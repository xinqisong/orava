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

    pub fn cursor_pos() -> Option<(i32, i32)> {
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
pub use native::{cursor_pos, dragging, foreground_fullscreen, install, paste, show, supported};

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

/// 二维自由拖动过程中的实时窗口几何与吸附/悬浮预览状态。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DragPreview {
    pub placement: Placement,
    pub floating: bool,
    pub snap_left: bool,
    pub vertical_pct: u8,
}

/// 拖拽松手后的落位结果（边缘磁吸或全屏自由悬浮）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DockAnchor {
    Docked { left: bool, vertical_pct: u8 },
    Floating { x_permille: u16, y_permille: u16 },
}

/// 松手后的最终落位与原生收起态窗口几何。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DragDrop {
    pub anchor: DockAnchor,
    pub placement: Placement,
}

/// 布局计算结果：包含原生窗口几何、是否自由悬浮及抽屉挂载边（`true` 表示图标在左、抽屉向右展开）。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Layout {
    pub placement: Placement,
    pub floating: bool,
    pub handle_left: bool,
}

pub const EDGE_SNAP_DISTANCE_LOGICAL_PX: f64 = 48.0;
pub const FLOAT_PERMILLE_MAX: u16 = 1000;

/// 判断光标水平物理坐标位于整个虚拟桌面水平中线的左半边（`true`）还是右半边（`false`）。
pub fn virtual_desktop_is_left(screens: &[Screen], cursor_x: i32) -> Option<bool> {
    let min_left = screens.iter().map(|screen| screen.left).min()?;
    let max_right = screens.iter().map(|screen| screen.right).max()?;
    let mid_twice = i64::from(min_left) + i64::from(max_right);
    Some(i64::from(cursor_x) * 2 < mid_twice)
}

/// 判断光标是否进入虚拟桌面最外侧左/右 48 逻辑像素磁吸区：`Some(true)` 吸左，`Some(false)` 吸右，`None` 自由悬浮。
pub fn detect_edge_snap(screens: &[Screen], cursor_x: i32) -> Option<bool> {
    let left_screen = outer(screens, true)?;
    let right_screen = outer(screens, false)?;
    let left_dist = i64::from(cursor_x) - i64::from(left_screen.work.left);
    let right_dist = i64::from(right_screen.work.right) - i64::from(cursor_x);
    let left_threshold =
        (EDGE_SNAP_DISTANCE_LOGICAL_PX * valid_scale(left_screen.scale)).round() as i64;
    let right_threshold =
        (EDGE_SNAP_DISTANCE_LOGICAL_PX * valid_scale(right_screen.scale)).round() as i64;
    let near_left = left_dist <= left_threshold;
    let near_right = right_dist <= right_threshold;
    match (near_left, near_right) {
        (true, false) => Some(true),
        (false, true) => Some(false),
        (true, true) => Some(left_dist <= right_dist),
        (false, false) => None,
    }
}

fn distance_sq_to_rect(x: i32, y: i32, rect: Rect) -> i64 {
    let dx = if x < rect.left {
        i64::from(rect.left) - i64::from(x)
    } else if x > rect.right {
        i64::from(x) - i64::from(rect.right)
    } else {
        0
    };
    let dy = if y < rect.top {
        i64::from(rect.top) - i64::from(y)
    } else if y > rect.bottom {
        i64::from(y) - i64::from(rect.bottom)
    } else {
        0
    };
    dx * dx + dy * dy
}

/// 返回包含指定物理坐标或距离该坐标最近的显示器。
pub fn nearest_screen(screens: &[Screen], x: i32, y: i32) -> Option<Screen> {
    screens
        .iter()
        .copied()
        .find(|s| x >= s.work.left && x < s.work.right && y >= s.work.top && y < s.work.bottom)
        .or_else(|| {
            screens
                .iter()
                .copied()
                .find(|s| x >= s.left && x < s.right && y >= s.work.top && y < s.work.bottom)
        })
        .or_else(|| {
            screens
                .iter()
                .copied()
                .min_by_key(|s| distance_sq_to_rect(x, y, s.work))
        })
}

fn virtual_work_bounds(screens: &[Screen]) -> Option<Rect> {
    let left = screens.iter().map(|s| s.work.left).min()?;
    let top = screens.iter().map(|s| s.work.top).min()?;
    let right = screens.iter().map(|s| s.work.right).max()?;
    let bottom = screens.iter().map(|s| s.work.bottom).max()?;
    Some(Rect::new(left, top, right, bottom))
}

const VERTICAL_PCT_MIN: u8 = 15;
const VERTICAL_PCT_MAX: u8 = 85;

fn valid_scale(scale: f64) -> f64 {
    if scale.is_finite() && scale > 0.0 {
        scale
    } else {
        1.0
    }
}

fn collapsed_logical_size(minimal: bool) -> (f64, f64) {
    if minimal { (12.0, 80.0) } else { (22.0, 52.0) }
}

fn floating_collapsed_logical_size(minimal: bool) -> (f64, f64) {
    if minimal { (36.0, 36.0) } else { (44.0, 44.0) }
}

fn compute_vertical_pct(work: Rect, cursor_y: i32, fallback_pct: u8) -> u8 {
    let clamped_fallback = fallback_pct.clamp(VERTICAL_PCT_MIN, VERTICAL_PCT_MAX);
    let work_h = work.height();
    if work_h <= 0 {
        clamped_fallback
    } else {
        let pct = 100.0 * f64::from(cursor_y.saturating_sub(work.top)) / f64::from(work_h);
        pct.round()
            .clamp(f64::from(VERTICAL_PCT_MIN), f64::from(VERTICAL_PCT_MAX)) as u8
    }
}

pub struct DragStart {
    pub position: (i32, i32),
    pub vertical_pct: u8,
    pub minimal: bool,
    pub threshold_px: f64,
}

/// 按下和释放都使用物理坐标，进入拖动后允许回到起点；接近最外侧 48 逻辑像素时实时预览贴边态，其余区域实时预览自由悬浮态。
pub fn drag_preview(
    screens: &[Screen],
    start: &DragStart,
    current: (i32, i32),
    already_dragging: bool,
) -> Option<DragPreview> {
    let dx = f64::from(current.0) - f64::from(start.position.0);
    let dy = f64::from(current.1) - f64::from(start.position.1);
    if !already_dragging && dx * dx + dy * dy <= start.threshold_px.powi(2) {
        return None;
    }
    let bounds = virtual_work_bounds(screens)?;
    let snap = detect_edge_snap(screens, current.0);
    let active_screen = nearest_screen(screens, current.0, current.1)?;
    let scale = valid_scale(active_screen.scale);
    let (floating, snap_left, vertical_pct, (logical_w, logical_h)) = match snap {
        Some(left) => {
            let target_screen = outer(screens, left)?;
            let pct = compute_vertical_pct(target_screen.work, current.1, start.vertical_pct);
            (false, left, pct, collapsed_logical_size(start.minimal))
        }
        None => {
            let pct = compute_vertical_pct(active_screen.work, current.1, start.vertical_pct);
            let left_half = virtual_desktop_is_left(screens, current.0).unwrap_or(false);
            (
                true,
                left_half,
                pct,
                floating_collapsed_logical_size(start.minimal),
            )
        }
    };

    let width = ((logical_w * scale).round() as i32).max(1);
    let height = ((logical_h * scale).round() as i32).max(1);
    let x_hi = bounds.right.saturating_sub(width).max(bounds.left);
    let y_hi = bounds.bottom.saturating_sub(height).max(bounds.top);
    let x = current.0.saturating_sub(width / 2).clamp(bounds.left, x_hi);
    let y = current.1.saturating_sub(height / 2).clamp(bounds.top, y_hi);

    Some(DragPreview {
        placement: Placement {
            x,
            y,
            width,
            height,
            anchor: f64::from(height) / (2.0 * scale),
        },
        floating,
        snap_left,
        vertical_pct,
    })
}

/// 松手落位纯函数：距最外侧左/右缘 `<= 48 * scale` 时磁吸贴边，否则夹紧在所在显示器工作区内保持自由悬浮并换算千分比坐标。
pub fn drag_drop(
    screens: &[Screen],
    cursor: (i32, i32),
    initial_vertical_pct: u8,
    minimal: bool,
) -> Option<DragDrop> {
    if let Some(left) = detect_edge_snap(screens, cursor.0) {
        let target = outer(screens, left)?;
        let vertical_pct = compute_vertical_pct(target.work, cursor.1, initial_vertical_pct);
        let placement = place(target, left, vertical_pct, minimal, DockMode::Collapsed);
        return Some(DragDrop {
            anchor: DockAnchor::Docked { left, vertical_pct },
            placement,
        });
    }

    let bounds = virtual_work_bounds(screens)?;
    let screen = nearest_screen(screens, cursor.0, cursor.1)?;
    let work = screen.work;
    let work_w = work.width().max(1);
    let work_h = work.height().max(1);
    let scale = valid_scale(screen.scale);
    let (logical_w, logical_h) = floating_collapsed_logical_size(minimal);
    let width = ((logical_w * scale).round() as i32).clamp(1, work_w);
    let height = ((logical_h * scale).round() as i32).clamp(1, work_h);
    let x_hi = work.right.saturating_sub(width).max(work.left);
    let y_hi = work.bottom.saturating_sub(height).max(work.top);
    let x = cursor.0.saturating_sub(width / 2).clamp(work.left, x_hi);
    let y = cursor.1.saturating_sub(height / 2).clamp(work.top, y_hi);

    let center_x = x.saturating_add(width / 2);
    let center_y = y.saturating_add(height / 2);
    let v_w = f64::from(bounds.width().max(1));
    let v_h = f64::from(bounds.height().max(1));
    let x_permille = (f64::from(center_x.saturating_sub(bounds.left)) / v_w
        * f64::from(FLOAT_PERMILLE_MAX))
    .round()
    .clamp(0.0, f64::from(FLOAT_PERMILLE_MAX)) as u16;
    let y_permille = (f64::from(center_y.saturating_sub(bounds.top)) / v_h
        * f64::from(FLOAT_PERMILLE_MAX))
    .round()
    .clamp(0.0, f64::from(FLOAT_PERMILLE_MAX)) as u16;

    Some(DragDrop {
        anchor: DockAnchor::Floating {
            x_permille,
            y_permille,
        },
        placement: Placement {
            x,
            y,
            width,
            height,
            anchor: f64::from(height) / (2.0 * scale),
        },
    })
}

/// 自由悬浮模式下的收起/展开几何计算：自动选择左右更宽一侧展开抽屉，并始终夹紧在有效工作区内不飞丢。
pub fn place_floating(
    screens: &[Screen],
    x_permille: u16,
    y_permille: u16,
    minimal: bool,
    mode: DockMode,
) -> Option<Layout> {
    let bounds = virtual_work_bounds(screens)?;
    let target_x = bounds.left
        + (f64::from(bounds.width().max(1)) * f64::from(x_permille.min(FLOAT_PERMILLE_MAX))
            / f64::from(FLOAT_PERMILLE_MAX))
        .round() as i32;
    let target_y = bounds.top
        + (f64::from(bounds.height().max(1)) * f64::from(y_permille.min(FLOAT_PERMILLE_MAX))
            / f64::from(FLOAT_PERMILLE_MAX))
        .round() as i32;

    let screen = nearest_screen(screens, target_x, target_y)?;
    let work = screen.work;
    let work_w = work.width().max(1);
    let work_h = work.height().max(1);
    let scale = valid_scale(screen.scale);
    let (float_w, float_h) = floating_collapsed_logical_size(minimal);
    let cw = ((float_w * scale).round() as i32).clamp(1, work_w);
    let ch = ((float_h * scale).round() as i32).clamp(1, work_h);
    let cx = target_x
        .saturating_sub(cw / 2)
        .clamp(work.left, work.right.saturating_sub(cw).max(work.left));
    let cy = target_y
        .saturating_sub(ch / 2)
        .clamp(work.top, work.bottom.saturating_sub(ch).max(work.top));
    let icon_cy = cy.saturating_add(ch / 2);

    let left_space = cx.saturating_sub(work.left);
    let right_space = work.right.saturating_sub(cx.saturating_add(cw));
    let handle_left = right_space >= left_space;

    let placement = match mode {
        DockMode::Collapsed => Placement {
            x: cx,
            y: cy,
            width: cw,
            height: ch,
            anchor: f64::from(ch) / (2.0 * scale),
        },
        DockMode::Drawer | DockMode::Menu => {
            let (logical_w, logical_h) = match mode {
                DockMode::Drawer => (404.0, 510.0),
                DockMode::Menu => (252.0, 188.0),
                DockMode::Collapsed => unreachable!(),
            };
            let width = ((logical_w * scale).round() as i32).clamp(1, work_w);
            let height = ((logical_h * scale).round() as i32).clamp(1, work_h);
            let x_raw = if handle_left {
                cx
            } else {
                cx.saturating_add(cw).saturating_sub(width)
            };
            let x = x_raw.clamp(work.left, work.right.saturating_sub(width).max(work.left));
            let y = icon_cy
                .saturating_sub(height / 2)
                .clamp(work.top, work.bottom.saturating_sub(height).max(work.top));
            Placement {
                x,
                y,
                width,
                height,
                anchor: f64::from(icon_cy - y) / scale,
            }
        }
    };

    Some(Layout {
        placement,
        floating: true,
        handle_left,
    })
}

/// 松手后吸附到对应侧最外侧显示器边缘（避开双屏中间拼缝），并夹紧垂直比例在 `15..=85`。
pub fn drag_snap(
    screens: &[Screen],
    snap_left: bool,
    vertical_pct: u8,
    minimal: bool,
) -> Option<Placement> {
    let target = outer(screens, snap_left)?;
    Some(place(
        target,
        snap_left,
        vertical_pct.clamp(VERTICAL_PCT_MIN, VERTICAL_PCT_MAX),
        minimal,
        DockMode::Collapsed,
    ))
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
        DockMode::Drawer => (404.0, 510.0),
        DockMode::Menu => (252.0, 188.0),
        DockMode::Collapsed => collapsed_logical_size(minimal),
    };
    let work_w = work.width().max(1);
    let work_h = work.height().max(1);
    let scale = valid_scale(screen.scale);
    let width = ((logical_w * scale).round() as i32).clamp(1, work_w);
    let height = ((logical_h * scale).round() as i32).clamp(1, work_h);
    let clamped_pct = vertical_pct.clamp(VERTICAL_PCT_MIN, VERTICAL_PCT_MAX);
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
                    DockMode::Drawer => 606,
                    DockMode::Menu => 378,
                    DockMode::Collapsed => 33,
                };
                assert_eq!(placement.width, expected_width);
                assert_eq!(placement.y + (placement.anchor * a.scale).round() as i32, y);
                assert!(placement.y >= -100 && placement.y + placement.height <= 900);
            }
        }
    }

    fn drag_start() -> DragStart {
        DragStart {
            position: (1910, 500),
            vertical_pct: 50,
            minimal: false,
            threshold_px: 4.0,
        }
    }

    #[test]
    fn zero_height_preserves_safe_percentage() {
        let screens = [Screen {
            left: 0,
            right: 1920,
            work: Rect::new(0, 100, 1920, 100),
            scale: 1.0,
        }];
        for (vertical_pct, expected) in [(50, 50), (5, 15), (95, 85)] {
            let start = DragStart {
                vertical_pct,
                ..drag_start()
            };
            assert_eq!(
                drag_preview(&screens, &start, (0, 200), false)
                    .unwrap()
                    .vertical_pct,
                expected
            );
        }
    }

    #[test]
    fn drag_2d_single_screen_supports_48px_magnetic_snap_and_free_floating() {
        let screen = Screen {
            left: 0,
            right: 1920,
            work: Rect::new(0, 0, 1920, 1000),
            scale: 1.0,
        };
        let screens = [screen];

        assert_eq!(
            drag_preview(&screens, &drag_start(), (1906, 500), false),
            None
        );
        // 位移未超过 4px 阈值时不进入拖动
        assert_eq!(
            drag_preview(&screens, &drag_start(), (1907, 502), false),
            None
        );

        // 屏幕中间区域：实时预览自由悬浮态（44x44）
        let mid_preview =
            drag_preview(&screens, &drag_start(), (1200, 300), false).expect("should enter drag");
        assert!(mid_preview.floating);
        assert_eq!(mid_preview.placement.width, 44);
        assert_eq!(mid_preview.placement.height, 44);
        assert_eq!(mid_preview.placement.x, 1200 - 22);
        assert_eq!(mid_preview.placement.y, 300 - 22);

        // 落点在屏幕中间（距边缘 > 48px）：保持自由悬浮并换算千分比
        let dropped_mid = drag_drop(&screens, (1200, 300), 50, false).expect("free drop");
        assert_eq!(
            dropped_mid.anchor,
            DockAnchor::Floating {
                x_permille: 625,
                y_permille: 300
            }
        );
        assert_eq!(dropped_mid.placement.width, 44);
        assert_eq!(dropped_mid.placement.height, 44);

        // 距左缘刚好 48px：进入左侧磁吸预览并吸附左缘，且垂直比例钳制到 15..=85
        let near_left = drag_preview(&screens, &drag_start(), (48, 20), true)
            .expect("should preview left snap");
        assert!(!near_left.floating);
        assert!(near_left.snap_left);
        assert_eq!(near_left.vertical_pct, 15);
        assert_eq!(near_left.placement.width, 22);
        assert_eq!(near_left.placement.height, 52);

        let dropped_left = drag_drop(&screens, (48, 20), 50, false).expect("snap left");
        assert_eq!(
            dropped_left.anchor,
            DockAnchor::Docked {
                left: true,
                vertical_pct: 15
            }
        );
        assert_eq!(dropped_left.placement.x, 0);
        assert_eq!(dropped_left.placement.y, 150 - 26);

        // 距左缘 49px：超出 48px 磁吸区，保持自由悬浮
        let just_outside_left = drag_drop(&screens, (49, 500), 50, false).expect("float near left");
        assert!(matches!(
            just_outside_left.anchor,
            DockAnchor::Floating { .. }
        ));

        // 距右缘刚好 48px（1920 - 48 = 1872）且超出底部上限：钳制 85% 并吸附右缘
        let dropped_right = drag_drop(&screens, (1872, 990), 50, false).expect("snap right");
        assert_eq!(
            dropped_right.anchor,
            DockAnchor::Docked {
                left: false,
                vertical_pct: 85
            }
        );
        assert_eq!(dropped_right.placement.x, 1920 - 22);
        assert_eq!(dropped_right.placement.y, 850 - 26);
    }

    #[test]
    fn drag_2d_dual_screen_magnetic_outer_edges_and_free_seam() {
        // 横向双屏：左屏 [-1600, 0]（1.5x -> 磁吸阈值 72px），右屏 [0, 1920]（1.0x -> 磁吸阈值 48px）
        let left_screen = Screen {
            left: -1600,
            right: 0,
            work: Rect::new(-1600, -100, 0, 900),
            scale: 1.5,
        };
        let right_screen = Screen {
            left: 0,
            right: 1920,
            work: Rect::new(0, 0, 1920, 1000),
            scale: 1.0,
        };
        let screens = [left_screen, right_screen];

        // 双屏拼缝附近（x = 0 或 x = -10）：绝不磁吸到拼缝，而是自由悬浮在所在屏工作区内
        let seam_right = drag_drop(&screens, (10, 400), 50, false).expect("seam right float");
        assert!(matches!(seam_right.anchor, DockAnchor::Floating { .. }));
        assert!(seam_right.placement.x >= right_screen.work.left);
        assert!(seam_right.placement.x + seam_right.placement.width <= right_screen.work.right);

        let seam_left = drag_drop(&screens, (-10, 400), 50, false).expect("seam left float");
        assert!(matches!(seam_left.anchor, DockAnchor::Floating { .. }));
        assert!(seam_left.placement.x >= left_screen.work.left);
        assert!(seam_left.placement.x + seam_left.placement.width <= left_screen.work.right);
        assert_eq!(seam_left.placement.width, 66); // 44 * 1.5

        // 最左屏左缘 72px 内（-1600 + 72 = -1528）：磁吸最左缘
        let outer_left = drag_drop(&screens, (-1528, 400), 50, false).expect("outer left snap");
        assert_eq!(
            outer_left.anchor,
            DockAnchor::Docked {
                left: true,
                vertical_pct: 50
            }
        );
        assert_eq!(outer_left.placement.x, -1600);
        assert_eq!(outer_left.placement.width, 33);

        // 最左屏左缘 73px（-1527）：超出 48*1.5 磁吸区，自由悬浮
        let outer_left_float =
            drag_drop(&screens, (-1527, 400), 50, false).expect("outer left float");
        assert!(matches!(
            outer_left_float.anchor,
            DockAnchor::Floating { .. }
        ));

        // 最右屏右缘 48px 内（1920 - 48 = 1872）：极简样式磁吸最右缘
        let outer_right_minimal =
            drag_drop(&screens, (1872, 990), 50, true).expect("minimal right snap");
        assert_eq!(
            outer_right_minimal.anchor,
            DockAnchor::Docked {
                left: false,
                vertical_pct: 85
            }
        );
        assert_eq!(outer_right_minimal.placement.x, 1920 - 12);
        assert_eq!(outer_right_minimal.placement.y, 850 - 40);
    }

    #[test]
    fn floating_placement_adapts_expand_direction_and_clamps_after_display_change() {
        let single = [Screen {
            left: 0,
            right: 1920,
            work: Rect::new(0, 0, 1920, 1000),
            scale: 1.0,
        }];

        // 图标在左半屏（x = 250‰ -> 480px）：右侧空间更宽 -> 图标挂在抽屉左侧（handle_left = true）向右展开
        let collapsed_left = place_floating(&single, 250, 500, false, DockMode::Collapsed).unwrap();
        let drawer_left = place_floating(&single, 250, 500, false, DockMode::Drawer).unwrap();
        assert!(collapsed_left.floating);
        assert!(drawer_left.floating);
        assert!(drawer_left.handle_left);
        assert_eq!(drawer_left.placement.x, collapsed_left.placement.x);
        assert_eq!(
            collapsed_left.placement.width, 44,
            "squirrel floating collapsed is 44x44"
        );
        assert_eq!(
            drawer_left.placement.y + (drawer_left.placement.anchor).round() as i32,
            collapsed_left.placement.y + collapsed_left.placement.height / 2
        );

        // 图标在右半屏（x = 750‰ -> 1440px）：左侧空间更宽 -> 图标挂在抽屉右侧（handle_left = false）向左展开
        let collapsed_right =
            place_floating(&single, 750, 100, false, DockMode::Collapsed).unwrap();
        let drawer_right = place_floating(&single, 750, 100, false, DockMode::Drawer).unwrap();
        assert!(!drawer_right.handle_left);
        assert_eq!(
            drawer_right.placement.x + drawer_right.placement.width,
            collapsed_right.placement.x + collapsed_right.placement.width
        );
        // 顶边夹紧不裁切
        assert!(drawer_right.placement.y >= single[0].work.top);
        assert!(drawer_right.placement.y + drawer_right.placement.height <= single[0].work.bottom);

        // 极简悬浮收起态尺寸为 36x36
        let minimal_float = place_floating(&single, 500, 500, true, DockMode::Collapsed).unwrap();
        assert_eq!(minimal_float.placement.width, 36);
        assert_eq!(minimal_float.placement.height, 36);

        // 模拟拔掉副屏或切换高 DPI 窄屏：原千分比坐标仍安全夹紧在新工作区内绝不飞丢
        let shrunk = [Screen {
            left: 0,
            right: 1280,
            work: Rect::new(0, 0, 1280, 720),
            scale: 1.5,
        }];
        for mode in [DockMode::Collapsed, DockMode::Drawer, DockMode::Menu] {
            let layout = place_floating(&shrunk, 999, 999, false, mode).unwrap();
            assert!(layout.placement.x >= shrunk[0].work.left);
            assert!(layout.placement.x + layout.placement.width <= shrunk[0].work.right);
            assert!(layout.placement.y >= shrunk[0].work.top);
            assert!(layout.placement.y + layout.placement.height <= shrunk[0].work.bottom);
        }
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
