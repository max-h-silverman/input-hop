use crate::platform;
use input_hop::{
    clipboard::ClipboardTracker,
    control::{FreshInput, INPUT_MS, LEASE_MS, Lease, Outstanding, Receiver},
    geometry::{Display, Edge, ReturnGate},
    protocol::{CLIP_FRAME, Frame, INPUT_FRAME, Input, VERSION, nonce},
    tls::{Greeting, Identity, Link, Packet, Result},
};
use serde::{Deserialize, Serialize};
use std::{
    fs,
    io::Write,
    net::{SocketAddr, TcpListener, TcpStream, ToSocketAddrs},
    path::PathBuf,
    sync::mpsc,
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

const MAC: bool = cfg!(target_os = "macos");
const PORT: u16 = 47273;
const SERVICE: &str = "_inputhop._tcp.local.";
static APP: OnceLock<App> = OnceLock::new();

#[derive(Clone, Default, Deserialize, Serialize)]
struct Settings {
    peer: Option<[u8; 32]>,
    address: String,
    side: Option<usize>,
    #[serde(default)]
    monitor: Option<String>,
    paused: bool,
}
struct Setup {
    until: u64,
    attempts: u8,
    prompt: String,
    confirmed: bool,
}
impl Setup {
    fn open(&self, clock: u64) -> bool {
        clock < self.until && self.attempts > 0
    }

    fn claim(&mut self, clock: u64, peer_ready: bool) -> Result<()> {
        if !self.open(clock) || !peer_ready {
            return Err("Open pairing on both computers".into());
        }
        self.attempts -= 1;
        Ok(())
    }
}
struct PairingPrompt(String);
impl Drop for PairingPrompt {
    fn drop(&mut self) {
        let mut setup = app().setup.lock().unwrap();
        if setup.prompt == self.0 {
            setup.prompt.clear();
            setup.confirmed = false;
        }
    }
}
struct Sidecar {
    token: [u8; 32],
    peer: [u8; 32],
    live: Arc<AtomicBool>,
    deadline: Arc<AtomicU64>,
    connected: bool,
}
struct App {
    started: Instant,
    dir: PathBuf,
    settings: Mutex<Settings>,
    setup: Mutex<Setup>,
    clip: Mutex<Option<Sidecar>>,
    running: AtomicBool,
    round_trip: AtomicU8,
    log: mpsc::SyncSender<String>,
    _lock: fs::File,
}
fn app() -> &'static App {
    APP.get().unwrap()
}
#[cfg(windows)]
pub fn paused() -> bool {
    app().settings.lock().unwrap().paused
}

pub fn now() -> u64 {
    app().started.elapsed().as_millis() as u64
}
pub(crate) fn diagnostic(message: &str) {
    let clean: String = message
        .chars()
        .filter(|character| !character.is_control())
        .collect();
    let _ = app().log.try_send(format!("{} ms {clean}", now()));
}
fn report(status: &str) {
    platform::status(status);
    diagnostic(status);
}
fn write_diagnostics(dir: PathBuf, messages: mpsc::Receiver<String>) {
    let path = dir.join("diagnostics.log");
    for message in messages {
        if fs::metadata(&path).is_ok_and(|m| m.len() >= 128 * 1024) {
            let _ = fs::rename(&path, dir.join("diagnostics.previous.log"));
        }
        if let Ok(mut file) = fs::OpenOptions::new().create(true).append(true).open(&path) {
            let _ = writeln!(file, "{message}");
        }
    }
}

fn update(change: impl FnOnce(&mut Settings)) -> Result<()> {
    let mut settings = app().settings.lock().unwrap();
    let mut next = settings.clone();
    change(&mut next);
    let path = app().dir.join("settings.json");
    let temporary = path.with_extension("tmp");
    fs::write(&temporary, serde_json::to_vec(&next)?)?;
    fs::rename(temporary, path)?;
    *settings = next;
    Ok(())
}
pub fn prepare() -> Result<()> {
    let dir = platform::data_directory();
    fs::create_dir_all(&dir)?;
    let lock = fs::File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(dir.join("app.lock"))?;
    lock.try_lock()
        .map_err(|_| "Another Input Hop instance is running")?;
    let settings = match fs::read(dir.join("settings.json")) {
        Ok(bytes) => serde_json::from_slice(&bytes)
            .map_err(|error| format!("Invalid Input Hop settings: {error}"))?,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Settings::default(),
        Err(error) => return Err(format!("Cannot read Input Hop settings: {error}").into()),
    };
    let (log, messages) = mpsc::sync_channel(128);
    let log_directory = dir.clone();
    APP.set(App {
        started: Instant::now(),
        dir,
        settings: Mutex::new(settings),
        setup: Mutex::new(Setup {
            until: 0,
            attempts: 0,
            prompt: String::new(),
            confirmed: false,
        }),
        clip: Mutex::new(None),
        running: AtomicBool::new(true),
        round_trip: AtomicU8::new(0),
        log,
        _lock: lock,
    })
    .ok()
    .unwrap();
    thread::spawn(move || write_diagnostics(log_directory, messages));
    thread::spawn(|| {
        if let Err(error) = run() {
            report(&format!("Stopped · {error}"));
        }
    });
    Ok(())
}
pub fn action(action: u32, value: &str) {
    let result = match action {
        2 if app().settings.lock().unwrap().peer.is_some() => {
            Err("Forget the paired device before opening pairing".into())
        }
        2 => {
            let mut setup = app().setup.lock().unwrap();
            *setup = Setup {
                until: now() + 120_000,
                attempts: 5,
                prompt: String::new(),
                confirmed: false,
            };
            platform::detail("Pairing open for two minutes");
            Ok(())
        }
        3 => {
            let mut setup = app().setup.lock().unwrap();
            if setup.until > now() && !setup.prompt.is_empty() && value == setup.prompt {
                setup.confirmed = true;
                diagnostic("Local pairing code confirmed");
            }
            Ok(())
        }
        4..=6 => {
            platform::restore();
            let mut setup = app().setup.lock().unwrap();
            if action == 6 {
                setup.until = 0;
                setup.confirmed = false;
            }
            let result = update(|settings| {
                if action == 6 {
                    settings.peer = None;
                }
                if action != 6 {
                    settings.paused = action == 4;
                }
            });
            if result.is_ok() {
                platform::detail(match action {
                    4 => "Paused",
                    5 => "Resuming",
                    _ => "Device forgotten",
                });
            }
            result
        }
        7 | 8 => platform::login(action == 7),
        9 => {
            app().running.store(false, Ordering::Release);
            platform::restore();
            Ok(())
        }
        11 => {
            platform::restore();
            update(|settings| settings.address = value.trim().to_owned())
        }
        12 => {
            app().round_trip.store(1, Ordering::Release);
            platform::detail("Round trip test · cross to Windows, then cross back");
            Ok(())
        }
        20..=23 => {
            platform::restore();
            let side = (action - 20) as usize;
            let displays = platform::displays();
            match Edge::select(&displays, side, None) {
                Some((monitor, _)) => update(|settings| {
                    settings.side = Some(side);
                    settings.monitor = Some(monitor.to_owned());
                }),
                None => Err("The selected edge is unavailable".into()),
            }
        }
        _ => Ok(()),
    };
    if let Err(error) = result {
        platform::detail(&error.to_string());
    }
}
pub fn pairing_view() -> (String, bool) {
    let setup = app().setup.lock().unwrap();
    let paired = app().settings.lock().unwrap().peer.is_some();
    if paired && setup.until == 0 {
        return (
            "Device paired. Close this window and look for Ready in the Input Hop menu.".into(),
            false,
        );
    }
    if now() >= setup.until {
        return (
            "Pairing expired. Choose Open pairing again on both computers.".into(),
            false,
        );
    }
    if setup.confirmed {
        return (
            "Code confirmed here. Confirm the matching code on the other computer.".into(),
            false,
        );
    }
    if !setup.prompt.is_empty() {
        return (setup.prompt.clone(), true);
    }
    if setup.attempts == 0 {
        return (
            "No pairing attempts remain. Choose Open pairing again on both computers.".into(),
            false,
        );
    }
    (
        "Waiting for the other computer. Choose Open pairing there too.".into(),
        false,
    )
}

fn edge(displays: &[Display], settings: &Settings) -> Option<Edge> {
    let side = settings.side.unwrap_or(usize::from(MAC));
    Edge::select(displays, side, settings.monitor.as_deref())
        .or_else(|| Edge::select(displays, side, None))
        .map(|(_, edge)| edge)
}
fn remember_default_edge(displays: &[Display]) -> Result<()> {
    let settings = app().settings.lock().unwrap().clone();
    if settings.monitor.is_none() {
        let side = settings.side.unwrap_or(usize::from(MAC));
        if let Some((monitor, _)) = Edge::select(displays, side, None) {
            update(|settings| {
                if settings.monitor.is_none() {
                    settings.monitor = Some(monitor.to_owned());
                }
            })?;
        }
    }
    Ok(())
}
fn trust(link: &mut Link, greeting: &Greeting) -> Result<()> {
    let pinned = app().settings.lock().unwrap().peer;
    if pinned.is_some_and(|peer| peer != link.peer) {
        return Err("Peer key changed · Forget Device to pair again".into());
    }
    let (deadline, _prompt) = if pinned.is_some() {
        (now() + 2_000, None)
    } else {
        let mut setup = app().setup.lock().unwrap();
        setup.claim(now(), greeting.pairing_ready)?;
        setup.prompt = format!("{} · {}", greeting.name, link.code);
        setup.confirmed = false;
        platform::detail(&setup.prompt);
        diagnostic("Pairing code offered");
        (setup.until, Some(PairingPrompt(setup.prompt.clone())))
    };
    let mut sent = false;
    let mut accepted = false;
    let mut saved = false;
    loop {
        {
            let setup = app().setup.lock().unwrap();
            if now() >= deadline || (pinned.is_none() && now() >= setup.until) {
                return Err("Peer authorization expired".into());
            }
            if (setup.confirmed || pinned.is_some()) && !sent {
                link.send(&Frame::Confirm, INPUT_FRAME)?;
                sent = true;
            }
        }
        if sent && accepted && !saved {
            if pinned.is_none() {
                let setup = app().setup.lock().unwrap();
                if now() >= setup.until || !setup.confirmed {
                    return Err("Pairing was canceled".into());
                }
                update(|settings| settings.peer = Some(link.peer))?;
            }
            link.send(&Frame::Saved, INPUT_FRAME)?;
            saved = true;
        }
        match link.read(INPUT_FRAME)? {
            Some(Frame::Confirm) => accepted = true,
            Some(Frame::Saved) if saved => {
                if pinned.is_none() {
                    app().setup.lock().unwrap().until = 0;
                    platform::detail("Device paired");
                    diagnostic("Both computers confirmed pairing");
                }
                return Ok(());
            }
            Some(_) => return Err("expected pairing confirmation".into()),
            None => {}
        }
    }
}
fn hello(peer: [u8; 32], clip: Option<[u8; 32]>) -> Frame {
    let pinned = app().settings.lock().unwrap().peer;
    let pairing_ready = clip.is_none()
        && (pinned == Some(peer) || (pinned.is_none() && app().setup.lock().unwrap().open(now())));
    let name = std::env::var(if MAC { "USER" } else { "COMPUTERNAME" }).unwrap_or_default();
    Frame::Hello {
        version: VERSION,
        name: if MAC {
            format!("MacBook ({name})")
        } else {
            name
        },
        clip,
        pairing_ready,
    }
}
fn continue_session(peer: [u8; 32]) -> bool {
    let settings = app().settings.lock().unwrap();
    app().running.load(Ordering::Acquire) && !settings.paused && settings.peer == Some(peer)
}

fn run() -> Result<()> {
    let identity = Arc::new(Identity::load(&platform::identity(&app().dir)?)?);
    let mdns = mdns_sd::ServiceDaemon::new()?;
    if MAC {
        let service = mdns_sd::ServiceInfo::new(
            SERVICE,
            "Input Hop Mac",
            "input-hop-mac.local.",
            (),
            PORT,
            None,
        )?
        .enable_addr_auto();
        mdns.register(service)?;
        let listener = TcpListener::bind(("0.0.0.0", PORT))?;
        let busy = Arc::new(AtomicBool::new(false));
        let count = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        report("Waiting for Windows");
        for socket in listener.incoming() {
            let socket = socket?;
            if count.fetch_add(1, Ordering::AcqRel) >= 4 {
                count.fetch_sub(1, Ordering::AcqRel);
                continue;
            }
            let identity = identity.clone();
            let busy = busy.clone();
            let count = count.clone();
            thread::spawn(move || {
                let outcome = (|| -> Result<()> {
                    let mut link = Link::open(socket, &identity, true)?;
                    let greeting = link.hello(INPUT_FRAME)?;
                    if let Some(token) = greeting.clip {
                        let (live, deadline) = {
                            let mut slot = app().clip.lock().unwrap();
                            let entry = slot
                                .as_mut()
                                .filter(|entry| {
                                    entry.token == token
                                        && entry.peer == link.peer
                                        && !entry.connected
                                })
                                .ok_or("obsolete clipboard connection")?;
                            entry.connected = true;
                            (entry.live.clone(), entry.deadline.clone())
                        };
                        let peer = link.peer;
                        clipboard(link, identity.id, live, deadline);
                        if let Some(entry) = app()
                            .clip
                            .lock()
                            .unwrap()
                            .as_mut()
                            .filter(|entry| entry.token == token && entry.peer == peer)
                        {
                            entry.connected = false;
                        }
                        return Ok(());
                    }
                    if busy.swap(true, Ordering::AcqRel) {
                        return Ok(());
                    }
                    let outcome = connected(link, greeting, identity.clone(), None);
                    busy.store(false, Ordering::Release);
                    outcome
                })();
                if let Err(error) = outcome {
                    report(&error.to_string());
                }
                count.fetch_sub(1, Ordering::AcqRel);
            });
        }
    } else {
        let browse = mdns.browse(SERVICE)?;
        let mut discovered = Vec::new();
        let mut receiver = Receiver::default();
        let mut retry = 150;
        while app().running.load(Ordering::Acquire) {
            if platform::available() {
                receiver.stop(platform::inject_cleanup);
            }
            while let Ok(event) = browse.try_recv() {
                if let mdns_sd::ServiceEvent::ServiceResolved(service) = event {
                    discovered = service
                        .get_addresses()
                        .iter()
                        .filter_map(|ip| match ip.to_ip_addr() {
                            std::net::IpAddr::V4(ip) => {
                                Some(SocketAddr::new(ip.into(), service.get_port()))
                            }
                            _ => None,
                        })
                        .collect();
                }
            }
            let settings = app().settings.lock().unwrap().clone();
            if !settings.paused
                && platform::available()
                && receiver.stop(platform::inject_cleanup)
                && platform::recover_pressed()
            {
                let mut addresses = Vec::new();
                if !settings.address.is_empty()
                    && let Ok(manual) = (settings.address.as_str(), PORT).to_socket_addrs()
                {
                    addresses.extend(manual);
                }
                addresses.extend(discovered.iter().copied());
                addresses.dedup();
                for address in addresses.into_iter().take(3) {
                    let Ok(socket) =
                        TcpStream::connect_timeout(&address, Duration::from_millis(350))
                    else {
                        continue;
                    };
                    let connected_at = now();
                    let outcome = (|| -> Result<()> {
                        let mut link = Link::open(socket, &identity, false)?;
                        link.send(&hello(link.peer, None), INPUT_FRAME)?;
                        let greeting = link.hello(INPUT_FRAME)?;
                        connected(
                            link,
                            greeting,
                            identity.clone(),
                            Some((address, &mut receiver)),
                        )
                    })();
                    if let Err(error) = outcome {
                        report(&error.to_string());
                    }
                    if now().saturating_sub(connected_at) >= LEASE_MS {
                        retry = 150;
                    }
                    if !receiver.empty() {
                        break;
                    }
                }
            }
            let wake = platform::generation();
            let delay = retry + u64::from(nonce::<1>()[0]);
            let started = now();
            while now() - started < delay
                && platform::generation() == wake
                && browse.is_empty()
                && app().running.load(Ordering::Acquire)
            {
                thread::sleep(Duration::from_millis(50));
            }
            retry = (retry * 2).min(4700);
        }
    }
    Ok(())
}

fn connected(
    mut link: Link,
    greeting: Greeting,
    identity: Arc<Identity>,
    windows: Option<(SocketAddr, &mut Receiver)>,
) -> Result<()> {
    if MAC {
        link.send(&hello(link.peer, None), INPUT_FRAME)?;
    }
    trust(&mut link, &greeting)?;
    let name = greeting.name;
    if !platform::available() {
        return Err(if MAC {
            "Mac capture unavailable · check permissions or unlock the Mac"
        } else {
            "Windows desktop unavailable · unlock Windows"
        }
        .into());
    }
    let peer = link.peer;
    let live = Arc::new(AtomicBool::new(true));
    let clipboard_deadline = Arc::new(AtomicU64::new(0));
    let mut fallback = Receiver::default();
    let mut receiver = &mut fallback;
    if let Some((address, windows_receiver)) = windows {
        receiver = windows_receiver;
        let started = now();
        let token = loop {
            if now() - started >= LEASE_MS {
                return Err("clipboard session token expired".into());
            }
            match link.read(INPUT_FRAME)? {
                Some(Frame::ClipToken(token)) => break token,
                Some(_) => return Err("expected clipboard session token".into()),
                None => {}
            }
        };
        let live = live.clone();
        let deadline = clipboard_deadline.clone();
        thread::spawn(move || {
            while live.load(Ordering::Acquire) && continue_session(peer) {
                let result = (|| -> Result<()> {
                    let socket = TcpStream::connect_timeout(&address, Duration::from_millis(350))?;
                    let mut clip = Link::open(socket, &identity, false)?;
                    if clip.peer != peer {
                        return Err("clipboard key mismatch".into());
                    }
                    clip.send(&hello(peer, Some(token)), INPUT_FRAME)?;
                    clipboard(clip, identity.id, live.clone(), deadline.clone());
                    Ok(())
                })();
                if let Err(error) = result {
                    platform::detail(&error.to_string());
                }
                thread::sleep(Duration::from_millis(500));
            }
        });
    } else {
        let token = nonce();
        *app().clip.lock().unwrap() = Some(Sidecar {
            token,
            peer,
            live: live.clone(),
            deadline: clipboard_deadline.clone(),
            connected: false,
        });
        if let Err(error) = link.send(&Frame::ClipToken(token), INPUT_FRAME) {
            *app().clip.lock().unwrap() = None;
            return Err(error);
        }
    }
    let result = session(&mut link, &name, receiver, &clipboard_deadline);
    live.store(false, Ordering::Release);
    if MAC {
        *app().clip.lock().unwrap() = None;
    }
    platform::restore();
    if !receiver.stop(platform::inject_cleanup) {
        report("Waiting for Windows desktop to release held inputs");
    }
    result
}

#[allow(dead_code)]
pub enum Source {
    Cross(u64, f64),
    Blocked(&'static str),
    Event(u64, u64, Input),
    Return(u64),
}
pub enum ClipRead {
    Text(String),
    Oversize,
    Ignore,
    #[cfg_attr(target_os = "macos", allow(dead_code))]
    Busy,
}

#[derive(Default)]
struct CaptureNotice(std::collections::HashSet<u64>);
impl Drop for CaptureNotice {
    fn drop(&mut self) {
        if !self.0.is_empty() {
            platform::detail("Screenshot result unknown");
        }
    }
}

fn session(
    link: &mut Link,
    name: &str,
    receiver: &mut Receiver,
    clipboard_deadline: &AtomicU64,
) -> Result<()> {
    let mut lease = Lease::new(now());
    receiver.reset_sequence();
    let mut outstanding = Outstanding::new(u64::from_ne_bytes(nonce()) & 0x0000_ffff_ffff_ffff);
    let mut freshness = FreshInput::default();
    let mut latest_token = None;
    let mut crossing = None;
    let mut activation = None;
    let mut control = None;
    let mut last_control = 0;
    let mut return_gate = ReturnGate::default();
    let mut windows_entry = None;
    let mut ready = false;
    let desktop_generation = platform::generation();
    let mut displays = platform::displays();
    remember_default_edge(&displays)?;
    let mut current_edge = edge(&displays, &app().settings.lock().unwrap());
    if current_edge.is_none() {
        return Err("Configured display edge unavailable".into());
    }
    let mut last_geometry = now();
    let mut capture = CaptureNotice::default();
    let mut samples = Vec::with_capacity(512);
    let mut last_diagnostic = now();
    report(&format!("Checking connection to {name}"));
    loop {
        let clock = now();
        if !lease.alive(clock)
            || !continue_session(link.peer)
            || !platform::available()
            || platform::generation() != desktop_generation
        {
            return Err("Session ended · network, desktop, or permissions changed".into());
        }
        if clock.saturating_sub(last_diagnostic) >= 5000 && !samples.is_empty() {
            last_diagnostic = clock;
            samples.sort_unstable();
            let p95 = samples[(samples.len() * 95).div_ceil(100) - 1];
            let age = INPUT_MS.saturating_sub(outstanding.deadline().saturating_sub(clock));
            diagnostic(&format!(
                "applied={} input-to-ack p95={p95}ms samples={} oldest-pending={age}ms",
                outstanding.applied(),
                samples.len()
            ));
            samples.clear();
        }
        if clock.saturating_sub(last_geometry) >= 200 {
            last_geometry = clock;
            let layout = platform::displays();
            let next = edge(&layout, &app().settings.lock().unwrap());
            if displays != layout || current_edge != next {
                return Err("Display layout or edge changed · reconnecting".into());
            }
            displays = layout;
            current_edge = next;
            if current_edge.is_none() {
                return Err("Configured display edge unavailable".into());
            }
        }
        if let Some(value) = lease.challenge(clock) {
            link.send(&Frame::Ping(value), INPUT_FRAME)?;
        }
        if MAC {
            if outstanding.expired(clock) {
                return Err(format!(
                    "Input acknowledgement timed out after sequence {}",
                    outstanding.applied()
                )
                .into());
            }
            if let Some((id, deadline)) = crossing
                && (clock >= deadline || !platform::pending(id))
            {
                crossing = None;
                diagnostic("Mac canceled the pending edge crossing");
                platform::restore();
                link.send(&Frame::Stop(id, None), INPUT_FRAME)?;
            }
            if let Some((id, deadline)) = activation {
                if platform::active(id) {
                    activation = None;
                    control = Some(id);
                    let token = latest_token.ok_or("Windows input freshness expired")?;
                    let sequence = outstanding.sent(now());
                    platform::ack_deadline(outstanding.deadline());
                    link.send(
                        &Frame::Event {
                            control: id,
                            sequence,
                            token,
                            event: Input::Motion(0, 0),
                        },
                        INPUT_FRAME,
                    )?;
                    if app()
                        .round_trip
                        .compare_exchange(1, 2, Ordering::AcqRel, Ordering::Relaxed)
                        .is_ok()
                    {
                        platform::detail("Round trip test · cross back to the Mac");
                    }
                    report(&format!("Windows has control · {name}"));
                } else if clock >= deadline || !platform::pending(id) {
                    activation = None;
                    let reason = platform::activation_failure();
                    diagnostic(reason);
                    if app().round_trip.load(Ordering::Acquire) == 1 {
                        platform::detail(reason);
                    }
                    platform::restore();
                    link.send(&Frame::Stop(id, None), INPUT_FRAME)?;
                }
            }
            for _ in 0..32 {
                match platform::source() {
                    Some(Source::Cross(id, fraction))
                        if ready
                            && control.is_none()
                            && crossing.is_none()
                            && activation.is_none()
                            && platform::pending(id) =>
                    {
                        crossing = Some((id, now() + INPUT_MS));
                        diagnostic("Mac edge detected · checking Windows readiness");
                        link.send(
                            &Frame::Start {
                                control: id,
                                fraction,
                            },
                            INPUT_FRAME,
                        )?;
                    }
                    Some(Source::Event(id, queued, event)) if control == Some(id) => {
                        if now().saturating_sub(queued) >= INPUT_MS {
                            return Err("Input queue exceeded 250 ms".into());
                        }
                        let token = latest_token.ok_or("Windows input freshness expired")?;
                        let sequence = outstanding.sent(queued);
                        platform::ack_deadline(outstanding.deadline());
                        if matches!(event, Input::Capture) {
                            capture.0.insert(sequence);
                        }
                        link.send(
                            &Frame::Event {
                                control: id,
                                sequence,
                                token,
                                event,
                            },
                            INPUT_FRAME,
                        )?;
                    }
                    Some(Source::Return(id))
                        if control == Some(id)
                            || crossing.is_some_and(|(value, _)| value == id)
                            || activation.is_some_and(|(value, _)| value == id) =>
                    {
                        control = None;
                        crossing = None;
                        activation = None;
                        outstanding.clear();
                        platform::ack_deadline(u64::MAX);
                        diagnostic("Mac ended remote control");
                        report(&format!("Ready · {name}"));
                        link.send(&Frame::Stop(id, None), INPUT_FRAME)?;
                    }
                    Some(Source::Blocked(reason)) => {
                        diagnostic(reason);
                        if app().round_trip.load(Ordering::Acquire) == 1 {
                            platform::detail(reason);
                        }
                    }
                    Some(_) => {}
                    None => break,
                }
            }
            if control.is_some_and(|id| !platform::active(id)) {
                return Err("Mac restored local control · input path interrupted".into());
            }
        } else {
            if let Some(token) = freshness.issue(clock) {
                link.send(&Frame::Fresh(token), INPUT_FRAME)?;
            }
            while let Some((id, result)) = platform::capture_result() {
                link.send(&Frame::CaptureResult(id, result), INPUT_FRAME)?;
            }
        }
        let Some(frame) = link.read(INPUT_FRAME)? else {
            continue;
        };
        let clock = now();
        if !lease.alive(clock)
            || !platform::available()
            || platform::generation() != desktop_generation
        {
            return Err("Input worker deadline expired".into());
        }
        match frame {
            Frame::Ping(challenge) => {
                link.send(
                    &Frame::Pong {
                        challenge,
                        applied: receiver.applied(),
                    },
                    INPUT_FRAME,
                )?;
            }
            Frame::Pong { challenge, applied } if lease.receive(clock, challenge) => {
                clipboard_deadline.store(clock + LEASE_MS, Ordering::Release);
                if MAC {
                    if outstanding.expired(clock) || !outstanding.ack(applied) {
                        return Err("Late or invalid input acknowledgement".into());
                    }
                    platform::ack_deadline(outstanding.deadline());
                    platform::lease(clock + LEASE_MS, current_edge);
                }
                if !ready {
                    ready = true;
                    report(&format!("Ready · {name}"));
                }
            }
            Frame::Start {
                control: id,
                fraction,
            } if !MAC && ready && id > last_control => {
                last_control = id;
                let Some(selected) = current_edge else {
                    return Err("Windows edge unavailable".into());
                };
                if !fraction.is_finite() || !receiver.start(id) {
                    return Err("Windows cannot accept control".into());
                }
                windows_entry = Some(selected.entry(fraction));
                return_gate = ReturnGate::default();
                link.send(&Frame::Ready(id), INPUT_FRAME)?;
            }
            Frame::Ready(id) if MAC && crossing.is_some_and(|(value, _)| value == id) => {
                crossing = None;
                if platform::begin_activate(id) {
                    activation = Some((id, clock + 500));
                } else {
                    diagnostic("Mac canceled the crossing before requesting cursor capture");
                    link.send(&Frame::Stop(id, None), INPUT_FRAME)?;
                }
            }
            Frame::Ready(_) if MAC => {}
            Frame::Stop(id, fraction) => {
                if !MAC && receiver.control() == Some(id) {
                    windows_entry = None;
                    if !receiver.stop(platform::inject_cleanup) {
                        return Err("Windows could not release held input".into());
                    }
                }
                if MAC && control == Some(id) {
                    control = None;
                    outstanding.clear();
                    platform::ack_deadline(u64::MAX);
                    platform::returned(fraction);
                    if fraction.is_some() {
                        diagnostic("Returned at Windows edge");
                    }
                    if fraction.is_some() && app().round_trip.swap(0, Ordering::AcqRel) == 2 {
                        platform::detail("Round trip complete");
                    }
                }
                report(&format!("Ready · {name}"));
            }
            Frame::Fresh(token) if MAC => latest_token = Some(token),
            Frame::Event {
                control: id,
                sequence,
                token,
                event,
            } if !MAC => {
                if receiver.control() != Some(id) {
                    continue;
                }
                if !freshness.accepts(clock, token) {
                    return Err("Windows rejected stale input".into());
                }
                if let Some((x, y)) = windows_entry.take() {
                    if !platform::warp(x, y) {
                        return Err("Windows cannot position cursor".into());
                    }
                    report(&format!("Windows has control · {name}"));
                }
                let motion = if let Input::Motion(dx, dy) = event {
                    Some((dx, dy))
                } else {
                    None
                };
                let result = receiver.apply(id, sequence, event, |event| {
                    platform::inject(event, sequence)
                });
                if !result {
                    return Err(
                        "Windows input failed · check the active desktop or elevated window".into(),
                    );
                }
                link.send(&Frame::Ack(sequence), INPUT_FRAME)?;
                if let (Some(motion), Some(selected), Some(position)) =
                    (motion, current_edge, platform::position())
                    && let Some(fraction) =
                        return_gate.observe(selected, position, motion, !receiver.empty())
                {
                    receiver.stop(platform::inject_cleanup);
                    link.send(&Frame::Stop(id, Some(fraction)), INPUT_FRAME)?;
                    report(&format!("Ready · {name}"));
                }
            }
            Frame::Ack(sequence) if MAC => {
                if samples.len() < 512
                    && let Some(queued) = outstanding.queued(sequence)
                {
                    samples.push(clock.saturating_sub(queued));
                }
                if outstanding.expired(clock) || !outstanding.ack(sequence) {
                    return Err("Late or invalid input acknowledgement".into());
                }
                platform::ack_deadline(outstanding.deadline());
            }
            Frame::CaptureResult(id, result) if MAC && capture.0.remove(&id) => {
                let message = match result {
                    Ok(path) => format!("Screenshot saved · {path}"),
                    Err(error) => format!("Screenshot failed · {error}"),
                };
                platform::detail(&message);
            }
            Frame::CaptureResult(..) if MAC => {}
            Frame::Pong { .. } => {}
            _ => return Err("Unexpected frame for this computer or session".into()),
        }
    }
}

fn clipboard(mut link: Link, device: [u8; 32], live: Arc<AtomicBool>, deadline: Arc<AtomicU64>) {
    while live.load(Ordering::Acquire) && deadline.load(Ordering::Acquire) == 0 {
        thread::sleep(Duration::from_millis(15));
    }
    let peer = link.peer;
    let current = || {
        live.load(Ordering::Acquire)
            && now() < deadline.load(Ordering::Acquire)
            && continue_session(peer)
            && platform::available()
    };
    if link.clipboard_timeouts().is_err() {
        return;
    }
    let mut observed = platform::clip_count();
    let mut outgoing = None;
    let mut revisions = ClipboardTracker::new(device);
    let mut pending = None;
    while current() {
        let count = platform::clip_count();
        if count != observed && outgoing.is_none() {
            match platform::clip_read() {
                ClipRead::Busy => {}
                value => {
                    if platform::clip_count() != count {
                        continue;
                    }
                    observed = count;
                    let revision = revisions.local();
                    pending = None;
                    let text = match value {
                        ClipRead::Text(text) => Some(text),
                        ClipRead::Oversize => {
                            platform::detail("Clipboard exceeds 1 MiB");
                            None
                        }
                        _ => None,
                    };
                    match Packet::clipboard(&Frame::Clipboard(revision, text), CLIP_FRAME) {
                        Ok(packet) => outgoing = Some(packet),
                        Err(_) => break,
                    }
                }
            }
        }
        if let Some(packet) = outgoing.as_mut() {
            match link.send_step(packet) {
                Ok(true) => outgoing = None,
                Ok(false) => {}
                Err(_) => break,
            }
        }
        match link.read(CLIP_FRAME) {
            Ok(Some(Frame::Clipboard(revision, text))) => {
                if let Some(text) = revisions.remote(link.peer, revision, text) {
                    pending = text.map(|text| (text, now() + INPUT_MS));
                }
            }
            Ok(None) => {}
            _ => break,
        }
        if let Some((text, until)) = pending.as_ref() {
            if now() >= *until {
                pending = None;
            } else if current()
                && let Some(count) = platform::clip_write(text, observed)
            {
                observed = count;
                pending = None;
            }
        }
    }
    if live.load(Ordering::Acquire) {
        platform::detail("Clipboard link interrupted");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn return_edge_recovers_after_its_saved_monitor_disappears() {
        use input_hop::geometry::Rect;
        let settings = Settings {
            monitor: Some("old monitor".into()),
            side: Some(0),
            ..Settings::default()
        };
        let preferred = Display("old monitor".into(), Rect(0., 0., 1920., 1080.));
        let replacement = Display("new monitor".into(), Rect(-1600., 1080., 1600., 900.));
        let layout = [preferred, replacement];
        assert_eq!(edge(&layout, &settings).unwrap().entry(0.), (3., 0.));
        let selected = edge(&layout[1..], &settings).unwrap();
        assert_eq!(selected.entry(0.5), (-1597., 1529.5));
        assert!(edge(&[], &settings).is_none());
    }

    #[test]
    fn a_peer_waiting_for_local_setup_does_not_use_a_pairing_attempt() {
        let mut setup = Setup {
            until: 3000,
            attempts: 2,
            prompt: String::new(),
            confirmed: false,
        };
        assert!(setup.claim(1000, false).is_err());
        assert_eq!(setup.attempts, 2);
        assert!(setup.claim(1000, true).is_ok());
        assert_eq!(setup.attempts, 1);
        assert!(setup.claim(3000, true).is_err());
        assert_eq!(setup.attempts, 1);
    }
}
