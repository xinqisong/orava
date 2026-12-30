//! 截图选区几何、窗口候选命中、8 向控制柄缩放、方向键微调与工具栏自动翻转定位。
//! 严格对齐 `app/src/features/screenshot/captureGeometry.ts`、`captureModel.ts` 与 `tokens.css`。

use orava_platform::screenshot::ScreenRect;

/// 严格对齐 `tokens.css` `--capture-frame-stroke: 3px`。
pub const CAPTURE_FRAME_STROKE: f32 = 3.0;
/// 选区与窗口建议高亮框颜色（`--capture-outline: #f1824c`）。
pub const CAPTURE_OUTLINE_RGB: u32 = 0xf1824c;
/// 控制柄边框颜色（`--capture-handle: #bb4e20`）。
pub const CAPTURE_HANDLE_RGB: u32 = 0xbb4e20;
/// 选区外暗遮罩（`--capture-dim: rgb(15 18 22 / 0.46)`）。
pub const CAPTURE_DIM_RGBA: u32 = 0x0f121675;
/// 尺寸/提示深色胶囊底色（`--capture-info: rgb(30 30 32 / 0.96)`）。
pub const CAPTURE_INFO_RGBA: u32 = 0x1e1e20f5;

pub const MIN_EDGE: i32 = 3;
pub const CLICK_SLOP: f32 = 3.0;
pub const HANDLE_HIT_SIZE: f32 = 16.0;
pub const HANDLE_VISUAL_SIZE: f32 = 8.0;
pub const PANEL_GAP: f32 = 10.0;
pub const SAFE_MARGIN: f32 = 8.0;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PixelPoint {
    pub x: f32,
    pub y: f32,
}

impl PixelPoint {
    pub const fn new(x: f32, y: f32) -> Self {
        Self { x, y }
    }

    pub fn dist(self, other: Self) -> f32 {
        (self.x - other.x).hypot(self.y - other.y)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PixelRect {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

impl PixelRect {
    pub const fn new(x: i32, y: i32, width: i32, height: i32) -> Self {
        Self {
            x,
            y,
            width,
            height,
        }
    }

    pub fn from_screen_rect(r: ScreenRect) -> Option<Self> {
        let w = i32::try_from(r.width).ok()?;
        let h = i32::try_from(r.height).ok()?;
        (w >= MIN_EDGE && h >= MIN_EDGE).then_some(Self {
            x: r.x,
            y: r.y,
            width: w,
            height: h,
        })
    }

    pub const fn right(self) -> i32 {
        self.x.saturating_add(self.width)
    }

    pub const fn bottom(self) -> i32 {
        self.y.saturating_add(self.height)
    }

    pub fn is_valid(self) -> bool {
        self.width >= MIN_EDGE && self.height >= MIN_EDGE
    }

    pub fn contains_point(self, p: PixelPoint) -> bool {
        p.x >= self.x as f32
            && p.x <= self.right() as f32
            && p.y >= self.y as f32
            && p.y <= self.bottom() as f32
    }

    /// 物理像素对齐矩形（不依赖拖动方向或显示器原点）。
    pub fn from_points(from: PixelPoint, to: PixelPoint, bounds: SizePx) -> Self {
        let x = from.x.min(to.x).floor().clamp(0.0, bounds.width as f32) as i32;
        let y = from.y.min(to.y).floor().clamp(0.0, bounds.height as f32) as i32;
        let right = from.x.max(to.x).ceil().clamp(0.0, bounds.width as f32) as i32;
        let bottom = from.y.max(to.y).ceil().clamp(0.0, bounds.height as f32) as i32;
        Self {
            x,
            y,
            width: (right - x).max(0),
            height: (bottom - y).max(0),
        }
    }

    pub fn clamp_point(self, p: PixelPoint) -> PixelPoint {
        PixelPoint {
            x: p.x.clamp(self.x as f32, self.right() as f32),
            y: p.y.clamp(self.y as f32, self.bottom() as f32),
        }
    }

    pub fn intersects(self, other: Self) -> bool {
        self.x < other.right()
            && self.right() > other.x
            && self.y < other.bottom()
            && self.bottom() > other.y
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SizePx {
    pub width: i32,
    pub height: i32,
}

impl SizePx {
    pub const fn new(width: i32, height: i32) -> Self {
        Self { width, height }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SizeF {
    pub width: f32,
    pub height: f32,
}

impl SizeF {
    pub const fn new(width: f32, height: f32) -> Self {
        Self { width, height }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RectF {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Handle {
    Nw,
    N,
    Ne,
    E,
    Se,
    S,
    Sw,
    W,
}

impl Handle {
    pub const ALL: [Self; 8] = [
        Self::Nw,
        Self::N,
        Self::Ne,
        Self::E,
        Self::Se,
        Self::S,
        Self::Sw,
        Self::W,
    ];

    pub const fn includes_n(self) -> bool {
        matches!(self, Self::Nw | Self::N | Self::Ne)
    }

    pub const fn includes_s(self) -> bool {
        matches!(self, Self::Sw | Self::S | Self::Se)
    }

    pub const fn includes_w(self) -> bool {
        matches!(self, Self::Nw | Self::W | Self::Sw)
    }

    pub const fn includes_e(self) -> bool {
        matches!(self, Self::Ne | Self::E | Self::Se)
    }

    pub const fn is_corner(self) -> bool {
        matches!(self, Self::Nw | Self::Ne | Self::Se | Self::Sw)
    }

    /// 控制柄在逻辑矩形中的归一化位置 `(0.0 | 0.5 | 1.0)`。
    pub const fn anchor(self) -> (f32, f32) {
        let ax = if self.includes_w() {
            0.0
        } else if self.includes_e() {
            1.0
        } else {
            0.5
        };
        let ay = if self.includes_n() {
            0.0
        } else if self.includes_s() {
            1.0
        } else {
            0.5
        };
        (ax, ay)
    }

    pub fn cursor_style(self) -> gpui::CursorStyle {
        use gpui::CursorStyle;
        match self {
            Self::Nw | Self::Se => CursorStyle::ResizeUpLeftDownRight,
            Self::Ne | Self::Sw => CursorStyle::ResizeUpRightDownLeft,
            Self::N | Self::S => CursorStyle::ResizeUpDown,
            Self::E | Self::W => CursorStyle::ResizeLeftRight,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DragAction {
    Handle(Handle),
    Move,
    Select,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DragState {
    pub at: PixelPoint,
    pub action: DragAction,
    pub before: Option<PixelRect>,
}

/// 严格对齐 `captureGeometry.ts` `adjustRect`：支持自由框选、Shift 正方形、平移、Shift 轴锁、8 控制柄缩放与边界夹紧。
pub fn adjust_rect(drag: DragState, p: PixelPoint, size: SizePx, shift: bool) -> PixelRect {
    let DragState { action, before, at } = drag;
    let Some(b) = before.filter(|_| action != DragAction::Select) else {
        if !shift {
            return PixelRect::from_points(at, p, size);
        }
        let sx = if p.x < at.x { -1.0 } else { 1.0 };
        let sy = if p.y < at.y { -1.0 } else { 1.0 };
        let ax = at.x.round().clamp(0.0, size.width as f32);
        let ay = at.y.round().clamp(0.0, size.height as f32);
        let max_x = if sx < 0.0 { ax } else { size.width as f32 - ax };
        let max_y = if sy < 0.0 {
            ay
        } else {
            size.height as f32 - ay
        };
        let side = max_x
            .min(max_y)
            .min((p.x - at.x).abs().max((p.y - at.y).abs()).round());
        return PixelRect::from_points(
            PixelPoint::new(ax, ay),
            PixelPoint::new(ax + sx * side, ay + sy * side),
            size,
        );
    };

    let mut dx = (p.x - at.x).round() as i32;
    let mut dy = (p.y - at.y).round() as i32;

    match action {
        DragAction::Select => unreachable!(),
        DragAction::Move => {
            if shift {
                if dx.unsigned_abs() > dy.unsigned_abs() {
                    dy = 0;
                } else {
                    dx = 0;
                }
            }
            PixelRect {
                x: b.x
                    .saturating_add(dx)
                    .clamp(0, (size.width - b.width).max(0)),
                y: b.y
                    .saturating_add(dy)
                    .clamp(0, (size.height - b.height).max(0)),
                width: b.width,
                height: b.height,
            }
        }
        DragAction::Handle(h) => {
            let right = b.right();
            let bottom = b.bottom();
            let x = if h.includes_w() {
                b.x.saturating_add(dx).clamp(0, (right - MIN_EDGE).max(0))
            } else {
                b.x
            };
            let y = if h.includes_n() {
                b.y.saturating_add(dy).clamp(0, (bottom - MIN_EDGE).max(0))
            } else {
                b.y
            };
            let r = if h.includes_e() {
                right
                    .saturating_add(dx)
                    .clamp((b.x + MIN_EDGE).min(size.width), size.width)
            } else {
                right
            };
            let s = if h.includes_s() {
                bottom
                    .saturating_add(dy)
                    .clamp((b.y + MIN_EDGE).min(size.height), size.height)
            } else {
                bottom
            };
            if shift && h.is_corner() {
                let side = (r - x).min(s - y).max(MIN_EDGE);
                return PixelRect {
                    x: if h.includes_w() { r - side } else { x },
                    y: if h.includes_n() { s - side } else { y },
                    width: side,
                    height: side,
                };
            }
            PixelRect {
                x,
                y,
                width: (r - x).max(MIN_EDGE),
                height: (s - y).max(MIN_EDGE),
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NudgeDir {
    Up,
    Down,
    Left,
    Right,
}

/// 方向键 1px 微调（`grow` = Ctrl+方向键向外扩，`shrink` = Shift+方向键向内缩）。
pub fn nudge_rect(
    crop: PixelRect,
    size: SizePx,
    dir: NudgeDir,
    grow: bool,
    shrink: bool,
) -> PixelRect {
    let edge = match dir {
        NudgeDir::Up => Handle::N,
        NudgeDir::Down => Handle::S,
        NudgeDir::Left => Handle::W,
        NudgeDir::Right => Handle::E,
    };
    let sign = if shrink { -1.0 } else { 1.0 };
    let step = match dir {
        NudgeDir::Left => PixelPoint::new(-sign, 0.0),
        NudgeDir::Right => PixelPoint::new(sign, 0.0),
        NudgeDir::Up => PixelPoint::new(0.0, -sign),
        NudgeDir::Down => PixelPoint::new(0.0, sign),
    };
    let action = if grow || shrink {
        DragAction::Handle(edge)
    } else {
        DragAction::Move
    };
    adjust_rect(
        DragState {
            at: PixelPoint::new(0.0, 0.0),
            action,
            before: Some(crop),
        },
        step,
        size,
        false,
    )
}

/// 将虚拟桌面物理坐标下的窗口外框裁剪到当前冻结画面的本地像素坐标。
pub fn clip_window_bounds(
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
    frame: ScreenRect,
) -> Option<PixelRect> {
    let local = |v: i32, origin: i32, limit: u32| -> i32 {
        (i64::from(v) - i64::from(origin)).clamp(0, i64::from(limit)) as i32
    };
    let x = local(left, frame.x, frame.width);
    let y = local(top, frame.y, frame.height);
    let r = local(right, frame.x, frame.width);
    let b = local(bottom, frame.y, frame.height);
    let width = r.checked_sub(x)?;
    let height = b.checked_sub(y)?;
    (width >= MIN_EDGE && height >= MIN_EDGE).then_some(PixelRect {
        x,
        y,
        width,
        height,
    })
}

/// 按 Z 序自前向后命中鼠标悬停处的窗口候选框。
pub fn hit_window_candidate(candidates: &[PixelRect], pt: PixelPoint) -> Option<PixelRect> {
    candidates
        .iter()
        .copied()
        .find(|rect| rect.is_valid() && rect.contains_point(pt))
}

/// 将源图像素矩形映射到逻辑视口坐标。
pub fn scale_rect(crop: PixelRect, source: SizePx, viewport: SizeF) -> RectF {
    let sx = if source.width > 0 {
        viewport.width / source.width as f32
    } else {
        1.0
    };
    let sy = if source.height > 0 {
        viewport.height / source.height as f32
    } else {
        1.0
    };
    RectF {
        x: crop.x as f32 * sx,
        y: crop.y as f32 * sy,
        width: crop.width as f32 * sx,
        height: crop.height as f32 * sy,
    }
}

/// 将逻辑视口坐标映射到源图像素坐标。
pub fn viewport_to_source(pt: PixelPoint, viewport: SizeF, source: SizePx) -> PixelPoint {
    let sx = if viewport.width > 0.0 {
        source.width as f32 / viewport.width
    } else {
        1.0
    };
    let sy = if viewport.height > 0.0 {
        source.height as f32 / viewport.height
    } else {
        1.0
    };
    PixelPoint {
        x: (pt.x * sx).clamp(0.0, source.width as f32),
        y: (pt.y * sy).clamp(0.0, source.height as f32),
    }
}

/// 命中 8 向控制柄（基于逻辑视口坐标）。
pub fn hit_handle(visible: RectF, cursor_logical: PixelPoint) -> Option<Handle> {
    let half = HANDLE_HIT_SIZE * 0.5;
    for h in Handle::ALL {
        let (ax, ay) = h.anchor();
        let cx = visible.x + visible.width * ax;
        let cy = visible.y + visible.height * ay;
        if (cursor_logical.x - cx).abs() <= half && (cursor_logical.y - cy).abs() <= half {
            return Some(h);
        }
    }
    None
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DockSide {
    Bottom,
    Top,
    Left,
    Right,
    Inside,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DockPlacement {
    pub left: f32,
    pub top: f32,
    pub reverse: bool,
    pub side: DockSide,
}

/// 严格对齐 `captureGeometry.ts` `placeDock`：
/// 默认贴选区右下方，底缘空间不足自动翻至上方，再不足退至左右外侧，全屏选区则贴屏幕内底且选项栏朝内展开。
pub fn place_dock(
    rect: RectF,
    screen: SizeF,
    bar: SizeF,
    options: SizeF,
    gap: f32,
    safe: f32,
) -> DockPlacement {
    let reserve = bar.height + gap + options.height;
    let below = screen.height - rect.y - rect.height - gap - safe;
    let above = rect.y - gap - safe;
    let flip = below < reserve && above > below;
    let max_left = (screen.width - safe - bar.width).floor().max(safe);
    let mut left = (rect.x + rect.width - bar.width).clamp(safe, max_left);
    let mut top = if flip {
        rect.y - gap - bar.height
    } else {
        rect.y + rect.height + gap
    };
    let available = if flip { above } else { below };
    let mut reverse = flip;
    let mut side = if flip {
        DockSide::Top
    } else {
        DockSide::Bottom
    };

    if available < reserve {
        let room_left = rect.x >= bar.width + gap + safe;
        let room_right = screen.width - rect.x - rect.width >= bar.width + gap + safe;
        if room_left || room_right {
            left = if room_left {
                rect.x - gap - bar.width
            } else {
                rect.x + rect.width + gap
            };
            let max_top = (screen.height - safe - bar.height).floor().max(safe);
            top = (rect.y + rect.height - bar.height).clamp(safe, max_top);
            reverse = top + reserve + safe > screen.height;
            side = if room_left {
                DockSide::Left
            } else {
                DockSide::Right
            };
        } else {
            top = (screen.height - safe - bar.height).floor().max(safe);
            reverse = true;
            side = DockSide::Inside;
        }
    }

    let max_top = (screen.height - safe - bar.height).floor().max(safe);
    DockPlacement {
        left: left.floor().clamp(safe, max_left),
        top: top.floor().clamp(safe, max_top),
        reverse,
        side,
    }
}

/// 严格对齐 `CaptureChrome.tsx` 中的 `W × H px` 尺寸角标避让布局。
pub fn place_size_badge(
    rect: RectF,
    screen: SizeF,
    badge: SizeF,
    dock: Option<DockPlacement>,
    bar: SizeF,
    gap: f32,
    safe: f32,
) -> (f32, f32) {
    let max_left = (screen.width - safe - badge.width).max(safe);
    let left = rect.x.clamp(safe, max_left);
    let below = rect.y + rect.height + gap;
    let above = rect.y - gap - badge.height;
    let clashing = dock.is_some_and(|d| {
        d.side == DockSide::Top
            && left + badge.width + safe > d.left
            && left < d.left + bar.width + safe
    });

    let mut x = left;
    let mut y = if above >= safe { above } else { rect.y + gap };
    if clashing || (above < safe && rect.height < badge.height + gap * 2.0) {
        if dock.is_none_or(|d| d.side != DockSide::Bottom)
            && below + badge.height + safe <= screen.height
        {
            y = below;
        } else if rect.x > badge.width + safe + gap {
            x = rect.x - gap - badge.width;
            y = rect.y + gap;
        } else if rect.x + rect.width + gap + badge.width + safe < screen.width {
            x = rect.x + rect.width + gap;
            y = rect.y + gap;
        } else {
            x = (left + gap).clamp(safe, max_left);
            y = rect.y + gap;
        }
    }
    (x.round(), y.round())
}

/// 放大镜浮窗位置：默认在光标右下方偏移 18px，近底边或右边自动翻转至对侧。
pub fn place_magnifier(cursor: PixelPoint, screen: SizeF, mag: SizeF, safe: f32) -> (f32, f32) {
    let offset = 18.0;
    let mut x = cursor.x + offset;
    if x + mag.width + safe > screen.width {
        x = (cursor.x - offset - mag.width).max(safe);
    }
    let mut y = cursor.y + offset;
    if y + mag.height + safe > screen.height {
        y = (cursor.y - offset - mag.height).max(safe);
    }
    (x.round(), y.round())
}

#[cfg(test)]
mod tests {
    use super::*;

    const SCREEN: SizePx = SizePx::new(1920, 1080);

    #[test]
    fn extreme_pointer_offsets_stay_in_frame() {
        for h in Handle::ALL {
            for shift in [false, true] {
                for x in [f32::MIN, f32::MAX] {
                    let drag = DragState {
                        at: PixelPoint::new(10., 10.),
                        before: Some(PixelRect::new(5, 5, 10, 10)),
                        action: DragAction::Handle(h),
                    };
                    let r = adjust_rect(drag, PixelPoint::new(x, -x), SCREEN, shift);
                    assert!(
                        r.is_valid()
                            && r.x >= 0
                            && r.y >= 0
                            && r.right() <= SCREEN.width
                            && r.bottom() <= SCREEN.height
                    );
                }
            }
        }
    }

    #[test]
    fn free_selection_and_shift_square_clamp_to_bounds() {
        let drag = DragState {
            at: PixelPoint::new(100.0, 200.0),
            action: DragAction::Select,
            before: None,
        };
        let free = adjust_rect(drag, PixelPoint::new(350.0, 420.0), SCREEN, false);
        assert_eq!(free, PixelRect::new(100, 200, 250, 220));

        // 反向拖动 + Shift 正方形
        let sq = adjust_rect(drag, PixelPoint::new(20.0, 50.0), SCREEN, true);
        assert_eq!(sq.width, sq.height);
        assert_eq!(sq, PixelRect::new(0, 100, 100, 100));
    }

    #[test]
    fn eight_handles_resize_and_preserve_min_edge() {
        let base = PixelRect::new(400, 300, 200, 150);
        for h in Handle::ALL {
            let drag = DragState {
                at: PixelPoint::new(500.0, 375.0),
                action: DragAction::Handle(h),
                before: Some(base),
            };
            let grown = adjust_rect(drag, PixelPoint::new(540.0, 415.0), SCREEN, false);
            assert!(grown.width >= MIN_EDGE && grown.height >= MIN_EDGE);
            assert!(grown.x >= 0 && grown.y >= 0);
            assert!(grown.right() <= SCREEN.width && grown.bottom() <= SCREEN.height);

            // 反向越界拉动不会把宽高拉成负数或小于 MIN_EDGE
            let shrunk = adjust_rect(drag, PixelPoint::new(1000.0, 1000.0), SCREEN, false);
            assert!(shrunk.width >= MIN_EDGE && shrunk.height >= MIN_EDGE);
        }

        // Shift 角柄等比正方形缩放
        let drag_se = DragState {
            at: PixelPoint::new(600.0, 450.0),
            action: DragAction::Handle(Handle::Se),
            before: Some(base),
        };
        let sq = adjust_rect(drag_se, PixelPoint::new(720.0, 500.0), SCREEN, true);
        assert_eq!(sq.width, sq.height);
    }

    #[test]
    fn move_selection_clamps_to_screen_and_nudge_steps_by_one_px() {
        let base = PixelRect::new(1700, 900, 200, 150);
        let drag = DragState {
            at: PixelPoint::new(1800.0, 950.0),
            action: DragAction::Move,
            before: Some(base),
        };
        let moved = adjust_rect(drag, PixelPoint::new(2500.0, 2000.0), SCREEN, false);
        assert_eq!(moved, PixelRect::new(1720, 930, 200, 150));

        let nudged = nudge_rect(base, SCREEN, NudgeDir::Left, false, false);
        assert_eq!(nudged, PixelRect::new(1699, 900, 200, 150));

        let grown = nudge_rect(base, SCREEN, NudgeDir::Right, true, false);
        assert_eq!(grown, PixelRect::new(1700, 900, 201, 150));

        let shrunk = nudge_rect(base, SCREEN, NudgeDir::Down, false, true);
        assert_eq!(shrunk, PixelRect::new(1700, 900, 200, 149));
    }

    #[test]
    fn place_dock_flips_above_side_and_inside_for_fullscreen() {
        let screen = SizeF::new(1920.0, 1080.0);
        let bar = SizeF::new(480.0, 40.0);
        let options = SizeF::new(260.0, 36.0);

        // 居中选区 -> 放下方
        let bottom = place_dock(
            RectF {
                x: 400.0,
                y: 300.0,
                width: 600.0,
                height: 300.0,
            },
            screen,
            bar,
            options,
            PANEL_GAP,
            SAFE_MARGIN,
        );
        assert_eq!(bottom.side, DockSide::Bottom);
        assert!(!bottom.reverse);

        // 贴底选区 -> 自动翻到上方
        let top = place_dock(
            RectF {
                x: 400.0,
                y: 740.0,
                width: 600.0,
                height: 320.0,
            },
            screen,
            bar,
            options,
            PANEL_GAP,
            SAFE_MARGIN,
        );
        assert_eq!(top.side, DockSide::Top);
        assert!(top.reverse);

        // 全屏选区 -> 贴内底且反向展开选项条
        let inside = place_dock(
            RectF {
                x: 0.0,
                y: 0.0,
                width: 1920.0,
                height: 1080.0,
            },
            screen,
            bar,
            options,
            PANEL_GAP,
            SAFE_MARGIN,
        );
        assert_eq!(inside.side, DockSide::Inside);
        assert!(inside.reverse);
    }

    #[test]
    fn place_dock_right_edge_selection_never_clips_toolbar_across_all_sides() {
        let screen = SizeF::new(1920.0, 1080.0);
        let options = SizeF::new(280.0, 34.0);

        for bar in [
            SizeF::new(984.0, 38.0),
            SizeF::new(989.6, 38.0),
            SizeF::new(1050.4, 38.0),
        ] {
            let cases = [
                // 贴最右侧中段 -> Bottom
                (
                    RectF {
                        x: 1500.0,
                        y: 220.0,
                        width: 420.0,
                        height: 360.0,
                    },
                    DockSide::Bottom,
                ),
                // 贴最右侧且贴底 -> Top
                (
                    RectF {
                        x: 1520.0,
                        y: 720.0,
                        width: 400.0,
                        height: 355.0,
                    },
                    DockSide::Top,
                ),
                // 贴最右侧且贯通上下 -> Left
                (
                    RectF {
                        x: 1200.0,
                        y: 10.0,
                        width: 720.0,
                        height: 1060.0,
                    },
                    DockSide::Left,
                ),
                // 贴最左侧且贯通上下 -> Right
                (
                    RectF {
                        x: 0.0,
                        y: 10.0,
                        width: 420.0,
                        height: 1060.0,
                    },
                    DockSide::Right,
                ),
                // 极宽贴右且贯通上下 -> Inside
                (
                    RectF {
                        x: 500.0,
                        y: 10.0,
                        width: 1420.0,
                        height: 1060.0,
                    },
                    DockSide::Inside,
                ),
            ];

            for (rect, expected_side) in cases {
                let place = place_dock(rect, screen, bar, options, PANEL_GAP, SAFE_MARGIN);
                assert_eq!(place.side, expected_side, "unexpected side for {rect:?}");
                assert!(
                    place.left >= SAFE_MARGIN,
                    "toolbar clipped on left: left={}, side={:?}",
                    place.left,
                    place.side
                );
                assert!(
                    place.left + bar.width <= screen.width - SAFE_MARGIN,
                    "toolbar right edge clipped: left={} + w={} > {} (side={:?})",
                    place.left,
                    bar.width,
                    screen.width - SAFE_MARGIN,
                    place.side
                );
            }
        }
    }

    #[test]
    fn window_candidate_clipping_hit_order_and_3px_stroke_constant() {
        assert_eq!(CAPTURE_FRAME_STROKE, 3.0);
        assert_eq!(CAPTURE_OUTLINE_RGB, 0xf1824c);

        let monitor = ScreenRect {
            x: -1920,
            y: 0,
            width: 1920,
            height: 1080,
        };
        let front = clip_window_bounds(-1700, 100, -1100, 600, monitor).unwrap_or_else(|| {
            panic!("valid front window");
        });
        let back = clip_window_bounds(-1920, 0, -500, 900, monitor).unwrap_or_else(|| {
            panic!("valid back window");
        });
        assert_eq!(front, PixelRect::new(220, 100, 600, 500));
        assert_eq!(back, PixelRect::new(0, 0, 1420, 900));
        assert!(clip_window_bounds(100, 100, 500, 500, monitor).is_none());

        let candidates = [front, back];
        // 重叠区域优先命中前层窗口
        assert_eq!(
            hit_window_candidate(&candidates, PixelPoint::new(300.0, 200.0)),
            Some(front)
        );
        // 仅在后层窗口内命中后层
        assert_eq!(
            hit_window_candidate(&candidates, PixelPoint::new(50.0, 50.0)),
            Some(back)
        );
        // 窗口外返回 None
        assert_eq!(
            hit_window_candidate(&candidates, PixelPoint::new(1800.0, 1000.0)),
            None
        );
    }

    #[test]
    fn handles_size_badge_and_magnifier_stay_inside_viewport() {
        let screen = SizeF::new(1920.0, 1080.0);
        let vis = RectF {
            x: 200.0,
            y: 120.0,
            width: 500.0,
            height: 300.0,
        };
        for h in Handle::ALL {
            let (ax, ay) = h.anchor();
            let pt = PixelPoint::new(vis.x + vis.width * ax, vis.y + vis.height * ay);
            assert_eq!(hit_handle(vis, pt), Some(h));
        }
        assert_eq!(hit_handle(vis, PixelPoint::new(450.0, 270.0)), None);

        // 贴顶选区时尺寸角标自动避让不越出上界
        let top_rect = RectF {
            x: 100.0,
            y: 4.0,
            width: 300.0,
            height: 200.0,
        };
        let (bx, by) = place_size_badge(
            top_rect,
            screen,
            SizeF::new(104.0, 24.0),
            None,
            SizeF::new(560.0, 38.0),
            PANEL_GAP,
            SAFE_MARGIN,
        );
        assert!(bx >= SAFE_MARGIN && by >= SAFE_MARGIN);

        // 光标贴右下角时放大镜自动翻至左上方
        let (mx, my) = place_magnifier(
            PixelPoint::new(1910.0, 1070.0),
            screen,
            SizeF::new(118.0, 148.0),
            SAFE_MARGIN,
        );
        assert!(mx + 118.0 <= screen.width && my + 148.0 <= screen.height);
        assert!(mx < 1910.0 && my < 1070.0);
    }
}
