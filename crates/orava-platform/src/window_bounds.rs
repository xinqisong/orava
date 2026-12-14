//! Atomic physical geometry for Orava's undecorated Windows panel.
#![allow(unsafe_code)]

use windows::Win32::Foundation::HWND;
use windows::Win32::UI::WindowsAndMessaging::{
    SWP_NOACTIVATE, SWP_NOOWNERZORDER, SWP_NOZORDER, SetWindowPos,
};

/// Must be called on the window's UI thread, with a live HWND obtained from the host window.
pub fn set_borderless_bounds(owner: isize, x: i32, y: i32, width: i32, height: i32) -> bool {
    if owner == 0 || width < 1 || height < 1 {
        return false;
    }
    // SAFETY: the caller supplies the panel's own HWND on its UI thread. This call only
    // passes that handle and scalar coordinates/flags, borrows no buffers, and neither
    // activates the window nor changes its Z-order.
    unsafe {
        SetWindowPos(
            HWND(owner as *mut core::ffi::c_void),
            None,
            x,
            y,
            width,
            height,
            SWP_NOACTIVATE | SWP_NOOWNERZORDER | SWP_NOZORDER,
        )
    }
    .is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Foundation::RECT;
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DestroyWindow, GetWindowRect, IsWindowVisible, WS_EX_NOACTIVATE, WS_POPUP,
    };
    use windows::core::w;

    #[test]
    fn resizes_a_hidden_window_without_showing_it() -> windows::core::Result<()> {
        // SAFETY: use the system's STATIC class for one private, hidden test window, owned by
        // this thread. No window from the running application or another process is touched.
        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_NOACTIVATE,
                w!("STATIC"),
                w!("Orava geometry test"),
                WS_POPUP,
                40,
                60,
                706,
                314,
                None,
                None,
                None,
                None,
            )
        }?;
        let changed = set_borderless_bounds(hwnd.0 as isize, 105, 60, 576, 314);
        let mut physical = RECT::default();
        // SAFETY: hwnd is still owned by this thread; physical is a live writable RECT;
        // destroy the hidden fixture before asserting so failed tests cannot leave it behind.
        let (read, visible, destroyed) = unsafe {
            let read = GetWindowRect(hwnd, &mut physical);
            let visible = IsWindowVisible(hwnd).as_bool();
            (read, visible, DestroyWindow(hwnd))
        };
        destroyed?;
        read?;
        assert!(changed);
        assert!(!visible);
        assert_eq!(
            (physical.left, physical.top, physical.right, physical.bottom),
            (105, 60, 681, 374)
        );
        Ok(())
    }
}
