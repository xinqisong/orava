//! Windows 滚动长截图抓帧与自动滚动后端：
//! - 在后台抓帧线程启用 Per-Monitor Aware V2 物理 DPI 作用域，使用复用 32bpp DIB 的 GDI `BitBlt`
//!   抓取物理选区（故意不叠加光标，避免鼠标指针被拼进长图）；
//! - 自动滚动时若光标位于选区外，先将其温和移至选区中心，再按选区高度自适应发送向下 `MOUSEEVENTF_WHEEL`；
//! - 严格遵守 UIPI 检查，避免向高权限窗口盲目注入输入。
#![allow(unsafe_code)]

use orava_core::PlatformError;
use windows::Win32::Foundation::POINT;
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BitBlt, CAPTUREBLT, CreateCompatibleDC, CreateDIBSection,
    DIB_RGB_COLORS, DeleteDC, DeleteObject, GdiFlush, GetDC, HDC, HGDIOBJ, ReleaseDC, SRCCOPY,
    SelectObject,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    INPUT, INPUT_0, INPUT_MOUSE, MOUSEEVENTF_WHEEL, MOUSEINPUT, SendInput,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GA_ROOT, GetAncestor, GetPhysicalCursorPos, SetCursorPos, WHEEL_DELTA, WindowFromPoint,
};

use crate::capture_placement::DpiScope;
use crate::recording::crop_bgra_to_rgba_scaled;
use crate::screenshot::ScreenRect;
use crate::scroll_capture::{
    AutoScrollFn, FrameGrabFn, ScrollCaptureCallbacks, ScrollCaptureConfig, ScrollCaptureSession,
};

pub(crate) fn start_windows_session(
    config: ScrollCaptureConfig,
    callbacks: ScrollCaptureCallbacks,
) -> Result<ScrollCaptureSession, PlatformError> {
    let region = config.region;
    ScrollCaptureSession::start_with_factory(
        config,
        callbacks,
        Box::new(move || {
            let dpi = DpiScope::physical().map_err(|_| {
                PlatformError::ReadFailed("physical DPI context unavailable".to_owned())
            })?;
            let mut grabber = GdiScrollGrabber::new(region, dpi)?;
            let grab: FrameGrabFn = Box::new(move || grabber.grab_rgba());
            let wheel: AutoScrollFn = Box::new(move || send_wheel_down_at_region(region));
            Ok((grab, wheel))
        }),
    )
}

struct GdiScrollGrabber {
    region: ScreenRect,
    _dpi: DpiScope,
    screen_dc: HDC,
    mem_dc: HDC,
    bitmap: HGDIOBJ,
    old_obj: HGDIOBJ,
    pixels_ptr: *const u8,
    stride: usize,
}

impl GdiScrollGrabber {
    fn new(region: ScreenRect, dpi: DpiScope) -> Result<Self, PlatformError> {
        let w = i32::try_from(region.width)
            .map_err(|_| PlatformError::ReadFailed("scroll region width overflow".to_owned()))?;
        let h = i32::try_from(region.height)
            .map_err(|_| PlatformError::ReadFailed("scroll region height overflow".to_owned()))?;
        let stride = (region.width as usize)
            .checked_mul(4)
            .ok_or_else(|| PlatformError::ReadFailed("scroll DIB stride overflow".to_owned()))?;

        // SAFETY: 所有 GDI 句柄均在当前抓帧线程创建、使用并在 Drop 中按创建逆序释放。
        unsafe {
            let screen_dc = GetDC(None);
            if screen_dc.0.is_null() {
                return Err(PlatformError::ReadFailed("GetDC(None) failed".to_owned()));
            }
            let mem_dc = CreateCompatibleDC(Some(screen_dc));
            if mem_dc.0.is_null() {
                let _ = ReleaseDC(None, screen_dc);
                return Err(PlatformError::ReadFailed(
                    "CreateCompatibleDC failed".to_owned(),
                ));
            }
            let bmi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: w,
                    biHeight: -h,
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut pixels = std::ptr::null_mut();
            let bitmap =
                match CreateDIBSection(Some(screen_dc), &bmi, DIB_RGB_COLORS, &mut pixels, None, 0)
                {
                    Ok(bmp) => bmp,
                    Err(err) => {
                        let _ = DeleteDC(mem_dc);
                        let _ = ReleaseDC(None, screen_dc);
                        return Err(PlatformError::ReadFailed(format!(
                            "CreateDIBSection failed: {err}"
                        )));
                    }
                };
            let obj = HGDIOBJ(bitmap.0);
            let old_obj = SelectObject(mem_dc, obj);
            if pixels.is_null() || old_obj.0.is_null() || old_obj.0 as isize == -1 {
                let _ = DeleteDC(mem_dc);
                let _ = DeleteObject(obj);
                let _ = ReleaseDC(None, screen_dc);
                return Err(PlatformError::ReadFailed(
                    "SelectObject failed for scroll capture surface".to_owned(),
                ));
            }
            Ok(Self {
                region,
                _dpi: dpi,
                screen_dc,
                mem_dc,
                bitmap: obj,
                old_obj,
                pixels_ptr: pixels.cast::<u8>(),
                stride,
            })
        }
    }

    fn grab_rgba(&mut self) -> Result<Vec<u8>, PlatformError> {
        let w = self.region.width as i32;
        let h = self.region.height as i32;
        // SAFETY: mem_dc 选入了尺寸为 region.width x region.height 的 32bpp 顶向下 DIB；
        // GdiFlush 确保 GDI 全部写入完成后再构造只读字节切片。
        unsafe {
            BitBlt(
                self.mem_dc,
                0,
                0,
                w,
                h,
                Some(self.screen_dc),
                self.region.x,
                self.region.y,
                SRCCOPY | CAPTUREBLT,
            )
            .map_err(|e| PlatformError::ReadFailed(format!("scroll BitBlt failed: {e}")))?;

            if !GdiFlush().as_bool() {
                return Err(PlatformError::ReadFailed(
                    "scroll GdiFlush failed".to_owned(),
                ));
            }
            let byte_len = self.stride * self.region.height as usize;
            let slice = std::slice::from_raw_parts(self.pixels_ptr, byte_len);
            crop_bgra_to_rgba_scaled(
                slice,
                self.stride,
                self.region.width,
                self.region.height,
                0,
                0,
                self.region.width,
                self.region.height,
                self.region.width,
                self.region.height,
            )
        }
    }
}

impl Drop for GdiScrollGrabber {
    fn drop(&mut self) {
        // SAFETY: 与 `GdiScrollGrabber::new` 分配的 GDI 句柄一一配对释放。
        unsafe {
            let _ = SelectObject(self.mem_dc, self.old_obj);
            let _ = DeleteObject(self.bitmap);
            let _ = DeleteDC(self.mem_dc);
            let _ = ReleaseDC(None, self.screen_dc);
        }
    }
}

/// 根据选区高度计算自适应向下滚动格数，避免矮选区单次滚动跨度过大导致无重叠区。
pub(crate) const fn wheel_notches_for_height(height: u32) -> i32 {
    if height < 360 {
        1
    } else if height < 720 {
        2
    } else {
        3
    }
}

/// 向选区中心发送向下滚轮事件（若光标在选区外，先温和定位到选区中心，确保滚轮命中目标内容区）。
fn send_wheel_down_at_region(region: ScreenRect) -> Result<(), PlatformError> {
    let cx = region.x.saturating_add((region.width as i32) / 2);
    let cy = region.y.saturating_add((region.height as i32) / 2);
    let inner_left = region.x.saturating_add(4);
    let inner_top = region.y.saturating_add(4);
    let inner_right = region
        .x
        .saturating_add_unsigned(region.width)
        .saturating_sub(4);
    let inner_bottom = region
        .y
        .saturating_add_unsigned(region.height)
        .saturating_sub(4);

    // SAFETY: 仅查询物理光标与目标点顶层窗口句柄、温和定位光标并发送标准栈上 MOUSEEVENTF_WHEEL 输入。
    unsafe {
        let mut cursor = POINT::default();
        let cursor_inside = GetPhysicalCursorPos(&mut cursor).is_ok()
            && cursor.x >= inner_left
            && cursor.x <= inner_right
            && cursor.y >= inner_top
            && cursor.y <= inner_bottom;

        let target_pt = if cursor_inside {
            cursor
        } else {
            let _ = SetCursorPos(cx, cy);
            POINT { x: cx, y: cy }
        };

        let hit = WindowFromPoint(target_pt);
        if !hit.0.is_null() {
            let root = GetAncestor(hit, GA_ROOT);
            let check = if root.0.is_null() { hit } else { root };
            if !crate::dock::can_inject_into(check) {
                return Err(PlatformError::PasteFailed(
                    "target window requires elevation (UIPI)".to_owned(),
                ));
            }
        }

        let delta = -(wheel_notches_for_height(region.height) * WHEEL_DELTA as i32);
        let input = [INPUT {
            r#type: INPUT_MOUSE,
            Anonymous: INPUT_0 {
                mi: MOUSEINPUT {
                    dx: 0,
                    dy: 0,
                    mouseData: delta as u32,
                    dwFlags: MOUSEEVENTF_WHEEL,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        }];

        let sent = SendInput(
            &input,
            i32::try_from(std::mem::size_of::<INPUT>()).unwrap_or(0),
        );
        if sent != 1 {
            return Err(PlatformError::PasteFailed(
                "SendInput did not inject mouse wheel event".to_owned(),
            ));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wheel_notches_scale_safely_with_region_height() {
        assert_eq!(wheel_notches_for_height(200), 1);
        assert_eq!(wheel_notches_for_height(500), 2);
        assert_eq!(wheel_notches_for_height(900), 3);
    }
}
