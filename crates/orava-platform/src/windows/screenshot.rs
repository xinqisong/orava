//! Win32 capture and clipboard publication, isolated behind a safe facade.
#![allow(unsafe_code)]

use clipboard_rs::RustImageData;
use clipboard_rs::common::RustImage;
use windows::Win32::Foundation::GlobalFree;
use windows::Win32::Foundation::{HANDLE, HGLOBAL, HWND, POINT};
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BitBlt, CAPTUREBLT, CreateCompatibleDC, CreateDIBSection,
    DIB_RGB_COLORS, DeleteDC, DeleteObject, GdiFlush, GetDC, GetMonitorInfoW, HGDIOBJ,
    MONITOR_DEFAULTTONULL, MONITORINFO, MonitorFromPoint, ReleaseDC, SRCCOPY, SelectObject,
};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, OpenClipboard, RegisterClipboardFormatW, SetClipboardData,
};
use windows::Win32::System::Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock};
use windows::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetThreadDpiAwarenessContext,
};
use windows::Win32::UI::WindowsAndMessaging::GetPhysicalCursorPos;
use windows::core::w;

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

pub fn capture_cursor_monitor() -> Result<ScreenFrame, ScreenshotError> {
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

struct ClipboardBlock(Option<HGLOBAL>);

impl ClipboardBlock {
    fn new(bytes: &[u8]) -> Result<Self, ScreenshotError> {
        // SAFETY: allocation is sized for the source, pointers are used only until unlock.
        unsafe {
            let mut owned = Self(Some(
                GlobalAlloc(GMEM_MOVEABLE, bytes.len()).map_err(|_| ScreenshotError)?,
            ));
            let handle = owned.0.ok_or(ScreenshotError)?;
            let ptr = GlobalLock(handle);
            if ptr.is_null() {
                return Err(ScreenshotError);
            }
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), ptr.cast::<u8>(), bytes.len());
            let _ = GlobalUnlock(handle);
            owned.0 = Some(handle);
            Ok(owned)
        }
    }

    fn publish(&mut self, format: u32) -> Result<(), ScreenshotError> {
        let handle = self.0.ok_or(ScreenshotError)?;
        // SAFETY: locally allocated movable handle, with this thread holding OpenClipboard.
        // Windows assumes ownership only when SetClipboardData succeeds.
        unsafe { SetClipboardData(format, Some(HANDLE(handle.0))) }.map_err(|_| ScreenshotError)?;
        self.0 = None;
        Ok(())
    }
}

impl Drop for ClipboardBlock {
    fn drop(&mut self) {
        if let Some(handle) = self.0.take() {
            // SAFETY: ownership was not transferred, so only we can free this handle.
            let _ = unsafe { GlobalFree(Some(handle)) };
        }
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
