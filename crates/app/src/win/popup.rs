//! Show/hide/position the popup panel (the eframe window) from any thread.

use super::{hwnd, RawHwnd};
use crate::gui::PANEL_SIZE;
use windows_sys::Win32::Foundation::POINT;
use windows_sys::Win32::Graphics::Dwm::DwmSetWindowAttribute;
use windows_sys::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MonitorFromPoint, MONITORINFO, MONITOR_DEFAULTTONEAREST,
};
use windows_sys::Win32::System::Threading::{AttachThreadInput, GetCurrentThreadId};
use windows_sys::Win32::UI::HiDpi::GetDpiForWindow;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    GetCursorPos, GetForegroundWindow, GetWindowThreadProcessId, IsWindowVisible,
    SetForegroundWindow, SetWindowPos, ShowWindow, HWND_TOPMOST, SWP_SHOWWINDOW, SW_HIDE,
};

/// Pure and total: place a `w`×`h` window near `cursor`, kept inside `work`
/// (l, t, r, b) whenever it fits; never panics, whatever the inputs.
pub fn place(cursor: (i32, i32), size: (i32, i32), work: (i32, i32, i32, i32)) -> (i32, i32) {
    let (w, h) = size;
    let (l, t, r, b) = work;
    let within = |v: i32, lo: i32, hi: i32| v.min(hi.max(lo)).max(lo);
    // Prefer above the cursor (like taskbar flyouts), else below it.
    let x = within(cursor.0 - w / 2, l + 8, r - w - 8);
    let y = if cursor.1 - h - 12 >= t {
        cursor.1 - h - 12
    } else {
        cursor.1 + 12
    };
    (x, within(y, t + 8, b - h - 8))
}

pub fn is_visible(raw: RawHwnd) -> bool {
    // SAFETY: querying a window handle; invalid handles just return false.
    raw != 0 && unsafe { IsWindowVisible(hwnd(raw)) } != 0
}

pub fn show_near_cursor(raw: RawHwnd) {
    if raw == 0 {
        return;
    }
    let h = hwnd(raw);
    // SAFETY: plain Win32 calls on a valid top-level window.
    unsafe {
        let mut pt = POINT { x: 0, y: 0 };
        GetCursorPos(&mut pt);
        // Size from the panel's logical size and the window's DPI (a hidden
        // window can report a bogus rect before its first show).
        let dpi = match GetDpiForWindow(h) {
            0 => 96,
            d => d,
        } as f32;
        let (w_px, h_px) = (
            (PANEL_SIZE[0] * dpi / 96.0) as i32,
            (PANEL_SIZE[1] * dpi / 96.0) as i32,
        );
        let mut mi: MONITORINFO = std::mem::zeroed();
        mi.cbSize = size_of::<MONITORINFO>() as u32;
        GetMonitorInfoW(MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST), &mut mi);
        let w = &mi.rcWork;
        let (x, y) = place(
            (pt.x, pt.y),
            (w_px, h_px),
            (w.left, w.top, w.right, w.bottom),
        );
        SetWindowPos(h, HWND_TOPMOST, x, y, w_px, h_px, SWP_SHOWWINDOW);
        bring_to_front(h);
    }
}

/// SetForegroundWindow is restricted for background threads; temporarily
/// attaching to the foreground thread's input queue is the standard workaround.
unsafe fn bring_to_front(h: windows_sys::Win32::Foundation::HWND) {
    // SAFETY: attach/detach pairs on thread ids we just queried.
    unsafe {
        let fg = GetForegroundWindow();
        let fg_thread = GetWindowThreadProcessId(fg, std::ptr::null_mut());
        let me = GetCurrentThreadId();
        let attached =
            fg_thread != 0 && fg_thread != me && AttachThreadInput(me, fg_thread, 1) != 0;
        SetForegroundWindow(h);
        if attached {
            AttachThreadInput(me, fg_thread, 0);
        }
    }
}

pub fn hide(raw: RawHwnd) {
    if raw != 0 {
        // SAFETY: hiding a valid window.
        unsafe { ShowWindow(hwnd(raw), SW_HIDE) };
    }
}

pub fn toggle(raw: RawHwnd) {
    if is_visible(raw) {
        hide(raw)
    } else {
        show_near_cursor(raw)
    }
}

/// Windows 11 rounded corners + shadow for the borderless popup.
pub fn round_corners(raw: RawHwnd) {
    const DWMWA_WINDOW_CORNER_PREFERENCE: u32 = 33;
    const DWMWCP_ROUND: i32 = 2;
    // SAFETY: attribute value is a valid i32; failure on older Windows is harmless.
    unsafe {
        DwmSetWindowAttribute(
            hwnd(raw),
            DWMWA_WINDOW_CORNER_PREFERENCE,
            (&DWMWCP_ROUND as *const i32).cast(),
            4,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn placement_never_panics_and_fits_when_possible() {
        for (cx, cy) in [(-500, -500), (0, 0), (5000, 5000), (640, 360)] {
            for (w, h) in [(0, 0), (380, 560), (5000, 5000)] {
                for work in [(0, 0, 1280, 720), (0, 0, 0, 0), (-1920, 0, 0, 1080)] {
                    let (x, y) = place((cx, cy), (w, h), work);
                    let (l, t, r, b) = work;
                    if w + 16 <= r - l && h + 16 <= b - t {
                        assert!(
                            x >= l + 8 && x + w <= r - 8 && y >= t + 8 && y + h <= b - 8,
                            "{cx},{cy} {w}x{h} {work:?}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn placement_stays_on_screen() {
        let work = (0, 0, 1920, 1040);
        // Cursor at the tray (bottom-right): window goes above and is clamped left.
        assert_eq!(place((1900, 1030), (380, 560), work), (1532, 458));
        // Cursor near the top: window goes below.
        assert_eq!(place((500, 20), (380, 560), work), (310, 32));
    }
}
