//! Atomic physical geometry and transition-free overlay helpers for Orava's Windows panels.
#![allow(unsafe_code)]

use windows::Win32::Foundation::{
    E_INVALIDARG, ERROR_SUCCESS, GetLastError, HWND, RECT, SetLastError,
};
use windows::Win32::Graphics::Dwm::{
    DWMWA_CLOAK, DWMWA_TRANSITIONS_FORCEDISABLED, DWMWA_WINDOW_CORNER_PREFERENCE,
    DWMWCP_DONOTROUND, DwmSetWindowAttribute,
};
use windows::Win32::System::Threading::{GetCurrentProcessId, GetCurrentThreadId};
use windows::Win32::UI::WindowsAndMessaging::{
    GWL_EXSTYLE, GWL_STYLE, GetWindowLongPtrW, GetWindowRect, GetWindowThreadProcessId,
    HWND_TOPMOST, SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOOWNERZORDER, SWP_NOZORDER,
    SWP_SHOWWINDOW, SetWindowLongPtrW, SetWindowPos, WINDOW_LONG_PTR_INDEX, WS_BORDER, WS_CAPTION,
    WS_DLGFRAME, WS_EX_TRANSPARENT, WS_POPUP, WS_THICKFRAME,
};

fn owned_on_current_thread(owner: isize) -> Option<HWND> {
    if owner == 0 {
        return None;
    }
    let handle = HWND(owner as *mut core::ffi::c_void);
    let mut pid = 0u32;
    // SAFETY: 仅查询句柄所属的进程和线程 ID，不修改任何窗口状态。
    let thread = unsafe { GetWindowThreadProcessId(handle, Some(&mut pid)) };
    // SAFETY: 读取当前进程和当前线程 ID，无副作用。
    let (current_pid, current_tid) = unsafe { (GetCurrentProcessId(), GetCurrentThreadId()) };
    (thread != 0 && pid == current_pid && thread == current_tid).then_some(handle)
}

fn set_window_long_ptr(hwnd: HWND, index: WINDOW_LONG_PTR_INDEX, value: isize) -> bool {
    // SAFETY: 清零线程 LastError，以便区分 SetWindowLongPtrW 返回旧值 0 与真正失败。
    unsafe { SetLastError(ERROR_SUCCESS) };
    // SAFETY: 调用方已校验 hwnd 归属当前进程当前线程，index 与 value 均为合法样式字。
    let prev = unsafe { SetWindowLongPtrW(hwnd, index, value) };
    // SAFETY: 读取当前线程的 LastError 标量。
    prev != 0 || unsafe { GetLastError() } == ERROR_SUCCESS
}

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

/// 禁用当前进程当前 UI 线程所拥有窗口的 DWM 开窗/关窗过渡动画。
pub fn disable_window_transitions(owner: isize) -> bool {
    let Some(hwnd) = owned_on_current_thread(owner) else {
        return false;
    };
    let disable: i32 = 1;
    // SAFETY: hwnd 已校验归属当前进程当前线程，传入栈上 4 字节 BOOL 及准确长度。
    unsafe {
        DwmSetWindowAttribute(
            hwnd,
            DWMWA_TRANSITIONS_FORCEDISABLED,
            (&raw const disable).cast(),
            std::mem::size_of::<i32>() as u32,
        )
    }
    .is_ok()
}

fn set_overlay_cloak(hwnd: HWND, cloaked: bool) -> bool {
    let value = i32::from(cloaked);
    // SAFETY: 调用方已校验窗口归属，DWM 在调用期间读取栈上 BOOL。
    unsafe {
        DwmSetWindowAttribute(
            hwnd,
            DWMWA_CLOAK,
            (&raw const value).cast(),
            std::mem::size_of_val(&value) as u32,
        )
    }
    .is_ok()
}

/// 解码期间显示窗口供 WebView2 绘制，同时由 DWM 隐藏窗口。
pub fn prepare_screenshot_overlay(owner: isize, x: i32, y: i32, width: i32, height: i32) -> bool {
    if width < 1 || height < 1 {
        return false;
    }
    let Some(hwnd) = owned_on_current_thread(owner) else {
        return false;
    };

    let Ok(_dpi) = crate::capture_placement::DpiScope::physical() else {
        return false;
    };
    if !disable_effects(owner, hwnd) {
        return false;
    }
    // SAFETY: hwnd 已校验归属当前进程当前线程，读取窗口基础样式。
    let style = unsafe { GetWindowLongPtrW(hwnd, GWL_STYLE) };
    let strip = (WS_CAPTION | WS_THICKFRAME | WS_BORDER | WS_DLGFRAME).0 as isize;
    let new_style = (style & !strip) | (WS_POPUP.0 as isize);
    if !set_window_long_ptr(hwnd, GWL_STYLE, new_style) {
        return false;
    }

    // SAFETY: hwnd 已校验归属当前进程当前线程，读取窗口扩展样式。
    let ex_style = unsafe { GetWindowLongPtrW(hwnd, GWL_EXSTYLE) };
    if !set_window_long_ptr(hwnd, GWL_EXSTYLE, ex_style | WS_EX_TRANSPARENT.0 as isize)
        || !set_overlay_cloak(hwnd, true)
    {
        return false;
    }

    // SAFETY: 当前线程拥有的窗口已由 DWM 隐藏，显示时不抢焦点。
    unsafe {
        SetWindowPos(
            hwnd,
            Some(HWND_TOPMOST),
            x,
            y,
            width,
            height,
            SWP_NOACTIVATE | SWP_FRAMECHANGED | SWP_SHOWWINDOW,
        )
    }
    .is_ok()
}

/// 恢复鼠标交互且验证物理矩形后才解除隐身。
pub fn reveal_screenshot_overlay(owner: isize, x: i32, y: i32, width: i32, height: i32) -> bool {
    if width < 1 || height < 1 {
        return false;
    }
    let Some(hwnd) = owned_on_current_thread(owner) else {
        return false;
    };

    let Ok(_dpi) = crate::capture_placement::DpiScope::physical() else {
        return false;
    };
    // SAFETY: 已校验窗口归属当前进程和 UI 线程。
    let ex_style = unsafe { GetWindowLongPtrW(hwnd, GWL_EXSTYLE) };
    let new_ex_style = ex_style & !(WS_EX_TRANSPARENT.0 as isize);
    if !set_window_long_ptr(hwnd, GWL_EXSTYLE, new_ex_style) {
        return false;
    }

    // SAFETY: hwnd 已校验归属当前进程当前线程；在解除隐身前先原子校准物理矩形与置顶层级。
    if unsafe {
        SetWindowPos(
            hwnd,
            Some(HWND_TOPMOST),
            x,
            y,
            width,
            height,
            SWP_NOACTIVATE | SWP_FRAMECHANGED,
        )
    }
    .is_err()
    {
        return false;
    }

    // WM_DPICHANGED may have adjusted the bounds during SetWindowPos.
    // Never expose a displaced capture or a click-through editor.
    let mut actual = RECT::default();
    // SAFETY: read back the owned HWND in the same physical DPI scope.
    let (bounds, style) = unsafe {
        (
            GetWindowRect(hwnd, &mut actual),
            GetWindowLongPtrW(hwnd, GWL_EXSTYLE),
        )
    };
    if bounds.is_err()
        || actual.left != x
        || actual.top != y
        || actual.right.checked_sub(x) != Some(width)
        || actual.bottom.checked_sub(y) != Some(height)
        || style & WS_EX_TRANSPARENT.0 as isize != 0
    {
        return false;
    }

    set_overlay_cloak(hwnd, false)
}

fn disable_effects(owner: isize, hwnd: HWND) -> bool {
    if !disable_window_transitions(owner) {
        return false;
    }

    let corner = DWMWCP_DONOTROUND;
    // SAFETY: hwnd 已校验归属当前进程当前线程；旧版 Windows 不支持圆角属性时忽略错误。
    let corners = unsafe {
        DwmSetWindowAttribute(
            hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            (&raw const corner).cast(),
            std::mem::size_of_val(&corner) as u32,
        )
    };
    // DWM on Windows 10 does not recognize the corner attribute.
    !corners.is_err_and(|error| error.code() != E_INVALIDARG)
}

pub(crate) fn configure_dock(owner: isize) -> bool {
    let Some(hwnd) = owned_on_current_thread(owner) else {
        return false;
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        WS_EX_APPWINDOW, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
    };
    // SAFETY: 仅访问本线程拥有的窗口扩展样式。
    let old = unsafe { GetWindowLongPtrW(hwnd, GWL_EXSTYLE) };
    // 置顶位必须由 SetWindowPos(HWND_TOPMOST) 改动。
    let flags = (WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW).0 as isize;
    disable_effects(owner, hwnd)
        && set_window_long_ptr(
            hwnd,
            GWL_EXSTYLE,
            (old & !(WS_EX_APPWINDOW.0 as isize)) | flags,
        )
}
#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Graphics::Dwm::{DWMWA_CLOAKED, DwmGetWindowAttribute};
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DestroyWindow, IsWindowVisible, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_POPUP,
    };
    use windows::core::w;

    fn cloak_flags(hwnd: HWND) -> windows::core::Result<u32> {
        let mut flags = 0u32;
        // SAFETY: 测试线程拥有此窗口，并提供可写的 DWORD。
        unsafe {
            DwmGetWindowAttribute(
                hwnd,
                DWMWA_CLOAKED,
                (&raw mut flags).cast(),
                std::mem::size_of::<u32>() as u32,
            )?;
        }
        Ok(flags)
    }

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

    #[test]
    fn prepare_and_reveal_screenshot_overlay_aligns_geometry_and_clears_transparent()
    -> windows::core::Result<()> {
        let _dpi = crate::capture_placement::DpiScope::physical()
            .map_err(|_| windows::core::Error::from_thread())?;
        // SAFETY: 在当前测试线程创建一个私有的 STATIC 顶层窗口用于校验样式与矩形，不触碰应用窗口。
        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_NOACTIVATE,
                w!("STATIC"),
                w!("Orava overlay test"),
                WS_POPUP | WS_BORDER,
                20,
                30,
                320,
                200,
                None,
                None,
                None,
                None,
            )
        }?;
        let owner = hwnd.0 as isize;
        let (x, y, width, height) = (-760, -400, 640, 360);

        let prepared = prepare_screenshot_overlay(owner, x, y, width, height);
        let mut prepared_rect = RECT::default();
        // SAFETY: hwnd 归属当前线程；读取样式、可见性与物理矩形。
        let (prepared_read, prepared_visible, prepared_style, prepared_ex_style) = unsafe {
            (
                GetWindowRect(hwnd, &mut prepared_rect),
                IsWindowVisible(hwnd).as_bool(),
                GetWindowLongPtrW(hwnd, GWL_STYLE),
                GetWindowLongPtrW(hwnd, GWL_EXSTYLE),
            )
        };

        let prepared_cloak = cloak_flags(hwnd);
        let revealed = reveal_screenshot_overlay(owner, x, y, width, height);
        let mut revealed_rect = RECT::default();
        // SAFETY: hwnd 归属当前线程；读取显形后的可见性、扩展样式与矩形，并检查非 UI 线程保护。
        let (revealed_read, revealed_visible, revealed_ex_style) = unsafe {
            (
                GetWindowRect(hwnd, &mut revealed_rect),
                IsWindowVisible(hwnd).as_bool(),
                GetWindowLongPtrW(hwnd, GWL_EXSTYLE),
            )
        };
        let revealed_cloak = cloak_flags(hwnd);
        let transition_disabled = disable_window_transitions(owner);
        let cross_thread_rejected = std::thread::spawn(move || {
            !prepare_screenshot_overlay(owner, x, y, width, height)
                && !reveal_screenshot_overlay(owner, x, y, width, height)
                && !disable_window_transitions(owner)
        })
        .join()
        .unwrap_or(false);

        // SAFETY: 断言前先销毁测试窗口，避免断言失败时残留窗口句柄。
        unsafe { DestroyWindow(hwnd) }?;
        assert_ne!(prepared_cloak?, 0);
        assert_eq!(revealed_cloak?, 0);
        prepared_read?;
        revealed_read?;

        let frame_bits = (WS_CAPTION | WS_THICKFRAME | WS_BORDER | WS_DLGFRAME).0 as isize;
        assert!(prepared);
        assert!(prepared_visible);
        assert_eq!(prepared_style & frame_bits, 0);
        assert_ne!(prepared_style & (WS_POPUP.0 as isize), 0);
        assert_eq!(prepared_ex_style & (WS_EX_LAYERED.0 as isize), 0);
        assert_ne!(prepared_ex_style & (WS_EX_TRANSPARENT.0 as isize), 0);
        assert_eq!(
            (
                prepared_rect.left,
                prepared_rect.top,
                prepared_rect.right,
                prepared_rect.bottom
            ),
            (x, y, x + width, y + height)
        );

        assert!(revealed);
        assert!(revealed_visible);
        assert_eq!(revealed_ex_style & (WS_EX_LAYERED.0 as isize), 0);
        assert_eq!(revealed_ex_style & (WS_EX_TRANSPARENT.0 as isize), 0);
        assert_eq!(
            (
                revealed_rect.left,
                revealed_rect.top,
                revealed_rect.right,
                revealed_rect.bottom
            ),
            (x, y, x + width, y + height)
        );
        assert!(transition_disabled);
        assert!(cross_thread_rejected);
        Ok(())
    }
}
