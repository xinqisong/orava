//! Windows 滚动长截图抓帧与自动滚动后端：
//! - 在后台抓帧线程启用 Per-Monitor Aware V2 物理 DPI 作用域，使用复用 32bpp DIB 的 GDI `BitBlt`
//!   抓取物理选区（故意不叠加光标，避免鼠标指针被拼进长图）；
//! - 自动滚动时只在用户启用时将选区外光标定位到中心，离开选区即停止，再按选区高度自适应发送向下 `MOUSEEVENTF_WHEEL`；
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
    GetAsyncKeyState, INPUT, INPUT_0, INPUT_MOUSE, MOUSEEVENTF_WHEEL, MOUSEINPUT, SendInput,
    VK_CONTROL, VK_LBUTTON, VK_MENU, VK_RBUTTON, VK_SHIFT,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GA_ROOT, GetAncestor, GetPhysicalCursorPos, GetWindowThreadProcessId, SetCursorPos,
    WHEEL_DELTA, WindowFromPoint,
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
            // SAFETY: 仅等待桌面合成器提交编辑器隐藏后的画面，避免暗遮罩进入首帧。
            unsafe { windows::Win32::Graphics::Dwm::DwmFlush() }
                .map_err(|_| PlatformError::ReadFailed("compositor flush failed".into()))?;
            let mut grabber = GdiScrollGrabber::new(region, dpi)?;
            let grab: FrameGrabFn = Box::new(move || grabber.grab_rgba());
            let mut target = None;
            let wheel: AutoScrollFn = Box::new(move |initial| {
                if initial {
                    target = None;
                }
                send_wheel_down_at_region(region, &mut target)
            });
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

fn inside(region: ScreenRect, pt: POINT) -> bool {
    pt.x >= region.x
        && pt.y >= region.y
        && pt.x < region.x.saturating_add_unsigned(region.width)
        && pt.y < region.y.saturating_add_unsigned(region.height)
}

/// 仅在启动时定位一次。鼠标移出、按住修饰键、目标更换或丢失均立即退回手动。
fn send_wheel_down_at_region(
    region: ScreenRect,
    target: &mut Option<windows::Win32::Foundation::HWND>,
) -> Result<(), PlatformError> {
    let stopped = || PlatformError::PasteFailed("auto-scroll target unavailable".into());
    // SAFETY: 在物理 DPI 作用域内查询光标、按键和命中窗口，只向同一外部窗口发送栈上的标准滚轮输入。
    unsafe {
        if [VK_CONTROL, VK_SHIFT, VK_MENU, VK_LBUTTON, VK_RBUTTON]
            .into_iter()
            .any(|key| GetAsyncKeyState(i32::from(key.0)) < 0)
        {
            return Err(stopped());
        }
        let mut cursor = POINT::default();
        GetPhysicalCursorPos(&mut cursor).map_err(|_| stopped())?;
        let move_once = !inside(region, cursor);
        if move_once {
            if target.is_some() {
                return Err(stopped());
            }
            cursor = POINT {
                x: region.x.saturating_add_unsigned(region.width / 2),
                y: region.y.saturating_add_unsigned(region.height / 2),
            };
        }
        let root = GetAncestor(WindowFromPoint(cursor), GA_ROOT);
        let mut pid = 0;
        if root.0.is_null()
            || target.is_some_and(|old| old != root)
            || GetWindowThreadProcessId(root, Some(&mut pid)) == 0
            || pid == std::process::id()
            || !crate::dock::can_inject_into(root)
        {
            return Err(stopped());
        }
        if move_once {
            SetCursorPos(cursor.x, cursor.y).map_err(|_| stopped())?;
        }
        GetPhysicalCursorPos(&mut cursor).map_err(|_| stopped())?;
        if !inside(region, cursor) || GetAncestor(WindowFromPoint(cursor), GA_ROOT) != root {
            return Err(stopped());
        }
        *target = Some(root);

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
    fn physical_region_is_half_open_even_on_negative_monitors() {
        let region = ScreenRect {
            x: -1920,
            y: -100,
            width: 120,
            height: 90,
        };
        assert!(inside(region, POINT { x: -1920, y: -100 }));
        assert!(inside(region, POINT { x: -1801, y: -11 }));
        assert!(!inside(region, POINT { x: -1800, y: -11 }));
        assert!(!inside(region, POINT { x: -1801, y: -10 }));
    }

    #[test]
    #[ignore = "需要交互桌面，在独立测试进程中检查 GDI 计数"]
    fn gdi_scroll_hundred_frames_release_all_handles() {
        use windows::Win32::System::Threading::{
            GR_GDIOBJECTS, GetCurrentProcess, GetGuiResources,
        };
        // SAFETY: 只读当前测试进程的 GDI 资源计数。
        let count = || unsafe { GetGuiResources(GetCurrentProcess(), GR_GDIOBJECTS) };
        let region = ScreenRect {
            x: 0,
            y: 0,
            width: 16,
            height: 16,
        };
        let make = || GdiScrollGrabber::new(region, DpiScope::physical().unwrap()).unwrap();
        drop(make());
        let before = count();
        let mut g = make();
        let during = count();
        for _ in 0..100 {
            assert_eq!(g.grab_rgba().unwrap().len(), 1024);
        }
        assert_eq!(count(), during);
        drop(g);
        let after = count();
        println!("GDI before={before} active={during} after={after}");
        assert!(during > before);
        assert_eq!(before, after);
    }

    #[test]
    fn wheel_notches_scale_safely_with_region_height() {
        assert_eq!(wheel_notches_for_height(200), 1);
        assert_eq!(wheel_notches_for_height(500), 2);
        assert_eq!(wheel_notches_for_height(900), 3);
    }
}
