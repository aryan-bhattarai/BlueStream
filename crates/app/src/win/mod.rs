//! Windows-only shell adapters: tray icon, popup window control, select-mode
//! capture, clipboard and autostart. All `unsafe` Win32 code lives here.

pub mod autostart;
pub mod popup;
pub mod select;
pub mod tray;

use windows_sys::Win32::Foundation::HWND;

/// Window handles cross threads as plain integers.
pub type RawHwnd = isize;

pub fn hwnd(raw: RawHwnd) -> HWND {
    raw as HWND
}

/// NUL-terminated UTF-16 for Win32 string parameters.
pub fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Copy `s` into a fixed-size UTF-16 buffer, truncating and NUL-terminating.
pub fn fill_wide<const N: usize>(buf: &mut [u16; N], s: &str) {
    let units: Vec<u16> = s.encode_utf16().take(N - 1).collect();
    buf.iter_mut().for_each(|c| *c = 0);
    buf[..units.len()].copy_from_slice(&units);
}

/// Clipboard text helpers (arboard).
pub fn clipboard_get() -> Option<String> {
    arboard::Clipboard::new().ok()?.get_text().ok()
}

pub fn clipboard_set(text: &str) -> bool {
    arboard::Clipboard::new()
        .and_then(|mut c| c.set_text(text.to_owned()))
        .is_ok()
}

/// Open a URI or folder with the shell (e.g. `ms-settings:bluetooth`).
pub fn open_uri(target: &str) {
    use windows_sys::Win32::UI::Shell::ShellExecuteW;
    use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
    let (op, t) = (wide("open"), wide(target));
    // SAFETY: valid NUL-terminated strings; null parent window.
    unsafe {
        ShellExecuteW(
            std::ptr::null_mut(),
            op.as_ptr(),
            t.as_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            SW_SHOWNORMAL,
        );
    }
}
