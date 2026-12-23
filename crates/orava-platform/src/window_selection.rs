//! One-shot foreground hint. No hooks, titles, pixels, enumeration or background polling.
use crate::screenshot::ScreenRect;
use std::time::{Duration, Instant};

/// Identity only; never serialize a native handle to the editor.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct WindowTarget {
    raw: isize,
    pid: u32,
    tid: u32,
}

// 非 Windows 下没有原生前台窗口分类实现，这些变体仅在 Windows 与单测中构造。
#[cfg_attr(not(windows), allow(dead_code))]
#[derive(Clone, Copy, PartialEq, Eq)]
enum Foreground {
    Other(WindowTarget),
    Own,
    Shell,
    Unknown,
}

#[derive(Default)]
pub struct FocusHistory {
    before_orava: Option<WindowTarget>,
    before_tray: Option<(Instant, WindowTarget)>,
}

impl FocusHistory {
    /// Called before our panel or settings takes keyboard focus.
    pub fn remember(&mut self) {
        self.remember_sample(platform::current());
    }

    fn remember_sample(&mut self, focus: Foreground) {
        match focus {
            Foreground::Other(win) => self.before_orava = Some(win),
            Foreground::Own => {}
            Foreground::Shell => self.before_orava = self.recent_tray(),
            Foreground::Unknown => self.before_orava = None,
        }
    }

    /// Entering the tray icon can precede the shell taking focus for its menu.
    pub fn entering_tray(&mut self) {
        self.before_tray = match platform::current() {
            Foreground::Other(target) => Some((Instant::now(), target)),
            Foreground::Own => self.before_orava.map(|w| (Instant::now(), w)),
            _ => None,
        };
    }

    fn recent_tray(&mut self) -> Option<WindowTarget> {
        self.before_tray
            .take()
            .filter(|(when, _)| when.elapsed() < Duration::from_secs(15))
            .map(|(_, target)| target)
    }

    /// Resolve synchronously at the trigger, before an async task or window hide can change focus.
    pub fn target(&mut self, from_tray: bool) -> Option<WindowTarget> {
        self.resolve(platform::current(), from_tray)
    }

    fn resolve(&mut self, focus: Foreground, from_tray: bool) -> Option<WindowTarget> {
        let tray = from_tray.then(|| self.recent_tray()).flatten();
        match focus {
            Foreground::Other(target) => Some(target),
            Foreground::Shell | Foreground::Own if from_tray => tray,
            Foreground::Own => self.before_orava,
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WindowBounds {
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
}

impl WindowTarget {
    pub fn bounds(self) -> Option<WindowBounds> {
        platform::bounds(self)
    }
}

impl WindowBounds {
    /// Convert from virtual-desktop physical pixels to local pixels of the *actual* frozen image.
    pub fn relative_to(self, frame: ScreenRect) -> Option<ScreenRect> {
        let local = |v: i32, origin: i32, limit: u32| {
            (i64::from(v) - i64::from(origin)).clamp(0, i64::from(limit)) as i32
        };
        let selected = ScreenRect::from_edges(
            local(self.left, frame.x, frame.width),
            local(self.top, frame.y, frame.height),
            local(self.right, frame.x, frame.width),
            local(self.bottom, frame.y, frame.height),
        )
        .ok()?;
        // Keep in sync with the editor's minimum adjustable edge.
        (selected.width >= 3 && selected.height >= 3).then_some(selected)
    }
}

#[cfg(not(windows))]
mod platform {
    use super::*;
    pub(super) fn current() -> Foreground {
        Foreground::Unknown
    }
    pub(super) fn bounds(_: WindowTarget) -> Option<WindowBounds> {
        None
    }
}

#[cfg(windows)]
mod platform {
    #![allow(unsafe_code)]
    use super::*;
    use windows::Win32::Foundation::{HWND, RECT};
    use windows::Win32::Graphics::Dwm::{
        DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetWindowAttribute,
    };
    use windows::Win32::System::Threading::GetCurrentProcessId;
    use windows::Win32::UI::HiDpi::{
        DPI_AWARENESS_CONTEXT, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
        SetThreadDpiAwarenessContext,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        GA_ROOT, GWL_EXSTYLE, GetAncestor, GetClassNameW, GetDesktopWindow, GetForegroundWindow,
        GetShellWindow, GetWindowLongW, GetWindowRect, GetWindowThreadProcessId, IsIconic,
        IsWindow, IsWindowVisible, WS_EX_NOACTIVATE,
    };

    fn classify(hwnd: HWND) -> Foreground {
        // SAFETY: query-only calls on a borrowed top-level HWND. The local class buffer and
        // PID out-parameter live throughout their respective calls; no window text is requested.
        unsafe {
            if hwnd.0.is_null()
                || !IsWindow(Some(hwnd)).as_bool()
                || GetAncestor(hwnd, GA_ROOT) != hwnd
            {
                return Foreground::Unknown;
            }
            let mut pid = 0;
            let tid = GetWindowThreadProcessId(hwnd, Some(&mut pid));
            if tid == 0 || pid == 0 {
                return Foreground::Unknown;
            }
            if pid == GetCurrentProcessId() {
                return Foreground::Own;
            }
            let mut class = [0_u16; 128];
            let n = GetClassNameW(hwnd, &mut class);
            if n <= 0 {
                return Foreground::Unknown;
            }
            let class = String::from_utf16_lossy(&class[..n as usize]);
            if hwnd == GetDesktopWindow()
                || hwnd == GetShellWindow()
                || matches!(
                    class.as_str(),
                    "Progman"
                        | "WorkerW"
                        | "Shell_TrayWnd"
                        | "Shell_SecondaryTrayWnd"
                        | "NotifyIconOverflowWindow"
                        | "TopLevelWindowForOverflowXamlIsland"
                        | "#32768"
                )
            {
                return Foreground::Shell;
            }
            if !IsWindowVisible(hwnd).as_bool()
                || IsIconic(hwnd).as_bool()
                || GetWindowLongW(hwnd, GWL_EXSTYLE) as u32 & WS_EX_NOACTIVATE.0 != 0
            {
                return Foreground::Unknown;
            }
            Foreground::Other(WindowTarget {
                raw: hwnd.0 as isize,
                pid,
                tid,
            })
        }
    }

    pub(super) fn current() -> Foreground {
        // SAFETY: GetForegroundWindow has no preconditions and may return a null HWND.
        classify(unsafe { GetForegroundWindow() })
    }

    struct RestoreDpi(DPI_AWARENESS_CONTEXT);
    impl Drop for RestoreDpi {
        fn drop(&mut self) {
            // SAFETY: restore this thread's previous DPI awareness, with no await or thread hop.
            unsafe {
                SetThreadDpiAwarenessContext(self.0);
            }
        }
    }

    pub(super) fn bounds(target: WindowTarget) -> Option<WindowBounds> {
        let hwnd = HWND(target.raw as *mut _);
        if classify(hwnd) != Foreground::Other(target) {
            return None;
        }
        // SAFETY: HWND identity is checked on both sides. Each DWM out pointer has the
        // documented type and exact size. A query failure never starts another capture.
        unsafe {
            let previous = SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
            if previous.0.is_null() {
                return None;
            }
            let _dpi = RestoreDpi(previous);
            let mut cloaked = 0_u32;
            DwmGetWindowAttribute(
                hwnd,
                DWMWA_CLOAKED,
                (&raw mut cloaked).cast(),
                size_of::<u32>() as u32,
            )
            .ok()?;
            if cloaked != 0 {
                return None;
            }
            let mut bounds = RECT::default();
            if DwmGetWindowAttribute(
                hwnd,
                DWMWA_EXTENDED_FRAME_BOUNDS,
                (&raw mut bounds).cast(),
                size_of::<RECT>() as u32,
            )
            .is_err()
            {
                GetWindowRect(hwnd, &mut bounds).ok()?;
            }
            if bounds.left >= bounds.right
                || bounds.top >= bounds.bottom
                || classify(hwnd) != Foreground::Other(target)
            {
                return None;
            }
            Some(WindowBounds {
                left: bounds.left,
                top: bounds.top,
                right: bounds.right,
                bottom: bounds.bottom,
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const A: WindowTarget = WindowTarget {
        raw: 1,
        pid: 2,
        tid: 3,
    };
    const B: WindowTarget = WindowTarget {
        raw: 4,
        pid: 5,
        tid: 6,
    };
    const SCREEN: ScreenRect = ScreenRect {
        x: -1920,
        y: -540,
        width: 1920,
        height: 1080,
    };
    fn crop(l: i32, t: i32, r: i32, b: i32) -> Option<ScreenRect> {
        WindowBounds {
            left: l,
            top: t,
            right: r,
            bottom: b,
        }
        .relative_to(SCREEN)
    }
    #[test]
    fn prior_target_for_panel_but_current_external_wins() {
        let mut f = FocusHistory::default();
        f.remember_sample(Foreground::Other(A));
        f.remember_sample(Foreground::Own);
        assert!(f.resolve(Foreground::Own, false) == Some(A));
        assert!(f.resolve(Foreground::Other(B), false) == Some(B));
        assert!(f.resolve(Foreground::Unknown, false).is_none());
        f.remember_sample(Foreground::Unknown);
        assert!(f.resolve(Foreground::Own, false).is_none());
    }
    #[test]
    fn tray_hint_is_fresh_and_single_use() {
        let mut f = FocusHistory {
            before_orava: Some(A),
            before_tray: Some((Instant::now(), B)),
        };
        assert!(f.resolve(Foreground::Shell, true) == Some(B));
        assert!(f.resolve(Foreground::Shell, true).is_none());
        f.before_tray = Some((Instant::now() - Duration::from_secs(35), B));
        assert!(f.resolve(Foreground::Own, true).is_none());
    }
    #[test]
    fn negative_monitor_origin_without_second_scaling() {
        assert_eq!(
            crop(-1800, -470, -100, 15),
            Some(ScreenRect {
                x: 120,
                y: 70,
                width: 1700,
                height: 485
            })
        );
    }
    #[test]
    fn clip_across_displays_before_validating_capture_budget() {
        assert_eq!(
            crop(-1200, -800, 1300, 100),
            Some(ScreenRect {
                x: 720,
                y: 0,
                width: 1200,
                height: 640
            })
        );
        assert_eq!(
            crop(i32::MIN, i32::MIN, i32::MAX, i32::MAX),
            Some(ScreenRect {
                x: 0,
                y: 0,
                width: 1920,
                height: 1080
            })
        );
    }
    #[test]
    fn empty_invalid_or_disjoint_falls_back_to_manual() {
        for hint in [
            crop(10, 10, 400, 550),
            crop(-300, 20, -300, 200),
            crop(-100, 0, -220, 1),
            crop(-2, 0, 900, 400),
            crop(-200, 540, -120, 701),
        ] {
            assert!(hint.is_none());
        }
    }
}
