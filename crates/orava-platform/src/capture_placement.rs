//! Move the owned clipboard HWND completely outside the virtual desktop before a capture.
#![allow(unsafe_code)]

use std::time::{Duration, Instant};

use windows::Win32::Foundation::{HWND, LPARAM, RECT};
use windows::Win32::Graphics::Dwm::{DWM_TIMING_INFO, DwmFlush, DwmGetCompositionTimingInfo};
use windows::Win32::Graphics::Gdi::{EnumDisplayMonitors, HDC, HMONITOR};
use windows::Win32::System::Threading::{GetCurrentProcessId, GetCurrentThreadId};
use windows::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetThreadDpiAwarenessContext,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetWindowRect, GetWindowThreadProcessId, IsWindowVisible, SWP_HIDEWINDOW, SWP_NOACTIVATE,
    SWP_NOOWNERZORDER, SWP_NOSENDCHANGING, SWP_NOSIZE, SWP_NOZORDER, SetWindowPos,
};
use windows::core::BOOL;

use crate::screenshot::ScreenshotError;

const MARGIN: i32 = 16;
const PRESENT_TIMEOUT: Duration = Duration::from_millis(120);
const COUNTER_POLL: Duration = Duration::from_millis(4);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct Bounds {
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
}
impl Bounds {
    fn valid(self) -> bool {
        self.left < self.right && self.top < self.bottom
    }
    fn intersects(self, b: Self) -> bool {
        self.left < b.right && self.right > b.left && self.top < b.bottom && self.bottom > b.top
    }
    fn include(self, b: Self) -> Self {
        Self {
            left: self.left.min(b.left),
            top: self.top.min(b.top),
            right: self.right.max(b.right),
            bottom: self.bottom.max(b.bottom),
        }
    }
    fn parking_positions(self, w: Self) -> [Option<(i32, i32)>; 4] {
        let width = w.right.checked_sub(w.left).filter(|v| *v > 0);
        let height = w.bottom.checked_sub(w.top).filter(|v| *v > 0);
        [
            self.right
                .checked_add(MARGIN)
                .and_then(|x| x.checked_add(width?).map(|_| (x, w.top))),
            self.left
                .checked_sub(MARGIN)
                .and_then(|x| x.checked_sub(width?))
                .map(|x| (x, w.top)),
            self.bottom
                .checked_add(MARGIN)
                .and_then(|y| y.checked_add(height?).map(|_| (w.left, y))),
            self.top
                .checked_sub(MARGIN)
                .and_then(|y| y.checked_sub(height?))
                .map(|y| (w.left, y)),
        ]
    }
}
impl From<RECT> for Bounds {
    fn from(r: RECT) -> Self {
        Self {
            left: r.left,
            top: r.top,
            right: r.right,
            bottom: r.bottom,
        }
    }
}

pub(crate) struct DpiScope(DPI_AWARENESS_CONTEXT);
impl DpiScope {
    pub(crate) fn physical() -> Result<Self, ScreenshotError> {
        // SAFETY: the DPI context change is thread-local; Drop restores the previous value.
        let old =
            unsafe { SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
        if old.0.is_null() {
            Err(ScreenshotError)
        } else {
            Ok(Self(old))
        }
    }
}
impl Drop for DpiScope {
    fn drop(&mut self) {
        // SAFETY: previously returned context from this same thread.
        unsafe {
            SetThreadDpiAwarenessContext(self.0);
        }
    }
}

unsafe extern "system" fn monitor_rect(_: HMONITOR, _: HDC, rect: *mut RECT, data: LPARAM) -> BOOL {
    if rect.is_null() || data.0 == 0 {
        return BOOL(0);
    }
    // SAFETY: the synchronously invoked enumerator passes a readable RECT and the
    // pointer to our caller-owned vector, which lives through EnumDisplayMonitors.
    let (rect, screens) = unsafe { (Bounds::from(*rect), &mut *(data.0 as *mut Vec<Bounds>)) };
    if rect.valid() {
        screens.push(rect);
    }
    BOOL(1)
}

fn screens() -> Result<Vec<Bounds>, ScreenshotError> {
    let mut monitors = Vec::with_capacity(4);
    // SAFETY: null HDC enumerates geometric screen edges only; no pixels are read.
    let ok = unsafe {
        EnumDisplayMonitors(
            None,
            None,
            Some(monitor_rect),
            LPARAM((&mut monitors as *mut Vec<Bounds>) as isize),
        )
    };
    if ok.as_bool() && !monitors.is_empty() {
        Ok(monitors)
    } else {
        Err(ScreenshotError)
    }
}

fn owner_thread(handle: HWND) -> Option<u32> {
    if handle.0.is_null() {
        return None;
    }
    let mut pid = 0;
    // SAFETY: two scalar process/thread queries, no mutations of HWND or its contents.
    let thread = unsafe { GetWindowThreadProcessId(handle, Some(&mut pid)) };
    // SAFETY: GetCurrentProcessId 无参数，无句柄所有权转移。
    (thread != 0 && pid == unsafe { GetCurrentProcessId() }).then_some(thread)
}

fn hwnd(owner: isize) -> HWND {
    HWND(owner as *mut core::ffi::c_void)
}

fn rect(handle: HWND) -> Result<Bounds, ScreenshotError> {
    owner_thread(handle).ok_or(ScreenshotError)?;
    let mut raw = RECT::default();
    // SAFETY: handle belongs to this process and RECT is a valid caller-owned output.
    unsafe { GetWindowRect(handle, &mut raw) }.map_err(|_| ScreenshotError)?;
    let bounds = Bounds::from(raw);
    bounds.valid().then_some(bounds).ok_or(ScreenshotError)
}

fn hidden(handle: HWND) -> bool {
    // SAFETY: passive visibility check on exactly the validated Orava HWND.
    !unsafe { IsWindowVisible(handle).as_bool() }
}

#[derive(Clone, Copy)]
struct Clock {
    refresh: u64,
    blank: u64,
}
impl Clock {
    fn advanced(self, old: Self) -> bool {
        self.refresh
            .checked_sub(old.refresh)
            .is_some_and(|n| n >= 2)
            && self.blank > old.blank
    }
}
fn desktop_clock() -> Result<Clock, ScreenshotError> {
    // HWND must be null for desktop-wide composition information on modern Windows.
    let mut info = DWM_TIMING_INFO {
        cbSize: std::mem::size_of::<DWM_TIMING_INFO>() as u32,
        ..Default::default()
    };
    // SAFETY: documented layout with initialized cbSize; query only, no desktop pixels.
    unsafe { DwmGetCompositionTimingInfo(HWND::default(), &mut info) }
        .map_err(|_| ScreenshotError)?;
    if info.qpcVBlank == 0 {
        return Err(ScreenshotError);
    }
    Ok(Clock {
        refresh: info.cRefresh,
        blank: info.qpcVBlank,
    })
}

pub struct ParkedPanel {
    owner: isize,
    parked_at: Clock,
}
impl ParkedPanel {
    pub fn owner(&self) -> isize {
        self.owner
    }

    pub fn still_excluded(&self) -> bool {
        let Ok(_dpi) = DpiScope::physical() else {
            return false;
        };
        let handle = hwnd(self.owner);
        hidden(handle)
            && rect(handle)
                .ok()
                .zip(screens().ok())
                .is_some_and(|(panel, monitors)| monitors.into_iter().all(|b| !b.intersects(panel)))
    }

    /// Poll actual desktop refresh progress only for this user-triggered screenshot. The existing
    /// blocking capture timeout still bounds a hung DwmFlush; this local deadline bounds polling.
    pub fn wait_for_scanout(&self, permitted: impl Fn() -> bool) -> Result<(), ScreenshotError> {
        if !permitted() || !self.still_excluded() {
            return Err(ScreenshotError);
        }
        let begin = Instant::now();
        // SAFETY: this compositor barrier is called from the capture worker, never the UI thread.
        unsafe { DwmFlush() }.map_err(|_| ScreenshotError)?;
        loop {
            if !permitted() || begin.elapsed() >= PRESENT_TIMEOUT {
                return Err(ScreenshotError);
            }
            if desktop_clock()?.advanced(self.parked_at) {
                return self.still_excluded().then_some(()).ok_or(ScreenshotError);
            }
            std::thread::sleep(COUNTER_POLL);
        }
    }
}

/// Must run on the panel's owning UI thread. Window position and hidden style change in the same
/// non-activating operation. A rejected/clamped position never becomes a capture permit.
pub fn park_capture_panel(owner: isize) -> Result<ParkedPanel, ScreenshotError> {
    let _dpi = DpiScope::physical()?;
    let handle = hwnd(owner);
    // SAFETY: this scalar query lets us reject a call from the wrong HWND thread.
    if owner_thread(handle) != Some(unsafe { GetCurrentThreadId() }) {
        return Err(ScreenshotError);
    }
    let panel = rect(handle)?;
    let visible = screens()?;
    let mut iter = visible.iter().copied();
    let union = iter
        .next()
        .map(|first| iter.fold(first, Bounds::include))
        .ok_or(ScreenshotError)?;
    for (x, y) in union.parking_positions(panel).into_iter().flatten() {
        // SAFETY: the exact process-owned UI-thread HWND is verified above. Atomically park
        // and hide it without activation, movement of the pointer, or changing its Z-order.
        let ok = unsafe {
            SetWindowPos(
                handle,
                None,
                x,
                y,
                0,
                0,
                SWP_HIDEWINDOW
                    | SWP_NOACTIVATE
                    | SWP_NOSIZE
                    | SWP_NOZORDER
                    | SWP_NOOWNERZORDER
                    | SWP_NOSENDCHANGING,
            )
        };
        if ok.is_ok() && hidden(handle) && rect(handle).is_ok_and(|at| !union.intersects(at)) {
            return Ok(ParkedPanel {
                owner,
                parked_at: desktop_clock()?,
            });
        }
    }
    Err(ScreenshotError)
}

/// Verify restaging before the previously parked window is made visible.
pub fn panel_on_monitor(owner: isize) -> bool {
    let Ok(_dpi) = DpiScope::physical() else {
        return false;
    };
    rect(hwnd(owner))
        .ok()
        .zip(screens().ok())
        .is_some_and(|(panel, monitors)| monitors.into_iter().any(|b| b.intersects(panel)))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn parking_bounds_cover_negative_and_positive_monitors_and_checked_overflow() {
        let left = Bounds {
            left: -3440,
            top: -1380,
            right: 0,
            bottom: 420,
        };
        let right = Bounds {
            left: 0,
            top: 0,
            right: 4096,
            bottom: 2304,
        };
        let panel = Bounds {
            left: -512,
            top: -432,
            right: 128,
            bottom: 138,
        };
        let union = left.include(right);
        for (x, y) in union.parking_positions(panel).into_iter().flatten() {
            let restaged = Bounds {
                left: x,
                top: y,
                right: x + 640,
                bottom: y + 570,
            };
            assert!(!left.intersects(restaged) && !right.intersects(restaged));
        }
        let extremes = Bounds {
            left: i32::MIN,
            top: i32::MIN,
            right: i32::MAX,
            bottom: i32::MAX,
        };
        assert_eq!(extremes.parking_positions(panel), [None; 4]);
    }
    #[test]
    fn compositor_gate_does_not_accept_an_app_only_flush_or_a_reset_counter() {
        let old = Clock {
            refresh: 22,
            blank: 100,
        };
        for bad in [
            Clock {
                refresh: 23,
                blank: 101,
            },
            Clock {
                refresh: 24,
                blank: 100,
            },
            Clock {
                refresh: 0,
                blank: 500,
            },
        ] {
            assert!(!bad.advanced(old));
        }
        assert!(
            Clock {
                refresh: 24,
                blank: 200
            }
            .advanced(old)
        );
    }
    #[test]
    fn real_win32_parks_and_restages_full_sized_hidden_hwnd_without_activation()
    -> windows::core::Result<()> {
        use windows::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DestroyWindow, GetForegroundWindow, WS_EX_NOACTIVATE, WS_POPUP,
        };
        use windows::core::w;
        let _dpi = DpiScope::physical().map_err(|_| windows::core::Error::from_thread())?;
        let possible = screens().map_err(|_| windows::core::Error::from_thread())?;
        let Some(first) = possible.first() else {
            return Err(windows::core::Error::from_thread());
        };
        let x = first.left + 30;
        let y = first.top + 30;
        // SAFETY: 只查询当前前台句柄，不向其发送消息。
        let original_focus = unsafe { GetForegroundWindow() };
        // SAFETY: 使用系统 STATIC 窗口类和静态宽字符串，测试窗口由本线程创建和销毁。
        let window = unsafe {
            CreateWindowExW(
                WS_EX_NOACTIVATE,
                w!("STATIC"),
                w!("Orava hidden geometry test"),
                WS_POPUP,
                x,
                y,
                640,
                570,
                None,
                None,
                None,
                None,
            )
        }?;
        let owner = window.0 as isize;
        let before = panel_on_monitor(owner);
        let parking_started = Instant::now();
        let park = park_capture_panel(owner);
        let parked_ms = parking_started.elapsed().as_secs_f64() * 1000.0;
        let ready_started = Instant::now();
        let timing = park
            .as_ref()
            .ok()
            .map(|p| (p.still_excluded(), p.wait_for_scanout(|| true).is_ok()));
        let ready_ms = ready_started.elapsed().as_secs_f64() * 1000.0;
        // SAFETY: restage this fixture alone and keep it hidden throughout.
        let restored = unsafe {
            SetWindowPos(
                window,
                None,
                x,
                y,
                0,
                0,
                SWP_NOACTIVATE | SWP_NOSIZE | SWP_NOZORDER,
            )
        };
        let after = panel_on_monitor(owner) && hidden(window);
        // SAFETY: 只比较前台句柄，无需解引用。
        let focus_unchanged = unsafe { GetForegroundWindow() } == original_focus;
        // SAFETY: destroyed on the creating thread, also when an assertion below fails.
        unsafe { DestroyWindow(window) }?;
        restored?;
        println!(
            "full_size=640x570 park_ms={parked_ms:.1} compositor_ms={ready_ms:.1} gate={timing:?}"
        );
        assert!(before && after && focus_unchanged);
        assert_eq!(timing, Some((true, true)));
        Ok(())
    }
}
