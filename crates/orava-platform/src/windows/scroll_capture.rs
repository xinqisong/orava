//! Windows 滚动长截图抓帧与双向自动滚动后端：
//! - 在后台抓帧线程启用 Per-Monitor Aware V2 物理 DPI 作用域，使用复用 32bpp DIB 的 GDI `BitBlt`
//!   抓取物理选区（故意不叠加光标，避免鼠标指针被拼进长图）；
//! - 自动滚动支持 `Down`（负向 `WHEEL_DELTA`）与 `Up`（正向 `WHEEL_DELTA`）；首次启动宽容等待点击左键松开并将选区外光标定位到中心，
//!   后续兼容远程桌面（仅在人工按键、点击、主动大幅移出选区 > 40px、目标窗口变化或连续无新增时礼貌停滚）；
//! - 严格遵守 UIPI 检查，避免向高权限窗口盲目注入输入。
#![allow(unsafe_code)]

use std::thread;
use std::time::Duration;

use orava_core::PlatformError;
use windows::Win32::Foundation::{HWND, POINT};
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BitBlt, CAPTUREBLT, CreateCompatibleDC, CreateDIBSection,
    DIB_RGB_COLORS, DeleteDC, DeleteObject, GdiFlush, GetDC, HDC, HGDIOBJ, ReleaseDC, SRCCOPY,
    SelectObject,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, INPUT, INPUT_0, INPUT_MOUSE, MOUSEEVENTF_WHEEL, MOUSEINPUT, SendInput,
    VK_CONTROL, VK_DOWN, VK_ESCAPE, VK_LBUTTON, VK_MBUTTON, VK_MENU, VK_NEXT, VK_PRIOR, VK_RBUTTON,
    VK_RETURN, VK_SHIFT, VK_SPACE, VK_UP,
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
    ScrollDirection,
};

/// 自动滚动期间允许的光标越界容差（物理像素，超出且为主动移动才礼貌停止）。
const CURSOR_LEAVE_TOLERANCE_PX: i32 = 40;
/// 首次注入时对点击按钮后左键释放延迟的宽容等待次数（每次 15ms，总计最多 150ms）。
const INITIAL_LBUTTON_WAIT_RETRIES: u32 = 10;

#[derive(Default)]
struct AutoScrollState {
    target: Option<HWND>,
    anchor_cursor: Option<POINT>,
}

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
            let mut state = AutoScrollState::default();
            let wheel: AutoScrollFn = Box::new(move |initial, direction| {
                send_wheel_at_region(region, initial, direction, &mut state)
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

/// 根据选区高度计算自适应滚轮格数，避免矮选区单次滚动跨度过大导致无重叠区。
pub(crate) const fn wheel_notches_for_height(height: u32) -> i32 {
    if height < 360 {
        1
    } else if height < 720 {
        2
    } else {
        3
    }
}

/// 根据滚动方向与选区高度计算 `MOUSEEVENTF_WHEEL` 增量：`Down` 为负，`Up` 为正。
pub(crate) const fn wheel_delta_for_direction(height: u32, direction: ScrollDirection) -> i32 {
    let magnitude = wheel_notches_for_height(height) * WHEEL_DELTA as i32;
    match direction {
        ScrollDirection::Down => -magnitude,
        ScrollDirection::Up => magnitude,
    }
}

fn inside(region: ScreenRect, pt: POINT) -> bool {
    pt.x >= region.x
        && pt.y >= region.y
        && pt.x < region.x.saturating_add_unsigned(region.width)
        && pt.y < region.y.saturating_add_unsigned(region.height)
}

/// 计算点到半开物理选区矩形的切比雪夫越界距离（框内为 `0`）。
fn distance_outside_region(region: ScreenRect, pt: POINT) -> i32 {
    let right = region.x.saturating_add_unsigned(region.width);
    let bottom = region.y.saturating_add_unsigned(region.height);
    let dx = if pt.x < region.x {
        region.x.saturating_sub(pt.x)
    } else if pt.x >= right {
        pt.x.saturating_sub(right).saturating_add(1)
    } else {
        0
    };
    let dy = if pt.y < region.y {
        region.y.saturating_sub(pt.y)
    } else if pt.y >= bottom {
        pt.y.saturating_sub(bottom).saturating_add(1)
    } else {
        0
    };
    dx.max(dy)
}

fn region_center(region: ScreenRect) -> POINT {
    POINT {
        x: region.x.saturating_add_unsigned(region.width / 2),
        y: region.y.saturating_add_unsigned(region.height / 2),
    }
}

/// 双向自动滚动注入：
/// - 首次启动时宽容等待点击按钮后的左键松开，并将选区外光标一次性定位到选区中心、记录目标根窗口；
/// - 后续兼容远程桌面光标同步，仅在人工按键、点击、主动移出选区超过 40px 或目标窗口变更/无权限时礼貌退回手动。
fn send_wheel_at_region(
    region: ScreenRect,
    initial: bool,
    direction: ScrollDirection,
    state: &mut AutoScrollState,
) -> Result<(), PlatformError> {
    let stopped = || PlatformError::PasteFailed("auto-scroll target unavailable".into());
    // SAFETY: 在物理 DPI 作用域内查询光标、按键和命中窗口，只向同一外部窗口发送栈上的标准滚轮输入。
    unsafe {
        if initial {
            state.target = None;
            state.anchor_cursor = None;

            // 点击控制条按钮在远程桌面下左键释放可能晚 ~40ms 上报，短暂等待松开而不直接秒停。
            let mut lbutton_held = GetAsyncKeyState(i32::from(VK_LBUTTON.0)) < 0;
            for _ in 0..INITIAL_LBUTTON_WAIT_RETRIES {
                if !lbutton_held {
                    break;
                }
                thread::sleep(Duration::from_millis(15));
                lbutton_held = GetAsyncKeyState(i32::from(VK_LBUTTON.0)) < 0;
            }
            if lbutton_held
                || [VK_CONTROL, VK_SHIFT, VK_MENU, VK_RBUTTON, VK_ESCAPE]
                    .into_iter()
                    .any(|key| GetAsyncKeyState(i32::from(key.0)) < 0)
            {
                return Err(stopped());
            }

            let center = region_center(region);
            let mut cursor = POINT::default();
            GetPhysicalCursorPos(&mut cursor).map_err(|_| stopped())?;
            let probe = if inside(region, cursor) {
                cursor
            } else {
                center
            };
            let root = GetAncestor(WindowFromPoint(probe), GA_ROOT);
            let mut pid = 0;
            if root.0.is_null()
                || GetWindowThreadProcessId(root, Some(&mut pid)) == 0
                || pid == std::process::id()
                || !crate::dock::can_inject_into(root)
            {
                return Err(stopped());
            }
            if !inside(region, cursor) {
                let _ = SetCursorPos(center.x, center.y);
            }
            let mut post_cursor = probe;
            let _ = GetPhysicalCursorPos(&mut post_cursor);
            state.target = Some(root);
            state.anchor_cursor = Some(post_cursor);
        } else {
            if [
                VK_LBUTTON, VK_RBUTTON, VK_MBUTTON, VK_CONTROL, VK_SHIFT, VK_MENU, VK_ESCAPE,
                VK_SPACE, VK_RETURN, VK_UP, VK_DOWN, VK_PRIOR, VK_NEXT,
            ]
            .into_iter()
            .any(|key| GetAsyncKeyState(i32::from(key.0)) < 0)
            {
                return Err(stopped());
            }

            let mut cursor = POINT::default();
            GetPhysicalCursorPos(&mut cursor).map_err(|_| stopped())?;
            let outside_dist = distance_outside_region(region, cursor);
            let moved_from_anchor = state.anchor_cursor.is_none_or(|anchor| {
                cursor
                    .x
                    .saturating_sub(anchor.x)
                    .abs()
                    .max(cursor.y.saturating_sub(anchor.y).abs())
                    > CURSOR_LEAVE_TOLERANCE_PX
            });
            if outside_dist > CURSOR_LEAVE_TOLERANCE_PX && moved_from_anchor {
                return Err(stopped());
            }

            let probe = if inside(region, cursor) {
                cursor
            } else {
                region_center(region)
            };
            let root = GetAncestor(WindowFromPoint(probe), GA_ROOT);
            let mut pid = 0;
            if root.0.is_null()
                || state.target != Some(root)
                || GetWindowThreadProcessId(root, Some(&mut pid)) == 0
                || pid == std::process::id()
                || !crate::dock::can_inject_into(root)
            {
                return Err(stopped());
            }
        }

        let delta = wheel_delta_for_direction(region.height, direction);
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
        assert_eq!(
            distance_outside_region(region, POINT { x: -1920, y: -100 }),
            0
        );
        assert_eq!(
            distance_outside_region(region, POINT { x: -1800, y: -50 }),
            1
        );
        assert_eq!(
            distance_outside_region(region, POINT { x: -1961, y: -50 }),
            41
        );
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
    fn wheel_notches_and_direction_delta_scale_safely() {
        assert_eq!(wheel_notches_for_height(200), 1);
        assert_eq!(wheel_notches_for_height(500), 2);
        assert_eq!(wheel_notches_for_height(900), 3);
        assert_eq!(
            wheel_delta_for_direction(500, ScrollDirection::Down),
            -(2 * WHEEL_DELTA as i32)
        );
        assert_eq!(
            wheel_delta_for_direction(500, ScrollDirection::Up),
            2 * WHEEL_DELTA as i32
        );
    }
}
