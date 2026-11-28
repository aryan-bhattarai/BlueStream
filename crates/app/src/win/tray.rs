//! Notification-area icon, context menu, global hotkeys and balloon
//! notifications, all owned by one dedicated thread with its own message loop
//! (so the icon stays live while the popup window is hidden).

use super::{fill_wide, wide};
use crate::config::{Hotkey, HotkeyKey};
use crate::icon::{render, IconState};
use std::sync::mpsc::Sender;
use std::sync::{Mutex, OnceLock};
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{
    CreateBitmap, CreateDIBSection, DeleteObject, BITMAPINFO, BITMAPINFOHEADER, BI_RGB,
    DIB_RGB_COLORS,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    RegisterHotKey, MOD_ALT, MOD_CONTROL, MOD_NOREPEAT, MOD_SHIFT, MOD_WIN, VK_F1,
};
use windows_sys::Win32::UI::Shell::{
    Shell_NotifyIconW, NIF_ICON, NIF_INFO, NIF_MESSAGE, NIF_TIP, NIIF_INFO, NIIF_NOSOUND, NIM_ADD,
    NIM_DELETE, NIM_MODIFY, NIN_BALLOONUSERCLICK, NOTIFYICONDATAW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreateIconIndirect, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyIcon,
    DestroyMenu, DispatchMessageW, GetCursorPos, GetMessageW, PostMessageW, RegisterClassW,
    RegisterWindowMessageW, SetForegroundWindow, TrackPopupMenu, TranslateMessage, HICON, ICONINFO,
    MF_CHECKED, MF_SEPARATOR, MF_STRING, MSG, TPM_BOTTOMALIGN, TPM_RETURNCMD, TPM_RIGHTBUTTON,
    WM_APP, WM_HOTKEY, WM_LBUTTONUP, WM_NULL, WM_RBUTTONUP, WNDCLASSW, WS_OVERLAPPED,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayEvent {
    TogglePopup,
    ShowPopup,
    ToggleSelectMode,
    ToggleAutoCopy,
    ToggleNotifyIncoming,
    ToggleNotifySent,
    TogglePrompter,
    OpenPrompter,
    ToggleVoice,
    Reconnect,
    SendSelection,
    Quit,
}

/// What the tray should currently display (set from any thread).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrayView {
    pub icon: IconState,
    pub tooltip: String,
    pub select_mode: bool,
    pub auto_copy: bool,
    pub notify_incoming: bool,
    pub notify_sent: bool,
    pub prompter: bool,
    pub voice: bool,
}

const WM_TRAY: u32 = WM_APP + 1;
const WM_REFRESH: u32 = WM_APP + 2;
const WM_BALLOON: u32 = WM_APP + 3;
/// Menu entries: (id, event).
const MENU: [(usize, TrayEvent); 10] = [
    (1, TrayEvent::ShowPopup),
    (2, TrayEvent::ToggleSelectMode),
    (3, TrayEvent::ToggleAutoCopy),
    (4, TrayEvent::ToggleNotifyIncoming),
    (5, TrayEvent::ToggleNotifySent),
    (6, TrayEvent::TogglePrompter),
    (7, TrayEvent::OpenPrompter),
    (8, TrayEvent::Reconnect),
    (9, TrayEvent::Quit),
    (10, TrayEvent::ToggleVoice),
];

/// Pure: Win32 modifier flags + virtual key for a parsed shortcut.
pub fn win32_hotkey(hk: &Hotkey) -> (u32, u32) {
    let mods = [
        (hk.ctrl, MOD_CONTROL),
        (hk.alt, MOD_ALT),
        (hk.shift, MOD_SHIFT),
        (hk.win, MOD_WIN),
    ]
    .iter()
    .filter(|(on, _)| *on)
    .fold(MOD_NOREPEAT, |acc, (_, m)| acc | m);
    let vk = match hk.key {
        HotkeyKey::Char(c) => u32::from(c as u8),
        HotkeyKey::F(n) => u32::from(VK_F1) + u32::from(n) - 1,
    };
    (mods, vk)
}

struct Ctx {
    events: Sender<TrayEvent>,
    hotkeys: Vec<(TrayEvent, Hotkey)>,
    view: Mutex<TrayView>,
    balloon: Mutex<Option<(String, String)>>,
    hwnd: Mutex<isize>,
    taskbar_created: u32,
}

static CTX: OnceLock<Ctx> = OnceLock::new();

/// Handle for updating the tray from other threads.
#[derive(Clone, Copy)]
pub struct Tray;

impl Tray {
    pub fn update(&self, view: TrayView) {
        if let Some(ctx) = CTX.get() {
            let changed = ctx
                .view
                .lock()
                .map(|mut v| std::mem::replace(&mut *v, view.clone()) != view)
                .unwrap_or(false);
            if changed {
                post(ctx, WM_REFRESH);
            }
        }
    }

    pub fn notify(&self, title: &str, body: &str) {
        if let Some(ctx) = CTX.get() {
            if let Ok(mut b) = ctx.balloon.lock() {
                *b = Some((title.to_owned(), body.to_owned()));
            }
            post(ctx, WM_BALLOON);
        }
    }
}

fn post(ctx: &Ctx, msg: u32) {
    let hwnd = ctx.hwnd.lock().map(|h| *h).unwrap_or(0);
    if hwnd != 0 {
        // SAFETY: posting to a window owned by the tray thread.
        unsafe { PostMessageW(hwnd as HWND, msg, 0, 0) };
    }
}

/// Start the tray thread. Hotkeys: Ctrl+Alt+B toggles the panel,
/// Ctrl+Alt+C sends the current selection. Returns an error message for each
/// hotkey that could not be registered (already taken by another app).
pub fn start(
    initial: TrayView,
    hotkeys: Vec<(TrayEvent, Hotkey)>,
    events: Sender<TrayEvent>,
) -> Tray {
    let taskbar_created = unsafe { RegisterWindowMessageW(wide("TaskbarCreated").as_ptr()) };
    let _ = CTX.set(Ctx {
        events,
        hotkeys,
        view: Mutex::new(initial),
        balloon: Mutex::new(None),
        hwnd: Mutex::new(0),
        taskbar_created,
    });
    std::thread::spawn(run);
    Tray
}

fn make_hicon(state: IconState) -> HICON {
    const SIZE: i32 = 32;
    let rgba = render(state, SIZE as u32);
    // SAFETY: standard DIB-section icon construction; all handles checked/freed.
    unsafe {
        let mut bmi: BITMAPINFO = std::mem::zeroed();
        bmi.bmiHeader = BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: SIZE,
            biHeight: -SIZE, // top-down
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB,
            ..std::mem::zeroed()
        };
        let mut bits: *mut core::ffi::c_void = std::ptr::null_mut();
        let color = CreateDIBSection(
            std::ptr::null_mut(),
            &bmi,
            DIB_RGB_COLORS,
            &mut bits,
            std::ptr::null_mut(),
            0,
        );
        if color.is_null() || bits.is_null() {
            return std::ptr::null_mut();
        }
        // RGBA (straight) -> BGRA (premultiplied) for the DIB.
        let dst = std::slice::from_raw_parts_mut(bits.cast::<u8>(), rgba.len());
        rgba.chunks_exact(4)
            .zip(dst.chunks_exact_mut(4))
            .for_each(|(s, d)| {
                let a = u16::from(s[3]);
                let pm = |c: u8| ((u16::from(c) * a) / 255) as u8;
                d.copy_from_slice(&[pm(s[2]), pm(s[1]), pm(s[0]), s[3]]);
            });
        let mask_bits = vec![0u8; (SIZE * SIZE / 8) as usize];
        let mask = CreateBitmap(SIZE, SIZE, 1, 1, mask_bits.as_ptr().cast());
        let info = ICONINFO {
            fIcon: 1,
            xHotspot: 0,
            yHotspot: 0,
            hbmMask: mask,
            hbmColor: color,
        };
        let icon = CreateIconIndirect(&info);
        DeleteObject(color);
        DeleteObject(mask);
        icon
    }
}

fn icon_data(hwnd: HWND) -> NOTIFYICONDATAW {
    // SAFETY: zeroed NOTIFYICONDATAW is a valid starting value.
    let mut nid: NOTIFYICONDATAW = unsafe { std::mem::zeroed() };
    nid.cbSize = size_of::<NOTIFYICONDATAW>() as u32;
    nid.hWnd = hwnd;
    nid.uID = 1;
    nid
}

fn apply_view(hwnd: HWND, msg: u32, last_icon: &mut HICON) {
    let Some(ctx) = CTX.get() else { return };
    let Ok(view) = ctx.view.lock().map(|v| v.clone()) else {
        return;
    };
    let icon = make_hicon(view.icon);
    let mut nid = icon_data(hwnd);
    nid.uFlags = NIF_ICON | NIF_TIP | NIF_MESSAGE;
    nid.uCallbackMessage = WM_TRAY;
    nid.hIcon = icon;
    fill_wide(&mut nid.szTip, &view.tooltip);
    // SAFETY: nid is fully initialised; old icon destroyed after replacement.
    unsafe {
        if Shell_NotifyIconW(msg, &nid) == 0 && msg == NIM_MODIFY {
            Shell_NotifyIconW(NIM_ADD, &nid);
        }
        if !last_icon.is_null() {
            DestroyIcon(*last_icon);
        }
    }
    *last_icon = icon;
}

fn show_balloon(hwnd: HWND) {
    let Some(ctx) = CTX.get() else { return };
    let Some((title, body)) = ctx.balloon.lock().ok().and_then(|mut b| b.take()) else {
        return;
    };
    let mut nid = icon_data(hwnd);
    nid.uFlags = NIF_INFO;
    // While listening to a call, our own chime would be heard (and transcribed).
    nid.dwInfoFlags = if crate::voice::current_status().listening {
        NIIF_INFO | NIIF_NOSOUND
    } else {
        NIIF_INFO
    };
    fill_wide(&mut nid.szInfoTitle, &title);
    fill_wide(&mut nid.szInfo, &body);
    // SAFETY: valid nid for an icon we added.
    unsafe { Shell_NotifyIconW(NIM_MODIFY, &nid) };
}

fn show_menu(hwnd: HWND) {
    let Some(ctx) = CTX.get() else { return };
    let Ok(view) = ctx.view.lock().map(|v| v.clone()) else {
        return;
    };
    let shortcut = |e: TrayEvent| {
        ctx.hotkeys
            .iter()
            .find(|(ev, _)| {
                *ev == e || (e == TrayEvent::ShowPopup && *ev == TrayEvent::TogglePopup)
            })
            .map(|(_, hk)| format!("\t{}", describe(hk)))
            .unwrap_or_default()
    };
    let item = |id: usize, on: Option<bool>, label: &str, e: TrayEvent| {
        (id, on, format!("{label}{}", shortcut(e)))
    };
    let entries = [
        Some(item(1, None, "Open bluestream", TrayEvent::ShowPopup)),
        None,
        Some(item(
            2,
            Some(view.select_mode),
            "Select mode (send what I select)",
            TrayEvent::ToggleSelectMode,
        )),
        Some(item(
            3,
            Some(view.auto_copy),
            "Copy incoming to clipboard",
            TrayEvent::ToggleAutoCopy,
        )),
        Some(item(
            4,
            Some(view.notify_incoming),
            "Notify when text arrives",
            TrayEvent::ToggleNotifyIncoming,
        )),
        Some(item(
            5,
            Some(view.notify_sent),
            "Notify when text is sent",
            TrayEvent::ToggleNotifySent,
        )),
        None,
        Some(item(
            6,
            Some(view.prompter),
            "Teleprompter for phones",
            TrayEvent::TogglePrompter,
        )),
        Some(item(7, None, "Open teleprompter", TrayEvent::OpenPrompter)),
        Some(item(
            10,
            Some(view.voice),
            "Listen to the call (transcribe voice)",
            TrayEvent::ToggleVoice,
        )),
        Some(item(8, None, "Reconnect", TrayEvent::Reconnect)),
        None,
        Some(item(9, None, "Quit bluestream", TrayEvent::Quit)),
    ];
    // SAFETY: menu created, shown modally on this thread, then destroyed.
    let choice = unsafe {
        let menu = CreatePopupMenu();
        for entry in &entries {
            match entry {
                None => {
                    AppendMenuW(menu, MF_SEPARATOR, 0, std::ptr::null());
                }
                Some((id, on, label)) => {
                    let flags = if *on == Some(true) {
                        MF_STRING | MF_CHECKED
                    } else {
                        MF_STRING
                    };
                    AppendMenuW(menu, flags, *id, wide(label).as_ptr());
                }
            }
        }
        let mut pt = POINT { x: 0, y: 0 };
        GetCursorPos(&mut pt);
        SetForegroundWindow(hwnd);
        let choice = TrackPopupMenu(
            menu,
            TPM_RETURNCMD | TPM_RIGHTBUTTON | TPM_BOTTOMALIGN,
            pt.x,
            pt.y,
            0,
            hwnd,
            std::ptr::null(),
        );
        PostMessageW(hwnd, WM_NULL, 0, 0);
        DestroyMenu(menu);
        choice as usize
    };
    if let Some((_, e)) = MENU.iter().find(|(id, _)| *id == choice) {
        let _ = ctx.events.send(*e);
    }
}

/// Pure: "Ctrl+Alt+S" style text for a shortcut.
pub fn describe(hk: &Hotkey) -> String {
    let key = match hk.key {
        HotkeyKey::Char(c) => c.to_string(),
        HotkeyKey::F(n) => format!("F{n}"),
    };
    [
        (hk.ctrl, "Ctrl"),
        (hk.alt, "Alt"),
        (hk.shift, "Shift"),
        (hk.win, "Win"),
    ]
    .iter()
    .filter(|(on, _)| *on)
    .map(|(_, n)| (*n).to_owned())
    .chain(std::iter::once(key))
    .collect::<Vec<_>>()
    .join("+")
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    thread_local!(static ICON: std::cell::Cell<HICON> = const { std::cell::Cell::new(std::ptr::null_mut()) });
    let Some(ctx) = CTX.get() else {
        // SAFETY: default handling.
        return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
    };
    let send = |e: TrayEvent| {
        let _ = ctx.events.send(e);
    };
    let refresh = |m: u32| {
        ICON.with(|cell| {
            let mut icon = cell.get();
            apply_view(hwnd, m, &mut icon);
            cell.set(icon);
        })
    };
    match msg {
        WM_TRAY => match lparam as u32 {
            WM_LBUTTONUP => send(TrayEvent::TogglePopup),
            WM_RBUTTONUP => show_menu(hwnd),
            NIN_BALLOONUSERCLICK => send(TrayEvent::ShowPopup),
            _ => {}
        },
        WM_REFRESH => refresh(NIM_MODIFY),
        WM_BALLOON => show_balloon(hwnd),
        WM_HOTKEY => {
            // Hotkey ids are 1-based indexes into the binding list.
            if let Some((event, _)) = ctx.hotkeys.get(wparam.wrapping_sub(1)) {
                send(*event);
            }
        }
        m if m == ctx.taskbar_created => refresh(NIM_ADD), // Explorer restarted
        // SAFETY: default handling for everything else.
        _ => return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
    0
}

fn run() {
    // SAFETY: window class + hidden window owned by this thread; message loop below.
    unsafe {
        let instance = GetModuleHandleW(std::ptr::null());
        let class = wide("BluestreamTray");
        let wc = WNDCLASSW {
            lpfnWndProc: Some(wndproc),
            hInstance: instance,
            lpszClassName: class.as_ptr(),
            ..std::mem::zeroed()
        };
        RegisterClassW(&wc);
        let hwnd = CreateWindowExW(
            0,
            class.as_ptr(),
            wide("bluestream").as_ptr(),
            WS_OVERLAPPED,
            0,
            0,
            0,
            0,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            instance,
            std::ptr::null(),
        );
        if hwnd.is_null() {
            return;
        }
        if let Some(ctx) = CTX.get() {
            if let Ok(mut h) = ctx.hwnd.lock() {
                *h = hwnd as isize;
            }
        }
        let mut icon: HICON = std::ptr::null_mut();
        apply_view(hwnd, NIM_ADD, &mut icon);
        if let Some(ctx) = CTX.get() {
            let results: Vec<String> = ctx
                .hotkeys
                .iter()
                .enumerate()
                .map(|(i, (_, hk))| {
                    let (mods, vk) = win32_hotkey(hk);
                    let ok = RegisterHotKey(hwnd, i as i32 + 1, mods, vk) != 0;
                    format!("{}={}", describe(hk), if ok { "ok" } else { "TAKEN" })
                })
                .collect();
            crate::log::line(format!("hotkeys: {}", results.join(", ")));
        }
        let mut msg: MSG = std::mem::zeroed();
        while GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        let nid = icon_data(hwnd);
        Shell_NotifyIconW(NIM_DELETE, &nid);
    }
}

/// Remove the icon immediately (call before exiting the process).
pub fn remove() {
    if let Some(ctx) = CTX.get() {
        let hwnd = ctx.hwnd.lock().map(|h| *h).unwrap_or(0);
        if hwnd != 0 {
            let nid = icon_data(hwnd as HWND);
            // SAFETY: deleting our own icon.
            unsafe { Shell_NotifyIconW(NIM_DELETE, &nid) };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::parse_hotkey;

    #[test]
    fn hotkey_mapping() {
        let hk = parse_hotkey("Ctrl+Alt+S").unwrap().unwrap();
        assert_eq!(
            win32_hotkey(&hk),
            (MOD_NOREPEAT | MOD_CONTROL | MOD_ALT, u32::from(b'S'))
        );
        let f9 = parse_hotkey("Ctrl+Shift+F9").unwrap().unwrap();
        assert_eq!(win32_hotkey(&f9).1, u32::from(VK_F1) + 8);
        assert_eq!(describe(&f9), "Ctrl+Shift+F9");
    }
}
