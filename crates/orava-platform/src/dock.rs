//! 位置和工作区均使用物理像素，缩放只作用于逻辑尺寸。

#[cfg(windows)]
mod native;
#[cfg(not(windows))]
mod native {
    use super::Placement;

    pub fn supported() -> bool {
        false
    }

    pub fn dragging() -> bool {
        false
    }

    pub fn cursor_y() -> Option<i32> {
        None
    }

    pub fn paste(_dock_hwnd: isize) -> bool {
        false
    }

    pub fn foreground_fullscreen() -> bool {
        false
    }

    pub fn show(_raw: isize, _placement: Placement) -> bool {
        false
    }

    pub fn install(_raw: isize, _cb: impl Fn(bool) + Send + Sync + 'static) -> bool {
        false
    }
}

#[cfg(windows)]
pub(crate) use native::can_inject_into;
pub use native::{cursor_y, dragging, foreground_fullscreen, install, paste, show, supported};

/// 物理像素矩形区域（左、上、右、下）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rect {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

impl Rect {
    pub const fn new(left: i32, top: i32, right: i32, bottom: i32) -> Self {
        Self {
            left,
            top,
            right,
            bottom,
        }
    }

    pub const fn width(self) -> i32 {
        self.right.saturating_sub(self.left)
    }

    pub const fn height(self) -> i32 {
        self.bottom.saturating_sub(self.top)
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Screen {
    pub left: i32,
    pub right: i32,
    pub work: Rect,
    pub scale: f64,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Placement {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
    pub anchor: f64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DockMode {
    Collapsed,
    Drawer,
    Menu,
}

pub fn outer(screens: &[Screen], left: bool) -> Option<Screen> {
    screens.iter().copied().min_by_key(|screen| {
        if left {
            i64::from(screen.left)
        } else {
            -i64::from(screen.right)
        }
    })
}

pub fn place(
    screen: Screen,
    left: bool,
    vertical_pct: u8,
    minimal: bool,
    mode: DockMode,
) -> Placement {
    let work = screen.work;
    let (logical_w, logical_h) = match mode {
        DockMode::Drawer => (384.0, 480.0),
        DockMode::Menu => (232.0, 148.0),
        DockMode::Collapsed if minimal => (12.0, 80.0),
        DockMode::Collapsed => (22.0, 52.0),
    };
    let work_w = work.width().max(1);
    let work_h = work.height().max(1);
    let scale = if screen.scale.is_finite() && screen.scale > 0.0 {
        screen.scale
    } else {
        1.0
    };
    let width = ((logical_w * scale).round() as i32).clamp(1, work_w);
    let height = ((logical_h * scale).round() as i32).clamp(1, work_h);
    let clamped_pct = vertical_pct.clamp(15, 85);
    let center = work.top + (f64::from(work_h) * f64::from(clamped_pct) / 100.0).round() as i32;
    let y = (center - height / 2).clamp(work.top, work.bottom - height);
    Placement {
        x: if left { work.left } else { work.right - width },
        y,
        width,
        height,
        anchor: f64::from(center - y) / scale,
    }
}

/// 根据拖动起点与当前物理 Y 坐标计算夹紧在 `15..=85` 的新垂直百分比。
/// 未超过拖动阈值时返回 `None`，工作区高度无效时安全返回当前夹紧值。
pub fn drag_vertical_pct(
    initial_pct: u8,
    start_y: i32,
    current_y: i32,
    work: Rect,
    min_delta_px: i32,
) -> Option<u8> {
    let delta_y = current_y.saturating_sub(start_y);
    if delta_y.abs() < min_delta_px.max(1) {
        return None;
    }
    let clamped_initial = initial_pct.clamp(15, 85);
    let work_height = work.height();
    if work_height <= 0 {
        return Some(clamped_initial);
    }
    let delta_pct = 100.0 * f64::from(delta_y) / f64::from(work_height);
    let next = (f64::from(clamped_initial) + delta_pct)
        .round()
        .clamp(15.0, 85.0) as u8;
    Some(next)
}

pub fn fullscreen(window: Rect, monitor: Rect, is_shell: bool) -> bool {
    !is_shell
        && monitor.width() > 0
        && monitor.height() > 0
        && window.left <= monitor.left
        && window.top <= monitor.top
        && window.right >= monitor.right
        && window.bottom >= monitor.bottom
}

/// Windows UIPI 规则：目标进程完整性级别高于当前进程且当前进程无 UIAccess 时，SendInput 会被静默拦截。
pub const fn uipi_blocks(current_il: u32, target_il: u32, has_ui_access: bool) -> bool {
    !has_ui_access && target_il > current_il
}

/// 解析合法的外部粘贴目标窗口句柄，绝不返回悬浮窗自身或空句柄。
pub const fn resolve_target_hwnd(
    current_foreground: isize,
    dock_hwnd: isize,
    last_external: isize,
) -> Option<isize> {
    if current_foreground != 0 && current_foreground != dock_hwnd {
        return Some(current_foreground);
    }
    if last_external != 0 && last_external != dock_hwnd {
        return Some(last_external);
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn outer_edges_and_anchor() {
        let a = Screen {
            left: -1600,
            right: 0,
            work: Rect::new(-1600, -100, 0, 900),
            scale: 1.5,
        };
        let b = Screen {
            left: 0,
            right: 1920,
            work: Rect::new(0, 0, 1920, 1040),
            scale: 1.0,
        };
        let c = Screen {
            work: Rect::new(0, -960, 1920, 0),
            ..b
        };
        for screens in [&[a, b, c][..], &[a, b], &[b, c], &[b]] {
            let left = outer(screens, true).unwrap();
            let right = outer(screens, false).unwrap();
            assert_eq!(left.left, screens[0].left);
            assert_eq!(right.right, 1920);
            assert_eq!(place(right, false, 50, true, DockMode::Collapsed).x, 1908);
        }
        for (pct, y) in [(0, 50), (15, 50), (50, 400), (85, 750), (99, 750)] {
            for mode in [DockMode::Collapsed, DockMode::Drawer, DockMode::Menu] {
                let placement = place(a, true, pct, false, mode);
                assert_eq!(placement.x, -1600);
                let expected_width = match mode {
                    DockMode::Drawer => 576,
                    DockMode::Menu => 348,
                    DockMode::Collapsed => 33,
                };
                assert_eq!(placement.width, expected_width);
                assert_eq!(placement.y + (placement.anchor * a.scale).round() as i32, y);
                assert!(placement.y >= -100 && placement.y + placement.height <= 900);
            }
        }
    }

    #[test]
    fn drag_vertical_pct_handles_threshold_clamping_and_zero_height() {
        let work = Rect::new(0, 0, 1920, 1000);
        assert_eq!(drag_vertical_pct(50, 500, 503, work, 4), None);
        assert_eq!(drag_vertical_pct(50, 500, 600, work, 4), Some(60));
        assert_eq!(drag_vertical_pct(50, 500, 0, work, 4), Some(15));
        assert_eq!(drag_vertical_pct(50, 500, 2000, work, 4), Some(85));

        // 零高度工作区绝不能产出 NaN 或 0，必须保持在 15..=85 合法区间。
        let degenerate = Rect::new(0, 100, 1920, 100);
        assert_eq!(drag_vertical_pct(50, 100, 200, degenerate, 4), Some(50));
        assert_eq!(drag_vertical_pct(5, 100, 200, degenerate, 4), Some(15));
        assert_eq!(drag_vertical_pct(95, 100, 200, degenerate, 4), Some(85));
    }

    #[test]
    fn ignores_shell_and_maximized() {
        let monitor = Rect::new(-100, 0, 0, 100);
        assert!(fullscreen(monitor, monitor, false));
        assert!(!fullscreen(monitor, monitor, true));
        assert!(!fullscreen(Rect::new(-108, -8, 8, 90), monitor, false));
    }

    #[test]
    fn uipi_and_target_resolution_protect_paste_boundaries() {
        const MEDIUM_IL: u32 = 0x2000;
        const HIGH_IL: u32 = 0x3000;
        assert!(uipi_blocks(MEDIUM_IL, HIGH_IL, false));
        assert!(!uipi_blocks(MEDIUM_IL, HIGH_IL, true));
        assert!(!uipi_blocks(HIGH_IL, HIGH_IL, false));
        assert!(!uipi_blocks(MEDIUM_IL, MEDIUM_IL, false));

        assert_eq!(resolve_target_hwnd(200, 100, 300), Some(200));
        assert_eq!(resolve_target_hwnd(100, 100, 300), Some(300));
        assert_eq!(resolve_target_hwnd(0, 100, 300), Some(300));
        assert_eq!(resolve_target_hwnd(100, 100, 100), None);
        assert_eq!(resolve_target_hwnd(0, 100, 0), None);
    }
}
