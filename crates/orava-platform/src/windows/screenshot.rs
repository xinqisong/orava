//! Win32 capture and clipboard publication, isolated behind a safe facade.
#![allow(unsafe_code)]

use clipboard_rs::RustImageData;
use clipboard_rs::common::RustImage;
use windows::Win32::Foundation::{HWND, POINT};
use windows::Win32::Graphics::Dwm::DwmFlush;
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BitBlt, CAPTUREBLT, CreateCompatibleDC, CreateDIBSection,
    DIB_RGB_COLORS, DeleteDC, DeleteObject, GdiFlush, GetDC, GetMonitorInfoW, HGDIOBJ,
    MONITOR_DEFAULTTONULL, MONITORINFO, MonitorFromPoint, ReleaseDC, SRCCOPY, SelectObject,
};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, OpenClipboard, RegisterClipboardFormatW,
};
use windows::Win32::System::Threading::{GetCurrentProcessId, GetCurrentThreadId};
use windows::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetThreadDpiAwarenessContext,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetPhysicalCursorPos, GetWindowThreadProcessId, IsWindowVisible, SWP_HIDEWINDOW,
    SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOOWNERZORDER, SWP_NOSIZE, SWP_NOZORDER, SetWindowPos,
};
use windows::core::w;

use super::image_clipboard::ClipboardBlock;
use crate::screenshot::{ScreenFrame, ScreenRect, ScreenshotError, opaque_bmp};

struct PhysicalDpi(DPI_AWARENESS_CONTEXT);

impl Drop for PhysicalDpi {
    fn drop(&mut self) {
        // SAFETY: this is the context returned for this same thread at construction.
        unsafe {
            SetThreadDpiAwarenessContext(self.0);
        }
    }
}

fn panel_owner(hwnd: HWND) -> Option<u32> {
    if hwnd.0.is_null() {
        return None;
    }
    let mut process = 0;
    // SAFETY: this only queries a HWND and writes to one local PID slot.
    let thread = unsafe { GetWindowThreadProcessId(hwnd, Some(&mut process)) };
    // SAFETY: GetCurrentProcessId takes no memory arguments.
    (thread != 0 && process == unsafe { GetCurrentProcessId() }).then_some(thread)
}

/// The normal Tauri hide is called first, to keep Tao's cached window flags consistent.
/// Call this only on that same owning UI thread before scheduling screenshot work.
pub fn confirm_capture_panel_hidden(owner: isize) -> Result<(), ScreenshotError> {
    let hwnd = HWND(owner as *mut core::ffi::c_void);
    // SAFETY: the current thread query takes no arguments.
    if panel_owner(hwnd) != Some(unsafe { GetCurrentThreadId() }) {
        return Err(ScreenshotError);
    }
    // SAFETY: this HWND was validated as our own window on this UI thread. We never activate,
    // move, resize or change the Z-order; this is a synchronous fallback only if not hidden.
    unsafe {
        if IsWindowVisible(hwnd).as_bool() {
            SetWindowPos(
                hwnd,
                None,
                0,
                0,
                0,
                0,
                SWP_HIDEWINDOW
                    | SWP_NOACTIVATE
                    | SWP_NOMOVE
                    | SWP_NOSIZE
                    | SWP_NOZORDER
                    | SWP_NOOWNERZORDER,
            )
            .map_err(|_| ScreenshotError)?;
        }
        if IsWindowVisible(hwnd).as_bool() {
            return Err(ScreenshotError);
        }
    }
    Ok(())
}

fn panel_still_hidden(owner: isize) -> bool {
    let hwnd = HWND(owner as *mut core::ffi::c_void);
    // SAFETY: passive Win32 visibility query, scoped to an app-owned handle.
    panel_owner(hwnd).is_some() && !unsafe { IsWindowVisible(hwnd).as_bool() }
}

fn read_after_panel_hide<T>(
    permitted: impl Fn() -> bool,
    hidden: impl Fn() -> bool,
    composed: impl FnOnce() -> Result<(), ScreenshotError>,
    pixels: impl FnOnce() -> Result<T, ScreenshotError>,
) -> Result<T, ScreenshotError> {
    let ready = || permitted() && hidden();
    if !ready() {
        return Err(ScreenshotError);
    }
    composed()?;
    if !ready() {
        return Err(ScreenshotError);
    }
    let frame = pixels()?;
    // Never publish even a successful BitBlt if the panel reappeared or the attempt timed out.
    if !ready() {
        return Err(ScreenshotError);
    }
    Ok(frame)
}

pub fn capture_cursor_monitor(
    excluded_panel: Option<isize>,
    permitted: impl Fn() -> bool,
) -> Result<ScreenFrame, ScreenshotError> {
    let hidden = || excluded_panel.is_none_or(panel_still_hidden);
    read_after_panel_hide(
        &permitted,
        hidden,
        || {
            // SAFETY: waits for this application's outstanding compositor presents.
            // Runs on a blocking worker, never on the window's UI thread.
            unsafe { DwmFlush() }.map_err(|_| ScreenshotError)
        },
        || grab_cursor_monitor(|| permitted() && hidden()),
    )
}

fn grab_cursor_monitor(permitted: impl FnOnce() -> bool) -> Result<ScreenFrame, ScreenshotError> {
    // SAFETY: All handles are locally acquired, used and released on this calling thread.
    // Win32 receives initialized structs with matching sizes. The DIB maps exactly
    // width * 4 * height checked bytes and GdiFlush completes it before Rust reads it.
    unsafe {
        // Blocking workers do not inherit a WebView window's per-monitor context.
        // Fail closed instead of covering a wrong rectangle if Windows can't provide it.
        let previous = SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        if previous.0.is_null() {
            return Err(ScreenshotError);
        }
        let _physical_dpi = PhysicalDpi(previous);
        let mut cursor = POINT::default();
        GetPhysicalCursorPos(&mut cursor).map_err(|_| ScreenshotError)?;
        let monitor = MonitorFromPoint(cursor, MONITOR_DEFAULTTONULL);
        if monitor.0.is_null() {
            return Err(ScreenshotError);
        }
        let mut info = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if !GetMonitorInfoW(monitor, &mut info).as_bool() {
            return Err(ScreenshotError);
        }
        let r = info.rcMonitor;
        let rect = ScreenRect::from_edges(r.left, r.top, r.right, r.bottom)?;
        let dc = GetDC(None);
        if dc.0.is_null() {
            return Err(ScreenshotError);
        }
        let result = (|| {
            let dst = CreateCompatibleDC(Some(dc));
            if dst.0.is_null() {
                return Err(ScreenshotError);
            }
            let bitmap_info = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: rect.width as i32,
                    biHeight: -(rect.height as i32),
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut pixels = std::ptr::null_mut();
            let result = (|| {
                let bitmap =
                    CreateDIBSection(Some(dc), &bitmap_info, DIB_RGB_COLORS, &mut pixels, None, 0)
                        .map_err(|_| ScreenshotError)?;
                let object = HGDIOBJ(bitmap.0);
                let old = SelectObject(dst, object);
                let result = if !pixels.is_null() && !old.0.is_null() && old.0 as isize != -1 {
                    if !permitted() {
                        let _ = SelectObject(dst, old);
                        let _ = DeleteObject(object);
                        return Err(ScreenshotError);
                    }
                    let result = BitBlt(
                        dst,
                        0,
                        0,
                        rect.width as i32,
                        rect.height as i32,
                        Some(dc),
                        rect.x,
                        rect.y,
                        SRCCOPY | CAPTUREBLT,
                    );
                    let flushed = GdiFlush().as_bool();
                    let _ = SelectObject(dst, old);
                    if result.is_ok() && flushed {
                        let len = (rect.width * rect.height * 4) as usize;
                        let pixels = std::slice::from_raw_parts(pixels.cast::<u8>(), len);
                        opaque_bmp(rect, pixels)
                    } else {
                        Err(ScreenshotError)
                    }
                } else {
                    Err(ScreenshotError)
                };
                let _ = DeleteObject(object);
                result
            })();
            let _ = DeleteDC(dst);
            result
        })();
        let _ = ReleaseDC(None, dc);
        result.map(|bmp| ScreenFrame { rect, bmp })
    }
}

/// Publish a clipboard image and its exclusion markers as one clipboard transaction.
/// If setting either marker fails, no image bytes are published.
pub fn copy_locally(owner: isize, png: &[u8]) -> Result<(), ScreenshotError> {
    if owner == 0 {
        return Err(ScreenshotError);
    }
    let img = RustImageData::from_bytes(png).map_err(|_| ScreenshotError)?;
    let dib = img.to_bitmap().map_err(|_| ScreenshotError)?;
    let dib = dib
        .get_bytes()
        .get(14..)
        .filter(|bytes| bytes.len() >= 40)
        .ok_or(ScreenshotError)?;
    let mut image = ClipboardBlock::new(dib)?;
    let mut exclude = ClipboardBlock::new(&0u32.to_le_bytes())?;
    let mut no_win_v = ClipboardBlock::new(&0u32.to_le_bytes())?;
    let mut no_cloud = ClipboardBlock::new(&0u32.to_le_bytes())?;
    // SAFETY: registered format names have static storage; owner is Orava's live HWND.
    // We close the clipboard even if emptying or publishing fails.
    unsafe {
        let marker = RegisterClipboardFormatW(w!("ExcludeClipboardContentFromMonitorProcessing"));
        let history_marker = RegisterClipboardFormatW(w!("CanIncludeInClipboardHistory"));
        let cloud_marker = RegisterClipboardFormatW(w!("CanUploadToCloudClipboard"));
        if marker == 0 || history_marker == 0 || cloud_marker == 0 {
            return Err(ScreenshotError);
        }
        OpenClipboard(Some(HWND(owner as *mut _))).map_err(|_| ScreenshotError)?;
        let result = (|| {
            EmptyClipboard().map_err(|_| ScreenshotError)?;
            exclude.publish(marker)?;
            no_win_v.publish(history_marker)?;
            no_cloud.publish(cloud_marker)?;
            image.publish(8)?; // CF_DIB
            Ok(())
        })();
        let _ = CloseClipboard();
        result
    }
}

#[cfg(test)]
mod capture_gate_tests {
    use super::*;
    use std::cell::{Cell, RefCell};

    #[test]
    fn capture_reads_only_after_hidden_panel_and_compositor() {
        let order = RefCell::new(vec![]);
        let bytes = read_after_panel_hide(
            || true,
            || {
                order.borrow_mut().push("hidden");
                true
            },
            || {
                order.borrow_mut().push("compose");
                Ok(())
            },
            || {
                order.borrow_mut().push("pixels");
                Ok([42, 24])
            },
        );
        assert!(matches!(bytes, Ok([42, 24])));
        assert_eq!(
            *order.borrow(),
            ["hidden", "compose", "hidden", "pixels", "hidden"]
        );
    }

    #[test]
    fn no_pixels_when_visible_uncomposed_or_timed_out() {
        for reason in ["visible", "compositor", "deadline"] {
            let active = Cell::new(true);
            let frame: Result<(), ScreenshotError> = read_after_panel_hide(
                || active.get(),
                || reason != "visible",
                || {
                    match reason {
                        "compositor" => return Err(ScreenshotError),
                        "deadline" => active.set(false),
                        _ => {}
                    }
                    Ok(())
                },
                || panic!("must not capture on {reason}"),
            );
            assert!(frame.is_err());
        }
    }

    #[test]
    fn discard_frame_if_panel_returns_during_read() {
        let hidden = Cell::new(true);
        let result = read_after_panel_hide(
            || true,
            || hidden.get(),
            || Ok(()),
            || {
                hidden.set(false);
                Ok("synthetic-frame")
            },
        );
        assert!(result.is_err());
    }

    #[test]
    fn only_owner_thread_can_confirm_hidden_native_fixture() -> windows::core::Result<()> {
        use windows::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DestroyWindow, WS_EX_NOACTIVATE, WS_POPUP,
        };
        // SAFETY: creates an undisplayed HWND that is unique to this unit test. No data source
        // is attached; neither this test nor the gate tests invoke the actual capture/read APIs.
        let window = unsafe {
            CreateWindowExW(
                WS_EX_NOACTIVATE,
                w!("STATIC"),
                w!("Orava hidden fixture"),
                WS_POPUP,
                0,
                0,
                32,
                32,
                None,
                None,
                None,
                None,
            )
        }?;
        let owner = window.0 as isize;
        let correct = confirm_capture_panel_hidden(owner);
        let foreign = std::thread::spawn(move || confirm_capture_panel_hidden(owner)).join();
        let hidden = panel_still_hidden(owner);
        // SAFETY: deletes only the test's private window on the creating thread.
        unsafe { DestroyWindow(window) }?;
        assert!(correct.is_ok() && matches!(foreign, Ok(Err(_))) && hidden);
        Ok(())
    }
}
