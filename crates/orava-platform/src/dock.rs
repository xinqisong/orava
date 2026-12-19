//! 位置和工作区均使用物理像素，缩放只作用于逻辑尺寸。

#[cfg(windows)]
mod native;
#[cfg(not(windows))]
mod native {
    use super::{Placement, Rect};

    pub fn supported() -> bool {
        false
    }

    pub fn dragging() -> bool {
        false
    }

    pub fn cursor_pos() -> Option<(i32, i32)> {
        None
    }

    pub fn window_rect(_raw: isize) -> Option<Rect> {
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
pub use native::{
    cursor_pos, dragging, foreground_fullscreen, install, paste, show, supported, window_rect,
};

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

/// 二维自由拖动过程中的实时窗口几何与吸附/悬浮预览状态（`handle_left` 表示贴边目标侧或悬浮朝向侧）。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DragPreview {
    pub placement: Placement,
    pub floating: bool,
    pub handle_left: bool,
    pub vertical_pct: u8,
}

/// 拖拽松手后的落位结果（边缘磁吸或全屏自由悬浮）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DockAnchor {
    Docked { left: bool, vertical_pct: u8 },
    Floating { x_permille: u16, y_permille: u16 },
}

/// 松手后的最终落位与原生窗口几何（收起态或展开抽屉）。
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

pub const DOCK_SIZE_MIN: u16 = 40;
pub const DOCK_SIZE_MAX: u16 = 96;
pub const DOCK_SIZE_STEP: u16 = 2;
pub const DOCK_SIZE_DEFAULT: u16 = 60;
pub const EDGE_SNAP_DISTANCE_LOGICAL_PX: f64 = 48.0;
pub const FLOAT_PERMILLE_MAX: u16 = 1000;
const HINT_HEIGHT_LOGICAL_PX: f64 = 72.0;

/// 判断光标水平物理坐标位于整个虚拟桌面水平中线的左半边（`true`）还是右半边（`false`）。
pub fn virtual_desktop_is_left(screens: &[Screen], cursor_x: i32) -> Option<bool> {
    let min_left = screens.iter().map(|screen| screen.left).min()?;
    let max_right = screens.iter().map(|screen| screen.right).max()?;
    let mid_twice = i64::from(min_left) + i64::from(max_right);
    Some(i64::from(cursor_x) * 2 < mid_twice)
}

fn detect_span_edge_snap(screens: &[Screen], left_edge: i32, right_edge: i32) -> Option<bool> {
    let left_screen = outer(screens, true)?;
    let right_screen = outer(screens, false)?;
    let left_dist = i64::from(left_edge) - i64::from(left_screen.work.left);
    let right_dist = i64::from(right_screen.work.right) - i64::from(right_edge);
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

/// 判断光标是否进入虚拟桌面最外侧左/右 48 逻辑像素磁吸区：`Some(true)` 吸左，`Some(false)` 吸右，`None` 自由悬浮。
pub fn detect_edge_snap(screens: &[Screen], cursor_x: i32) -> Option<bool> {
    detect_span_edge_snap(screens, cursor_x, cursor_x)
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

/// 与 app/src/lib/edgeDock.ts 同步，先按逻辑像素取整，再应用所在屏幕的 DPI。
pub fn collapsed_logical_size(minimal: bool, floating: bool, size: u16) -> (f64, f64) {
    let body = f64::from(size.clamp(DOCK_SIZE_MIN, DOCK_SIZE_MAX));
    let ratio = body / f64::from(DOCK_SIZE_DEFAULT);
    let scaled = |base: f64, min: f64| (base * ratio).round().max(min);
    match (minimal, floating) {
        (false, true) => (body + 16.0, body + 16.0),
        (true, true) => {
            let side = scaled(50.0, 40.0);
            (side, side)
        }
        (false, false) => (scaled(56.0, 42.0), scaled(80.0, 64.0)),
        (true, false) => (scaled(32.0, 26.0), scaled(80.0, 56.0)),
    }
}

fn expanded_logical_size(mode: DockMode) -> Option<(f64, f64)> {
    match mode {
        DockMode::Drawer => Some((384.0, 510.0)),
        DockMode::Menu => Some((252.0, 188.0)),
        DockMode::Collapsed => None,
    }
}

struct FloatingBox {
    x: i32,
    y: i32,
    width: i32,
    height: i32,
    scale: f64,
}

fn clamp_floating_box(
    screen: Screen,
    center_x: i32,
    center_y: i32,
    minimal: bool,
    size: u16,
) -> FloatingBox {
    let work = screen.work;
    let work_w = work.width().max(1);
    let work_h = work.height().max(1);
    let scale = valid_scale(screen.scale);
    let (logical_w, logical_h) = collapsed_logical_size(minimal, true, size);
    let width = ((logical_w * scale).round() as i32).clamp(1, work_w);
    let height = ((logical_h * scale).round() as i32).clamp(1, work_h);
    let x = center_x
        .saturating_sub(width / 2)
        .clamp(work.left, work.right.saturating_sub(width).max(work.left));
    let y = center_y
        .saturating_sub(height / 2)
        .clamp(work.top, work.bottom.saturating_sub(height).max(work.top));
    FloatingBox {
        x,
        y,
        width,
        height,
        scale,
    }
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
    pub size: u16,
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
    let (floating, handle_left, vertical_pct) = match snap {
        Some(left) => {
            let target_screen = outer(screens, left)?;
            let pct = compute_vertical_pct(target_screen.work, current.1, start.vertical_pct);
            (false, left, pct)
        }
        None => {
            let pct = compute_vertical_pct(active_screen.work, current.1, start.vertical_pct);
            let left_half = virtual_desktop_is_left(screens, current.0).unwrap_or(false);
            (true, left_half, pct)
        }
    };

    let (logical_w, logical_h) = collapsed_logical_size(start.minimal, floating, start.size);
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
        handle_left,
        vertical_pct,
    })
}

fn to_virtual_permille(bounds: Rect, center_x: i32, center_y: i32) -> (u16, u16) {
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
    (x_permille, y_permille)
}

fn clamp_centered_drawer(screen: Screen, center_x: i32, center_y: i32) -> Option<Placement> {
    let work = screen.work;
    let scale = valid_scale(screen.scale);
    let (logical_w, logical_h) = expanded_logical_size(DockMode::Drawer)?;
    let width = ((logical_w * scale).round() as i32).clamp(1, work.width().max(1));
    let height = ((logical_h * scale).round() as i32).clamp(1, work.height().max(1));
    let x = center_x
        .saturating_sub(width / 2)
        .clamp(work.left, work.right.saturating_sub(width).max(work.left));
    let y = center_y
        .saturating_sub(height / 2)
        .clamp(work.top, work.bottom.saturating_sub(height).max(work.top));
    Some(Placement {
        x,
        y,
        width,
        height,
        anchor: f64::from(height) / (2.0 * scale),
    })
}

/// 松手落位纯函数：距最外侧左/右缘 `<= 48 * scale` 时磁吸贴边，否则夹紧在所在显示器工作区内保持自由悬浮并换算千分比坐标。
pub fn drag_drop(
    screens: &[Screen],
    cursor: (i32, i32),
    initial_vertical_pct: u8,
    minimal: bool,
    size: u16,
) -> Option<DragDrop> {
    if let Some(left) = detect_edge_snap(screens, cursor.0) {
        let target = outer(screens, left)?;
        let vertical_pct = compute_vertical_pct(target.work, cursor.1, initial_vertical_pct);
        let placement = place(
            target,
            left,
            vertical_pct,
            minimal,
            size,
            DockMode::Collapsed,
        );
        return Some(DragDrop {
            anchor: DockAnchor::Docked { left, vertical_pct },
            placement,
        });
    }

    let bounds = virtual_work_bounds(screens)?;
    let screen = nearest_screen(screens, cursor.0, cursor.1)?;
    let box_rect = clamp_floating_box(screen, cursor.0, cursor.1, minimal, size);

    let center_x = box_rect.x.saturating_add(box_rect.width / 2);
    let center_y = box_rect.y.saturating_add(box_rect.height / 2);
    let (x_permille, y_permille) = to_virtual_permille(bounds, center_x, center_y);

    Some(DragDrop {
        anchor: DockAnchor::Floating {
            x_permille,
            y_permille,
        },
        placement: Placement {
            x: box_rect.x,
            y: box_rect.y,
            width: box_rect.width,
            height: box_rect.height,
            anchor: f64::from(box_rect.height) / (2.0 * box_rect.scale),
        },
    })
}

/// 自由悬浮模式下的收起/展开几何计算：展开抽屉以持久化目标点为中心放置，右键菜单自动选择左右更宽一侧展开，并始终夹紧在有效工作区内不飞丢。
pub fn place_floating(
    screens: &[Screen],
    x_permille: u16,
    y_permille: u16,
    minimal: bool,
    size: u16,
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
    let box_rect = clamp_floating_box(screen, target_x, target_y, minimal, size);
    let icon_cy = box_rect.y.saturating_add(box_rect.height / 2);

    let left_space = box_rect.x.saturating_sub(work.left);
    let right_space = work
        .right
        .saturating_sub(box_rect.x.saturating_add(box_rect.width));
    let handle_left = right_space >= left_space;

    let placement = match mode {
        DockMode::Collapsed => Placement {
            x: box_rect.x,
            y: box_rect.y,
            width: box_rect.width,
            height: box_rect.height,
            anchor: f64::from(box_rect.height) / (2.0 * box_rect.scale),
        },
        DockMode::Drawer => {
            // 展开抽屉以持久化目标点为中心放置并夹紧在所在屏工作区内，保证拖动松手后刷新零跳动。
            clamp_centered_drawer(screen, target_x, target_y)?
        }
        DockMode::Menu => {
            let (logical_w, logical_h) = expanded_logical_size(DockMode::Menu)?;
            let width = ((logical_w * box_rect.scale).round() as i32).clamp(1, work_w);
            let height = ((logical_h * box_rect.scale).round() as i32).clamp(1, work_h);
            let x_raw = if handle_left {
                box_rect.x
            } else {
                box_rect
                    .x
                    .saturating_add(box_rect.width)
                    .saturating_sub(width)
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
                anchor: f64::from(icon_cy - y) / box_rect.scale,
            }
        }
    };

    Some(Layout {
        placement,
        floating: true,
        handle_left,
    })
}

/// 展开抽屉整窗拖动的起点快照（物理像素）。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DrawerDragStart {
    pub cursor: (i32, i32),
    pub window: Rect,
    pub threshold_px: f64,
}

/// 展开抽屉整窗拖动实时预览：按当前光标所在屏幕 DPI 维持 `384×510` 逻辑尺寸，保持抓手相对位置并夹紧在虚拟工作区内。
pub fn drawer_drag_preview(
    screens: &[Screen],
    start: &DrawerDragStart,
    current: (i32, i32),
    already_dragging: bool,
) -> Option<Placement> {
    let dx = f64::from(current.0) - f64::from(start.cursor.0);
    let dy = f64::from(current.1) - f64::from(start.cursor.1);
    if !already_dragging && dx * dx + dy * dy <= start.threshold_px.powi(2) {
        return None;
    }
    let bounds = virtual_work_bounds(screens)?;
    let active_screen = nearest_screen(screens, current.0, current.1)?;
    let scale = valid_scale(active_screen.scale);
    let (logical_w, logical_h) = expanded_logical_size(DockMode::Drawer)?;
    let width = ((logical_w * scale).round() as i32).clamp(1, active_screen.work.width().max(1));
    let height = ((logical_h * scale).round() as i32).clamp(1, active_screen.work.height().max(1));
    let start_w = start.window.width().max(1);
    let start_h = start.window.height().max(1);
    let grab_x = f64::from(start.cursor.0.saturating_sub(start.window.left)) / f64::from(start_w);
    let grab_y = f64::from(start.cursor.1.saturating_sub(start.window.top)) / f64::from(start_h);
    let raw_x = current
        .0
        .saturating_sub((grab_x * f64::from(width)).round() as i32);
    let raw_y = current
        .1
        .saturating_sub((grab_y * f64::from(height)).round() as i32);
    let x_hi = bounds.right.saturating_sub(width).max(bounds.left);
    let y_hi = bounds.bottom.saturating_sub(height).max(bounds.top);
    let x = raw_x.clamp(bounds.left, x_hi);
    let y = raw_y.clamp(bounds.top, y_hi);
    Some(Placement {
        x,
        y,
        width,
        height,
        anchor: f64::from(height) / (2.0 * scale),
    })
}

/// 展开抽屉整窗拖动松手落位：外缘进入虚拟桌面最外侧 48 逻辑像素时磁吸贴边，否则按窗口中心持久化为自由悬浮。
pub fn drawer_drag_drop(
    screens: &[Screen],
    window: Placement,
    initial_vertical_pct: u8,
) -> Option<DragDrop> {
    let center_x = window.x.saturating_add(window.width / 2);
    let center_y = window.y.saturating_add(window.height / 2);
    let screen = nearest_screen(screens, center_x, center_y)?;
    let normalized = clamp_centered_drawer(screen, center_x, center_y)?;
    let (left_edge, right_edge) = if window.width == normalized.width {
        (window.x, window.x.saturating_add(window.width))
    } else {
        let left = center_x.saturating_sub(normalized.width / 2);
        (left, left.saturating_add(normalized.width))
    };

    if let Some(left) = detect_span_edge_snap(screens, left_edge, right_edge) {
        let target = outer(screens, left)?;
        let vertical_pct = compute_vertical_pct(target.work, center_y, initial_vertical_pct);
        let placement = place(
            target,
            left,
            vertical_pct,
            false,
            DOCK_SIZE_DEFAULT,
            DockMode::Drawer,
        );
        return Some(DragDrop {
            anchor: DockAnchor::Docked { left, vertical_pct },
            placement,
        });
    }

    let bounds = virtual_work_bounds(screens)?;
    let clamped_cx = normalized.x.saturating_add(normalized.width / 2);
    let clamped_cy = normalized.y.saturating_add(normalized.height / 2);
    let (x_permille, y_permille) = to_virtual_permille(bounds, clamped_cx, clamped_cy);

    Some(DragDrop {
        anchor: DockAnchor::Floating {
            x_permille,
            y_permille,
        },
        placement: normalized,
    })
}

/// 计算关闭桌面悬浮条后 2 秒找回提示条的原生位置：贴边与自由悬浮态均紧贴关闭前锚点且夹紧在目标屏工作区内。
pub fn place_hint(screens: &[Screen], drawer_layout: Layout) -> Option<Placement> {
    let mut placement = drawer_layout.placement;
    let center_x = placement.x.saturating_add(placement.width / 2);
    let center_y = placement.y.saturating_add(placement.height / 2);
    let screen = nearest_screen(screens, center_x, center_y)?;
    let scale = valid_scale(screen.scale);
    let height = placement
        .height
        .min(((HINT_HEIGHT_LOGICAL_PX * scale).round() as i32).max(1));
    let anchor_y = placement
        .y
        .saturating_add((placement.anchor * scale).round() as i32);
    let y = anchor_y.saturating_sub(height / 2).clamp(
        screen.work.top,
        screen
            .work
            .bottom
            .saturating_sub(height)
            .max(screen.work.top),
    );
    placement.height = height;
    placement.y = y;
    placement.anchor = f64::from(height) / (2.0 * scale);
    Some(placement)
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
    size: u16,
    mode: DockMode,
) -> Placement {
    let work = screen.work;
    let (logical_w, logical_h) =
        expanded_logical_size(mode).unwrap_or_else(|| collapsed_logical_size(minimal, false, size));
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
    fn size_tracks_preview_drop_and_anchor_without_resizing_expanded_windows() {
        let screen = Screen {
            left: 0,
            right: 1000,
            work: Rect::new(0, 0, 1000, 1000),
            scale: 1.0,
        };
        for (size, minimal, floating, w, h) in [
            (40, false, 56, 42, 64),
            (60, false, 76, 56, 80),
            (96, false, 112, 90, 128),
            (40, true, 40, 26, 56),
            (60, true, 50, 32, 80),
            (96, true, 80, 51, 128),
        ] {
            let start = DragStart {
                size,
                minimal,
                ..drag_start()
            };
            for (x, width, height) in [(500, floating, floating), (0, w, h), (1000, w, h)] {
                let cursor = (x, 500);
                let preview = drag_preview(&[screen], &start, cursor, true).unwrap();
                let dropped = drag_drop(&[screen], cursor, 50, minimal, size).unwrap();
                let placed = if x == 500 {
                    place_floating(&[screen], 500, 500, minimal, size, DockMode::Collapsed)
                        .unwrap()
                        .placement
                } else {
                    place(screen, x == 0, 50, minimal, size, DockMode::Collapsed)
                };
                assert_eq!((placed.width, placed.height), (width, height));
                assert_eq!(placed.x, (x - width / 2).clamp(0, 1000 - width));
                assert_eq!(placed.y + height / 2, 500);
                assert_eq!(preview.placement, placed);
                assert_eq!(dropped.placement, placed);
            }
            for (mode, dims) in [(DockMode::Drawer, (384, 510)), (DockMode::Menu, (252, 188))] {
                let p = place_floating(&[screen], 500, 500, minimal, size, mode)
                    .unwrap()
                    .placement;
                assert_eq!((p.width, p.height), dims);
            }
        }
    }

    #[test]
    fn all_dock_sizes_and_dpi_scales_preserve_invariants() {
        for scale in [1.0_f64, 1.25, 1.5, 2.0] {
            let screen = Screen {
                left: 0,
                right: (1920.0 * scale).round() as i32,
                work: Rect::new(
                    0,
                    0,
                    (1920.0 * scale).round() as i32,
                    (1040.0 * scale).round() as i32,
                ),
                scale,
            };
            let cx = screen.work.width() / 2;
            let cy = screen.work.height() / 2;
            for size in (DOCK_SIZE_MIN..=DOCK_SIZE_MAX).step_by(usize::from(DOCK_SIZE_STEP)) {
                for minimal in [false, true] {
                    let (float_lw, float_lh) = collapsed_logical_size(minimal, true, size);
                    let (dock_lw, dock_lh) = collapsed_logical_size(minimal, false, size);
                    let start = DragStart {
                        position: (cx, cy),
                        vertical_pct: 50,
                        minimal,
                        size,
                        threshold_px: 4.0 * scale,
                    };
                    // 自由悬浮：preview / drop / place_floating 三者尺寸一致且在工作区内
                    let float_preview = drag_preview(&[screen], &start, (cx, cy), true).unwrap();
                    let float_drop = drag_drop(&[screen], (cx, cy), 50, minimal, size).unwrap();
                    let float_placed =
                        place_floating(&[screen], 500, 500, minimal, size, DockMode::Collapsed)
                            .unwrap()
                            .placement;
                    let expected_fw = (float_lw * scale).round() as i32;
                    let expected_fh = (float_lh * scale).round() as i32;
                    assert_eq!(
                        (
                            float_preview.placement.width,
                            float_preview.placement.height
                        ),
                        (expected_fw, expected_fh)
                    );
                    assert_eq!(
                        (float_drop.placement.width, float_drop.placement.height),
                        (expected_fw, expected_fh)
                    );
                    assert_eq!(
                        (float_placed.width, float_placed.height),
                        (expected_fw, expected_fh)
                    );
                    assert_eq!(float_preview.placement, float_drop.placement);
                    assert!(
                        float_placed.x >= screen.work.left
                            && float_placed.x + float_placed.width <= screen.work.right
                    );
                    assert!(
                        float_placed.y >= screen.work.top
                            && float_placed.y + float_placed.height <= screen.work.bottom
                    );

                    // 左右贴边：preview / drop / place 一致且贴紧边缘
                    for (left, edge_x) in [(true, screen.work.left), (false, screen.work.right)] {
                        let dock_preview =
                            drag_preview(&[screen], &start, (edge_x, cy), true).unwrap();
                        let dock_drop =
                            drag_drop(&[screen], (edge_x, cy), 50, minimal, size).unwrap();
                        let dock_placed =
                            place(screen, left, 50, minimal, size, DockMode::Collapsed);
                        let expected_dw = (dock_lw * scale).round() as i32;
                        let expected_dh = (dock_lh * scale).round() as i32;
                        assert_eq!(
                            (dock_placed.width, dock_placed.height),
                            (expected_dw, expected_dh)
                        );
                        assert_eq!(
                            (
                                dock_preview.placement.x,
                                dock_preview.placement.y,
                                dock_preview.placement.width,
                                dock_preview.placement.height,
                            ),
                            (
                                dock_placed.x,
                                dock_placed.y,
                                dock_placed.width,
                                dock_placed.height,
                            )
                        );
                        assert_eq!(dock_drop.placement, dock_placed);
                        if left {
                            assert_eq!(dock_placed.x, screen.work.left);
                        } else {
                            assert_eq!(dock_placed.x + dock_placed.width, screen.work.right);
                        }
                    }

                    // 抽屉与右键菜单尺寸不随图标尺寸变化，仅按 DPI 缩放
                    for (mode, lw, lh) in [
                        (DockMode::Drawer, 384.0, 510.0),
                        (DockMode::Menu, 252.0, 188.0),
                    ] {
                        let p = place_floating(&[screen], 500, 500, minimal, size, mode)
                            .unwrap()
                            .placement;
                        assert_eq!(p.width, (lw * scale).round() as i32);
                        assert_eq!(p.height, (lh * scale).round() as i32);
                    }
                }
            }
        }
    }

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
            assert_eq!(
                place(
                    right,
                    false,
                    50,
                    true,
                    DOCK_SIZE_DEFAULT,
                    DockMode::Collapsed
                )
                .x,
                1888
            );
        }
        for (pct, y) in [(0, 50), (15, 50), (50, 400), (85, 750), (99, 750)] {
            for mode in [DockMode::Collapsed, DockMode::Drawer, DockMode::Menu] {
                let placement = place(a, true, pct, false, DOCK_SIZE_DEFAULT, mode);
                assert_eq!(placement.x, -1600);
                let expected_width = match mode {
                    DockMode::Drawer => 576,
                    DockMode::Menu => 378,
                    DockMode::Collapsed => 84,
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
            size: DOCK_SIZE_DEFAULT,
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

        // 屏幕中间区域：实时预览自由悬浮态（76x76，含松鼠旁悬停关闭角标热区）
        let mid_preview =
            drag_preview(&screens, &drag_start(), (1200, 300), false).expect("should enter drag");
        assert!(mid_preview.floating);
        assert_eq!(mid_preview.placement.width, 76);
        assert_eq!(mid_preview.placement.height, 76);
        assert_eq!(mid_preview.placement.x, 1200 - 38);
        assert_eq!(mid_preview.placement.y, 300 - 38);

        // 落点在屏幕中间（距边缘 > 48px）：保持自由悬浮并换算千分比
        let dropped_mid =
            drag_drop(&screens, (1200, 300), 50, false, DOCK_SIZE_DEFAULT).expect("free drop");
        assert_eq!(
            dropped_mid.anchor,
            DockAnchor::Floating {
                x_permille: 625,
                y_permille: 300
            }
        );
        assert_eq!(dropped_mid.placement.width, 76);
        assert_eq!(dropped_mid.placement.height, 76);

        // 距左缘刚好 48px：进入左侧磁吸预览并吸附左缘，且垂直比例钳制到 15..=85
        let near_left = drag_preview(&screens, &drag_start(), (48, 20), true)
            .expect("should preview left snap");
        assert!(!near_left.floating);
        assert!(near_left.handle_left);
        assert_eq!(near_left.vertical_pct, 15);
        assert_eq!(near_left.placement.width, 56);
        assert_eq!(near_left.placement.height, 80);

        let dropped_left =
            drag_drop(&screens, (48, 20), 50, false, DOCK_SIZE_DEFAULT).expect("snap left");
        assert_eq!(
            dropped_left.anchor,
            DockAnchor::Docked {
                left: true,
                vertical_pct: 15
            }
        );
        assert_eq!(dropped_left.placement.x, 0);
        assert_eq!(dropped_left.placement.y, 150 - 40);

        // 距左缘 49px：超出 48px 磁吸区，保持自由悬浮
        let just_outside_left =
            drag_drop(&screens, (49, 500), 50, false, DOCK_SIZE_DEFAULT).expect("float near left");
        assert!(matches!(
            just_outside_left.anchor,
            DockAnchor::Floating { .. }
        ));

        // 距右缘刚好 48px（1920 - 48 = 1872）且超出底部上限：钳制 85% 并吸附右缘
        let dropped_right =
            drag_drop(&screens, (1872, 990), 50, false, DOCK_SIZE_DEFAULT).expect("snap right");
        assert_eq!(
            dropped_right.anchor,
            DockAnchor::Docked {
                left: false,
                vertical_pct: 85
            }
        );
        assert_eq!(dropped_right.placement.x, 1920 - 56);
        assert_eq!(dropped_right.placement.y, 850 - 40);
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
        let seam_right =
            drag_drop(&screens, (10, 400), 50, false, DOCK_SIZE_DEFAULT).expect("seam right float");
        assert!(matches!(seam_right.anchor, DockAnchor::Floating { .. }));
        assert!(seam_right.placement.x >= right_screen.work.left);
        assert!(seam_right.placement.x + seam_right.placement.width <= right_screen.work.right);

        let seam_left =
            drag_drop(&screens, (-10, 400), 50, false, DOCK_SIZE_DEFAULT).expect("seam left float");
        assert!(matches!(seam_left.anchor, DockAnchor::Floating { .. }));
        assert!(seam_left.placement.x >= left_screen.work.left);
        assert!(seam_left.placement.x + seam_left.placement.width <= left_screen.work.right);
        assert_eq!(seam_left.placement.width, 114); // 76 * 1.5

        // 最左屏左缘 72px 内（-1600 + 72 = -1528）：磁吸最左缘
        let outer_left = drag_drop(&screens, (-1528, 400), 50, false, DOCK_SIZE_DEFAULT)
            .expect("outer left snap");
        assert_eq!(
            outer_left.anchor,
            DockAnchor::Docked {
                left: true,
                vertical_pct: 50
            }
        );
        assert_eq!(outer_left.placement.x, -1600);
        assert_eq!(outer_left.placement.width, 84);

        // 最左屏左缘 73px（-1527）：超出 48*1.5 磁吸区，自由悬浮
        let outer_left_float = drag_drop(&screens, (-1527, 400), 50, false, DOCK_SIZE_DEFAULT)
            .expect("outer left float");
        assert!(matches!(
            outer_left_float.anchor,
            DockAnchor::Floating { .. }
        ));

        // 最右屏右缘 48px 内（1920 - 48 = 1872）：极简样式磁吸最右缘
        let outer_right_minimal = drag_drop(&screens, (1872, 990), 50, true, DOCK_SIZE_DEFAULT)
            .expect("minimal right snap");
        assert_eq!(
            outer_right_minimal.anchor,
            DockAnchor::Docked {
                left: false,
                vertical_pct: 85
            }
        );
        assert_eq!(outer_right_minimal.placement.x, 1920 - 32);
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

        // 图标在左半屏（x = 250‰ -> 480px）：右键菜单向右展开（handle_left = true）；抽屉以目标点为中心放置
        let collapsed_left = place_floating(
            &single,
            250,
            500,
            false,
            DOCK_SIZE_DEFAULT,
            DockMode::Collapsed,
        )
        .unwrap();
        let drawer_left = place_floating(
            &single,
            250,
            500,
            false,
            DOCK_SIZE_DEFAULT,
            DockMode::Drawer,
        )
        .unwrap();
        let menu_left =
            place_floating(&single, 250, 500, false, DOCK_SIZE_DEFAULT, DockMode::Menu).unwrap();
        assert!(collapsed_left.floating);
        assert!(drawer_left.floating);
        assert!(menu_left.handle_left);
        assert_eq!(menu_left.placement.x, collapsed_left.placement.x);
        assert_eq!(
            collapsed_left.placement.width, 76,
            "squirrel floating collapsed is 76x76"
        );
        assert_eq!(drawer_left.placement.width, 384);
        assert_eq!(drawer_left.placement.x, 480 - 384 / 2);
        assert_eq!(drawer_left.placement.y, 500 - 510 / 2);

        // 图标在右半屏（x = 750‰ -> 1440px）：右键菜单向左展开（handle_left = false）；抽屉以目标点为中心并夹紧顶边
        let collapsed_right = place_floating(
            &single,
            750,
            100,
            false,
            DOCK_SIZE_DEFAULT,
            DockMode::Collapsed,
        )
        .unwrap();
        let drawer_right = place_floating(
            &single,
            750,
            100,
            false,
            DOCK_SIZE_DEFAULT,
            DockMode::Drawer,
        )
        .unwrap();
        let menu_right =
            place_floating(&single, 750, 100, false, DOCK_SIZE_DEFAULT, DockMode::Menu).unwrap();
        assert!(!menu_right.handle_left);
        assert_eq!(
            menu_right.placement.x + menu_right.placement.width,
            collapsed_right.placement.x + collapsed_right.placement.width
        );
        assert_eq!(drawer_right.placement.x, 1440 - 384 / 2);
        // 顶边夹紧不裁切
        assert!(drawer_right.placement.y >= single[0].work.top);
        assert!(drawer_right.placement.y + drawer_right.placement.height <= single[0].work.bottom);

        // 极简悬浮收起态尺寸为 50x50
        let minimal_float = place_floating(
            &single,
            500,
            500,
            true,
            DOCK_SIZE_DEFAULT,
            DockMode::Collapsed,
        )
        .unwrap();
        assert_eq!(minimal_float.placement.width, 50);
        assert_eq!(minimal_float.placement.height, 50);

        // 模拟拔掉副屏或切换高 DPI 窄屏：原千分比坐标仍安全夹紧在新工作区内绝不飞丢
        let shrunk = [Screen {
            left: 0,
            right: 1280,
            work: Rect::new(0, 0, 1280, 720),
            scale: 1.5,
        }];
        for mode in [DockMode::Collapsed, DockMode::Drawer, DockMode::Menu] {
            let layout = place_floating(&shrunk, 999, 999, false, DOCK_SIZE_DEFAULT, mode).unwrap();
            assert!(layout.placement.x >= shrunk[0].work.left);
            assert!(layout.placement.x + layout.placement.width <= shrunk[0].work.right);
            assert!(layout.placement.y >= shrunk[0].work.top);
            assert!(layout.placement.y + layout.placement.height <= shrunk[0].work.bottom);
        }
    }

    #[test]
    fn drawer_drag_preview_and_drop_preserve_size_and_roundtrip_without_jump() {
        let single = [Screen {
            left: 0,
            right: 1920,
            work: Rect::new(0, 0, 1920, 1000),
            scale: 1.0,
        }];
        let start = DrawerDragStart {
            cursor: (1600, 200),
            window: Rect::new(1536, 180, 1920, 690),
            threshold_px: 4.0,
        };
        // 未超过 4px 阈值时不触发拖动
        assert_eq!(
            drawer_drag_preview(&single, &start, (1602, 202), false),
            None
        );

        // 拖到屏幕中间：保持 384x510 展开尺寸不变
        let moved =
            drawer_drag_preview(&single, &start, (1000, 320), false).expect("drawer drag preview");
        assert_eq!(moved.width, 384);
        assert_eq!(moved.height, 510);
        assert_eq!(moved.x, 1536 - 600);
        assert_eq!(moved.y, 180 + 120);

        // 松手落位为自由悬浮，且再次 place_floating(..., Drawer) 与松手位置一致（零横跳）
        let dropped = drawer_drag_drop(&single, moved, 50).expect("drawer free drop");
        let DockAnchor::Floating {
            x_permille,
            y_permille,
        } = dropped.anchor
        else {
            panic!("expected floating anchor");
        };
        let refreshed = place_floating(
            &single,
            x_permille,
            y_permille,
            false,
            DOCK_SIZE_DEFAULT,
            DockMode::Drawer,
        )
        .expect("refresh drawer");
        assert!((refreshed.placement.x - dropped.placement.x).abs() <= 1);
        assert!((refreshed.placement.y - dropped.placement.y).abs() <= 1);
        assert_eq!(refreshed.placement.width, 384);
        assert_eq!(refreshed.placement.height, 510);

        // 点关闭后松鼠落到新窗口中心位置
        let collapsed = place_floating(
            &single,
            x_permille,
            y_permille,
            false,
            DOCK_SIZE_DEFAULT,
            DockMode::Collapsed,
        )
        .expect("collapsed after close");
        let drawer_cx = dropped.placement.x + dropped.placement.width / 2;
        let drawer_cy = dropped.placement.y + dropped.placement.height / 2;
        let mascot_cx = collapsed.placement.x + collapsed.placement.width / 2;
        let mascot_cy = collapsed.placement.y + collapsed.placement.height / 2;
        assert!((mascot_cx - drawer_cx).abs() <= 1);
        assert!((mascot_cy - drawer_cy).abs() <= 1);

        // 窗口左缘进入左屏 48px 磁吸区：自动磁吸贴左缘并保持抽屉展开
        let near_left = Placement {
            x: 48,
            y: 100,
            width: 384,
            height: 510,
            anchor: 255.0,
        };
        let snapped_left = drawer_drag_drop(&single, near_left, 50).expect("snap drawer left");
        assert_eq!(
            snapped_left.anchor,
            DockAnchor::Docked {
                left: true,
                vertical_pct: 36
            }
        );
        assert_eq!(snapped_left.placement.x, 0);
        assert_eq!(snapped_left.placement.width, 384);

        // 双屏拼缝处（x = -100 或 x = 10）：绝不磁吸，保持自由悬浮
        let dual = [
            Screen {
                left: -1600,
                right: 0,
                work: Rect::new(-1600, -100, 0, 900),
                scale: 1.5,
            },
            Screen {
                left: 0,
                right: 1920,
                work: Rect::new(0, 0, 1920, 1000),
                scale: 1.0,
            },
        ];
        let at_seam = Placement {
            x: 10,
            y: 200,
            width: 384,
            height: 510,
            anchor: 255.0,
        };
        let seam_drop = drawer_drag_drop(&dual, at_seam, 50).expect("seam float");
        assert!(matches!(seam_drop.anchor, DockAnchor::Floating { .. }));

        // 双屏最左缘 48*1.5 = 72px 内：磁吸最左屏左缘
        let outer_left = Placement {
            x: -1600 + 72,
            y: 50,
            width: 576,
            height: 765,
            anchor: 255.0,
        };
        let snapped_outer = drawer_drag_drop(&dual, outer_left, 50).expect("outer left snap");
        assert!(matches!(
            snapped_outer.anchor,
            DockAnchor::Docked { left: true, .. }
        ));
        assert_eq!(snapped_outer.placement.x, -1600);

        // 跨 DPI 拖动（1.0x 右屏 → 1.5x 左屏）：预览实时按 1.5x 缩放为 576×765，松手零跳动
        let cross_start = DrawerDragStart {
            cursor: (1000, 220),
            window: Rect::new(808, 200, 1192, 710),
            threshold_px: 4.0,
        };
        let on_hidpi = drawer_drag_preview(&dual, &cross_start, (-800, 300), true)
            .expect("cross-DPI drawer preview");
        assert_eq!(on_hidpi.width, 576);
        assert_eq!(on_hidpi.height, 765);
        let cross_drop = drawer_drag_drop(&dual, on_hidpi, 50).expect("cross-DPI free drop");
        assert_eq!(cross_drop.placement.width, 576);
        assert_eq!(cross_drop.placement.height, 765);
        assert_eq!(cross_drop.placement.x, on_hidpi.x);

        // 跨 DPI 未预缩放矩形在最右缘（1.0x，右屏右缘 1920）落位：按目标屏缩放宽度准确判定磁吸
        let stale_hidpi_on_right = Placement {
            x: 1920 - 48 - 384 - 96,
            y: 100,
            width: 576,
            height: 765,
            anchor: 255.0,
        };
        let snapped_right =
            drawer_drag_drop(&dual, stale_hidpi_on_right, 50).expect("cross-DPI right edge snap");
        assert!(matches!(
            snapped_right.anchor,
            DockAnchor::Docked { left: false, .. }
        ));
        assert_eq!(snapped_right.placement.x, 1920 - 384);
    }

    #[test]
    fn restore_hint_anchors_to_both_docked_and_floating_positions() {
        let dual = [
            Screen {
                left: -1600,
                right: 0,
                work: Rect::new(-1600, -100, 0, 900),
                scale: 1.5,
            },
            Screen {
                left: 0,
                right: 1920,
                work: Rect::new(0, 0, 1920, 1000),
                scale: 1.0,
            },
        ];

        // 贴边右侧：提示条停留在右屏右缘，高度为 72px
        let docked_drawer = Layout {
            placement: place(
                dual[1],
                false,
                50,
                false,
                DOCK_SIZE_DEFAULT,
                DockMode::Drawer,
            ),
            floating: false,
            handle_left: false,
        };
        let docked_hint = place_hint(&dual, docked_drawer).expect("docked hint");
        assert_eq!(docked_hint.x, 1920 - 384);
        assert_eq!(docked_hint.height, 72);
        assert_eq!(docked_hint.y, 500 - 36);

        // 自由悬浮在左屏（1.5x）：提示条留在左屏悬浮位置而非跳回右屏贴边，高度按 1.5x 缩放为 108px
        let floating_drawer =
            place_floating(&dual, 200, 500, false, DOCK_SIZE_DEFAULT, DockMode::Drawer)
                .expect("floating drawer on left monitor");
        let floating_hint = place_hint(&dual, floating_drawer).expect("floating hint");
        assert_eq!(floating_hint.x, floating_drawer.placement.x);
        assert_eq!(floating_hint.width, floating_drawer.placement.width);
        assert_eq!(floating_hint.height, 108);
        assert!(floating_hint.x >= dual[0].work.left);
        assert!(floating_hint.x + floating_hint.width <= dual[0].work.right);
        assert!(floating_hint.y >= dual[0].work.top);
        assert!(floating_hint.y + floating_hint.height <= dual[0].work.bottom);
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
