use crate::app::{self, ClipRead, Source, now};
use input_hop::{
    geometry::{Display, Edge, Rect},
    protocol::{CLIP_LIMIT, Held, Input},
    tls::{Identity, Result},
};
use std::{
    collections::{HashSet, VecDeque},
    ffi::{CStr, CString, c_char},
    fs,
    path::{Path, PathBuf},
    process::Command,
    sync::{
        LazyLock, Mutex,
        atomic::{AtomicU64, Ordering},
    },
};

unsafe extern "C" {
    fn mac_menu();
    fn mac_startup_error(message: *const c_char);
    fn mac_begin_cursor_capture();
    fn mac_capture_stage() -> i32;
    fn mac_displays(rects: *mut f64, names: *mut c_char, limit: usize) -> usize;
    fn mac_status(value: *const c_char);
    fn mac_detail(value: *const c_char);
    fn mac_key_read(data: *mut u8, limit: usize) -> isize;
    fn mac_key_write(data: *const u8, len: usize) -> bool;
    fn mac_clip_count() -> isize;
    fn mac_clip_read(data: *mut u8, limit: usize) -> isize;
    fn mac_clip_write(data: *const u8, len: usize, expected: isize) -> isize;
}

#[derive(Default)]
struct Tap {
    available: bool,
    ticked: u64,
    until: u64,
    ack: u64,
    edge: Option<Edge>,
    control: Option<u64>,
    pending: Option<u64>,
    cursor_requested: bool,
    next: u64,
    queue: VecDeque<Source>,
    physical: HashSet<Held>,
    squelch: HashSet<Held>,
    forwarded: HashSet<Held>,
    consumed_command: HashSet<Held>,
    inward: bool,
    return_position: Option<(f64, f64)>,
    fraction: f64,
    last_blocked: u64,
    probe: bool,
    probe_capture: bool,
    probe_returned: bool,
}
static TAP: LazyLock<Mutex<Tap>> = LazyLock::new(|| {
    Mutex::new(Tap {
        ack: u64::MAX,
        inward: true,
        ..Tap::default()
    })
});
static GENERATION: AtomicU64 = AtomicU64::new(0);

impl Tap {
    fn request_cursor(&mut self, id: u64) -> bool {
        if self.pending != Some(id) || !self.available {
            return false;
        }
        self.cursor_requested = true;
        true
    }
    fn sync_cursor(&mut self, captured: bool) {
        if !captured && self.control.is_some() {
            self.restore();
        } else if captured && self.cursor_requested && self.available && self.physical.is_empty() {
            self.control = self.pending.take();
            self.cursor_requested = false;
        }
    }
    fn restore(&mut self) {
        self.return_to_mac(None);
    }
    fn return_to_mac(&mut self, fraction: Option<f64>) {
        let control = self.control.take();
        let pending = self.pending.take();
        self.cursor_requested = false;
        if control.is_some() {
            if !self.probe {
                self.return_position = self
                    .edge
                    .map(|edge| edge.return_point(fraction.unwrap_or(self.fraction)));
            }
            self.squelch.extend(
                self.physical
                    .iter()
                    .copied()
                    .filter(|held| !key_is_caps(*held)),
            );
        }
        if let Some(id) = control.or(pending) {
            self.forwarded.clear();
            self.consumed_command.clear();
            self.queue.clear();
            self.queue.push_back(Source::Return(id));
            self.inward = false;
        }
        self.probe = false;
        self.ack = u64::MAX;
    }
    fn expire(&mut self, clock: u64) {
        if !self.available || clock >= self.until || clock >= self.ack {
            self.restore();
        }
    }
    fn emit(&mut self, id: u64, clock: u64, event: Input) {
        if self.probe {
            return;
        }
        if self.queue.len() >= 128 {
            self.restore();
            return;
        }
        if let Input::Motion(dx, dy) = event
            && let Some(Source::Event(_, _, Input::Motion(x, y))) = self.queue.back_mut()
        {
            *x = x.saturating_add(dx);
            *y = y.saturating_add(dy);
            return;
        }
        self.queue.push_back(Source::Event(id, clock, event));
    }
}

fn key_is_caps(held: Held) -> bool {
    held == Held::Key(57)
}
fn command(held: Held) -> bool {
    matches!(held, Held::Key(54 | 55))
}

fn modifier_down(code: u32, flags: u64) -> bool {
    // The group bits come from Core Graphics. IOKit supplies left/right device bits.
    let (group, side, both) = match code {
        54 => (0x100000, 0x10, 0x18),
        55 => (0x100000, 0x08, 0x18),
        56 => (0x020000, 0x02, 0x06),
        60 => (0x020000, 0x04, 0x06),
        58 => (0x080000, 0x20, 0x60),
        61 => (0x080000, 0x40, 0x60),
        59 => (0x040000, 0x01, 0x2001),
        62 => (0x040000, 0x2000, 0x2001),
        63 => return flags & 0x800000 != 0,
        _ => return false,
    };
    flags & group != 0 && (flags & both == 0 || flags & side != 0)
}

#[unsafe(no_mangle)]
extern "C" fn hop_event(
    kind: u32,
    code: u32,
    dx: i32,
    dy: i32,
    x: f64,
    y: f64,
    flags: u64,
) -> bool {
    // Every holder of this lock does bounded in-memory work. A busy worker must not
    // turn a Windows-owned event into local input.
    let mut tap = TAP.lock().unwrap();
    route(
        &mut tap,
        now(),
        NativeEvent {
            kind,
            code,
            dx,
            dy,
            x,
            y,
            flags,
        },
    )
}

struct NativeEvent {
    kind: u32,
    code: u32,
    dx: i32,
    dy: i32,
    x: f64,
    y: f64,
    flags: u64,
}

fn route(tap: &mut Tap, clock: u64, event: NativeEvent) -> bool {
    let NativeEvent {
        kind,
        code,
        dx,
        dy,
        x,
        y,
        flags,
    } = event;
    tap.expire(clock);
    let mut transition = match kind {
        1..=3 => Some((Held::Key(code as u16), kind != 2)),
        4 | 5 => Some((Held::Button(code as u8), kind == 4)),
        _ => None,
    };
    if let Some((held, value)) = transition.as_mut() {
        if kind == 3 {
            *value = modifier_down(code, flags);
        }
        if key_is_caps(*held) {
            *value = false;
        }
        if tap.squelch.contains(held) {
            if !*value {
                tap.squelch.remove(held);
                tap.physical.remove(held);
            }
            return true;
        }
        if *value {
            tap.physical.insert(*held);
        } else {
            tap.physical.remove(held);
        }
    }
    if let Some(id) = tap.control {
        let shift_cmd = flags & 0x120000 == 0x120000 && flags & 0xC0000 == 0;
        let emergency = flags & 0xC0000 == 0xC0000;
        if kind == 1 && code == 53 && emergency {
            tap.probe_returned = tap.probe;
            tap.restore();
            return true;
        }
        if kind == 1 && code == 21 && shift_cmd {
            if tap.squelch.insert(Held::Key(21)) {
                tap.consumed_command
                    .extend(tap.physical.iter().copied().filter(|held| command(*held)));
                let modifiers: Vec<_> = tap
                    .forwarded
                    .iter()
                    .copied()
                    .filter(|key| matches!(key, Held::Key(54 | 55 | 56 | 60)))
                    .collect();
                for key in modifiers {
                    tap.forwarded.remove(&key);
                    tap.emit(id, clock, Input::Transition(key, false));
                }
                tap.probe_capture = tap.probe;
                tap.emit(id, clock, Input::Capture);
            }
            return true;
        }
        if let Some((held, down)) = transition {
            if key_is_caps(held) {
                if kind == 3 {
                    tap.emit(id, clock, Input::Transition(held, true));
                    tap.emit(id, clock, Input::Transition(held, false));
                }
                return true;
            }
            if down && command(held) {
                return true;
            }
            if down {
                if !matches!(held, Held::Key(54..=62)) {
                    let deferred: Vec<_> = tap
                        .physical
                        .iter()
                        .copied()
                        .filter(|key| {
                            matches!(key, Held::Key(54 | 55 | 56 | 60))
                                && *key != held
                                && !tap.forwarded.contains(key)
                        })
                        .collect();
                    for key in deferred {
                        tap.forwarded.insert(key);
                        tap.emit(id, clock, Input::Transition(key, true));
                    }
                }
                tap.forwarded.insert(held);
            } else if !tap.forwarded.remove(&held) {
                if command(held) && !tap.consumed_command.remove(&held) {
                    tap.emit(id, clock, Input::Transition(held, true));
                    tap.emit(id, clock, Input::Transition(held, false));
                }
                return true;
            }
            tap.emit(id, clock, Input::Transition(held, down));
        } else if kind == 7 {
            tap.emit(id, clock, Input::Motion(dx, dy));
        } else if kind == 6 {
            tap.emit(id, clock, Input::Scroll(dx, dy));
        }
        return true;
    }
    if let Some(edge) = tap.edge {
        if kind == 7 {
            tap.physical.retain(|held| match *held {
                Held::Key(code @ 54..=63) => modifier_down(u32::from(code), flags),
                _ => true,
            });
        }
        if kind == 7 && edge.rearmed(x, y) {
            tap.inward = true;
        }
        let fraction = if kind == 7 {
            edge.crossing(x, y, dx, dy)
        } else {
            None
        };
        if tap.pending.is_some() && (kind != 7 || !edge.near_boundary(x, y)) {
            tap.pending = None;
            tap.cursor_requested = false;
        }
        let modifiers = flags & 0x9E0000 != 0;
        if let Some(fraction) = fraction
            && tap.available
            && clock < tap.until
            && tap.pending.is_none()
        {
            if tap.inward && tap.physical.is_empty() && !modifiers {
                tap.next += 1;
                let id = tap.next;
                tap.pending = Some(id);
                tap.fraction = fraction;
                tap.queue
                    .retain(|source| !matches!(source, Source::Cross(..)));
                tap.queue.push_back(Source::Cross(id, fraction));
            } else if clock.saturating_sub(tap.last_blocked) >= 1000 && tap.queue.len() < 128 {
                tap.last_blocked = clock;
                let reason = if !tap.inward {
                    "Move slightly inward before crossing again"
                } else {
                    "Release held keys and mouse buttons before crossing"
                };
                tap.queue.push_back(Source::Blocked(reason));
            }
        }
    }
    false
}

#[unsafe(no_mangle)]
extern "C" fn hop_tick(available: bool) {
    let (probe_capture, probe_returned, changed) = {
        let mut tap = TAP.lock().unwrap();
        let changed = tap.available != available;
        if changed {
            GENERATION.fetch_add(1, Ordering::AcqRel);
        }
        tap.available = available;
        tap.ticked = now();
        let clock = tap.ticked;
        tap.expire(clock);
        (
            std::mem::take(&mut tap.probe_capture),
            std::mem::take(&mut tap.probe_returned),
            changed,
        )
    };
    if probe_capture {
        detail("Probe claimed the screenshot chord");
    }
    if probe_returned {
        status("Probe returned to local input");
    } else if changed && !available {
        status("Capture unavailable · check permissions, secure input, or sleep");
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn hop_take_return_position(x: *mut f64, y: *mut f64) -> bool {
    let Some((px, py)) = TAP.lock().unwrap().return_position.take() else {
        return false;
    };
    unsafe {
        *x = px;
        *y = py;
    }
    true
}
#[unsafe(no_mangle)]
extern "C" fn hop_return_position_applied(x: f64, y: f64) {
    let mut tap = TAP.lock().unwrap();
    if tap.edge.is_some_and(|edge| edge.rearmed(x, y)) {
        tap.inward = true;
    }
}
#[unsafe(no_mangle)]
extern "C" fn hop_wants_cursor_capture() -> bool {
    let tap = TAP.lock().unwrap();
    tap.cursor_requested || tap.control.is_some()
}
#[unsafe(no_mangle)]
extern "C" fn hop_cursor_capture(captured: bool) {
    TAP.lock().unwrap().sync_cursor(captured);
}
#[unsafe(no_mangle)]
extern "C" fn hop_pairing_view(buffer: *mut c_char, limit: usize) -> bool {
    let (text, ready) = app::pairing_view();
    let Ok(text) = CString::new(text) else {
        return false;
    };
    let bytes = text.as_bytes_with_nul();
    if bytes.len() > limit {
        return false;
    }
    unsafe {
        std::ptr::copy_nonoverlapping(bytes.as_ptr().cast(), buffer, bytes.len());
    }
    ready
}

#[unsafe(no_mangle)]
extern "C" fn hop_action(action: u32, value: *const c_char) {
    if action == 10 {
        std::thread::spawn(|| {
            status("Probe starts in two seconds · switch to TextEdit");
            std::thread::sleep(std::time::Duration::from_secs(2));
            let start = {
                let mut tap = TAP.lock().unwrap();
                if tap.available
                    && tap.control.is_none()
                    && tap.pending.is_none()
                    && tap.physical.is_empty()
                {
                    tap.until = now() + 8000;
                    tap.pending = Some(0);
                    tap.probe = true;
                    true
                } else {
                    false
                }
            };
            if start && begin_activate(0) {
                let deadline = now() + 500;
                while pending(0) && now() < deadline {
                    std::thread::sleep(std::time::Duration::from_millis(10));
                }
                if active(0) {
                    status("Probe active · Control–Option–Escape returns");
                } else {
                    status(activation_failure());
                    restore();
                }
            } else {
                status("Probe could not start");
            }
        });
    } else {
        app::action(
            action,
            unsafe { CStr::from_ptr(value) }.to_str().unwrap_or(""),
        );
    }
}

pub fn startup_error(text: &str) {
    if let Ok(text) = CString::new(text) {
        unsafe {
            mac_startup_error(text.as_ptr());
        }
    }
}
pub fn menu() {
    unsafe {
        mac_menu();
    }
}
pub fn status(text: &str) {
    if let Ok(text) = CString::new(text) {
        unsafe {
            mac_status(text.as_ptr());
        }
    }
}
pub fn detail(text: &str) {
    if let Ok(text) = CString::new(text) {
        unsafe {
            mac_detail(text.as_ptr());
        }
    }
}
pub fn data_directory() -> PathBuf {
    PathBuf::from(std::env::var_os("HOME").unwrap()).join("Library/Application Support/Input Hop")
}
pub fn identity(_: &Path) -> Result<Vec<u8>> {
    let mut bytes = vec![0; 4096];
    match unsafe { mac_key_read(bytes.as_mut_ptr(), bytes.len()) } {
        -1 => Err("Cannot read the Input Hop device key from Keychain".into()),
        0 => {
            let bytes = Identity::generate()?;
            if unsafe { mac_key_write(bytes.as_ptr(), bytes.len()) } {
                Ok(bytes)
            } else {
                Err("Cannot save the Input Hop device key in Keychain".into())
            }
        }
        size => {
            bytes.truncate(size as usize);
            Ok(bytes)
        }
    }
}
pub fn available() -> bool {
    let tap = TAP.lock().unwrap();
    tap.available && now().saturating_sub(tap.ticked) < 250
}
pub fn generation() -> u64 {
    GENERATION.load(Ordering::Acquire)
}
pub fn restore() {
    let mut tap = TAP.lock().unwrap();
    tap.restore();
    tap.until = 0;
}
pub fn returned(fraction: Option<f64>) {
    TAP.lock().unwrap().return_to_mac(fraction);
}
pub fn lease(until: u64, edge: Option<Edge>) {
    let mut tap = TAP.lock().unwrap();
    if !tap.probe {
        tap.expire(now());
        tap.until = until;
        tap.edge = edge;
    }
}
pub fn pending(id: u64) -> bool {
    TAP.lock().unwrap().pending == Some(id)
}
pub fn active(id: u64) -> bool {
    TAP.lock().unwrap().control == Some(id)
}
pub fn begin_activate(id: u64) -> bool {
    {
        let mut tap = TAP.lock().unwrap();
        tap.expire(now());
        if !tap.request_cursor(id) {
            return false;
        }
    }
    unsafe {
        mac_begin_cursor_capture();
    }
    true
}
pub fn activation_failure() -> &'static str {
    match unsafe { mac_capture_stage() } {
        1 => "macOS background pointer capture is unavailable",
        2 => "macOS refused to disconnect movement from the Mac pointer",
        3 => "macOS refused to hide the Mac pointer",
        4 => "Mac lost native cursor capture before the handoff completed",
        _ => "Mac canceled the crossing before taking native cursor capture",
    }
}
pub fn source() -> Option<Source> {
    TAP.lock().unwrap().queue.pop_front()
}
pub fn ack_deadline(until: u64) {
    TAP.lock().unwrap().ack = until;
}
pub fn displays() -> Vec<Display> {
    let mut bounds = [[0.; 4]; 64];
    let mut names = [[0; 40]; 64];
    let count = unsafe {
        mac_displays(
            bounds.as_mut_ptr().cast(),
            names.as_mut_ptr().cast(),
            bounds.len(),
        )
    };
    bounds[..count]
        .iter()
        .zip(names.iter())
        .map(|(&[x, y, w, h], name)| {
            let id = unsafe { CStr::from_ptr(name.as_ptr()) }
                .to_string_lossy()
                .into_owned();
            Display(id, Rect(x, y, w, h))
        })
        .collect()
}
pub fn warp(_: f64, _: f64) -> bool {
    false
}
pub fn position() -> Option<(f64, f64)> {
    None
}
pub fn inject(_: Input, _: u64) -> bool {
    false
}
pub fn inject_cleanup(_: Input) -> bool {
    false
}
pub fn recover_pressed() -> bool {
    true
}
pub fn capture_result() -> Option<(u64, std::result::Result<String, String>)> {
    None
}

pub fn clip_count() -> u64 {
    unsafe { mac_clip_count() as u64 }
}
pub fn clip_read() -> ClipRead {
    let mut bytes = vec![0; CLIP_LIMIT];
    match unsafe { mac_clip_read(bytes.as_mut_ptr(), bytes.len()) } {
        -1 => ClipRead::Ignore,
        -2 => ClipRead::Oversize,
        size => {
            bytes.truncate(size as usize);
            String::from_utf8(bytes).map_or(ClipRead::Ignore, ClipRead::Text)
        }
    }
}
pub fn clip_write(text: &str, expected: u64) -> Option<u64> {
    let value = unsafe { mac_clip_write(text.as_ptr(), text.len(), expected as isize) };
    u64::try_from(value).ok()
}
pub fn login(enable: bool) -> Result<()> {
    let executable = std::env::current_exe()?;
    if !executable
        .to_string_lossy()
        .contains(".app/Contents/MacOS/")
    {
        return Err("Install Input Hop.app before enabling launch at login".into());
    }
    let dir = PathBuf::from(std::env::var_os("HOME").unwrap()).join("Library/LaunchAgents");
    let plist = dir.join("com.inputhop.app.plist");
    if enable {
        fs::create_dir_all(&dir)?;
        let executable = executable
            .to_string_lossy()
            .replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;");
        fs::write(
            &plist,
            format!(
                r#"<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0"><dict><key>Label</key><string>com.inputhop.app</string>
<key>ProgramArguments</key><array><string>{executable}</string></array>
<key>RunAtLoad</key><true/><key>KeepAlive</key><dict><key>SuccessfulExit</key><false/></dict>
<key>ThrottleInterval</key><integer>10</integer></dict></plist>"#
            ),
        )?;
        let uid = Command::new("/usr/bin/id").arg("-u").output()?;
        let service = format!(
            "gui/{}/com.inputhop.app",
            String::from_utf8(uid.stdout)?.trim()
        );
        if !Command::new("/bin/launchctl")
            .args(["enable", &service])
            .status()?
            .success()
        {
            return Err("Could not enable the Input Hop login supervisor".into());
        }
        detail("Launch at login enabled for the next sign-in");
    } else {
        if plist.exists() {
            fs::remove_file(plist)?;
        }
        let uid = Command::new("/usr/bin/id").arg("-u").output()?;
        let service = format!(
            "gui/{}/com.inputhop.app",
            String::from_utf8(uid.stdout)?.trim()
        );
        let _ = Command::new("/bin/launchctl")
            .args(["disable", &service])
            .status();
        detail("Launch at login disabled");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(tap: &mut Tap, kind: u32, code: u32, flags: u64) -> bool {
        route(
            tap,
            100,
            NativeEvent {
                kind,
                code,
                dx: 0,
                dy: 0,
                x: 0.0,
                y: 0.0,
                flags,
            },
        )
    }

    #[test]
    fn a_modifier_released_after_launch_does_not_block_the_edge() {
        use input_hop::geometry::{Display, Rect};
        let displays = [Display("mac".into(), Rect(0., 0., 1600., 900.))];
        let mut tap = Tap {
            edge: Edge::select(&displays, 1, None).map(|(_, edge)| edge),
            available: true,
            until: 2000,
            ack: u64::MAX,
            inward: true,
            ..Tap::default()
        };
        assert!(!key(&mut tap, 3, 55, 0));
        assert!(!route(
            &mut tap,
            101,
            NativeEvent {
                kind: 7,
                code: 0,
                dx: 5,
                dy: 0,
                x: 1599.0,
                y: 300.0,
                flags: 0
            }
        ));
        assert!(matches!(tap.queue.pop_front(), Some(Source::Cross(1, _))));
    }

    #[test]
    fn releasing_left_shift_while_right_shift_is_down_uses_the_left_state() {
        let mut tap = Tap {
            available: true,
            until: 2000,
            ack: u64::MAX,
            ..Tap::default()
        };
        assert!(!key(&mut tap, 3, 56, 0x020000 | 2));
        assert!(!key(&mut tap, 3, 60, 0x020000 | 2 | 4));
        assert!(!key(&mut tap, 3, 56, 0x020000 | 4));
        assert_eq!(tap.physical, HashSet::from([Held::Key(60)]));
    }

    #[test]
    fn recovery_places_the_pointer_inside_the_mac_edge_only_after_active_control() {
        use input_hop::geometry::Rect;
        let displays = [Display("mac".into(), Rect(0., 0., 1600., 901.))];
        let edge = Edge::select(&displays, 1, None).unwrap().1;
        let mut tap = Tap {
            pending: Some(8),
            edge: Some(edge),
            fraction: 0.25,
            ..Tap::default()
        };
        tap.restore();
        assert_eq!(tap.return_position, None);
        tap.control = Some(9);
        tap.restore();
        let (x, y) = tap.return_position.take().unwrap();
        assert!(edge.rearmed(x, y));
        assert_eq!(y, 225.);
        tap.control = Some(10);
        tap.return_to_mac(Some(0.75));
        assert_eq!(tap.return_position.take(), Some((x, 675.)));
        tap.restore();
        assert_eq!(tap.return_position, None);
    }

    #[test]
    fn input_stays_local_until_native_capture_succeeds_and_returns_on_capture_loss() {
        let mut tap = Tap {
            pending: Some(8),
            available: true,
            until: 2000,
            ack: u64::MAX,
            ..Tap::default()
        };
        assert!(tap.request_cursor(8));
        assert!(tap.control.is_none());
        tap.sync_cursor(false);
        assert!(tap.control.is_none());
        tap.sync_cursor(true);
        assert_eq!(tap.control, Some(8));
        assert!(key(&mut tap, 1, 0, 0));
        tap.sync_cursor(false);
        assert!(matches!(tap.queue.pop_front(), Some(Source::Return(8))));
        assert!(key(&mut tap, 2, 0, 0));
        assert!(!key(&mut tap, 1, 0, 0));
    }

    #[test]
    fn remote_capture_balances_shift_and_consumes_repeats_and_key_up() {
        let mut tap = Tap {
            control: Some(3),
            available: true,
            until: 2000,
            ack: u64::MAX,
            ..Tap::default()
        };
        assert!(key(&mut tap, 3, 55, 0x100000));
        assert!(key(&mut tap, 3, 56, 0x120000));
        assert!(key(&mut tap, 1, 21, 0x120000));
        assert!(key(&mut tap, 1, 21, 0x120000));
        assert!(key(&mut tap, 2, 21, 0x120000));
        assert!(key(&mut tap, 3, 56, 0x100000));
        assert!(key(&mut tap, 3, 55, 0));
        let events: Vec<_> = tap
            .queue
            .into_iter()
            .filter_map(|item| match item {
                Source::Event(_, _, event) => Some(event),
                _ => None,
            })
            .collect();
        assert_eq!(
            events,
            [
                Input::Transition(Held::Key(56), true),
                Input::Transition(Held::Key(56), false),
                Input::Capture
            ]
        );
    }

    #[test]
    fn emergency_return_discards_remote_keys_until_physical_release() {
        let mut tap = Tap {
            control: Some(8),
            available: true,
            until: 2000,
            ack: u64::MAX,
            ..Tap::default()
        };
        assert!(key(&mut tap, 1, 0, 0));
        assert!(key(&mut tap, 1, 53, 0xC0000));
        assert!(matches!(tap.queue.pop_front(), Some(Source::Return(8))));
        assert!(key(&mut tap, 1, 0, 0));
        assert!(key(&mut tap, 2, 0, 0));
        assert!(!key(&mut tap, 1, 0, 0));
    }
}
