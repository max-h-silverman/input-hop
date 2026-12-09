use crate::app::{self, ClipRead, Source};
use input_hop::{
    geometry::{Display, Edge, Rect, windows_mouse_coordinate},
    protocol::{CLIP_LIMIT, Held, Input, nonce},
    tls::{Identity, Result},
};
use std::{
    ffi::c_void,
    fs,
    mem::{size_of, zeroed},
    os::windows::ffi::{OsStrExt, OsStringExt},
    path::{Path, PathBuf},
    process::Command,
    ptr::{null, null_mut},
    sync::{
        LazyLock, Mutex, OnceLock,
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
        mpsc,
    },
    time::{SystemTime, UNIX_EPOCH},
};
use windows_sys::Win32::{
    Foundation::*,
    Graphics::Gdi::*,
    Security::Cryptography::*,
    Storage::FileSystem::MoveFileExW,
    System::{
        Com::CoTaskMemFree, DataExchange::*, LibraryLoader::GetModuleHandleW, Memory::*,
        RemoteDesktop::*, StationsAndDesktops::*,
    },
    UI::{HiDpi::*, Input::KeyboardAndMouse::*, Shell::*, WindowsAndMessaging::*},
};

type Pressed = std::collections::HashSet<Held>;
static PRESSED: Mutex<Option<Pressed>> = Mutex::new(None);
type CaptureResult = (u64, std::result::Result<String, String>);
static CAPTURE: OnceLock<(
    mpsc::SyncSender<CaptureResult>,
    Mutex<mpsc::Receiver<CaptureResult>>,
)> = OnceLock::new();
static CAPTURING: AtomicBool = AtomicBool::new(false);
static CURSOR_FLAGS: AtomicUsize = AtomicUsize::new(usize::MAX);
static WINDOW: AtomicUsize = AtomicUsize::new(0);
static EDIT: AtomicUsize = AtomicUsize::new(0);
static PAIR_WINDOW: AtomicUsize = AtomicUsize::new(0);
static PAIR_STATE: AtomicUsize = AtomicUsize::new(0);
static PAIR_CONFIRM: AtomicUsize = AtomicUsize::new(0);
static SUSPENDED: AtomicBool = AtomicBool::new(false);
static LOCKED: AtomicBool = AtomicBool::new(false);
static GENERATION: AtomicU64 = AtomicU64::new(0);
static STATUS: LazyLock<Mutex<String>> = LazyLock::new(|| Mutex::new("Waiting for MacBook".into()));
static DETAIL: LazyLock<Mutex<String>> = LazyLock::new(|| Mutex::new(String::new()));
const TRAY: u32 = WM_APP + 1;

fn wide(value: &str) -> Vec<u16> {
    value.encode_utf16().chain([0]).collect()
}
fn hwnd() -> HWND {
    WINDOW.load(Ordering::Acquire) as HWND
}
fn update_tray() {
    let window = hwnd();
    if window.is_null() {
        return;
    }
    let mut icon = tray(window);
    icon.uFlags = NIF_TIP;
    let status = STATUS.lock().unwrap();
    for (dst, src) in icon.szTip.iter_mut().take(127).zip(status.encode_utf16()) {
        *dst = src;
    }
    unsafe {
        Shell_NotifyIconW(NIM_MODIFY, &icon);
    }
}
fn tray(window: HWND) -> NOTIFYICONDATAW {
    let mut icon: NOTIFYICONDATAW = unsafe { zeroed() };
    icon.cbSize = size_of::<NOTIFYICONDATAW>() as u32;
    icon.hWnd = window;
    icon.uID = 1;
    icon
}
pub fn status(text: &str) {
    *STATUS.lock().unwrap() = text.to_owned();
    update_tray();
}
pub fn detail(text: &str) {
    *DETAIL.lock().unwrap() = text.to_owned();
}

fn refresh_pairing() {
    let (text, ready) = app::pairing_view();
    unsafe {
        SetWindowTextW(
            PAIR_STATE.load(Ordering::Acquire) as HWND,
            wide(&text).as_ptr(),
        );
        EnableWindow(
            PAIR_CONFIRM.load(Ordering::Acquire) as HWND,
            i32::from(ready),
        );
    }
}

fn show_pairing(owner: HWND) {
    unsafe {
        let mut window = PAIR_WINDOW.load(Ordering::Acquire) as HWND;
        if window.is_null() {
            let instance = GetModuleHandleW(null());
            window = CreateWindowExW(
                0,
                wide("InputHop").as_ptr(),
                wide("Input Hop pairing").as_ptr(),
                WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU,
                CW_USEDEFAULT,
                CW_USEDEFAULT,
                440,
                185,
                owner,
                null_mut(),
                instance,
                null(),
            );
            if window.is_null() {
                return;
            }
            PAIR_WINDOW.store(window as usize, Ordering::Release);
            CreateWindowExW(
                0,
                wide("STATIC").as_ptr(),
                wide("Confirm only if the same code appears on both computers.").as_ptr(),
                WS_CHILD | WS_VISIBLE,
                16,
                16,
                393,
                25,
                window,
                null_mut(),
                instance,
                null(),
            );
            let state = CreateWindowExW(
                0,
                wide("STATIC").as_ptr(),
                wide("").as_ptr(),
                WS_CHILD | WS_VISIBLE,
                16,
                53,
                393,
                42,
                window,
                null_mut(),
                instance,
                null(),
            );
            let confirm = CreateWindowExW(
                0,
                wide("BUTTON").as_ptr(),
                wide("Confirm matching code").as_ptr(),
                WS_CHILD | WS_VISIBLE | WS_TABSTOP,
                221,
                100,
                188,
                30,
                window,
                102 as HMENU,
                instance,
                null(),
            );
            PAIR_STATE.store(state as usize, Ordering::Release);
            PAIR_CONFIRM.store(confirm as usize, Ordering::Release);
        }
        ShowWindow(window, SW_SHOW);
        SetForegroundWindow(window);
        SetTimer(window, 2, 200, None);
        refresh_pairing();
    }
}

unsafe extern "system" fn window_proc(window: HWND, message: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    unsafe {
        match message {
            TRAY if matches!(l as u32, WM_RBUTTONUP | WM_LBUTTONUP) => {
                let menu = CreatePopupMenu();
                let status = STATUS.lock().unwrap().clone();
                let detail = DETAIL.lock().unwrap().clone();
                AppendMenuW(menu, MF_GRAYED, 0, wide(&status).as_ptr());
                if !detail.is_empty() {
                    AppendMenuW(menu, MF_GRAYED, 0, wide(&detail).as_ptr());
                }
                for (id, title) in [
                    (2, "Open pairing"),
                    (11, "Set Mac hostname or address"),
                    (10, "Probe input in Notepad"),
                    (4, "Pause"),
                    (5, "Resume"),
                    (6, "Forget Device"),
                    (20, "Return to Mac ← Left"),
                    (21, "Return to Mac Right →"),
                    (22, "Return to Mac ↑ Top"),
                    (23, "Return to Mac Bottom ↓"),
                    (7, "Enable launch at login"),
                    (8, "Disable launch at login"),
                    (9, "Quit"),
                ] {
                    AppendMenuW(menu, MF_STRING, id, wide(title).as_ptr());
                }
                let mut point: POINT = zeroed();
                GetCursorPos(&mut point);
                SetForegroundWindow(window);
                let command = TrackPopupMenu(
                    menu,
                    TPM_RETURNCMD | TPM_RIGHTBUTTON,
                    point.x,
                    point.y,
                    0,
                    window,
                    null(),
                );
                DestroyMenu(menu);
                match command {
                    2 => {
                        app::action(2, "");
                        show_pairing(window);
                    }
                    9 => {
                        app::action(9, "");
                        // Give the input loop time to retire control and release held inputs.
                        SetTimer(window, 1, 350, None);
                    }
                    10 => probe(),
                    11 => {
                        ShowWindow(window, SW_SHOW);
                        SetForegroundWindow(window);
                    }
                    _ => app::action(command as u32, ""),
                }
                0
            }
            WM_COMMAND if w & 0xffff == 101 => {
                let mut value = [0; 256];
                let len = GetWindowTextW(
                    EDIT.load(Ordering::Acquire) as HWND,
                    value.as_mut_ptr(),
                    value.len() as i32,
                );
                app::action(11, &String::from_utf16_lossy(&value[..len as usize]));
                ShowWindow(window, SW_HIDE);
                0
            }
            WM_COMMAND if w & 0xffff == 102 => {
                let mut value = [0; 256];
                let len = GetWindowTextW(
                    PAIR_STATE.load(Ordering::Acquire) as HWND,
                    value.as_mut_ptr(),
                    value.len() as i32,
                );
                app::action(3, &String::from_utf16_lossy(&value[..len as usize]));
                refresh_pairing();
                0
            }
            WM_TIMER if w == 2 => {
                refresh_pairing();
                0
            }
            WM_CLOSE => {
                if window == PAIR_WINDOW.load(Ordering::Acquire) as HWND {
                    KillTimer(window, 2);
                }
                ShowWindow(window, SW_HIDE);
                0
            }
            WM_TIMER if w == 1 => {
                DestroyWindow(window);
                0
            }
            WM_DESTROY => {
                Shell_NotifyIconW(NIM_DELETE, &tray(window));
                WTSUnRegisterSessionNotification(window);
                RemoveClipboardFormatListener(window);
                PostQuitMessage(0);
                0
            }
            WM_WTSSESSION_CHANGE => {
                if matches!(
                    w as u32,
                    WTS_SESSION_LOCK | WTS_CONSOLE_DISCONNECT | WTS_REMOTE_DISCONNECT
                ) {
                    LOCKED.store(true, Ordering::Release);
                } else if matches!(
                    w as u32,
                    WTS_SESSION_UNLOCK | WTS_CONSOLE_CONNECT | WTS_REMOTE_CONNECT
                ) {
                    LOCKED.store(false, Ordering::Release);
                }
                GENERATION.fetch_add(1, Ordering::AcqRel);
                0
            }
            WM_POWERBROADCAST => {
                if w as u32 == PBT_APMSUSPEND {
                    SUSPENDED.store(true, Ordering::Release);
                }
                if matches!(w as u32, PBT_APMRESUMEAUTOMATIC | PBT_APMRESUMESUSPEND) {
                    SUSPENDED.store(false, Ordering::Release);
                }
                GENERATION.fetch_add(1, Ordering::AcqRel);
                1
            }
            WM_DISPLAYCHANGE => {
                GENERATION.fetch_add(1, Ordering::AcqRel);
                0
            }
            WM_CLIPBOARDUPDATE => 0,
            _ => DefWindowProcW(window, message, w, l),
        }
    }
}

pub fn initialize() {
    unsafe {
        SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
}
pub fn startup_error(text: &str) {
    unsafe {
        MessageBoxW(
            null_mut(),
            wide(text).as_ptr(),
            wide("Input Hop").as_ptr(),
            MB_OK | MB_ICONINFORMATION,
        );
    }
}
pub fn menu() {
    unsafe {
        let instance = GetModuleHandleW(null());
        let class = wide("InputHop");
        let definition = WNDCLASSW {
            hInstance: instance,
            lpfnWndProc: Some(window_proc),
            lpszClassName: class.as_ptr(),
            ..zeroed()
        };
        RegisterClassW(&definition);
        let window = CreateWindowExW(
            0,
            class.as_ptr(),
            wide("Mac hostname or address").as_ptr(),
            WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            410,
            130,
            null_mut(),
            null_mut(),
            instance,
            null(),
        );
        if window.is_null() {
            return;
        }
        WINDOW.store(window as usize, Ordering::Release);
        let edit = CreateWindowExW(
            WS_EX_CLIENTEDGE,
            wide("EDIT").as_ptr(),
            wide("").as_ptr(),
            WS_CHILD | WS_VISIBLE | ES_AUTOHSCROLL as u32,
            15,
            15,
            365,
            25,
            window,
            null_mut(),
            instance,
            null(),
        );
        EDIT.store(edit as usize, Ordering::Release);
        CreateWindowExW(
            0,
            wide("BUTTON").as_ptr(),
            wide("Save").as_ptr(),
            WS_CHILD | WS_VISIBLE | BS_PUSHBUTTON as u32,
            301,
            48,
            79,
            26,
            window,
            101 as HMENU,
            instance,
            null(),
        );
        WTSRegisterSessionNotification(window, NOTIFY_FOR_THIS_SESSION);
        AddClipboardFormatListener(window);
        let mut icon = tray(window);
        icon.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP;
        icon.uCallbackMessage = TRAY;
        icon.hIcon = LoadIconW(null_mut(), IDI_APPLICATION);
        Shell_NotifyIconW(NIM_ADD, &icon);
        update_tray();
        let mut message = zeroed();
        while GetMessageW(&mut message, null_mut(), 0, 0) > 0 {
            TranslateMessage(&message);
            DispatchMessageW(&message);
        }
    }
}
fn probe() {
    if message_box(
        "Focus Notepad within four seconds. Input Hop will type 'a' and perform a short left drag.",
    ) != IDOK
    {
        return;
    }
    std::thread::spawn(|| {
        std::thread::sleep(std::time::Duration::from_secs(4));
        let title = unsafe {
            let mut buffer = [0; 256];
            let len = GetWindowTextW(
                GetForegroundWindow(),
                buffer.as_mut_ptr(),
                buffer.len() as i32,
            );
            String::from_utf16_lossy(&buffer[..len as usize])
        };
        if !app::paused() || !available() || !title.to_ascii_lowercase().contains("notepad") {
            detail("Probe canceled · focus an unlocked Notepad window");
            return;
        }
        if !recover_pressed() {
            return;
        }
        let mut receiver = input_hop::control::Receiver::default();
        receiver.start(1);
        for (index, event) in [
            Input::Transition(Held::Key(56), true),
            Input::Transition(Held::Key(0), true),
            Input::Transition(Held::Key(0), false),
            Input::Transition(Held::Key(56), false),
            Input::Transition(Held::Button(0), true),
            Input::Motion(24, 4),
            Input::Transition(Held::Button(0), false),
        ]
        .into_iter()
        .enumerate()
        {
            if !receiver.apply(1, index as u64 + 1, event, |event| inject(event, 0)) {
                break;
            }
        }
        while !receiver.stop(inject_cleanup) {
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        detail("Probe ended · check typed text, drag, and released inputs in Notepad");
    });
}
#[allow(non_snake_case)]
fn message_box(text: &str) -> i32 {
    unsafe {
        MessageBoxW(
            hwnd(),
            wide(text).as_ptr(),
            wide("Input Hop").as_ptr(),
            MB_OKCANCEL,
        )
    }
}

pub fn available() -> bool {
    if LOCKED.load(Ordering::Acquire) || SUSPENDED.load(Ordering::Acquire) {
        return false;
    }
    unsafe {
        let desktop = OpenInputDesktop(0, 0, DESKTOP_READOBJECTS);
        if desktop.is_null() {
            return false;
        }
        let mut name = [0_u16; 64];
        let ok = GetUserObjectInformationW(
            desktop,
            UOI_NAME,
            name.as_mut_ptr().cast(),
            size_of::<[u16; 64]>() as u32,
            null_mut(),
        );
        CloseDesktop(desktop);
        ok != 0 && name.starts_with(&wide("Default"))
    }
}
pub fn generation() -> u64 {
    GENERATION.load(Ordering::Acquire)
}
pub fn restore() {
    GENERATION.fetch_add(1, Ordering::AcqRel);
}
pub fn returned(_: Option<f64>) {}
pub fn active(_: u64) -> bool {
    false
}
pub fn activation_failure() -> &'static str {
    "Windows cannot capture Mac input"
}
pub fn begin_activate(_: u64) -> bool {
    false
}
pub fn pending(_: u64) -> bool {
    false
}
pub fn source() -> Option<Source> {
    None
}
pub fn lease(_: u64, _: Option<Edge>) {}
pub fn ack_deadline(_: u64) {}
pub fn warp(x: f64, y: f64) -> bool {
    unsafe { SetCursorPos(x.round() as i32, y.round() as i32) != 0 }
}
pub fn position() -> Option<(f64, f64)> {
    let mut point: POINT = unsafe { zeroed() };
    (unsafe { GetCursorPos(&mut point) } != 0).then(|| (point.x.into(), point.y.into()))
}
unsafe extern "system" fn monitor(
    handle: HMONITOR,
    _: HDC,
    rect: *mut RECT,
    context: LPARAM,
) -> windows_sys::core::BOOL {
    let output = unsafe { &mut *(context as *mut Vec<Display>) };
    let rect = unsafe { *rect };
    let mut info: MONITORINFOEXW = unsafe { zeroed() };
    info.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;
    if unsafe { GetMonitorInfoW(handle, &mut info.monitorInfo) } != 0 {
        let len = info
            .szDevice
            .iter()
            .position(|value| *value == 0)
            .unwrap_or(info.szDevice.len());
        let id = String::from_utf16_lossy(&info.szDevice[..len]);
        output.push(Display(
            id,
            Rect(
                rect.left.into(),
                rect.top.into(),
                (rect.right - rect.left).into(),
                (rect.bottom - rect.top).into(),
            ),
        ));
    }
    1
}
pub fn displays() -> Vec<Display> {
    let mut output: Vec<Display> = Vec::new();
    unsafe {
        EnumDisplayMonitors(
            null_mut(),
            null(),
            Some(monitor),
            (&mut output as *mut Vec<Display>) as LPARAM,
        );
    }
    output.sort_by(|a, b| a.0.cmp(&b.0));
    output
}
// ANSI Mac virtual key codes to Set 1 scans. The 0x100 bit denotes the E0 prefix.
fn scan(code: u16) -> Option<u16> {
    const SCANS: [u16; 127] = [
        0x1e, 0x1f, 0x20, 0x21, 0x23, 0x22, 0x2c, 0x2d, 0x2e, 0x2f, 0x56, 0x30, 0x10, 0x11, 0x12,
        0x13, 0x15, 0x14, 0x02, 0x03, 0x04, 0x05, 0x07, 0x06, 0x0d, 0x0a, 0x08, 0x0c, 0x09, 0x0b,
        0x1b, 0x18, 0x16, 0x1a, 0x17, 0x19, 0x1c, 0x26, 0x24, 0x28, 0x25, 0x27, 0x2b, 0x33, 0x35,
        0x31, 0x32, 0x34, 0x0f, 0x39, 0x29, 0x0e, 0, 0x01, 0x15c, 0x15b, 0x2a, 0x3a, 0x38, 0x1d,
        0x36, 0x138, 0x11d, 0, 0, 0x53, 0, 0x37, 0, 0x4e, 0, 0x45, 0, 0, 0, 0x135, 0x11c, 0, 0x4a,
        0, 0, 0x59, 0x52, 0x4f, 0x50, 0x51, 0x4b, 0x4c, 0x4d, 0x47, 0, 0x48, 0x49, 0, 0, 0, 0x3f,
        0x40, 0x41, 0x3d, 0x42, 0x43, 0, 0x57, 0, 0x64, 0, 0x65, 0, 0x44, 0, 0x58, 0, 0x67, 0x152,
        0x147, 0x149, 0x153, 0x3e, 0x14f, 0x3c, 0x151, 0x3b, 0x14b, 0x14d, 0x150, 0x148,
    ];
    SCANS
        .get(code as usize)
        .copied()
        .filter(|value| *value != 0)
}
fn mouse(flags: u32, data: u32, dx: i32, dy: i32) -> bool {
    submit(INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
            mi: MOUSEINPUT {
                dx,
                dy,
                mouseData: data,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: 0,
            },
        },
    })
}
fn mouse_motion(dx: i32, dy: i32) -> bool {
    let mut info = CURSORINFO {
        cbSize: size_of::<CURSORINFO>() as u32,
        ..unsafe { zeroed() }
    };
    if unsafe { GetCursorInfo(&mut info) } == 0 {
        return false;
    }
    let flags = info.flags as usize;
    if CURSOR_FLAGS.swap(flags, Ordering::Relaxed) != flags {
        let present = unsafe { GetSystemMetrics(SM_MOUSEPRESENT) } != 0;
        app::diagnostic(&format!(
            "Windows cursor flags={flags} mouse-present={present}"
        ));
    }
    let (left, top, width, height) = unsafe {
        (
            GetSystemMetrics(SM_XVIRTUALSCREEN),
            GetSystemMetrics(SM_YVIRTUALSCREEN),
            GetSystemMetrics(SM_CXVIRTUALSCREEN),
            GetSystemMetrics(SM_CYVIRTUALSCREEN),
        )
    };
    let x = windows_mouse_coordinate(info.ptScreenPos.x.saturating_add(dx), left, width);
    let y = windows_mouse_coordinate(info.ptScreenPos.y.saturating_add(dy), top, height);
    match (x, y) {
        (Some(x), Some(y)) => mouse(
            MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK,
            0,
            x,
            y,
        ),
        _ => false,
    }
}
fn submit(input: INPUT) -> bool {
    unsafe { SendInput(1, &input, size_of::<INPUT>() as i32) == 1 }
}
fn journal(pressed: &Pressed) -> bool {
    let target = data_directory().join("held-inputs.json");
    let temporary = target.with_extension("tmp");
    serde_json::to_vec(pressed).ok().is_some_and(|bytes| {
        fs::write(&temporary, bytes).is_ok() && fs::rename(temporary, target).is_ok()
    })
}
pub fn recover_pressed() -> bool {
    let mut state = PRESSED.lock().unwrap();
    if let Some(pressed) = state.as_mut() {
        if pressed.is_empty() {
            return true;
        }
        pressed.retain(|held| !native_inject(Input::Transition(*held, false), 0));
        return journal(pressed) && pressed.is_empty();
    }
    let path = data_directory().join("held-inputs.json");
    let mut pressed: Pressed = match fs::read(path) {
        Ok(bytes) => match serde_json::from_slice(&bytes) {
            Ok(pressed) => pressed,
            Err(_) => {
                detail("Cannot read held input recovery state");
                return false;
            }
        },
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Pressed::new(),
        Err(_) => {
            detail("Cannot access held input recovery state");
            return false;
        }
    };
    pressed.retain(|held| !native_inject(Input::Transition(*held, false), 0));
    if !pressed.is_empty() || !journal(&pressed) {
        return false;
    }
    *state = Some(pressed);
    true
}
pub fn inject(event: Input, sequence: u64) -> bool {
    let Input::Transition(held, down) = event else {
        return native_inject(event, sequence);
    };
    if matches!(held, Held::Key(code) if scan(code).is_none())
        || matches!(held, Held::Button(button) if button > 4)
    {
        return true;
    }
    let mut state = PRESSED.lock().unwrap();
    let Some(pressed) = state.as_mut() else {
        return false;
    };
    let newly_held = down && pressed.insert(held);
    if newly_held && !journal(pressed) {
        pressed.remove(&held);
        return false;
    }
    let applied = native_inject(event, sequence);
    if ((newly_held && !applied) || (!down && applied))
        && pressed.remove(&held)
        && !journal(pressed)
    {
        // Keep the recovery entry until Windows confirms a release and the journal can update.
        pressed.insert(held);
        return false;
    }
    applied
}
fn native_inject(event: Input, sequence: u64) -> bool {
    match event {
        Input::Transition(Held::Key(code), down) => {
            let Some(scan) = scan(code) else {
                return true;
            };
            let flags = KEYEVENTF_SCANCODE
                | if down { 0 } else { KEYEVENTF_KEYUP }
                | if scan & 0x100 != 0 {
                    KEYEVENTF_EXTENDEDKEY
                } else {
                    0
                };
            submit(INPUT {
                r#type: INPUT_KEYBOARD,
                Anonymous: INPUT_0 {
                    ki: KEYBDINPUT {
                        wVk: 0,
                        wScan: scan & 0xff,
                        dwFlags: flags,
                        time: 0,
                        dwExtraInfo: 0,
                    },
                },
            })
        }
        Input::Transition(Held::Button(button), down) => {
            let (press, release, data) = match button {
                0 => (MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP, 0),
                1 => (MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP, 0),
                2 => (MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP, 0),
                3 | 4 => (MOUSEEVENTF_XDOWN, MOUSEEVENTF_XUP, u32::from(button - 2)),
                _ => return true,
            };
            mouse(if down { press } else { release }, data, 0, 0)
        }
        Input::Motion(0, 0) => true,
        Input::Motion(dx, dy) => mouse_motion(dx, dy),
        Input::Scroll(x, y) => {
            (y == 0 || mouse(MOUSEEVENTF_WHEEL, y.saturating_mul(120) as u32, 0, 0))
                && (x == 0 || mouse(MOUSEEVENTF_HWHEEL, x.saturating_mul(-120) as u32, 0, 0))
        }
        Input::Capture => {
            capture(sequence);
            true
        }
    }
}
pub fn inject_cleanup(event: Input) -> bool {
    available() && inject(event, 0)
}

pub fn data_directory() -> PathBuf {
    PathBuf::from(std::env::var_os("LOCALAPPDATA").unwrap()).join("Input Hop")
}
pub fn identity(dir: &Path) -> Result<Vec<u8>> {
    fn crypt(bytes: &[u8], protect: bool) -> Result<Vec<u8>> {
        let input = CRYPT_INTEGER_BLOB {
            cbData: bytes.len().try_into()?,
            pbData: bytes.as_ptr().cast_mut(),
        };
        let mut output: CRYPT_INTEGER_BLOB = unsafe { zeroed() };
        unsafe {
            let ok = if protect {
                CryptProtectData(
                    &input,
                    null(),
                    null(),
                    null(),
                    null(),
                    CRYPTPROTECT_UI_FORBIDDEN,
                    &mut output,
                )
            } else {
                CryptUnprotectData(
                    &input,
                    null_mut(),
                    null(),
                    null(),
                    null(),
                    CRYPTPROTECT_UI_FORBIDDEN,
                    &mut output,
                )
            };
            if ok == 0 {
                return Err(std::io::Error::last_os_error().into());
            }
            let bytes = std::slice::from_raw_parts(output.pbData, output.cbData as usize).to_vec();
            LocalFree(output.pbData.cast());
            Ok(bytes)
        }
    }
    let path = dir.join("identity.dpapi");
    match fs::read(&path) {
        Ok(bytes) => crypt(&bytes, false),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            let bytes = Identity::generate()?;
            fs::write(path, crypt(&bytes, true)?)?;
            Ok(bytes)
        }
        Err(error) => Err(error.into()),
    }
}

pub fn clip_count() -> u64 {
    unsafe { u64::from(GetClipboardSequenceNumber()) }
}
struct OpenClip;
impl OpenClip {
    fn open() -> Option<Self> {
        (!hwnd().is_null() && unsafe { OpenClipboard(hwnd()) } != 0).then_some(Self)
    }
}
impl Drop for OpenClip {
    fn drop(&mut self) {
        unsafe {
            CloseClipboard();
        }
    }
}
pub fn clip_read() -> ClipRead {
    let Some(_clipboard) = OpenClip::open() else {
        return ClipRead::Busy;
    };
    unsafe {
        for format in [
            15,
            RegisterClipboardFormatW(wide("ExcludeClipboardContentFromMonitorProcessing").as_ptr()),
        ] {
            if IsClipboardFormatAvailable(format) != 0 {
                return ClipRead::Ignore;
            }
        }
        let handle = GetClipboardData(13);
        if handle.is_null() {
            return ClipRead::Ignore;
        }
        let units = GlobalSize(handle) / 2;
        let data = GlobalLock(handle).cast::<u16>();
        if data.is_null() {
            return ClipRead::Busy;
        }
        let units = std::slice::from_raw_parts(data, units.min(CLIP_LIMIT + 1));
        let output = match units.iter().position(|&unit| unit == 0) {
            Some(end) => String::from_utf16(&units[..end]).map_or(ClipRead::Ignore, |text| {
                if text.len() > CLIP_LIMIT {
                    ClipRead::Oversize
                } else {
                    ClipRead::Text(text)
                }
            }),
            None if units.len() > CLIP_LIMIT => ClipRead::Oversize,
            None => ClipRead::Ignore,
        };
        GlobalUnlock(handle);
        output
    }
}
pub fn clip_write(text: &str, expected: u64) -> Option<u64> {
    if text.contains('\0') {
        return None;
    }
    let units = wide(text);
    let _clipboard = OpenClip::open()?;
    if clip_count() != expected {
        return None;
    }
    unsafe {
        let handle = GlobalAlloc(GMEM_MOVEABLE, units.len() * 2);
        if handle.is_null() {
            return None;
        }
        let data = GlobalLock(handle).cast::<u16>();
        if data.is_null() {
            GlobalFree(handle);
            return None;
        }
        data.copy_from_nonoverlapping(units.as_ptr(), units.len());
        GlobalUnlock(handle);
        if EmptyClipboard() == 0 || SetClipboardData(13, handle).is_null() {
            GlobalFree(handle);
            return None;
        }
        Some(clip_count())
    }
}

fn capture_channels() -> &'static (
    mpsc::SyncSender<CaptureResult>,
    Mutex<mpsc::Receiver<CaptureResult>>,
) {
    CAPTURE.get_or_init(|| {
        let (tx, rx) = mpsc::sync_channel(4);
        (tx, Mutex::new(rx))
    })
}
pub fn capture_result() -> Option<CaptureResult> {
    capture_channels().1.lock().unwrap().try_recv().ok()
}
fn capture(sequence: u64) {
    let sender = &capture_channels().0;
    if CAPTURING.swap(true, Ordering::AcqRel) {
        let _ = sender.try_send((sequence, Err("another screenshot is saving".into())));
        return;
    }
    let mut info: MONITORINFO = unsafe { zeroed() };
    info.cbSize = size_of::<MONITORINFO>() as u32;
    let monitor = unsafe {
        let mut point = zeroed();
        if GetCursorPos(&mut point) == 0 {
            null_mut()
        } else {
            MonitorFromPoint(point, MONITOR_DEFAULTTONULL)
        }
    };
    if monitor.is_null() || unsafe { GetMonitorInfoW(monitor, &mut info) } == 0 {
        CAPTURING.store(false, Ordering::Release);
        let _ = sender.try_send((
            sequence,
            Err("could not resolve the monitor under the pointer".into()),
        ));
        return;
    }
    let session = generation();
    std::thread::spawn(move || {
        let result = if generation() == session && available() {
            screenshot(info.rcMonitor)
        } else {
            Err("Windows desktop changed before capture".into())
        };
        let _ = sender.try_send((
            sequence,
            result.map_err(|error| error.to_string().chars().take(500).collect()),
        ));
        CAPTURING.store(false, Ordering::Release);
    });
}
fn screenshot(rect: RECT) -> Result<String> {
    let width = rect.right - rect.left;
    let height = rect.bottom - rect.top;
    if width <= 0 || height <= 0 || (i64::from(width) * i64::from(height)) > 100_000_000 {
        return Err("invalid monitor size".into());
    }
    let mut bgra = vec![0_u8; width as usize * height as usize * 4];
    unsafe {
        let screen = GetDC(null_mut());
        if screen.is_null() {
            return Err("could not access the screen".into());
        }
        let dc = CreateCompatibleDC(screen);
        let bitmap = CreateCompatibleBitmap(screen, width, height);
        let old = if dc.is_null() || bitmap.is_null() {
            null_mut()
        } else {
            SelectObject(dc, bitmap)
        };
        let mut read = 0;
        if !old.is_null() {
            let copied = BitBlt(
                dc,
                0,
                0,
                width,
                height,
                screen,
                rect.left,
                rect.top,
                SRCCOPY | CAPTUREBLT,
            );
            SelectObject(dc, old);
            if copied != 0 {
                let mut info: BITMAPINFO = zeroed();
                info.bmiHeader.biSize = size_of::<BITMAPINFOHEADER>() as u32;
                info.bmiHeader.biWidth = width;
                info.bmiHeader.biHeight = -height;
                info.bmiHeader.biPlanes = 1;
                info.bmiHeader.biBitCount = 32;
                read = GetDIBits(
                    dc,
                    bitmap,
                    0,
                    height as u32,
                    bgra.as_mut_ptr().cast(),
                    &mut info,
                    DIB_RGB_COLORS,
                );
            }
        }
        if !bitmap.is_null() {
            DeleteObject(bitmap);
        }
        if !dc.is_null() {
            DeleteDC(dc);
        }
        ReleaseDC(null_mut(), screen);
        if read != height {
            return Err("Windows could not capture the complete monitor".into());
        }
    }
    let rgb: Vec<_> = bgra
        .as_chunks::<4>()
        .0
        .iter()
        .flat_map(|p| [p[2], p[1], p[0]])
        .collect();
    let mut path = null_mut();
    unsafe {
        if SHGetKnownFolderPath(&FOLDERID_Desktop, 0, null_mut(), &mut path) < 0 || path.is_null() {
            return Err("could not locate the Windows Desktop".into());
        }
    }
    let desktop = unsafe {
        let mut length = 0;
        while *path.add(length) != 0 {
            length += 1;
        }
        let folder = PathBuf::from(std::ffi::OsString::from_wide(std::slice::from_raw_parts(
            path, length,
        )));
        CoTaskMemFree(path as *const c_void);
        folder
    };
    let epoch = SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis();
    let suffix = u64::from_ne_bytes(nonce());
    let path = desktop.join(format!("Input Hop {epoch}-{suffix:016x}.png"));
    let temporary = path.with_extension("png.partial");
    let file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temporary)?;
    let result = (|| -> Result<()> {
        let mut encoder = png::Encoder::new(&file, width as u32, height as u32);
        encoder.set_color(png::ColorType::Rgb);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder.write_header()?;
        writer.write_image_data(&rgb)?;
        writer.finish()?;
        file.sync_all()?;
        drop(file);
        let from: Vec<_> = temporary.as_os_str().encode_wide().chain([0]).collect();
        let to: Vec<_> = path.as_os_str().encode_wide().chain([0]).collect();
        if unsafe { MoveFileExW(from.as_ptr(), to.as_ptr(), 0) } == 0 {
            return Err(std::io::Error::last_os_error().into());
        }
        Ok(())
    })();
    let _ = fs::remove_file(temporary);
    result?;
    Ok(path
        .file_name()
        .expect("screenshot filename")
        .to_string_lossy()
        .into_owned())
}

pub fn login(enable: bool) -> Result<()> {
    if !enable {
        if !Command::new("schtasks.exe")
            .args(["/Delete", "/TN", "Input Hop", "/F"])
            .status()?
            .success()
        {
            return Err("Could not remove the Input Hop login task".into());
        }
        return Ok(());
    }
    let path = std::env::current_exe()?;
    let xml_path = data_directory().join("login-task.xml");
    let escaped = path
        .to_string_lossy()
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;");
    let principal = Command::new("whoami.exe").output()?;
    if !principal.status.success() {
        return Err("Could not resolve the signed-in user".into());
    }
    let principal = String::from_utf8(principal.stdout)?
        .trim()
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;");
    let xml = format!(
        r#"<?xml version="1.0" encoding="UTF-16"?>
<Task version="1.2" xmlns="http://schemas.microsoft.com/windows/2004/02/mit/task">
<Triggers><LogonTrigger><UserId>{principal}</UserId></LogonTrigger></Triggers>
<Principals><Principal id="Author"><UserId>{principal}</UserId><LogonType>InteractiveToken</LogonType><RunLevel>LeastPrivilege</RunLevel></Principal></Principals>
<Settings><MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy><DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>
<StopIfGoingOnBatteries>false</StopIfGoingOnBatteries><ExecutionTimeLimit>PT0S</ExecutionTimeLimit>
<RestartOnFailure><Interval>PT1M</Interval><Count>3</Count></RestartOnFailure></Settings>
<Actions Context="Author"><Exec><Command>{escaped}</Command></Exec></Actions></Task>"#
    );
    let bytes: Vec<_> = [0xff, 0xfe]
        .into_iter()
        .chain(xml.encode_utf16().flat_map(u16::to_le_bytes))
        .collect();
    fs::write(&xml_path, bytes)?;
    if !Command::new("schtasks.exe")
        .args(["/Create", "/TN", "Input Hop", "/XML"])
        .arg(xml_path)
        .arg("/F")
        .status()?
        .success()
    {
        return Err("Could not register the Input Hop login task".into());
    }
    Ok(())
}
