//! Select mode on Windows.
//!
//! Windows has no global "selection changed" event, so we detect the user's
//! selection *gesture* (mouse drag or double-click) with a low-level mouse
//! hook, then copy the selection by sending Ctrl+C to the focused app and
//! restore the user's previous clipboard text afterwards.
//!
//! Safety rails: terminals are skipped (Ctrl+C would interrupt programs),
//! password managers are skipped, and our own window is ignored. The pure
//! `capture::decide_capture` then filters secrets, duplicates and echoes.

use super::{clipboard_get, clipboard_set};
use std::sync::mpsc::{sync_channel, Receiver, SyncSender};
use std::sync::OnceLock;
use std::thread;
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::{CloseHandle, HWND, LPARAM, LRESULT, WPARAM};
use windows_sys::Win32::System::DataExchange::GetClipboardSequenceNumber;
use windows_sys::Win32::System::Threading::{
    GetCurrentProcessId, OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32,
    PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, GetDoubleClickTime, SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT,
    KEYEVENTF_KEYUP, VK_C, VK_CONTROL, VK_INSERT, VK_LBUTTON, VK_LWIN, VK_MENU, VK_RWIN, VK_SHIFT,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, DispatchMessageW, GetClassNameW, GetForegroundWindow, GetMessageW,
    GetWindowThreadProcessId, SetWindowsHookExW, TranslateMessage, MSG, MSLLHOOKSTRUCT,
    WH_MOUSE_LL, WM_LBUTTONDOWN, WM_LBUTTONUP,
};

/// Pure gesture detector state.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Gestures {
    down: Option<(i32, i32, u32)>,
    last_up: Option<(i32, i32, u32)>,
}

pub const DRAG_MIN_PX: i32 = 8;

/// Pure: feed a button event; returns the new state and whether a selection
/// gesture (drag-select or double-click) just completed.
pub fn on_button(
    g: Gestures,
    is_down: bool,
    x: i32,
    y: i32,
    t: u32,
    dbl_ms: u32,
) -> (Gestures, bool) {
    if is_down {
        return (
            Gestures {
                down: Some((x, y, t)),
                ..g
            },
            false,
        );
    }
    let dragged = g
        .down
        .is_some_and(|(dx, dy, _)| (x - dx).abs() >= DRAG_MIN_PX || (y - dy).abs() >= DRAG_MIN_PX);
    let double = g.last_up.is_some_and(|(ux, uy, ut)| {
        t.wrapping_sub(ut) <= dbl_ms && (x - ux).abs() <= 4 && (y - uy).abs() <= 4
    });
    (
        Gestures {
            down: None,
            last_up: Some((x, y, t)),
        },
        dragged || double,
    )
}

static GESTURE_TX: OnceLock<SyncSender<()>> = OnceLock::new();

unsafe extern "system" fn mouse_hook(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    thread_local!(static STATE: std::cell::Cell<Gestures> = const { std::cell::Cell::new(Gestures { down: None, last_up: None }) });
    if code >= 0 && (wparam as u32 == WM_LBUTTONDOWN || wparam as u32 == WM_LBUTTONUP) {
        // SAFETY: for WH_MOUSE_LL, lparam points to an MSLLHOOKSTRUCT.
        let info = unsafe { &*(lparam as *const MSLLHOOKSTRUCT) };
        let dbl = unsafe { GetDoubleClickTime() };
        let fired = STATE.with(|s| {
            let (next, fired) = on_button(
                s.get(),
                wparam as u32 == WM_LBUTTONDOWN,
                info.pt.x,
                info.pt.y,
                info.time,
                dbl,
            );
            s.set(next);
            fired
        });
        if fired {
            if let Some(tx) = GESTURE_TX.get() {
                let _ = tx.try_send(()); // never block the hook
            }
        }
    }
    // SAFETY: always pass the event on.
    unsafe { CallNextHookEx(std::ptr::null_mut(), code, wparam, lparam) }
}

/// Install the hook. `on_gesture` runs on a worker thread after each
/// selection gesture; it decides whether to capture (select mode on/off).
pub fn start_hook(on_gesture: impl Fn() + Send + 'static) {
    let (tx, rx): (SyncSender<()>, Receiver<()>) = sync_channel(4);
    if GESTURE_TX.set(tx).is_err() {
        return;
    }
    thread::spawn(move || {
        for () in rx {
            // Let the app finish updating its selection.
            thread::sleep(Duration::from_millis(120));
            on_gesture();
        }
    });
    thread::spawn(|| {
        // SAFETY: LL hooks need a message loop on the installing thread.
        unsafe {
            let hook = SetWindowsHookExW(WH_MOUSE_LL, Some(mouse_hook), std::ptr::null_mut(), 0);
            if hook.is_null() {
                return;
            }
            let mut msg: MSG = std::mem::zeroed();
            while GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
    });
}

// ---- foreground-window checks ---------------------------------------------

/// Terminal windows: Ctrl+C there would interrupt the running program
/// (e.g. Claude Code), so we copy with Ctrl+Insert instead, which every
/// Windows terminal treats as "copy selection" and shells ignore otherwise.
const TERMINAL_CLASSES: [&str; 6] = [
    "ConsoleWindowClass",
    "CASCADIA_HOSTING_WINDOW_CLASS",
    "PseudoConsoleWindow",
    "mintty",
    "VirtualConsoleClass",
    "PuTTY",
];
const TERMINAL_EXES: [&str; 7] = [
    "windowsterminal.exe",
    "putty.exe",
    "wezterm-gui.exe",
    "alacritty.exe",
    "conhost.exe",
    "mintty.exe",
    "tabby.exe",
];
/// Never capture from these.
const PASSWORD_MANAGERS: [&str; 5] = [
    "keepass.exe",
    "keepassxc.exe",
    "1password.exe",
    "bitwarden.exe",
    "dashlane.exe",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Target {
    /// Ordinary app: copy with Ctrl+C.
    App,
    /// Terminal: copy with Ctrl+Insert.
    Terminal,
    Skip(&'static str),
}

/// Pure: decide how (or whether) to copy from the foreground window.
pub fn classify(class: &str, exe: &str, pid: u32, own_pid: u32) -> Target {
    let exe = exe
        .rsplit(['\\', '/'])
        .next()
        .unwrap_or(exe)
        .to_ascii_lowercase();
    match () {
        _ if pid == own_pid => Target::Skip("bluestream itself"),
        _ if PASSWORD_MANAGERS.contains(&exe.as_str()) => Target::Skip("password manager"),
        _ if TERMINAL_CLASSES.contains(&class) || TERMINAL_EXES.contains(&exe.as_str()) => {
            Target::Terminal
        }
        _ => Target::App,
    }
}

fn foreground_info() -> (HWND, String, String, u32) {
    // SAFETY: read-only queries on the foreground window/process.
    unsafe {
        let fg = GetForegroundWindow();
        let mut class = [0u16; 256];
        let n = GetClassNameW(fg, class.as_mut_ptr(), class.len() as i32).max(0) as usize;
        let mut pid = 0u32;
        GetWindowThreadProcessId(fg, &mut pid);
        let mut exe = [0u16; 1024];
        let mut len = exe.len() as u32;
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        let exe_name = if process.is_null() {
            String::new()
        } else {
            let ok =
                QueryFullProcessImageNameW(process, PROCESS_NAME_WIN32, exe.as_mut_ptr(), &mut len)
                    != 0;
            CloseHandle(process);
            if ok {
                String::from_utf16_lossy(&exe[..len as usize])
            } else {
                String::new()
            }
        };
        (fg, String::from_utf16_lossy(&class[..n]), exe_name, pid)
    }
}

fn key_down(vk: u16) -> bool {
    // SAFETY: no preconditions.
    (unsafe { GetAsyncKeyState(i32::from(vk)) } as u16 & 0x8000) != 0
}

fn wait_for_modifiers_released(max: Duration) -> bool {
    let deadline = Instant::now() + max;
    let held = || {
        [VK_CONTROL, VK_MENU, VK_SHIFT, VK_LWIN, VK_RWIN, VK_LBUTTON]
            .iter()
            .any(|k| key_down(*k))
    };
    while held() {
        if Instant::now() > deadline {
            return false;
        }
        thread::sleep(Duration::from_millis(20));
    }
    true
}

/// Press `modifier`+`key` via SendInput.
fn send_chord(modifier: u16, key: u16) {
    let ev = |vk: u16, up: bool| INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: vk,
                wScan: 0,
                dwFlags: if up { KEYEVENTF_KEYUP } else { 0 },
                time: 0,
                dwExtraInfo: 0,
            },
        },
    };
    let inputs = [
        ev(modifier, false),
        ev(key, false),
        ev(key, true),
        ev(modifier, true),
    ];
    // SAFETY: valid INPUT array.
    unsafe {
        SendInput(
            inputs.len() as u32,
            inputs.as_ptr(),
            size_of::<INPUT>() as i32,
        )
    };
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Captured {
    Text(String),
    Nothing,
    Skipped(&'static str),
}

/// Copy the current selection of the foreground app without disturbing the
/// user's clipboard (text contents are restored afterwards).
pub fn capture_selection() -> Captured {
    let (_, class, exe, pid) = foreground_info();
    // SAFETY: no preconditions.
    let own = unsafe { GetCurrentProcessId() };
    let target = classify(&class, &exe, pid, own);
    if let Target::Skip(why) = target {
        return Captured::Skipped(why);
    }
    if !wait_for_modifiers_released(Duration::from_millis(1500)) {
        return Captured::Skipped("keys still held");
    }
    let previous = clipboard_get();
    // SAFETY: no preconditions.
    let seq0 = unsafe { GetClipboardSequenceNumber() };
    match target {
        Target::Terminal => send_chord(VK_CONTROL, VK_INSERT),
        _ => send_chord(VK_CONTROL, VK_C),
    }
    let deadline = Instant::now() + Duration::from_millis(500);
    // SAFETY: no preconditions.
    while unsafe { GetClipboardSequenceNumber() } == seq0 {
        if Instant::now() > deadline {
            return Captured::Nothing; // nothing was selected
        }
        thread::sleep(Duration::from_millis(15));
    }
    thread::sleep(Duration::from_millis(30));
    let text = (0..5).find_map(|_| {
        clipboard_get().or_else(|| {
            thread::sleep(Duration::from_millis(30));
            None
        })
    });
    if let Some(prev) = previous {
        clipboard_set(&prev);
    }
    text.map_or(Captured::Nothing, Captured::Text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_drag_and_double_click_but_not_plain_click() {
        let g = Gestures::default();
        let (g, f) = on_button(g, true, 100, 100, 1000, 500);
        assert!(!f);
        let (g, f) = on_button(g, false, 101, 100, 1050, 500);
        assert!(!f, "a plain click is not a selection");
        let (g, _) = on_button(g, true, 101, 100, 1200, 500);
        let (g, f) = on_button(g, false, 101, 101, 1250, 500);
        assert!(f, "second click within the double-click time");
        let (g, _) = on_button(g, true, 10, 10, 9000, 500);
        let (_, f) = on_button(g, false, 200, 12, 9400, 500);
        assert!(f, "drag selection");
    }

    #[test]
    fn terminals_are_captured_with_ctrl_insert_password_managers_skipped() {
        assert_eq!(
            classify(
                "CASCADIA_HOSTING_WINDOW_CLASS",
                r"C:\x\WindowsTerminal.exe",
                1,
                2
            ),
            Target::Terminal
        );
        assert_eq!(
            classify(
                "ConsoleWindowClass",
                r"C:\Windows\System32\conhost.exe",
                1,
                2
            ),
            Target::Terminal
        );
        assert_eq!(
            classify(
                "Chrome_WidgetWin_1",
                r"C:\Program Files\KeePassXC\KeePassXC.exe",
                1,
                2
            ),
            Target::Skip("password manager")
        );
        assert_eq!(
            classify("Chrome_WidgetWin_1", r"C:\chrome.exe", 7, 7),
            Target::Skip("bluestream itself")
        );
        assert_eq!(
            classify(
                "Chrome_WidgetWin_1",
                r"C:\Program Files\Google\Chrome\chrome.exe",
                1,
                2
            ),
            Target::App
        );
    }
}
