//! Atomic physical geometry and transition-free overlay helpers for Orava's Windows panels.
#![allow(unsafe_code)]

use windows::Win32::Foundation::{
    COLORREF, E_INVALIDARG, ERROR_SUCCESS, GetLastError, HWND, RECT, SetLastError,
};
use windows::Win32::Graphics::Dwm::{
    DWMWA_TRANSITIONS_FORCEDISABLED, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_DONOTROUND,
    DwmSetWindowAttribute,
};
use windows::Win32::System::Threading::{GetCurrentProcessId, GetCurrentThreadId};
use windows::Win32::UI::WindowsAndMessaging::{
    GWL_EXSTYLE, GWL_STYLE, GetWindowLongPtrW, GetWindowRect, GetWindowThreadProcessId,
    HWND_TOPMOST, LWA_ALPHA, SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOOWNERZORDER, SWP_NOZORDER,
    SWP_SHOWWINDOW, SetLayeredWindowAttributes, SetWindowLongPtrW, SetWindowPos,
    WINDOW_LONG_PTR_INDEX, WS_BORDER, WS_CAPTION, WS_DLGFRAME, WS_EX_LAYERED, WS_EX_TRANSPARENT,
    WS_POPUP, WS_THICKFRAME,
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

/// 准备全屏截图遮罩窗：禁用 DWM 动画与圆角、去除非客户区边框、以全透明且鼠标穿透状态原子显示，
/// 让 WebView2 在可见态完成首帧解码与 GPU 合成而不触发闪烁或弹跳。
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
    if corners.is_err_and(|error| error.code() != E_INVALIDARG) {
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
    let new_ex_style = ex_style | ((WS_EX_LAYERED | WS_EX_TRANSPARENT).0 as isize);
    if !set_window_long_ptr(hwnd, GWL_EXSTYLE, new_ex_style) {
        return false;
    }

    // SAFETY: hwnd 已带 WS_EX_LAYERED 且归属当前进程当前线程，先设为完全透明避免首帧闪黑。
    if unsafe { SetLayeredWindowAttributes(hwnd, COLORREF(0), 0, LWA_ALPHA) }.is_err() {
        return false;
    }

    // SAFETY: hwnd 已校验归属当前进程当前线程，一次原子定位到物理矩形并以透明状态显示，不抢焦点。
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

/// 在首帧合成就绪后瞬间显形截图遮罩窗：移除鼠标穿透、确保几何尺寸精确且置顶，并将透明度切至 255。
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
    // SAFETY: hwnd 已校验归属当前进程当前线程，读取扩展样式以移除鼠标穿透并保留分层属性。
    let ex_style = unsafe { GetWindowLongPtrW(hwnd, GWL_EXSTYLE) };
    let new_ex_style = (ex_style & !(WS_EX_TRANSPARENT.0 as isize)) | (WS_EX_LAYERED.0 as isize);
    if !set_window_long_ptr(hwnd, GWL_EXSTYLE, new_ex_style) {
        return false;
    }

    // SAFETY: hwnd 已校验归属当前进程当前线程；在切为不透明前先原子校准物理矩形与置顶层级。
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
        || style & (WS_EX_TRANSPARENT | WS_EX_LAYERED).0 as isize != WS_EX_LAYERED.0 as isize
    {
        return false;
    }

    // SAFETY: hwnd 已带 WS_EX_LAYERED 且归属当前进程当前线程，一帧内将透明度切至 255 瞬间显形。
    unsafe { SetLayeredWindowAttributes(hwnd, COLORREF(0), 255, LWA_ALPHA) }.is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DestroyWindow, GetLayeredWindowAttributes, IsWindowVisible,
        WS_EX_NOACTIVATE, WS_POPUP,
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

        let mut alpha = 255;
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

        // SAFETY: the test owns hwnd and the output byte.
        let read_alpha = unsafe { GetLayeredWindowAttributes(hwnd, None, Some(&mut alpha), None) };
        let mut visible_alpha = 0;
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
        // SAFETY: the test owns hwnd and the output byte.
        let read_visible =
            unsafe { GetLayeredWindowAttributes(hwnd, None, Some(&mut visible_alpha), None) };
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
        read_alpha?;
        read_visible?;
        assert_eq!((alpha, visible_alpha), (0, 255));
        prepared_read?;
        revealed_read?;

        let frame_bits = (WS_CAPTION | WS_THICKFRAME | WS_BORDER | WS_DLGFRAME).0 as isize;
        assert!(prepared);
        assert!(prepared_visible);
        assert_eq!(prepared_style & frame_bits, 0);
        assert_ne!(prepared_style & (WS_POPUP.0 as isize), 0);
        assert_ne!(prepared_ex_style & (WS_EX_LAYERED.0 as isize), 0);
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
        assert_ne!(revealed_ex_style & (WS_EX_LAYERED.0 as isize), 0);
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
