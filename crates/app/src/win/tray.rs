//! Notification-area icon, context menu, global hotkeys and balloon
//! notifications, all owned by one dedicated thread with its own message loop
//! (so the icon stays live while the popup window is hidden).

use super::{fill_wide, wide};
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
    RegisterHotKey, MOD_ALT, MOD_CONTROL, MOD_NOREPEAT,
};
use windows_sys::Win32::UI::Shell::{
    Shell_NotifyIconW, NIF_ICON, NIF_INFO, NIF_MESSAGE, NIF_TIP, NIIF_INFO, NIM_ADD, NIM_DELETE,
    NIM_MODIFY, NIN_BALLOONUSERCLICK, NOTIFYICONDATAW,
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
}

const WM_TRAY: u32 = WM_APP + 1;
const WM_REFRESH: u32 = WM_APP + 2;
const WM_BALLOON: u32 = WM_APP + 3;
const HOTKEY_TOGGLE: i32 = 1;
const HOTKEY_SEND: i32 = 2;
const ID_OPEN: usize = 1;
const ID_SELECT: usize = 2;
const ID_AUTOCOPY: usize = 3;
const ID_QUIT: usize = 9;

struct Ctx {
    events: Sender<TrayEvent>,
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
pub fn start(initial: TrayView, events: Sender<TrayEvent>) -> Tray {
    let taskbar_created = unsafe { RegisterWindowMessageW(wide("TaskbarCreated").as_ptr()) };
    let _ = CTX.set(Ctx {
        events,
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
    nid.dwInfoFlags = NIIF_INFO;
    fill_wide(&mut nid.szInfoTitle, &title);
    fill_wide(&mut nid.szInfo, &body);
    // SAFETY: valid nid for an icon we added.
    unsafe { Shell_NotifyIconW(NIM_MODIFY, &nid) };
}

fn show_menu(hwnd: HWND) {
    let Some(ctx) = CTX.get() else { return };
    let (select, autocopy) = ctx
        .view
        .lock()
        .map(|v| (v.select_mode, v.auto_copy))
        .unwrap_or((false, false));
    let check = |on: bool| {
        if on {
            MF_STRING | MF_CHECKED
        } else {
            MF_STRING
        }
    };
    // SAFETY: menu created, shown modally on this thread, then destroyed.
    let choice = unsafe {
        let menu = CreatePopupMenu();
        AppendMenuW(
            menu,
            MF_STRING,
            ID_OPEN,
            wide("Open bluestream\tCtrl+Alt+B").as_ptr(),
        );
        AppendMenuW(menu, MF_SEPARATOR, 0, std::ptr::null());
        AppendMenuW(
            menu,
            check(select),
            ID_SELECT,
            wide("Select mode (send what I select)").as_ptr(),
        );
        AppendMenuW(
            menu,
            check(autocopy),
            ID_AUTOCOPY,
            wide("Copy incoming to clipboard").as_ptr(),
        );
        AppendMenuW(menu, MF_SEPARATOR, 0, std::ptr::null());
        AppendMenuW(menu, MF_STRING, ID_QUIT, wide("Quit bluestream").as_ptr());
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
    let event = match choice {
        ID_OPEN => Some(TrayEvent::ShowPopup),
        ID_SELECT => Some(TrayEvent::ToggleSelectMode),
        ID_AUTOCOPY => Some(TrayEvent::ToggleAutoCopy),
        ID_QUIT => Some(TrayEvent::Quit),
        _ => None,
    };
    if let Some(e) = event {
        let _ = ctx.events.send(e);
    }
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
        WM_HOTKEY if wparam as i32 == HOTKEY_TOGGLE => send(TrayEvent::TogglePopup),
        WM_HOTKEY if wparam as i32 == HOTKEY_SEND => {
            crate::log::line("hotkey Ctrl+Alt+C");
            send(TrayEvent::SendSelection)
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
        let ok_b = RegisterHotKey(
            hwnd,
            HOTKEY_TOGGLE,
            MOD_CONTROL | MOD_ALT | MOD_NOREPEAT,
            u32::from(b'B'),
        ) != 0;
        let ok_c = RegisterHotKey(
            hwnd,
            HOTKEY_SEND,
            MOD_CONTROL | MOD_ALT | MOD_NOREPEAT,
            u32::from(b'C'),
        ) != 0;
        crate::log::line(format!(
            "hotkeys registered: Ctrl+Alt+B={ok_b} Ctrl+Alt+C={ok_c}"
        ));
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
