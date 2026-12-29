use crate::{
    card_actions::{
        CardMenuAction, CardMenuEntry, CustomGroupFilter, QuickCardAction,
        build_card_menu_for_clip, clamp_menu_position, estimate_menu_height, matches_custom_filter,
        matches_search_query,
    },
    cards::{
        self, Action, CaptureTrigger, Card, Event, Events, RenderPreviewTarget, View, tab_labels,
    },
    hover_preview_window::{self, HOVER_PREVIEW_DELAY_MS, HoverAnchorMode, HoverPreviewScheduler},
    icons::*,
    image_files,
    motion::{
        self, DURATION_BASE_MS, DURATION_FAST_MS, DURATION_INSTANT_MS, DURATION_PANEL_WIDTH_MS,
        Easing, SmoothScroller, Tween, lerp_rgba,
    },
    native::{self, Anchor},
    ocr_window, preview_window,
    settings::{SettingsTab, tr},
    settings_model::{GpuiSettings, PanelLayout, merge_visible_groups},
    settings_window, smart_actions,
    theme::*,
    timeline::{self, SNAP_RADIUS, Tier, TimelineModel},
    toast_window,
};
use chrono::{Datelike, Local, TimeZone, Timelike};
use gpui::{prelude::*, *};
use gpui_component::{
    input::{Input, InputEvent, InputState, Textarea, TextareaState},
    tooltip::Tooltip,
};
use orava_core::{ClipId, ClipSummary, Hlc, Kind, Paster};
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
    sync::{Arc, mpsc::Sender},
    time::{Duration, Instant},
};
use tokio::sync::{broadcast, mpsc::UnboundedReceiver};

pub(crate) const DEACTIVATE_GRACE_MS: u64 = 180;
const KIND_POPOVER_W: f32 = 138.;
const CARD_MENU_W: f32 = 184.;
const GROUP_MENU_W: f32 = 176.;
const GROUP_BAR_H: f32 = 26.;
const GROUP_BAR_MB_LIST: f32 = 4.;
const GROUP_BAR_MB_BOTTOM: f32 = 2.;

/// 底部横卡模式各垂直分段的像素预算（保证切入「自定义」展开分组条后总高度绝不超出 `height_for`，且时间轴与悬停阴影零裁切）。
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct BottomVerticalLayout {
    pub header_pt: f32,
    pub header_pb: f32,
    pub group_bar_h: f32,
    pub group_bar_mb: f32,
    pub strip_h: f32,
    pub timeline_h: f32,
    pub shell_pb: f32,
}

impl BottomVerticalLayout {
    #[cfg(test)]
    pub const fn total_height(self) -> f32 {
        2.0 + self.header_pt
            + SEARCH
            + self.header_pb
            + self.group_bar_h
            + self.group_bar_mb
            + self.strip_h
            + self.timeline_h
            + self.shell_pb
    }
}

pub(crate) const fn bottom_panel_vertical_budget(
    card_h: f32,
    has_group_bar: bool,
) -> BottomVerticalLayout {
    if has_group_bar {
        BottomVerticalLayout {
            header_pt: 6.0,
            header_pb: 2.0,
            group_bar_h: GROUP_BAR_H,
            group_bar_mb: GROUP_BAR_MB_BOTTOM,
            strip_h: card_h + 6.0,
            timeline_h: 30.0,
            shell_pb: 6.0,
        }
    } else {
        BottomVerticalLayout {
            header_pt: 12.0,
            header_pb: 8.0,
            group_bar_h: 0.0,
            group_bar_mb: 0.0,
            strip_h: card_h + 16.0,
            timeline_h: TIMELINE,
            shell_pb: 12.0,
        }
    }
}

/// 居中列表模式列表滚动区可用视口高度（精确扣除壳体边框、顶栏、底边距与可选自定义分组条）。
pub(crate) fn centered_list_viewport_height(shell_h: f32, has_group_bar: bool) -> f32 {
    let group_offset = if has_group_bar {
        GROUP_BAR_H + GROUP_BAR_MB_LIST
    } else {
        0.0
    };
    // shell border(2) + shell pb(12) + header pt(12) + SEARCH(48) + header pb(8) + group_offset
    (shell_h - 2.0 - 12.0 - 12.0 - SEARCH - 8.0 - group_offset).max(0.0)
}

/// 居中列表左右分栏几何布局（默认壳宽 `840px`；可用宽 `< 700px` 时自动退化为单栏防挤压）。
/// 竖向时间轴 `vertical_timeline` 紧贴放置在左侧 `list_strip` 右侧（列表与右侧实时预览区之间），
/// 气泡向左弹出不遮挡右侧预览，且不与右侧独立滚动条混淆。
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct CenteredListSplitGeometry {
    pub split_active: bool,
    pub left_w: f32,
    pub timeline_w: f32,
    pub right_w: f32,
}

impl CenteredListSplitGeometry {
    pub const fn left_group_w(self) -> f32 {
        self.left_w + self.timeline_w
    }
}

/// 纯函数：计算居中列表在当前壳宽下是否启用左右分栏、左侧列表宽度、中间竖向时间轴占位与右侧预览宽度。
pub(crate) fn compute_centered_list_split(
    shell_w: f32,
    has_timeline: bool,
) -> CenteredListSplitGeometry {
    let inner_w = (shell_w - 2.0 * (PAD + 1.0)).max(280.0);
    let timeline_w = if has_timeline {
        TIMELINE_SIDE_W + 6.0
    } else {
        0.0
    };
    if shell_w < LIST_SPLIT_MIN_WIDTH {
        return CenteredListSplitGeometry {
            split_active: false,
            left_w: (inner_w - timeline_w).max(200.0),
            timeline_w,
            right_w: 0.0,
        };
    }
    let gap = 10.0;
    let content_w = (inner_w - timeline_w - gap).max(480.0);
    let left_w = LIST_LEFT_PANE_WIDTH.min((content_w * 0.48).max(260.0));
    let right_w = (content_w - left_w).max(240.0);
    CenteredListSplitGeometry {
        split_active: true,
        left_w,
        timeline_w,
        right_w,
    }
}

/// 纯函数：判定收到新的 `Event::Cards` 时是否应把选中项与滚动条重置回第 0 位。
/// 仅当顶部第 1 条记录的 `ClipId` 或 `sort_hlc` 发生变化且用户未打开编辑/备注/菜单弹层时重置。
pub(crate) fn should_reset_to_top_on_cards_update(
    prev_top: Option<(ClipId, Hlc)>,
    next_top: Option<(ClipId, Hlc)>,
    has_blocking_overlay: bool,
) -> bool {
    next_top.is_some() && prev_top != next_top && !has_blocking_overlay
}

/// 纯函数：判定收到新的 `Event::Cards` 时，当前居中列表右栏缓存是否需要刷新（例如全文编辑后内容变更或当前记录被删除）。
/// 对于未发生正文/体积变更的记录（如普通图片卡片）返回 `false`，避免无谓重解码闪烁。
pub(crate) fn split_preview_needs_refresh_on_cards_update(
    prev_snapshot: Option<(&str, u64)>,
    next_snapshot: Option<(&str, u64)>,
) -> bool {
    match (prev_snapshot, next_snapshot) {
        (Some(prev), Some(next)) => prev != next,
        (Some(_), None) => true,
        (None, _) => false,
    }
}

/// 纯函数：校验居中列表右栏异步响应是否仍与当前选中记录、代际以及敏感预览策略严格匹配。
pub(crate) fn should_accept_split_preview_response(
    expected_clip: Option<ClipId>,
    expected_gen: u64,
    resp_clip: ClipId,
    resp_gen: u64,
    clip_sensitive: bool,
    show_sensitive_previews: bool,
) -> bool {
    expected_clip == Some(resp_clip)
        && expected_gen == resp_gen
        && (!clip_sensitive || show_sensitive_previews)
}

/// `Space` / `Shift+Space` 在面板或抽屉内可触发的快速预览动作。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SpaceShortcutAction {
    FullTextEditor,
    ImagePreview,
}

/// 纯函数：判定 `Space` / `Shift+Space` 应打开全文编辑弹层还是高清大图预览窗。
/// - 搜索框有内容时普通 `Space` 绝不拦截，保证用户输入含空格关键词（如 `"hello world"`）；
/// - `Shift+Space` 在搜索框有内容时也允许快速预览（对齐 `docs/ui-design.md` §7.2）；
/// - 任何右键/分类弹层打开时绝不穿透触发。
pub(crate) fn resolve_space_shortcut(
    search_empty: bool,
    shift: bool,
    popover_open: bool,
    kind: Kind,
) -> Option<SpaceShortcutAction> {
    if popover_open || !(search_empty || shift) {
        return None;
    }
    match kind {
        Kind::Text | Kind::Code | Kind::RichText => Some(SpaceShortcutAction::FullTextEditor),
        Kind::Image => Some(SpaceShortcutAction::ImagePreview),
        _ => None,
    }
}

/// 兼容单张本地图片文件的 `Space` / `Shift+Space` 预览判定。
pub(crate) fn resolve_space_shortcut_for_clip(
    search_empty: bool,
    shift: bool,
    popover_open: bool,
    clip: &ClipSummary,
) -> Option<SpaceShortcutAction> {
    if popover_open || !(search_empty || shift) {
        return None;
    }
    if image_files::is_image_like_clip(clip) {
        return Some(SpaceShortcutAction::ImagePreview);
    }
    resolve_space_shortcut(search_empty, shift, popover_open, clip.kind)
}

/// 兼容旧名：判定 `Space` / `Shift+Space` 是否应打开全文查看与编辑弹层。
#[cfg(test)]
pub(crate) fn should_trigger_full_text_space_shortcut(
    search_empty: bool,
    shift: bool,
    popover_open: bool,
    kind: Kind,
) -> bool {
    resolve_space_shortcut(search_empty, shift, popover_open, kind)
        == Some(SpaceShortcutAction::FullTextEditor)
}

/// 纯函数：判定窗口失焦或窗外点击时是否应自动关闭悬浮面板/抽屉（保护刚呼出瞬间、IME 组合态、窗口拖动中、截图流程中与固定抽屉绝不误关）。
pub(crate) fn should_dismiss_on_deactivate(
    elapsed_since_open_ms: Option<u64>,
    is_composing: bool,
    dragging_window: bool,
    screenshot_busy: bool,
    drawer_pinned: bool,
) -> bool {
    if is_composing || dragging_window || screenshot_busy || drawer_pinned {
        return false;
    }
    if elapsed_since_open_ms.is_some_and(|ms| ms < DEACTIVATE_GRACE_MS) {
        return false;
    }
    true
}

/// 纯函数：判定透明留白 backdrop 点击是否应关闭当前悬浮窗（固定态抽屉忽略误点）。
pub(crate) const fn should_dismiss_on_backdrop_click(view: View, drawer_pinned: bool) -> bool {
    !(matches!(view, View::Drawer) && drawer_pinned)
}

/// 纯函数：判定粘贴后是否应自动收起悬浮窗（固定态抽屉保持打开，便于连续粘贴）。
pub(crate) const fn should_dismiss_after_copy(view: View, drawer_pinned: bool) -> bool {
    !(matches!(view, View::Drawer) && drawer_pinned)
}

/// 纯函数：判定主面板/抽屉触发外跳卡片动作（提字、钉图、另存、浏览器打开）时是否应立即瞬隐收起面板。
/// 未固定的主面板与抽屉一律立刻收起不遮挡屏幕；已固定（`drawer_pinned == true`）的红松鼠抽屉保持打开。
pub(crate) const fn should_dismiss_on_external_card_action(
    view: View,
    drawer_pinned: bool,
) -> bool {
    !(matches!(view, View::Drawer) && drawer_pinned)
}

/// 纯函数：从任何悬浮视图打开设置窗口前，必须隐藏当前置顶悬浮窗口，防止遮盖设置窗。
pub(crate) const fn should_hide_floating_on_open_settings(_view: View) -> bool {
    true
}

/// 纯函数：首次就绪时决定是否自动弹出主面板。
/// 携带 `--autostart` 登录静默启动或 `--open-settings` 时不弹出主面板。
pub(crate) const fn should_show_panel_on_startup(is_autostart: bool, open_settings: bool) -> bool {
    !is_autostart && !open_settings
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct BottomToolbarGeometry {
    pub search_w: f32,
    pub tab_px: f32,
    pub tab_gap: f32,
    pub collapsed: bool,
    pub btn_size: f32,
}

/// 纯函数：底部卡片模式三栏居中工具栏在不同壳宽下的自适应尺寸（保证 3 卡窄宽与满屏宽均不重叠、不裁切）。
pub(crate) fn bottom_toolbar_geometry(
    shell_w: f32,
    compact: bool,
    en: bool,
) -> BottomToolbarGeometry {
    let inner_w = (shell_w - 2. * (PAD + 1.)).max(320.);
    let collapsed = compact || shell_w <= 924.;
    let tight = compact || shell_w <= 700.;
    let search_w = if tight {
        let min_w = if shell_w <= 580. { 104. } else { 116. };
        (inner_w * 0.22 - SEARCH * 0.5).clamp(min_w, 140.)
    } else {
        (inner_w * 0.24 - SEARCH).clamp(128., 160.)
    };
    let tab_px = if tight {
        if en { 4. } else { 5. }
    } else if en {
        6.
    } else {
        8.
    };
    let tab_gap = if tight { 1. } else { 3. };
    let btn_size = if compact || shell_w <= 600. {
        34.
    } else {
        FIELD
    };
    BottomToolbarGeometry {
        search_w,
        tab_px,
        tab_gap,
        collapsed,
        btn_size,
    }
}

/// 纯函数：计算 CenteredList 分类下拉弹层相对面板壳体左上角的锚点坐标（紧贴分类按钮正下方左对齐，并在窄宽下避免右侧溢出）。
pub(crate) fn kind_popover_anchor(
    trigger: Option<Bounds<Pixels>>,
    shell: Option<Bounds<Pixels>>,
    popover_w: f32,
    fallback_shell_w: f32,
) -> (f32, f32) {
    if let (Some(trigger), Some(shell)) = (trigger, shell) {
        let shell_w = f32::from(shell.size.width).max(fallback_shell_w);
        let max_left = (shell_w - PAD - popover_w).max(PAD);
        let left = f32::from(trigger.origin.x - shell.origin.x).clamp(PAD, max_left);
        let top = f32::from(trigger.bottom() - shell.origin.y) + 4.0;
        return (left, top);
    }
    let max_left = (fallback_shell_w - PAD - popover_w).max(PAD);
    let fallback_left = (fallback_shell_w - PAD - 128.0 - 8.0 - 116.0).clamp(PAD, max_left);
    let fallback_top = 12.0 + (SEARCH + FIELD) * 0.5 + 4.0;
    (fallback_left, fallback_top)
}

/// 悬浮面板显隐动效阶段（呼出 180ms / 收起 120ms / 静止零刷新）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum VisibilityPhase {
    Hidden,
    Entering,
    Visible,
    Exiting,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ExitDecision {
    HideImmediate,
    AlreadyExiting,
    Started(u64),
}

/// 纯 Rust 面板显隐生命周期状态机，以单调递增 `generation` 守卫退出回调，防止快速重开被过期退出隐藏。
pub(crate) struct PanelLifecycle {
    pub phase: VisibilityPhase,
    pub generation: u64,
    pub opacity: Tween,
    pub offset_y: Tween,
}

impl PanelLifecycle {
    pub fn new() -> Self {
        Self {
            phase: VisibilityPhase::Hidden,
            generation: 0,
            opacity: Tween::settled(0.0),
            offset_y: Tween::settled(0.0),
        }
    }

    pub fn begin_open(&mut self, start_offset_y: f32, now: Instant, reduce_motion: bool) -> u64 {
        let was_exiting = self.phase == VisibilityPhase::Exiting;
        let from_opacity = if was_exiting {
            self.opacity.value(now).clamp(0.60, 1.0)
        } else {
            0.60
        };
        let from_offset = if reduce_motion {
            0.0
        } else if was_exiting {
            self.offset_y.value(now).clamp(0.0, start_offset_y.max(8.0))
        } else {
            start_offset_y
        };
        let dur = if reduce_motion {
            DURATION_INSTANT_MS
        } else {
            DURATION_BASE_MS
        };
        self.generation = self.generation.wrapping_add(1);
        self.opacity = Tween::new(from_opacity, 1.0, now, dur, Easing::Standard);
        self.offset_y = if reduce_motion {
            Tween::settled(0.0)
        } else {
            Tween::new(from_offset, 0.0, now, dur, Easing::Standard)
        };
        self.phase = VisibilityPhase::Entering;
        self.generation
    }

    pub fn begin_exit(&mut self, now: Instant, reduce_motion: bool) -> ExitDecision {
        if reduce_motion || self.phase == VisibilityPhase::Hidden {
            self.hide_immediate();
            return ExitDecision::HideImmediate;
        }
        if self.phase == VisibilityPhase::Exiting {
            return ExitDecision::AlreadyExiting;
        }
        self.generation = self.generation.wrapping_add(1);
        self.opacity
            .retarget(0.0, now, DURATION_FAST_MS, Easing::Exit);
        self.offset_y
            .retarget(8.0, now, DURATION_FAST_MS, Easing::Exit);
        self.phase = VisibilityPhase::Exiting;
        ExitDecision::Started(self.generation)
    }

    pub fn hide_immediate(&mut self) -> u64 {
        self.generation = self.generation.wrapping_add(1);
        self.phase = VisibilityPhase::Hidden;
        self.opacity.snap(0.0);
        self.offset_y.snap(0.0);
        self.generation
    }

    pub fn should_finish_exit(&self, expected_gen: u64) -> bool {
        self.generation == expected_gen && self.phase == VisibilityPhase::Exiting
    }

    pub fn can_toggle_close(&self, window_visible: bool) -> bool {
        window_visible
            && !matches!(
                self.phase,
                VisibilityPhase::Hidden | VisibilityPhase::Exiting
            )
    }

    pub fn sample(&mut self, now: Instant) -> (f32, f32, bool, Option<u64>) {
        match self.phase {
            VisibilityPhase::Hidden => (0.0, 0.0, false, None),
            VisibilityPhase::Visible => (1.0, 0.0, false, None),
            VisibilityPhase::Entering => {
                let (op, a1) = self.opacity.sample(now);
                let (dy, a2) = self.offset_y.sample(now);
                if !a1 && !a2 {
                    self.phase = VisibilityPhase::Visible;
                }
                (op.clamp(0.60, 1.0), dy, a1 || a2, None)
            }
            VisibilityPhase::Exiting => {
                let (op, a1) = self.opacity.sample(now);
                let (dy, a2) = self.offset_y.sample(now);
                if !a1 && !a2 {
                    (0.0, 8.0, false, Some(self.generation))
                } else {
                    (op.clamp(0.0, 1.0), dy, true, None)
                }
            }
        }
    }
}

struct TabLens<const N: usize> {
    track_bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    item_bounds: [Rc<Cell<Option<Bounds<Pixels>>>>; N],
    x: Tween,
    w: Tween,
    initialized: bool,
    last_active: Option<usize>,
}

impl<const N: usize> TabLens<N> {
    fn new() -> Self {
        Self {
            track_bounds: Rc::new(Cell::new(None)),
            item_bounds: std::array::from_fn(|_| Rc::new(Cell::new(None))),
            x: Tween::settled(0.0),
            w: Tween::settled(0.0),
            initialized: false,
            last_active: None,
        }
    }

    fn reset(&mut self) {
        self.track_bounds.set(None);
        for slot in &self.item_bounds {
            slot.set(None);
        }
        self.initialized = false;
        self.last_active = None;
        self.x.snap(self.x.target());
        self.w.snap(self.w.target());
    }

    fn stop(&mut self) {
        self.x.snap(self.x.target());
        self.w.snap(self.w.target());
    }

    fn measure(&self, idx: usize) -> Option<(f32, f32)> {
        let track = self.track_bounds.get()?;
        let item = self.item_bounds.get(idx)?.get()?;
        let width = f32::from(item.size.width);
        if width <= 1.0 {
            return None;
        }
        let left = (f32::from(item.origin.x) - f32::from(track.origin.x)).max(0.0);
        Some((left, width))
    }

    fn sync_and_sample(
        &mut self,
        active: usize,
        now: Instant,
        reduce_motion: bool,
    ) -> (Option<(f32, f32)>, bool) {
        let Some((target_x, target_w)) = self.measure(active) else {
            self.last_active = Some(active);
            return (None, false);
        };
        let dur = if reduce_motion { 0.0 } else { DURATION_BASE_MS };
        if !self.initialized {
            self.initialized = true;
            if let Some(prev) = self.last_active
                && prev != active
                && let Some((prev_x, prev_w)) = self.measure(prev)
            {
                self.x.snap(prev_x);
                self.w.snap(prev_w);
                self.last_active = Some(active);
                self.x.retarget(target_x, now, dur, Easing::Standard);
                self.w.retarget(target_w, now, dur, Easing::Standard);
            } else {
                self.x.snap(target_x);
                self.w.snap(target_w);
                self.last_active = Some(active);
                return (Some((target_x, target_w)), false);
            }
        } else if self.last_active != Some(active) {
            self.last_active = Some(active);
            self.x.retarget(target_x, now, dur, Easing::Standard);
            self.w.retarget(target_w, now, dur, Easing::Standard);
        } else if (self.x.target() - target_x).abs() > 0.5
            || (self.w.target() - target_w).abs() > 0.5
        {
            if self.x.is_active(now) || self.w.is_active(now) {
                self.x.retarget(target_x, now, dur, Easing::Standard);
                self.w.retarget(target_w, now, dur, Easing::Standard);
            } else {
                self.x.snap(target_x);
                self.w.snap(target_w);
            }
        }
        let (x, ax) = self.x.sample(now);
        let (w, aw) = self.w.sample(now);
        (Some((x, w)), ax || aw)
    }
}

fn lerp_shadow(a: BoxShadow, b: BoxShadow, t: f32) -> BoxShadow {
    let t = t.clamp(0.0, 1.0);
    let ca: Rgba = a.color.into();
    let cb: Rgba = b.color.into();
    BoxShadow {
        color: lerp_rgba(ca, cb, t).into(),
        offset: point(
            px(f32::from(a.offset.x) + (f32::from(b.offset.x) - f32::from(a.offset.x)) * t),
            px(f32::from(a.offset.y) + (f32::from(b.offset.y) - f32::from(a.offset.y)) * t),
        ),
        blur_radius: px(
            f32::from(a.blur_radius) + (f32::from(b.blur_radius) - f32::from(a.blur_radius)) * t
        ),
        spread_radius: px(f32::from(a.spread_radius)
            + (f32::from(b.spread_radius) - f32::from(a.spread_radius)) * t),
        inset: a.inset,
    }
}

#[derive(Clone, Copy)]
struct FrameMotion {
    now: Instant,
    reduce_motion: bool,
}

struct CardContextMenu {
    clip_id: orava_core::ClipId,
    pos: Point<Pixels>,
}

struct GroupContextMenu {
    group: String,
    pos: Point<Pixels>,
}

struct TextEditorOverlay {
    #[allow(dead_code)]
    clip_id: orava_core::ClipId,
    textarea: Entity<TextareaState>,
}

struct MetaEditorOverlay {
    clip_id: orava_core::ClipId,
    title_input: Entity<InputState>,
    board_input: Entity<InputState>,
    keep_pinned: bool,
}

enum GroupPromptKind {
    Create,
    Rename { from: String },
}

struct GroupPromptOverlay {
    kind: GroupPromptKind,
    input: Entity<InputState>,
}

pub struct Panel {
    input: Entity<InputState>,
    actions: Sender<Action>,
    events: Events,
    bus: broadcast::Sender<Event>,
    settings: GpuiSettings,
    paster: Arc<orava_platform::SystemPaster>,
    cards: Vec<Card>,
    requested: std::collections::HashSet<orava_core::ClipId>,
    seeking: bool,
    timeline_hover: bool,
    kind_menu_open: bool,
    kind_trigger_bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    shell_bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    opened_at: Option<Instant>,
    toast: Option<(u64, SharedString, bool)>,
    toast_seq: u64,
    tab: usize,
    dock_tab: usize,
    custom_group_filter: CustomGroupFilter,
    color_cycle: std::collections::HashMap<orava_core::ClipId, smart_actions::ColorFormat>,
    card_menu: Option<CardContextMenu>,
    group_menu: Option<GroupContextMenu>,
    text_editor: Option<TextEditorOverlay>,
    meta_editor: Option<MetaEditorOverlay>,
    group_prompt: Option<GroupPromptOverlay>,
    panel_tab_lens: TabLens<7>,
    dock_tab_lens: TabLens<3>,
    last_tab_px: f32,
    hovered_clip: Option<orava_core::ClipId>,
    card_hover_tweens: std::collections::HashMap<orava_core::ClipId, Tween>,
    hover_preview: HoverPreviewScheduler,
    card_bounds: Rc<RefCell<std::collections::HashMap<ClipId, Bounds<Pixels>>>>,
    split_preview_clip_id: Option<ClipId>,
    split_preview_gen: u64,
    split_preview_image: Option<(ClipId, Arc<RenderImage>, u32, u32)>,
    split_preview_text: Option<(ClipId, String)>,
    split_preview_scroll: ScrollHandle,
    selected: usize,
    scroll: ScrollHandle,
    group_bar_scroll: ScrollHandle,
    smooth_scroll: SmoothScroller,
    drag: Option<(Pixels, Pixels)>,
    moved: bool,
    dark: bool,
    paused: bool,
    drawer_pinned: bool,
    view: View,
    anchor: Anchor,
    ready: bool,
    failed: bool,
    width: f32,
    width_tween: Tween,
    lifecycle: PanelLifecycle,
    images: [Arc<Image>; 3],
    focus: FocusHandle,
}

fn icon(data: &'static [u8], size: f32) -> Svg {
    svg().data(data).size(px(size)).flex_none()
}

fn row() -> Div {
    div().flex().items_center()
}

fn col() -> Div {
    div().flex().flex_col()
}

fn icon_button(
    id: impl Into<ElementId>,
    data: &'static [u8],
    size: f32,
    glyph_size: f32,
    active: bool,
    danger: bool,
    p: Palette,
) -> Stateful<Div> {
    let base_color = if active { p.brand } else { p.muted };
    let hover_color = if danger { p.danger } else { p.brand };
    row()
        .id(id)
        .flex_none()
        .size(px(size))
        .justify_center()
        .rounded_full()
        .cursor_pointer()
        .text_color(base_color)
        .when(size > ACTION, |v| {
            v.bg(p.card)
                .border_1()
                .border_color(if active { p.brand } else { p.line })
                .shadow(vec![p.shadow()])
        })
        .hover(move |v| {
            v.bg(if size > ACTION { p.hover } else { p.track })
                .text_color(hover_color)
        })
        .active(move |v| v.bg(p.pressed).mt(px(0.5)).opacity(0.92))
        .child(icon(data, glyph_size).text_color(base_color))
}

impl Panel {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        actions: Sender<Action>,
        events: Events,
        mut inbox: UnboundedReceiver<Event>,
        bus: broadcast::Sender<Event>,
        initial_settings: GpuiSettings,
        paster: orava_platform::SystemPaster,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let dark = settings_window::resolve_dark(initial_settings.theme);
        let paster = Arc::new(paster);
        if let Err(err) = native::register(
            window,
            events.clone(),
            &initial_settings,
            dark,
            paster.clone(),
        ) {
            eprintln!("Windows integration: {err}");
        }
        sync_component_theme(dark, Some(window), cx);
        let en = initial_settings.is_english();
        let input = cx.new(|cx| {
            InputState::new(window, cx).placeholder(tr(en, "搜索剪贴历史", "Search clipboard"))
        });
        // 输入框的 Delete 绑定早于普通按键捕获，面板快捷键必须先于组件动作分派。
        let weak = cx.weak_entity();
        let panel_window_id = window.window_handle().window_id();
        cx.intercept_keystrokes(move |event, w, cx| {
            if w.window_handle().window_id() != panel_window_id {
                return;
            }
            if let Some(panel) = weak.upgrade() {
                panel.update(cx, |this, cx| this.key(event, w, cx));
            }
        })
        .detach();
        cx.subscribe(&input, |this, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                this.reset(cx)
            }
        })
        .detach();
        cx.observe_window_activation(window, |this, w, cx| {
            if w.is_window_active() {
                this.focus(w, cx)
            } else if native::visible(w) && this.lifecycle.phase != VisibilityPhase::Exiting {
                let elapsed = this.opened_at.map(|t| t.elapsed().as_millis() as u64);
                let composing = this.is_any_input_composing(cx);
                if should_dismiss_on_deactivate(
                    elapsed,
                    composing,
                    native::is_dragging_window(),
                    crate::screenshot::is_busy(),
                    this.is_drawer_pinned(),
                ) {
                    this.dismiss_window(w, cx);
                }
            }
        })
        .detach();
        cx.spawn_in(window, async move |weak, cx| {
            while let Some(event) = inbox.recv().await {
                if weak
                    .update_in(cx, |this, w, cx| this.event(event, w, cx))
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();
        let paused = initial_settings.paused;
        Self {
            actions,
            events,
            bus,
            settings: initial_settings,
            input,
            paster,
            cards: vec![],
            requested: Default::default(),
            seeking: false,
            timeline_hover: false,
            kind_menu_open: false,
            kind_trigger_bounds: Rc::new(Cell::new(None)),
            shell_bounds: Rc::new(Cell::new(None)),
            opened_at: None,
            toast: None,
            toast_seq: 0,
            tab: 0,
            dock_tab: 0,
            custom_group_filter: CustomGroupFilter::All,
            color_cycle: Default::default(),
            card_menu: None,
            group_menu: None,
            text_editor: None,
            meta_editor: None,
            group_prompt: None,
            panel_tab_lens: TabLens::new(),
            dock_tab_lens: TabLens::new(),
            last_tab_px: 0.0,
            hovered_clip: None,
            card_hover_tweens: Default::default(),
            hover_preview: HoverPreviewScheduler::new(),
            card_bounds: Rc::new(RefCell::new(std::collections::HashMap::new())),
            split_preview_clip_id: None,
            split_preview_gen: 0,
            split_preview_image: None,
            split_preview_text: None,
            split_preview_scroll: ScrollHandle::new(),
            selected: 0,
            scroll: ScrollHandle::new(),
            group_bar_scroll: ScrollHandle::new(),
            smooth_scroll: SmoothScroller::new(),
            drag: None,
            moved: false,
            dark,
            paused,
            drawer_pinned: false,
            view: View::Panel,
            anchor: Anchor::new(View::Panel),
            ready: false,
            failed: false,
            width: 0.,
            width_tween: Tween::settled(0.0),
            lifecycle: PanelLifecycle::new(),
            images: [cards::MASCOT, cards::EMPTY, cards::MISS].map(|b| cards::png(b.to_vec())),
            focus: cx.focus_handle(),
        }
    }

    fn is_drawer_pinned(&self) -> bool {
        self.view == View::Drawer && self.drawer_pinned
    }

    fn is_custom_tab(&self) -> bool {
        (self.view == View::Panel && self.tab == 6)
            || (self.view == View::Drawer && self.dock_tab == 2)
    }

    fn group_bar_offset(&self) -> f32 {
        if self.is_custom_tab() {
            GROUP_BAR_H + GROUP_BAR_MB_LIST
        } else {
            0.0
        }
    }

    fn reconcile_custom_group_filter(&mut self) {
        if let CustomGroupFilter::Group(ref name) = self.custom_group_filter
            && !self.visible_groups().iter().any(|g| g == name)
        {
            self.custom_group_filter = CustomGroupFilter::All;
        }
    }

    fn close_popovers(&mut self) {
        self.kind_menu_open = false;
        self.card_menu = None;
        self.group_menu = None;
    }

    fn close_all_overlays(&mut self) {
        self.close_popovers();
        self.text_editor = None;
        self.meta_editor = None;
        self.group_prompt = None;
    }

    fn has_blocking_overlay(&self) -> bool {
        self.kind_menu_open
            || self.card_menu.is_some()
            || self.group_menu.is_some()
            || self.text_editor.is_some()
            || self.meta_editor.is_some()
            || self.group_prompt.is_some()
    }

    fn cancel_hover_preview(&mut self, cx: &mut App) {
        self.hover_preview.cancel();
        hover_preview_window::dismiss(cx);
    }

    fn clear_split_preview(&mut self, w: &mut Window) {
        self.split_preview_gen = self.split_preview_gen.wrapping_add(1);
        if let Some((_, old_img, _, _)) = self.split_preview_image.take() {
            let _ = w.drop_image(old_img);
        }
        self.split_preview_clip_id = None;
        self.split_preview_text = None;
        self.split_preview_scroll.set_offset(Point::default());
    }

    fn is_any_input_composing(&self, cx: &App) -> bool {
        if self.view == View::Panel && self.input.read(cx).is_composing() {
            return true;
        }
        if let Some(ref ed) = self.text_editor
            && ed.textarea.read(cx).is_composing()
        {
            return true;
        }
        if let Some(ref meta) = self.meta_editor
            && (meta.title_input.read(cx).is_composing()
                || meta.board_input.read(cx).is_composing())
        {
            return true;
        }
        if let Some(ref gp) = self.group_prompt
            && gp.input.read(cx).is_composing()
        {
            return true;
        }
        false
    }

    fn visible_groups(&self) -> Vec<String> {
        merge_visible_groups(
            &self.settings.custom_groups,
            self.cards.iter().filter_map(|c| c.clip.board.as_deref()),
        )
    }

    fn stop_idle_animations(&mut self) {
        self.width_tween.snap(self.width);
        self.smooth_scroll.snap(if self.is_list() {
            f32::from(self.scroll.offset().y)
        } else {
            f32::from(self.scroll.offset().x)
        });
        self.panel_tab_lens.stop();
        self.dock_tab_lens.stop();
        self.hovered_clip = None;
        self.card_hover_tweens.clear();
    }

    /// 0ms 立即隐藏（用于粘贴、打开设置窗、启动截图或开启减少动态效果时，绝不留残影）。
    fn dismiss_window_immediate(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        self.cancel_hover_preview(cx);
        self.clear_split_preview(w);
        self.lifecycle.hide_immediate();
        self.stop_idle_animations();
        self.close_all_overlays();
        self.drawer_pinned = false;
        self.opened_at = None;
        self.drag = None;
        self.seeking = false;
        native::set_outside_click_watch(false);
        native::hide(w);
        native::set_drawer_open(false);
        cx.notify();
    }

    fn finish_exit(&mut self, expected_gen: u64, w: &mut Window, cx: &mut Context<Self>) {
        if !self.lifecycle.should_finish_exit(expected_gen) {
            return;
        }
        self.cancel_hover_preview(cx);
        self.clear_split_preview(w);
        self.lifecycle.phase = VisibilityPhase::Hidden;
        self.stop_idle_animations();
        native::set_outside_click_watch(false);
        native::hide(w);
        native::set_drawer_open(false);
        cx.notify();
    }

    /// 常规交互收起：播 120ms `ease_exit` 退出动画后隐藏；减少动态或已隐藏时直接 0ms 收起。
    fn dismiss_window(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        self.cancel_hover_preview(cx);
        if !native::visible(w) {
            self.dismiss_window_immediate(w, cx);
            return;
        }
        let reduce = motion::should_reduce_motion(cx);
        match self.lifecycle.begin_exit(Instant::now(), reduce) {
            ExitDecision::HideImmediate => {
                self.dismiss_window_immediate(w, cx);
            }
            ExitDecision::AlreadyExiting => {}
            ExitDecision::Started(exit_gen) => {
                self.close_all_overlays();
                self.drawer_pinned = false;
                self.opened_at = None;
                self.drag = None;
                self.seeking = false;
                self.hovered_clip = None;
                native::set_outside_click_watch(false);
                cx.notify();
                // 兜底定时器：防止失焦时桌面合成器跳过帧回调导致窗口滞留，受 `lifecycle.generation` 严格守卫。
                cx.spawn_in(w, async move |weak, cx| {
                    cx.background_executor()
                        .timer(std::time::Duration::from_millis(
                            (DURATION_FAST_MS as u64) + 40,
                        ))
                        .await;
                    let _ = weak.update_in(cx, |this, w, cx| {
                        this.finish_exit(exit_gen, w, cx);
                    });
                })
                .detach();
            }
        }
    }

    fn dismiss_for_external_card_action(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if should_dismiss_on_external_card_action(self.view, self.drawer_pinned) {
            self.dismiss_window_immediate(w, cx);
        }
    }

    fn open_settings_window(&mut self, tab: SettingsTab, w: &mut Window, cx: &mut Context<Self>) {
        if should_hide_floating_on_open_settings(self.view) {
            self.dismiss_window_immediate(w, cx);
        }
        settings_window::open_or_focus(
            self.actions.clone(),
            self.bus.clone(),
            self.settings.clone(),
            tab,
            cx,
        );
    }

    fn show_toast(&mut self, msg: impl Into<SharedString>, w: &mut Window, cx: &mut Context<Self>) {
        self.show_toast_styled(msg, false, w, cx);
    }

    fn show_toast_styled(
        &mut self,
        msg: impl Into<SharedString>,
        is_error: bool,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let msg: SharedString = msg.into();
        if !native::visible(w) {
            toast_window::show_global_toast(msg, is_error, self.dark, cx);
            return;
        }
        self.toast_seq = self.toast_seq.wrapping_add(1);
        let seq = self.toast_seq;
        self.toast = Some((seq, msg, is_error));
        cx.notify();
        cx.spawn_in(w, async move |weak, cx| {
            cx.background_executor()
                .timer(std::time::Duration::from_millis(2600))
                .await;
            let _ = weak.update_in(cx, |this, _, cx| {
                if this.toast.as_ref().is_some_and(|(id, _, _)| *id == seq) {
                    this.toast = None;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn focus(&self, w: &mut Window, cx: &mut Context<Self>) {
        if self.view == View::Panel {
            self.input.update(cx, |input, cx| input.focus(w, cx));
        } else {
            self.focus.focus(w, cx);
        }
    }

    fn launch_screenshot(&mut self, trigger: CaptureTrigger, cx: &mut Context<Self>) {
        if crate::screenshot::is_busy() {
            return;
        }
        self.cancel_hover_preview(cx);
        if trigger != CaptureTrigger::GlobalHotkey {
            self.lifecycle.hide_immediate();
            self.stop_idle_animations();
            self.kind_menu_open = false;
            self.drawer_pinned = false;
            self.opened_at = None;
            self.drag = None;
            self.seeking = false;
            native::set_drawer_open(false);
        }
        crate::screenshot::start_capture(
            self.actions.clone(),
            self.events.clone(),
            self.settings.clone(),
            trigger,
            self.view,
            cx,
        );
    }

    fn launch_color_picker(&mut self, trigger: CaptureTrigger, cx: &mut Context<Self>) {
        if crate::screenshot::is_busy() {
            return;
        }
        self.cancel_hover_preview(cx);
        if trigger != CaptureTrigger::GlobalHotkey {
            self.lifecycle.hide_immediate();
            self.stop_idle_animations();
            self.kind_menu_open = false;
            self.drawer_pinned = false;
            self.opened_at = None;
            self.drag = None;
            self.seeking = false;
            native::set_drawer_open(false);
        }
        crate::screenshot::start_color_picker(
            self.actions.clone(),
            self.events.clone(),
            self.settings.clone(),
            trigger,
            self.view,
            cx,
        );
    }

    fn is_list(&self) -> bool {
        self.settings.panel_layout == PanelLayout::CenteredList
    }

    fn en(&self) -> bool {
        self.settings.is_english()
    }

    fn event(&mut self, event: Event, w: &mut Window, cx: &mut Context<Self>) {
        match event {
            Event::RestoreWindows { panel, settings } => {
                native::refresh_dock();
                if crate::screenshot::is_busy() {
                    return;
                }
                if panel {
                    self.open(View::Panel, w, cx);
                }
                if let Some(sh) = settings
                    && settings_window::current_hwnd() == Some(sh)
                {
                    native::show_hwnd(sh);
                }
            }
            Event::SystemThemeChanged => {
                cx.spawn_in(w, async move |weak, cx| {
                    cx.background_executor()
                        .spawn(async {
                            native::refresh_system_theme();
                            native::refresh_reduced_motion();
                        })
                        .await;
                    let _ = weak.update_in(cx, |this, w, cx| {
                        this.set_dark(settings_window::resolve_dark(this.settings.theme), w, cx);
                        cx.refresh_windows();
                    });
                })
                .detach();
            }
            Event::DockHidden => self.change_dock(false),
            Event::DismissOutside => {
                if native::visible(w) && self.lifecycle.phase != VisibilityPhase::Exiting {
                    let elapsed = self.opened_at.map(|t| t.elapsed().as_millis() as u64);
                    let composing = self.is_any_input_composing(cx);
                    if should_dismiss_on_deactivate(
                        elapsed,
                        composing,
                        native::is_dragging_window(),
                        crate::screenshot::is_busy(),
                        self.is_drawer_pinned(),
                    ) {
                        self.dismiss_window(w, cx);
                    }
                }
            }
            Event::DismissPanelImmediate => {
                if native::visible(w) {
                    self.dismiss_for_external_card_action(w, cx);
                }
            }
            Event::Toggle | Event::Show(_) if crate::screenshot::is_busy() => return,
            Event::Toggle
                if self.view == View::Panel
                    && self.lifecycle.can_toggle_close(native::visible(w)) =>
            {
                self.dismiss_window(w, cx);
            }
            Event::Toggle => self.open(View::Panel, w, cx),
            Event::Show(view) => self.open(view, w, cx),
            Event::ScreenshotHotkey => {
                self.launch_screenshot(CaptureTrigger::GlobalHotkey, cx);
            }
            Event::ColorPickerHotkey => {
                self.launch_color_picker(CaptureTrigger::GlobalHotkey, cx);
            }
            Event::StartScreenshot { trigger } => {
                self.launch_screenshot(trigger, cx);
            }
            Event::StartColorPicker { trigger } => {
                self.launch_color_picker(trigger, cx);
            }
            Event::ScreenshotCopied => {
                let msg = tr(self.en(), "已复制截图", "Screenshot copied");
                self.show_toast(msg, w, cx);
            }
            Event::ColorPicked(color) => {
                let msg = if self.en() {
                    format!("Picked {color}")
                } else {
                    format!("已取色 {color}")
                };
                self.show_toast(msg, w, cx);
            }
            Event::SettingsLoaded(s) | Event::SettingsSaved(Ok(s)) => {
                let dark = settings_window::resolve_dark(s.theme);
                let layout_changed = self.settings.panel_layout != s.panel_layout
                    || self.settings.density != s.density;
                let lang_changed = self.settings.is_english() != s.is_english();
                if self.settings.show_sensitive_previews != s.show_sensitive_previews {
                    self.cancel_hover_preview(cx);
                    self.clear_split_preview(w);
                    self.requested.clear();
                    for card in &mut self.cards {
                        card.preview = None;
                        card.image_unavailable = false;
                    }
                }
                self.paused = s.paused;
                self.settings = s;
                self.reconcile_custom_group_filter();
                self.set_dark(dark, w, cx);
                if lang_changed {
                    gpui_component::set_locale(if self.en() { "en" } else { "zh-CN" });
                    let placeholder = tr(self.en(), "搜索剪贴历史", "Search clipboard");
                    self.input
                        .update(cx, |inp, cx| inp.set_placeholder(placeholder, w, cx));
                    self.panel_tab_lens.reset();
                    self.dock_tab_lens.reset();
                }
                if layout_changed {
                    self.cancel_hover_preview(cx);
                    self.clear_split_preview(w);
                    self.kind_menu_open = false;
                    self.scroll.set_offset(Point::default());
                    self.smooth_scroll.snap(0.0);
                    self.panel_tab_lens.reset();
                    if self.view == View::Panel && self.ready {
                        self.width = self
                            .anchor
                            .limit(self.metrics().panel(self.filtered(cx).len()));
                        self.width_tween.snap(self.width);
                        self.anchor.fit(
                            w,
                            self.view,
                            self.settings.panel_layout,
                            self.settings.density,
                            self.width,
                            false,
                        );
                    }
                }
            }
            Event::Preview(id, image, dims, file_size) => {
                if self.requested.contains(&id)
                    && let Some(c) = self.cards.iter_mut().find(|c| c.clip.id == id)
                {
                    let sensitive_hidden =
                        c.clip.sensitive && !self.settings.show_sensitive_previews;
                    c.preview = image;
                    if dims.is_some() {
                        c.dims = dims;
                    }
                    if file_size.is_some() {
                        c.file_size = file_size;
                    }
                    if c.preview.is_some() {
                        c.image_unavailable = false;
                    } else if !sensitive_hidden && image_files::is_single_image_file(&c.clip) {
                        c.image_unavailable = true;
                        c.dims = None;
                        c.file_size = None;
                    }
                }
            }
            Event::SplitTextLoaded {
                id,
                generation,
                text,
            } => {
                let sensitive = self
                    .cards
                    .iter()
                    .find(|c| c.clip.id == id)
                    .is_some_and(|c| c.clip.sensitive);
                if should_accept_split_preview_response(
                    self.split_preview_clip_id,
                    self.split_preview_gen,
                    id,
                    generation,
                    sensitive,
                    self.settings.show_sensitive_previews,
                ) {
                    self.split_preview_text = Some((id, text));
                }
            }
            Event::ClipRenderImageFailed { id, target } => {
                if let Some(card) = self.cards.iter_mut().find(|c| c.clip.id == id)
                    && (!card.clip.sensitive || self.settings.show_sensitive_previews)
                    && image_files::is_single_image_file(&card.clip)
                {
                    card.image_unavailable = true;
                    card.preview = None;
                    card.dims = None;
                    card.file_size = None;
                }
                if let RenderPreviewTarget::SplitPane(resp_gen) = target
                    && self.split_preview_clip_id == Some(id)
                    && self.split_preview_gen == resp_gen
                    && let Some((_, old, _, _)) = self.split_preview_image.take()
                {
                    let _ = w.drop_image(old);
                }
            }
            Event::ClipRenderImageLoaded {
                id,
                target,
                png,
                width,
                height,
                file_size,
                title,
            } => {
                let card_sensitive = self
                    .cards
                    .iter()
                    .find(|c| c.clip.id == id)
                    .is_some_and(|c| c.clip.sensitive);
                if card_sensitive && !self.settings.show_sensitive_previews {
                    return;
                }
                if let Some(card) = self.cards.iter_mut().find(|c| c.clip.id == id) {
                    card.dims = Some((width, height));
                    if file_size.is_some() {
                        card.file_size = file_size;
                    }
                    card.image_unavailable = false;
                }
                match target {
                    RenderPreviewTarget::SplitPane(resp_gen) => {
                        if should_accept_split_preview_response(
                            self.split_preview_clip_id,
                            self.split_preview_gen,
                            id,
                            resp_gen,
                            card_sensitive,
                            self.settings.show_sensitive_previews,
                        ) && self.view == View::Panel
                            && self.is_list()
                            && native::visible(w)
                        {
                            let req_gen = self.split_preview_gen;
                            let bg = cx.background_executor().clone();
                            cx.spawn_in(w, async move |weak, cx| {
                                let decoded = bg
                                    .spawn(async move {
                                        hover_preview_window::decode_png_render_image(&png)
                                    })
                                    .await;
                                let Some(render_img) = decoded else {
                                    return;
                                };
                                let _ = weak.update_in(cx, |this, w, cx| {
                                    let sensitive_now = this
                                        .cards
                                        .iter()
                                        .find(|c| c.clip.id == id)
                                        .is_some_and(|c| c.clip.sensitive);
                                    if should_accept_split_preview_response(
                                        this.split_preview_clip_id,
                                        this.split_preview_gen,
                                        id,
                                        req_gen,
                                        sensitive_now,
                                        this.settings.show_sensitive_previews,
                                    ) && this.view == View::Panel
                                        && this.is_list()
                                        && native::visible(w)
                                    {
                                        if let Some((_, old, _, _)) =
                                            this.split_preview_image.take()
                                        {
                                            let _ = w.drop_image(old);
                                        }
                                        this.split_preview_image =
                                            Some((id, render_img, width, height));
                                        cx.notify();
                                    }
                                });
                            })
                            .detach();
                        }
                    }
                    RenderPreviewTarget::HoverBubble(hover_gen) => {
                        let allowed_view = self.view == View::Drawer
                            || (self.view == View::Panel && !self.is_list());
                        if !allowed_view
                            || !native::visible(w)
                            || self.has_blocking_overlay()
                            || self.drag.is_some()
                            || self.seeking
                            || !self.hover_preview.should_fire(hover_gen, id)
                        {
                            return;
                        }
                        let Some(card) = self.cards.iter().find(|c| c.clip.id == id) else {
                            return;
                        };
                        if card.clip.sensitive && !self.settings.show_sensitive_previews {
                            return;
                        }
                        let Some(panel_phys) = native::window_physical_rect(w) else {
                            return;
                        };
                        let Some(bounds) = self.card_bounds.borrow().get(&id).copied() else {
                            return;
                        };
                        let scale = w.scale_factor().clamp(1.0, 4.0);
                        let card_phys = orava_platform::screenshot::ScreenRect {
                            x:
                                panel_phys.x.saturating_add(
                                    (f32::from(bounds.origin.x) * scale).round() as i32,
                                ),
                            y:
                                panel_phys.y.saturating_add(
                                    (f32::from(bounds.origin.y) * scale).round() as i32,
                                ),
                            width: (f32::from(bounds.size.width) * scale).round().max(1.0) as u32,
                            height: (f32::from(bounds.size.height) * scale).round().max(1.0) as u32,
                        };
                        let display_bytes =
                            file_size.or(card.file_size).unwrap_or(card.clip.total_size);
                        let meta_line =
                            format!("{width} × {height} · {}", format_bytes(display_bytes));
                        let sub_line = title
                            .filter(|t| !t.trim().is_empty())
                            .or_else(|| {
                                card.clip.source_app.as_deref().map(|a| {
                                    a.rsplit(['/', '\\'])
                                        .next()
                                        .unwrap_or(a)
                                        .trim_end_matches(".exe")
                                        .to_owned()
                                })
                            })
                            .filter(|s| !s.is_empty())
                            .map(SharedString::from);
                        let mode = if self.view == View::Drawer {
                            HoverAnchorMode::BesideDrawer
                        } else {
                            HoverAnchorMode::AboveCard
                        };
                        hover_preview_window::show_or_update(
                            png, width, height, meta_line, sub_line, card_phys, panel_phys, mode,
                            self.dark, cx,
                        );
                    }
                }
            }
            Event::Cards(mut cards) => {
                let prev_top = self.cards.first().map(|c| (c.clip.id, c.clip.sort_hlc));
                let prev_split_snapshot = self.split_preview_clip_id.and_then(|cid| {
                    self.cards
                        .iter()
                        .find(|c| c.clip.id == cid)
                        .map(|c| (c.clip.preview_text.clone(), c.clip.total_size))
                });
                let mut cached: std::collections::HashMap<_, _> = self
                    .cards
                    .drain(..)
                    .map(|c| {
                        (
                            c.clip.id,
                            (c.preview, c.dims, c.file_size, c.image_unavailable),
                        )
                    })
                    .collect();
                for card in &mut cards {
                    if let Some((preview, dims, file_size, image_unavailable)) =
                        cached.remove(&card.clip.id)
                    {
                        card.preview = preview;
                        card.dims = dims;
                        card.file_size = file_size;
                        card.image_unavailable = image_unavailable;
                    }
                }
                self.cards = cards;
                if let Some(cid) = self.split_preview_clip_id {
                    let next_split_snapshot = self
                        .cards
                        .iter()
                        .find(|c| c.clip.id == cid)
                        .map(|c| (c.clip.preview_text.as_str(), c.clip.total_size));
                    let prev_ref = prev_split_snapshot
                        .as_ref()
                        .map(|(txt, sz)| (txt.as_str(), *sz));
                    if split_preview_needs_refresh_on_cards_update(prev_ref, next_split_snapshot) {
                        self.clear_split_preview(w);
                    }
                }
                self.reconcile_custom_group_filter();
                self.failed = false;
                let next_top = self.cards.first().map(|c| (c.clip.id, c.clip.sort_hlc));
                if should_reset_to_top_on_cards_update(
                    prev_top,
                    next_top,
                    self.has_blocking_overlay(),
                ) {
                    self.cancel_hover_preview(cx);
                    self.selected = 0;
                    self.scroll.set_offset(Point::default());
                    self.smooth_scroll.snap(0.0);
                    self.split_preview_scroll.set_offset(Point::default());
                }
                if let Some(hovered) = self.hovered_clip
                    && !self.cards.iter().any(|c| c.clip.id == hovered)
                {
                    self.hovered_clip = None;
                    self.cancel_hover_preview(cx);
                }
                if !self.card_hover_tweens.is_empty()
                    || !self.color_cycle.is_empty()
                    || !self.card_bounds.borrow().is_empty()
                {
                    let live: std::collections::HashSet<_> =
                        self.cards.iter().map(|c| c.clip.id).collect();
                    self.card_hover_tweens.retain(|id, _| live.contains(id));
                    self.color_cycle.retain(|id, _| live.contains(id));
                    self.card_bounds
                        .borrow_mut()
                        .retain(|id, _| live.contains(id));
                }
                if !self.ready {
                    self.ready = true;
                    let is_autostart = crate::has_autostart_arg(std::env::args());
                    let open_settings = std::env::args().any(|a| a == "--open-settings");
                    if open_settings {
                        let tab = std::env::args()
                            .find_map(|a| {
                                a.strip_prefix("--settings-tab=")
                                    .and_then(SettingsTab::from_arg)
                            })
                            .unwrap_or(SettingsTab::General);
                        self.open_settings_window(tab, w, cx);
                    } else if should_show_panel_on_startup(is_autostart, open_settings) {
                        self.open(View::Panel, w, cx);
                    }
                }
            }
            Event::QuitForUpdate => {
                self.cancel_hover_preview(cx);
                self.clear_split_preview(w);
                native::quit(w);
                cx.quit();
                return;
            }
            Event::SettingsSaved(Err(_)) => {
                let _ = native::update_panel_hotkey(&self.settings.shortcut);
                let _ =
                    native::update_screenshot_hotkey(self.settings.screenshot_shortcut.as_deref());
                let _ = native::update_color_picker_hotkey(
                    self.settings.color_picker_shortcut.as_deref(),
                );
                native::set_dock_enabled(self.settings.edge_dock_enabled);
                native::set_dock_style(self.settings.edge_dock_style);
                native::set_dock_edge(self.settings.edge_dock_edge);
                native::set_dock_size(self.settings.edge_dock_size.into());
                native::set_dock_hide_fullscreen(self.settings.edge_dock_hide_fullscreen);
                self.show_toast(
                    tr(self.en(), "保存设置失败", "Settings could not be saved"),
                    w,
                    cx,
                );
            }
            Event::Failed => {
                self.failed = true;
                if !self.ready {
                    self.ready = true;
                    let is_autostart = crate::has_autostart_arg(std::env::args());
                    if should_show_panel_on_startup(is_autostart, false) {
                        self.open(View::Panel, w, cx);
                    }
                }
            }
            Event::Copied => {
                if should_dismiss_after_copy(self.view, self.drawer_pinned) {
                    self.dismiss_window_immediate(w, cx);
                } else {
                    self.show_toast(tr(self.en(), "已粘贴", "Pasted"), w, cx);
                }
                let target = self.paster.clone();
                cx.background_spawn(async move {
                    if target.paste_into_target().is_err() {
                        eprintln!("Paste unavailable, copied to clipboard");
                    }
                })
                .detach();
            }
            Event::CopiedOnly => {
                let msg = tr(self.en(), "已复制", "Copied");
                self.show_toast(msg, w, cx);
            }
            Event::Toast { message, is_error } => {
                self.show_toast_styled(message, is_error, w, cx);
            }
            Event::OcrReady { text } => {
                self.cancel_hover_preview(cx);
                ocr_window::open_or_update(self.actions.clone(), text, self.dark, self.en(), cx);
            }
            Event::ClipTextLoaded { id, text } => {
                self.open_text_editor(id, text, w, cx);
            }
            Event::ClipImageLoaded {
                id,
                png,
                width,
                height,
                title,
            } => {
                self.cancel_hover_preview(cx);
                preview_window::open_or_update(
                    self.actions.clone(),
                    self.events.clone(),
                    id,
                    png,
                    width,
                    height,
                    title,
                    self.dark,
                    self.en(),
                    cx,
                );
            }
            Event::PinImageReady { png, .. } => {
                self.cancel_hover_preview(cx);
                let en = self.en();
                let dark = self.dark;
                let actions = self.actions.clone();
                match crate::screenshot_pin::prepare_pin(png) {
                    Ok(prepared) => {
                        let (cx_pos, cy_pos) = native::cursor_physical_pos();
                        let source_rect = orava_platform::screenshot::ScreenRect {
                            x: cx_pos.saturating_sub(160),
                            y: cy_pos.saturating_sub(120),
                            width: 320,
                            height: 240,
                        };
                        match crate::screenshot_pin::open_pin(
                            actions,
                            source_rect,
                            prepared,
                            dark,
                            en,
                            cx,
                        ) {
                            Ok(task) => task.detach(),
                            Err(err) => self.show_toast(err.message(en), w, cx),
                        }
                    }
                    Err(err) => self.show_toast(err.message(en), w, cx),
                }
            }
            _ => return,
        }
        cx.notify();
    }

    fn open(&mut self, view: View, w: &mut Window, cx: &mut Context<Self>) {
        if !w.is_window_active() {
            self.paster.remember_target();
            native::remember_foreground();
        }
        self.cancel_hover_preview(cx);
        self.clear_split_preview(w);
        let view_changed = self.view != view;
        self.view = view;
        self.drawer_pinned = false;
        self.close_all_overlays();
        toast_window::dismiss_active_toast(cx);
        self.opened_at = Some(Instant::now());
        self.anchor = Anchor::new(view);
        self.hovered_clip = None;
        self.card_hover_tweens.clear();
        for card in &mut self.cards {
            if card.image_unavailable {
                card.image_unavailable = false;
                self.requested.remove(&card.clip.id);
            }
        }
        if view_changed {
            self.panel_tab_lens.reset();
            self.dock_tab_lens.reset();
        }
        native::set_drawer_open(view == View::Drawer);
        native::set_outside_click_watch(true);
        self.width = self
            .anchor
            .limit(self.metrics().panel(self.filtered(cx).len()));
        self.width_tween.snap(self.width);
        let start_offset_y = if view == View::Panel && !self.is_list() {
            14.0
        } else {
            10.0
        };
        let reduce = motion::should_reduce_motion(cx);
        self.lifecycle
            .begin_open(start_offset_y, Instant::now(), reduce);
        self.anchor.fit(
            w,
            view,
            self.settings.panel_layout,
            self.settings.density,
            self.width,
            true,
        );
        self.focus(w, cx);
        self.reset(cx);
    }

    fn metrics(&self) -> Metrics {
        Metrics::for_density(self.settings.density, self.anchor.compact)
    }

    fn reset(&mut self, cx: &mut Context<Self>) {
        self.cancel_hover_preview(cx);
        self.selected = 0;
        self.scroll.set_offset(Point::default());
        self.smooth_scroll.snap(0.0);
        self.split_preview_scroll.set_offset(Point::default());
        self.hovered_clip = None;
        self.card_hover_tweens.clear();
        self.drag = None;
        self.seeking = false;
        self.moved = false;
        cx.notify()
    }

    fn set_card_hovered(
        &mut self,
        id: orava_core::ClipId,
        hovered: bool,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let now = Instant::now();
        let reduce = motion::should_reduce_motion(cx);
        let dur = if reduce { 0.0 } else { DURATION_INSTANT_MS };
        if hovered {
            if let Some(prev) = self.hovered_clip
                && prev != id
                && let Some(tw) = self.card_hover_tweens.get_mut(&prev)
            {
                tw.retarget(0.0, now, dur, Easing::Standard);
            }
            self.hovered_clip = Some(id);
            let tw = self
                .card_hover_tweens
                .entry(id)
                .or_insert_with(|| Tween::settled(0.0));
            tw.retarget(1.0, now, dur, Easing::Standard);

            // 底部横卡与红松鼠抽屉：悬停图片 / 单张图片文件卡片约 250ms 后触发高清预览气泡
            let can_hover_bubble = (self.view == View::Drawer
                || (self.view == View::Panel && !self.is_list()))
                && !self.has_blocking_overlay()
                && self.drag.is_none()
                && !self.seeking;
            let image_eligible = can_hover_bubble
                && self.cards.iter().any(|c| {
                    c.clip.id == id
                        && image_files::is_image_like_clip(&c.clip)
                        && !c.image_unavailable
                        && (!c.clip.sensitive || self.settings.show_sensitive_previews)
                });
            if image_eligible {
                let hover_gen = self.hover_preview.begin_hover(id);
                cx.spawn_in(w, async move |weak, cx| {
                    cx.background_executor()
                        .timer(Duration::from_millis(HOVER_PREVIEW_DELAY_MS))
                        .await;
                    let _ = weak.update_in(cx, |this, w, _| {
                        let allowed_view = this.view == View::Drawer
                            || (this.view == View::Panel && !this.is_list());
                        if allowed_view
                            && native::visible(w)
                            && !this.has_blocking_overlay()
                            && this.drag.is_none()
                            && !this.seeking
                            && this.hovered_clip == Some(id)
                            && this.hover_preview.should_fire(hover_gen, id)
                        {
                            let _ = this.actions.send(Action::LoadClipRenderImage {
                                id,
                                target: RenderPreviewTarget::HoverBubble(hover_gen),
                                max_edge: 840,
                            });
                        }
                    });
                })
                .detach();
            } else {
                self.cancel_hover_preview(cx);
            }
            cx.notify();
        } else {
            if self.hovered_clip == Some(id) {
                self.hovered_clip = None;
                self.cancel_hover_preview(cx);
            }
            if let Some(tw) = self.card_hover_tweens.get_mut(&id) {
                tw.retarget(0.0, now, dur, Easing::Standard);
                cx.notify();
            }
        }
    }

    fn filtered(&self, cx: &App) -> Vec<usize> {
        let q = self.input.read(cx).value().trim().to_lowercase();
        self.cards
            .iter()
            .enumerate()
            .filter(|(_, card)| {
                let c = &card.clip;
                if self.view == View::Drawer {
                    return match self.dock_tab {
                        1 => image_files::is_image_like_clip(c),
                        2 => matches_custom_filter(c, &self.custom_group_filter),
                        _ => true,
                    };
                }
                let kind = match self.tab {
                    1 => matches!(c.kind, Kind::Text | Kind::RichText),
                    2 => image_files::is_image_like_clip(c),
                    3 => c.kind == Kind::Link,
                    4 => c.kind == Kind::Code,
                    5 => c.kind == Kind::Color,
                    6 => matches_custom_filter(c, &self.custom_group_filter),
                    _ => true,
                };
                kind && matches_search_query(c, &q)
            })
            .map(|(i, _)| i)
            .take(if self.view == View::Drawer {
                20
            } else {
                usize::MAX
            })
            .collect()
    }

    fn timeline_model(&self, ids: &[usize]) -> TimelineModel {
        let times: Vec<Option<u64>> = ids
            .iter()
            .map(|&i| Some(self.cards[i].clip.sort_hlc.physical_ms()))
            .collect();
        timeline::build_timeline(&times, Local::now().date_naive())
    }

    fn shell_width(&self, w: &Window) -> f32 {
        let vp_w = f32::from(w.viewport_size().width);
        let max_shell_w = (vp_w - 2. * SHELL_SHADOW_INSET).max(320.);
        if self.view == View::Panel && !self.is_list() {
            let target = if self.width > 0. {
                self.width
            } else {
                self.metrics().panel(0)
            };
            target.min(max_shell_w)
        } else if self.view == View::Panel {
            max_shell_w
        } else {
            vp_w
        }
    }

    fn shell_height(&self, w: &Window) -> f32 {
        let vp_h = f32::from(w.viewport_size().height);
        if self.view == View::Panel {
            (vp_h - 2. * SHELL_SHADOW_INSET).max(120.)
        } else {
            vp_h
        }
    }

    fn horizontal_track_origin_x(&self, w: &Window) -> f32 {
        let vp_w = f32::from(w.viewport_size().width);
        let shell_left = ((vp_w - self.shell_width(w)) * 0.5).max(0.0);
        shell_left + TRACK_OFFSET_X
    }

    fn max_scroll_for(&self, count: usize, w: &Window) -> f32 {
        let m = self.metrics();
        if self.is_list() {
            let list_h = centered_list_viewport_height(self.shell_height(w), self.is_custom_tab());
            let content_h = if count == 0 {
                0.
            } else {
                (m.list_row + ROW_GAP) * count as f32 - ROW_GAP
            };
            (content_h - list_h).max(0.)
        } else {
            let inner_w = (self.shell_width(w) - 2. * (PAD + 1.)).max(0.);
            let content_w = if count == 0 {
                0.
            } else {
                (m.width + m.gap) * count as f32 - m.gap
            };
            (content_w - inner_w).max(0.)
        }
    }

    fn rail_length(&self, w: &Window) -> f32 {
        if self.is_list() {
            (centered_list_viewport_height(self.shell_height(w), self.is_custom_tab()) - 24.)
                .max(1.)
        } else {
            (self.shell_width(w) - 2. * TRACK_OFFSET_X).max(1.)
        }
    }

    fn vertical_track_origin_y(&self) -> f32 {
        SHELL_SHADOW_INSET + 12. + 1. + SEARCH + 8. + 12. + self.group_bar_offset()
    }

    fn set_timeline_position(
        &mut self,
        model: &TimelineModel,
        position: f32,
        max_scroll: f32,
        cx: &mut Context<Self>,
    ) {
        if model.count <= 1 || max_scroll <= 0. {
            return;
        }
        let idx = model.index_at(position);
        let distance = (idx / (model.count - 1) as f32) * max_scroll;
        if self.is_list() {
            self.shift_y_with_max(px(-distance), px(max_scroll), cx);
        } else {
            self.shift_with_max(px(-distance), px(max_scroll), cx);
        }
    }

    fn change_dock(&mut self, enabled: bool) {
        native::set_dock_enabled(enabled);
        let mut next = self.settings.clone();
        next.edge_dock_enabled = enabled;
        let _ = self.actions.send(Action::SaveSettings(
            Box::new((self.settings.clone(), next)),
            0,
        ));
    }

    fn set_paused(&mut self, paused: bool, cx: &mut Context<Self>) {
        if self.paused == paused {
            return;
        }
        self.paused = paused;
        let _ = self.actions.send(Action::Pause(self.paused));
        cx.notify();
    }

    fn set_dark(&mut self, dark: bool, w: &mut Window, cx: &mut Context<Self>) {
        if self.dark == dark {
            return;
        }
        self.dark = dark;
        native::dark(self.dark);
        sync_component_theme(self.dark, Some(w), cx);
        cx.notify();
    }

    fn scroll_selected_into_view(&mut self, count: usize, w: &Window, cx: &mut Context<Self>) {
        let m = self.metrics();
        let max_s = self.max_scroll_for(count, w);
        let reduce = motion::should_reduce_motion(cx);
        let now = Instant::now();
        if self.is_list() {
            let start = (m.list_row + ROW_GAP) * self.selected as f32;
            let list_h = centered_list_viewport_height(self.shell_height(w), self.is_custom_tab());
            let room = (list_h - m.list_row).max(0.);
            let bound = f32::from(self.scroll.max_offset().y).max(max_s);
            let cur = if self.smooth_scroll.is_active() {
                self.smooth_scroll.target()
            } else {
                let actual = f32::from(self.scroll.offset().y);
                self.smooth_scroll.snap(actual);
                actual
            };
            let target = cur.clamp(-start, room - start).clamp(-bound, 0.0);
            self.smooth_scroll.set_target(target, now, reduce);
            if reduce {
                self.scroll.set_offset(point(px(0.), px(target)));
            }
            cx.notify();
        } else {
            let start = (m.width + m.gap) * self.selected as f32;
            let room = (f32::from(self.scroll.bounds().size.width) - m.width).max(0.0);
            let bound = f32::from(self.scroll.max_offset().x).max(max_s);
            let cur = if self.smooth_scroll.is_active() {
                self.smooth_scroll.target()
            } else {
                let actual = f32::from(self.scroll.offset().x);
                self.smooth_scroll.snap(actual);
                actual
            };
            let target = cur.clamp(-start, room - start).clamp(-bound, 0.0);
            self.smooth_scroll.set_target(target, now, reduce);
            if reduce {
                self.scroll.set_offset(point(px(target), px(0.)));
            }
            cx.notify();
        }
    }

    fn key(&mut self, event: &KeystrokeEvent, w: &mut Window, cx: &mut Context<Self>) {
        // 按下任意键时立即取消悬停预览气泡，绝不干扰键盘浏览/搜索/输入
        self.cancel_hover_preview(cx);
        let key = event.keystroke.key.as_str();
        let mods = event.keystroke.modifiers;

        // 弹层开启时：仅拦截 Esc 关闭弹层（尊重输入法组合态），其余按键交由弹层内输入框自由消费
        if let Some(ref ed) = self.text_editor {
            if ed.textarea.read(cx).is_composing() {
                return;
            }
            if key == "escape" {
                self.text_editor = None;
                self.focus(w, cx);
                cx.stop_propagation();
                cx.notify();
            }
            return;
        }
        if let Some(ref meta) = self.meta_editor {
            if meta.title_input.read(cx).is_composing() || meta.board_input.read(cx).is_composing()
            {
                return;
            }
            if key == "escape" {
                self.meta_editor = None;
                self.focus(w, cx);
                cx.stop_propagation();
                cx.notify();
            }
            return;
        }
        if let Some(ref gp) = self.group_prompt {
            if gp.input.read(cx).is_composing() {
                return;
            }
            if key == "escape" {
                self.group_prompt = None;
                self.focus(w, cx);
                cx.stop_propagation();
                cx.notify();
            }
            return;
        }

        if self.view == View::Panel && self.input.read(cx).is_composing() {
            return;
        }
        if key == "escape" {
            if self.kind_menu_open || self.card_menu.is_some() || self.group_menu.is_some() {
                self.close_popovers();
                cx.notify();
            } else {
                self.dismiss_window(w, cx);
            }
            cx.stop_propagation();
            return;
        }
        // 右键菜单或分类下拉菜单开启时，禁止卡片级快捷键穿透误删/误贴
        let popover_open =
            self.kind_menu_open || self.card_menu.is_some() || self.group_menu.is_some();
        if popover_open {
            return;
        }
        if self.view == View::Panel && key == "f8" {
            self.launch_screenshot(CaptureTrigger::PanelButton, cx);
            cx.stop_propagation();
            return;
        }
        if self.view == View::Panel && mods.control && !mods.alt {
            if let Ok(n @ 1..=9) = key.parse::<usize>()
                && let Some(&i) = self.filtered(cx).get(n - 1)
            {
                let _ = self.actions.send(Action::Copy(self.cards[i].clip.id));
                cx.stop_propagation();
                return;
            }
            let ids = self.filtered(cx);
            if let Some(&idx) = ids.get(self.selected) {
                let clip_id = self.cards[idx].clip.id;
                let clip_kind = self.cards[idx].clip.kind;
                let clip_pinned = self.cards[idx].clip.pinned;
                match key {
                    "c" if self.input.read(cx).value().is_empty() => {
                        let _ = self.actions.send(Action::CopyOnly(clip_id));
                        cx.stop_propagation();
                        return;
                    }
                    "e" if matches!(clip_kind, Kind::Text | Kind::Code | Kind::RichText) => {
                        self.close_popovers();
                        let _ = self.actions.send(Action::LoadClipText(clip_id));
                        cx.stop_propagation();
                        return;
                    }
                    "p" => {
                        let _ = self.actions.send(Action::Pin(clip_id, !clip_pinned));
                        cx.stop_propagation();
                        return;
                    }
                    "backspace" => {
                        let _ = self.actions.send(Action::Delete(clip_id));
                        cx.stop_propagation();
                        return;
                    }
                    _ => {}
                }
            }
            return;
        }
        if self.view == View::Drawer && !mods.control && !mods.alt {
            let ids = self.filtered(cx);
            if ids.is_empty() {
                return;
            }
            match key {
                "up" | "down" => {
                    self.selected = if key == "up" {
                        self.selected.saturating_sub(1)
                    } else {
                        (self.selected + 1).min(ids.len() - 1)
                    };
                    cx.stop_propagation();
                    cx.notify();
                }
                "space" => {
                    let target_idx = self
                        .hovered_clip
                        .and_then(|hid| ids.iter().copied().find(|&i| self.cards[i].clip.id == hid))
                        .or_else(|| ids.get(self.selected).copied());
                    if let Some(idx) = target_idx {
                        let clip = &self.cards[idx].clip;
                        let clip_id = clip.id;
                        if let Some(action) =
                            resolve_space_shortcut_for_clip(true, mods.shift, popover_open, clip)
                        {
                            self.close_popovers();
                            match action {
                                SpaceShortcutAction::FullTextEditor => {
                                    let _ = self.actions.send(Action::LoadClipText(clip_id));
                                }
                                SpaceShortcutAction::ImagePreview => {
                                    let _ = self.actions.send(Action::LoadClipImage(clip_id));
                                }
                            }
                            cx.stop_propagation();
                            cx.notify();
                        }
                    }
                }
                _ => {}
            }
            return;
        }
        if self.view != View::Panel || mods.control || mods.alt {
            return;
        }
        let ids = self.filtered(cx);
        let Some(&idx) = ids.get(self.selected) else {
            return;
        };
        let clip_id = self.cards[idx].clip.id;
        let clip_pinned = self.cards[idx].clip.pinned;
        let space_action = resolve_space_shortcut_for_clip(
            self.input.read(cx).value().is_empty(),
            mods.shift,
            popover_open,
            &self.cards[idx].clip,
        );
        let is_list = self.is_list();
        match key {
            "left" | "right" if !is_list => {
                self.selected = if key == "left" {
                    self.selected.saturating_sub(1)
                } else {
                    (self.selected + 1).min(ids.len() - 1)
                };
                self.scroll_selected_into_view(ids.len(), w, cx);
            }
            "up" | "down" if is_list => {
                self.selected = if key == "up" {
                    self.selected.saturating_sub(1)
                } else {
                    (self.selected + 1).min(ids.len() - 1)
                };
                self.scroll_selected_into_view(ids.len(), w, cx);
            }
            "home" if self.input.read(cx).value().is_empty() => {
                self.selected = 0;
                self.scroll_selected_into_view(ids.len(), w, cx);
            }
            "end" if self.input.read(cx).value().is_empty() => {
                self.selected = ids.len().saturating_sub(1);
                self.scroll_selected_into_view(ids.len(), w, cx);
            }
            "space" if space_action.is_some() => {
                self.close_popovers();
                match space_action {
                    Some(SpaceShortcutAction::FullTextEditor) => {
                        let _ = self.actions.send(Action::LoadClipText(clip_id));
                    }
                    Some(SpaceShortcutAction::ImagePreview) => {
                        let _ = self.actions.send(Action::LoadClipImage(clip_id));
                    }
                    None => {}
                }
            }
            "enter" => {
                if mods.shift {
                    let _ = self.actions.send(Action::CopyPlainText(clip_id));
                } else {
                    let _ = self.actions.send(Action::Copy(clip_id));
                }
            }
            "delete" => {
                let _ = self.actions.send(Action::Delete(clip_id));
            }
            "p" if self.input.read(cx).value().is_empty() => {
                native::consume_pin_key();
                let _ = self.actions.send(Action::Pin(clip_id, !clip_pinned));
            }
            _ => return,
        }
        cx.stop_propagation();
        cx.notify();
    }

    fn tabs(
        &self,
        tab_px: f32,
        tab_gap: f32,
        lens: Option<(f32, f32)>,
        p: Palette,
        cx: &Context<Self>,
    ) -> Div {
        let dock = self.view == View::Drawer;
        let en = self.en();
        let dock_labels: [&str; 3] = if en {
            ["All", "Image", "Custom"]
        } else {
            ["全部", "图片", "自定义"]
        };
        let labels: &[&str] = if dock { &dock_labels } else { tab_labels(en) };
        let track_slot = if dock {
            self.dock_tab_lens.track_bounds.clone()
        } else {
            self.panel_tab_lens.track_bounds.clone()
        };
        let has_lens = lens.is_some();
        row()
            .relative()
            .min_w_0()
            .overflow_hidden()
            .when(dock, |v| v.w_full())
            .flex_none()
            .p(px(4.))
            .gap(px(if dock { 4. } else { tab_gap }))
            .rounded_full()
            .bg(p.track)
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(
                canvas(
                    move |bounds, _, _| {
                        track_slot.set(Some(bounds));
                    },
                    |_, _, _, _| {},
                )
                .absolute()
                .inset_0()
                .size_full(),
            )
            .when_some(lens, |v, (lx, lw)| {
                v.child(
                    div()
                        .absolute()
                        .top(px(4.))
                        .left(px(lx))
                        .w(px(lw))
                        .h(px(TAB))
                        .rounded_full()
                        .bg(p.card)
                        .border_1()
                        .border_color(p.line)
                        .shadow(vec![p.shadow()]),
                )
            })
            .children(labels.iter().enumerate().map(|(i, &label)| {
                let active = i == if dock { self.dock_tab } else { self.tab };
                let item_slot = if dock {
                    self.dock_tab_lens.item_bounds[i].clone()
                } else {
                    self.panel_tab_lens.item_bounds[i].clone()
                };
                row()
                    .id(("tab", i))
                    .relative()
                    .justify_center()
                    .h(px(TAB))
                    .px(px(if dock { 8. } else { tab_px }))
                    .when(dock, |v| v.flex_1())
                    .cursor_pointer()
                    .rounded_full()
                    .whitespace_nowrap()
                    .text_size(px(if dock { 12. } else { BASE }))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(if active { p.brand } else { p.muted })
                    .when(active && !has_lens, |v| {
                        v.bg(p.card)
                            .border_1()
                            .border_color(p.line)
                            .shadow(vec![p.shadow()])
                    })
                    .hover(move |v| v.text_color(p.brand))
                    .active(move |v| v.opacity(0.86))
                    .child(
                        canvas(
                            move |bounds, _, _| {
                                item_slot.set(Some(bounds));
                            },
                            |_, _, _, _| {},
                        )
                        .absolute()
                        .inset_0()
                        .size_full(),
                    )
                    .child(label)
                    .on_click(cx.listener(move |this, _, w, cx| {
                        if dock {
                            this.dock_tab = i
                        } else {
                            this.tab = i
                        };
                        this.focus(w, cx);
                        this.reset(cx)
                    }))
            }))
    }

    fn kind_select(&self, p: Palette, cx: &Context<Self>) -> Stateful<Div> {
        let en = self.en();
        let labels = tab_labels(en);
        let current = labels[self.tab.min(labels.len() - 1)];
        let filtered = self.tab != 0;
        let trigger_slot = self.kind_trigger_bounds.clone();
        row()
            .id("panel-kind-select")
            .relative()
            .flex_none()
            .h(px(FIELD))
            .w(px(116.))
            .px(px(12.))
            .justify_between()
            .gap(px(6.))
            .rounded_full()
            .bg(p.card)
            .border_1()
            .border_color(if self.kind_menu_open || filtered {
                p.brand
            } else {
                p.line
            })
            .shadow(vec![p.shadow()])
            .cursor_pointer()
            .hover(move |s| s.bg(p.hover))
            .active(move |s| s.bg(p.pressed).opacity(0.92))
            .child(
                canvas(
                    move |bounds, _, _| {
                        trigger_slot.set(Some(bounds));
                    },
                    |_, _, _, _| {},
                )
                .absolute()
                .inset_0()
                .size_full(),
            )
            .child(
                div()
                    .truncate()
                    .text_size(px(BASE))
                    .font_weight(if filtered {
                        FontWeight::SEMIBOLD
                    } else {
                        FontWeight::MEDIUM
                    })
                    .text_color(if filtered { p.brand } else { p.ink })
                    .child(current),
            )
            .child(icon(CHEVRON_DOWN, 14.).text_color(p.muted))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(cx.listener(|this, _, _, cx| {
                this.kind_menu_open = !this.kind_menu_open;
                cx.notify();
            }))
    }

    fn kind_dropdown_popover(&self, shell_w: f32, p: Palette, cx: &Context<Self>) -> Stateful<Div> {
        let en = self.en();
        let labels = tab_labels(en);
        let (left, top) = kind_popover_anchor(
            self.kind_trigger_bounds.get(),
            self.shell_bounds.get(),
            KIND_POPOVER_W,
            shell_w,
        );
        let item_h = 30.0;
        let last_idx = labels.len().saturating_sub(1);
        // §5.2.1：父容器 R=14、s=1、p=6 => d=7，仅首项上两角与末项下两角按公式匹配
        let end_r = nested_corner_radius(CARD_RADIUS, CONTROL, 7.0, item_h);
        col()
            .id("panel-kind-popover")
            .absolute()
            .top(px(top))
            .left(px(left))
            .w(px(KIND_POPOVER_W))
            .p(px(6.))
            .gap(px(2.))
            .rounded(px(CARD_RADIUS))
            .bg(p.card)
            .border_1()
            .border_color(p.line)
            .shadow(vec![p.popover_shadow()])
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .children(labels.iter().enumerate().map(|(i, &label)| {
                let active = self.tab == i;
                let top_r = if i == 0 { end_r } else { CONTROL };
                let bot_r = if i == last_idx { end_r } else { CONTROL };
                row()
                    .id(("kind-opt", i))
                    .h(px(item_h))
                    .px(px(10.))
                    .justify_between()
                    .rounded_tl(px(top_r))
                    .rounded_tr(px(top_r))
                    .rounded_bl(px(bot_r))
                    .rounded_br(px(bot_r))
                    .cursor_pointer()
                    .text_size(px(12.))
                    .font_weight(if active {
                        FontWeight::SEMIBOLD
                    } else {
                        FontWeight::NORMAL
                    })
                    .text_color(if active { p.brand } else { p.ink })
                    .when(active, |v| v.bg(p.nav_active))
                    .hover(move |s| s.bg(p.hover).text_color(p.brand))
                    .active(move |s| s.bg(p.pressed))
                    .child(label)
                    .when(active, |v| v.child(icon(TICK02, 12.).text_color(p.brand)))
                    .on_click(cx.listener(move |this, _, w, cx| {
                        this.tab = i;
                        this.kind_menu_open = false;
                        this.focus(w, cx);
                        this.reset(cx);
                    }))
            }))
    }

    fn run_quick_action(&mut self, id: orava_core::ClipId, w: &mut Window, cx: &mut Context<Self>) {
        self.cancel_hover_preview(cx);
        self.close_popovers();
        let Some(card) = self.cards.iter().find(|c| c.clip.id == id) else {
            return;
        };
        let quick = QuickCardAction::for_clip(&card.clip);
        let preview = card.clip.preview_text.clone();
        let en = self.en();
        match quick {
            Some(QuickCardAction::OcrImage) => {
                self.dismiss_for_external_card_action(w, cx);
                let _ = self.actions.send(Action::OcrClip {
                    id,
                    silent_copy: false,
                });
            }
            Some(QuickCardAction::OpenLink) => {
                self.dismiss_for_external_card_action(w, cx);
                let _ = self.actions.send(Action::OpenLink(id));
            }
            Some(QuickCardAction::CycleColorFormat) => {
                if let Some(rgb_val) = smart_actions::parse_color_rgb(&preview) {
                    let cur = self
                        .color_cycle
                        .get(&id)
                        .copied()
                        .or_else(|| smart_actions::detect_color_format(&preview))
                        .unwrap_or(smart_actions::ColorFormat::Hex);
                    let (next_fmt, formatted) = smart_actions::cycle_color_format(rgb_val, cur);
                    self.color_cycle.insert(id, next_fmt);
                    let toast = if en {
                        format!("Copied {}: {formatted}", next_fmt.label())
                    } else {
                        format!("已复制 {}：{formatted}", next_fmt.label())
                    };
                    let _ = self.actions.send(Action::CopyTextDirect {
                        text: formatted,
                        paste: false,
                        toast: Some(toast),
                        record_in_history: false,
                    });
                } else {
                    self.show_toast_styled(
                        tr(en, "无法解析该色值", "Could not parse color value"),
                        true,
                        w,
                        cx,
                    );
                }
            }
            Some(QuickCardAction::EditFullText) => {
                let _ = self.actions.send(Action::LoadClipText(id));
            }
            None => {}
        }
        cx.notify();
    }

    fn run_card_menu_action(
        &mut self,
        id: orava_core::ClipId,
        action: CardMenuAction,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.cancel_hover_preview(cx);
        self.close_popovers();
        let Some(card) = self.cards.iter().find(|c| c.clip.id == id) else {
            return;
        };
        let pinned = card.clip.pinned;
        let preview = card.clip.preview_text.clone();
        let en = self.en();

        match action {
            CardMenuAction::PreviewImage => {
                let _ = self.actions.send(Action::LoadClipImage(id));
            }
            CardMenuAction::OcrClip => {
                self.dismiss_for_external_card_action(w, cx);
                let _ = self.actions.send(Action::OcrClip {
                    id,
                    silent_copy: false,
                });
            }
            CardMenuAction::PinImageClip => {
                self.dismiss_for_external_card_action(w, cx);
                let _ = self.actions.send(Action::PinImageClip(id));
            }
            CardMenuAction::SaveImageClip => {
                self.dismiss_for_external_card_action(w, cx);
                let _ = self.actions.send(Action::SaveImageClip(id));
            }
            CardMenuAction::OpenLink => {
                self.dismiss_for_external_card_action(w, cx);
                let _ = self.actions.send(Action::OpenLink(id));
            }
            CardMenuAction::CopyPlainLink => {
                let _ = self.actions.send(Action::CopyPlainLink(id));
            }
            CardMenuAction::CopyColorHex
            | CardMenuAction::CopyColorRgb
            | CardMenuAction::CopyColorHsl => {
                let fmt = match action {
                    CardMenuAction::CopyColorHex => smart_actions::ColorFormat::Hex,
                    CardMenuAction::CopyColorRgb => smart_actions::ColorFormat::Rgb,
                    _ => smart_actions::ColorFormat::Hsl,
                };
                if let Some(rgb_val) = smart_actions::parse_color_rgb(&preview) {
                    let formatted = smart_actions::format_color(rgb_val, fmt);
                    self.color_cycle.insert(id, fmt);
                    let toast = if en {
                        format!("Copied {}: {formatted}", fmt.label())
                    } else {
                        format!("已复制 {}：{formatted}", fmt.label())
                    };
                    let _ = self.actions.send(Action::CopyTextDirect {
                        text: formatted,
                        paste: false,
                        toast: Some(toast),
                        record_in_history: false,
                    });
                } else {
                    self.show_toast_styled(
                        tr(en, "无法解析该色值", "Could not parse color value"),
                        true,
                        w,
                        cx,
                    );
                }
            }
            CardMenuAction::EditFullText => {
                let _ = self.actions.send(Action::LoadClipText(id));
            }
            CardMenuAction::FormatJsonCopy => {
                let _ = self.actions.send(Action::FormatJsonCopy(id));
            }
            CardMenuAction::TrimAndPaste => {
                let _ = self.actions.send(Action::TrimAndPaste(id));
            }
            CardMenuAction::TogglePin => {
                let _ = self.actions.send(Action::Pin(id, !pinned));
            }
            CardMenuAction::EditMeta => {
                self.open_meta_editor(id, w, cx);
                return;
            }
            CardMenuAction::Delete => {
                let _ = self.actions.send(Action::Delete(id));
            }
        }
        cx.notify();
    }

    fn open_text_editor(
        &mut self,
        id: orava_core::ClipId,
        text: String,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.cancel_hover_preview(cx);
        self.close_all_overlays();
        let textarea = cx.new(|cx| TextareaState::new(w, cx));
        textarea.update(cx, |state, cx| {
            state.set_value(text, w, cx);
            state.focus(w, cx);
        });
        self.text_editor = Some(TextEditorOverlay {
            clip_id: id,
            textarea,
        });
        cx.notify();
    }

    fn open_meta_editor(&mut self, id: orava_core::ClipId, w: &mut Window, cx: &mut Context<Self>) {
        let Some(card) = self.cards.iter().find(|c| c.clip.id == id) else {
            return;
        };
        let cur_title = card.clip.title.clone().unwrap_or_default();
        let cur_board = card.clip.board.clone().unwrap_or_default();
        let en = self.en();
        self.cancel_hover_preview(cx);
        self.close_all_overlays();

        let title_input = cx.new(|cx| {
            InputState::new(w, cx).placeholder(tr(
                en,
                "输入备注名（最多 40 字）",
                "Note title (up to 40 chars)",
            ))
        });
        title_input.update(cx, |inp, cx| {
            inp.set_value(cur_title, w, cx);
            inp.focus(w, cx);
        });

        let board_input = cx.new(|cx| {
            InputState::new(w, cx).placeholder(tr(
                en,
                "输入或点选分组（最多 20 字）",
                "Group name (up to 20 chars)",
            ))
        });
        board_input.update(cx, |inp, cx| {
            inp.set_value(cur_board, w, cx);
        });

        // 未置顶卡片默认勾选「同时保持置顶（存入自定义）」，已置顶卡片默认保持置顶
        self.meta_editor = Some(MetaEditorOverlay {
            clip_id: id,
            title_input,
            board_input,
            keep_pinned: true,
        });
        cx.notify();
    }

    fn open_group_prompt(&mut self, kind: GroupPromptKind, w: &mut Window, cx: &mut Context<Self>) {
        let en = self.en();
        self.cancel_hover_preview(cx);
        self.close_all_overlays();
        let initial = match &kind {
            GroupPromptKind::Create => String::new(),
            GroupPromptKind::Rename { from } => from.clone(),
        };
        let input = cx.new(|cx| {
            InputState::new(w, cx).placeholder(tr(
                en,
                "输入分组名（最多 20 字）",
                "Group name (up to 20 chars)",
            ))
        });
        input.update(cx, |inp, cx| {
            inp.set_value(initial, w, cx);
            inp.focus(w, cx);
        });
        cx.subscribe_in(&input, w, |this, _, event: &InputEvent, w, cx| {
            if matches!(event, InputEvent::PressEnter { .. }) {
                this.submit_group_prompt(w, cx);
            }
        })
        .detach();
        self.group_prompt = Some(GroupPromptOverlay { kind, input });
        cx.notify();
    }

    fn submit_group_prompt(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let Some(prompt) = self.group_prompt.take() else {
            return;
        };
        let raw = prompt.input.read(cx).value().to_string();
        let Some(norm) = orava_core::normalize_clip_board(Some(&raw)) else {
            self.show_toast_styled(
                tr(self.en(), "分组名称不能为空", "Group name cannot be empty"),
                true,
                w,
                cx,
            );
            self.focus(w, cx);
            cx.notify();
            return;
        };
        match prompt.kind {
            GroupPromptKind::Create => {
                let _ = self.settings.add_custom_group(&norm);
                let _ = self.actions.send(Action::AddGroup(norm.clone()));
                self.custom_group_filter = CustomGroupFilter::Group(norm);
            }
            GroupPromptKind::Rename { from } => {
                if from != norm {
                    let _ = self.settings.rename_custom_group(&from, &norm);
                    let _ = self.actions.send(Action::RenameGroup {
                        from: from.clone(),
                        to: norm.clone(),
                    });
                    if self.custom_group_filter == CustomGroupFilter::Group(from) {
                        self.custom_group_filter = CustomGroupFilter::Group(norm);
                    }
                }
            }
        }
        self.focus(w, cx);
        cx.notify();
    }

    /// 仅在选中「自定义」标签时在顶栏正下方展开的紧凑分组胶囊条。
    fn group_bar(&self, p: Palette, cx: &Context<Self>) -> Stateful<Div> {
        let en = self.en();
        let groups = self.visible_groups();
        let pill = |id: ElementId, label: String, active: bool| {
            row()
                .id(id)
                .flex_none()
                .h(px(24.))
                .px(px(10.))
                .rounded_full()
                .cursor_pointer()
                .text_size(px(SMALL))
                .font_weight(if active {
                    FontWeight::SEMIBOLD
                } else {
                    FontWeight::MEDIUM
                })
                .bg(if active { p.nav_active } else { p.card })
                .border_1()
                .border_color(if active { p.brand } else { p.line })
                .text_color(if active { p.brand } else { p.muted })
                .hover(move |s| s.bg(p.hover).text_color(p.brand))
                .active(move |s| s.bg(p.pressed))
                .whitespace_nowrap()
                .child(label)
        };

        let (bar_h, bar_mb) = if self.view == View::Panel && !self.is_list() {
            let v = bottom_panel_vertical_budget(self.metrics().height, true);
            (v.group_bar_h, v.group_bar_mb)
        } else {
            (GROUP_BAR_H, GROUP_BAR_MB_LIST)
        };

        row()
            .id("custom-group-bar")
            .w_full()
            .h(px(bar_h))
            .mb(px(bar_mb))
            .flex_none()
            .gap(px(6.))
            .track_scroll(&self.group_bar_scroll)
            .overflow_x_scroll()
            .on_scroll(cx.listener(|this, e: &ScrollEvent, _, cx| {
                let d = e.delta.pixel_delta(px(36.));
                let delta = if d.y.abs() > d.x.abs() { d.y } else { d.x };
                let bound = this.group_bar_scroll.max_offset().x;
                if bound > px(0.) {
                    cx.stop_propagation();
                    let next = (this.group_bar_scroll.offset().x + delta).clamp(-bound, px(0.));
                    this.group_bar_scroll.set_offset(point(next, px(0.)));
                    cx.notify();
                }
            }))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(
                pill(
                    "grp-all".into(),
                    tr(en, "全部", "All").to_owned(),
                    self.custom_group_filter == CustomGroupFilter::All,
                )
                .on_click(cx.listener(|this, _, _, cx| {
                    this.custom_group_filter = CustomGroupFilter::All;
                    this.reset(cx);
                })),
            )
            .child(
                pill(
                    "grp-ungrouped".into(),
                    tr(en, "未分组", "Ungrouped").to_owned(),
                    self.custom_group_filter == CustomGroupFilter::Ungrouped,
                )
                .on_click(cx.listener(|this, _, _, cx| {
                    this.custom_group_filter = CustomGroupFilter::Ungrouped;
                    this.reset(cx);
                })),
            )
            .children(groups.into_iter().enumerate().map(|(idx, g)| {
                let active = self.custom_group_filter == CustomGroupFilter::Group(g.clone());
                let g_click = g.clone();
                let g_right = g.clone();
                pill(("grp-item", idx).into(), g, active)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.custom_group_filter = CustomGroupFilter::Group(g_click.clone());
                        this.reset(cx);
                    }))
                    .on_mouse_down(
                        MouseButton::Right,
                        cx.listener(move |this, e: &MouseDownEvent, _, cx| {
                            cx.stop_propagation();
                            this.cancel_hover_preview(cx);
                            this.close_popovers();
                            this.group_menu = Some(GroupContextMenu {
                                group: g_right.clone(),
                                pos: e.position,
                            });
                            cx.notify();
                        }),
                    )
            }))
            .child(
                row()
                    .id("grp-add")
                    .flex_none()
                    .h(px(24.))
                    .px(px(9.))
                    .gap(px(4.))
                    .rounded_full()
                    .cursor_pointer()
                    .bg(p.track)
                    .border_1()
                    .border_color(p.line)
                    .text_size(px(SMALL))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(p.muted)
                    .hover(move |s| s.bg(p.hover).border_color(p.brand).text_color(p.brand))
                    .active(move |s| s.bg(p.pressed))
                    .whitespace_nowrap()
                    .child(icon(PLUS_SIGN, 11.).text_color(p.brand))
                    .child(tr(en, "新建分组", "New group"))
                    .on_click(cx.listener(|this, _, w, cx| {
                        this.open_group_prompt(GroupPromptKind::Create, w, cx);
                    })),
            )
    }

    fn card_context_menu_el(
        &self,
        menu: &CardContextMenu,
        shell_w: f32,
        shell_h: f32,
        p: Palette,
        cx: &Context<Self>,
    ) -> Option<Stateful<Div>> {
        let card = self.cards.iter().find(|c| c.clip.id == menu.clip_id)?;
        let entries = build_card_menu_for_clip(&card.clip, self.en());
        let menu_h = estimate_menu_height(&entries);
        let max_menu_h = (shell_h - 16.0).max(120.0);
        let effective_h = menu_h.min(max_menu_h);
        let (raw_x, raw_y) = if let Some(shell) = self.shell_bounds.get() {
            (
                f32::from(menu.pos.x - shell.origin.x),
                f32::from(menu.pos.y - shell.origin.y),
            )
        } else {
            (
                f32::from(menu.pos.x) - SHELL_SHADOW_INSET,
                f32::from(menu.pos.y) - SHELL_SHADOW_INSET,
            )
        };
        let (left, top) = clamp_menu_position(
            raw_x,
            raw_y,
            CARD_MENU_W,
            effective_h,
            shell_w,
            shell_h,
            8.0,
        );
        // §5.2.1：父容器 R=14、s=1、p=6 => d=7，仅首项上两角与末项下两角按公式匹配
        let end_r = nested_corner_radius(CARD_RADIUS, CONTROL, 7.0, 28.0);
        let last_idx = entries.len().saturating_sub(1);
        let clip_id = menu.clip_id;

        Some(
            col()
                .id("card-ctx-menu")
                .absolute()
                .left(px(left))
                .top(px(top))
                .w(px(CARD_MENU_W))
                .max_h(px(max_menu_h))
                .overflow_y_scroll()
                .p(px(6.))
                .gap(px(2.))
                .rounded(px(CARD_RADIUS))
                .bg(p.card)
                .border_1()
                .border_color(p.line)
                .shadow(vec![p.popover_shadow()])
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
                .children(
                    entries
                        .into_iter()
                        .enumerate()
                        .map(|(idx, entry)| match entry {
                            CardMenuEntry::Separator => {
                                div().h(px(1.)).my(px(2.)).bg(p.line).into_any_element()
                            }
                            CardMenuEntry::Action {
                                action,
                                label,
                                danger,
                            } => {
                                let top_r = if idx == 0 { end_r } else { CONTROL };
                                let bot_r = if idx == last_idx { end_r } else { CONTROL };
                                row()
                                    .id(("card-ctx-item", idx))
                                    .h(px(28.))
                                    .px(px(10.))
                                    .rounded_tl(px(top_r))
                                    .rounded_tr(px(top_r))
                                    .rounded_bl(px(bot_r))
                                    .rounded_br(px(bot_r))
                                    .cursor_pointer()
                                    .text_size(px(12.))
                                    .text_color(if danger { p.danger } else { p.ink })
                                    .hover(move |s| {
                                        s.bg(p.hover).text_color(if danger {
                                            p.danger
                                        } else {
                                            p.brand
                                        })
                                    })
                                    .active(move |s| s.bg(p.pressed))
                                    .child(label)
                                    .on_click(cx.listener(move |this, _, w, cx| {
                                        cx.stop_propagation();
                                        this.run_card_menu_action(clip_id, action, w, cx);
                                    }))
                                    .into_any_element()
                            }
                        }),
                ),
        )
    }

    fn group_context_menu_el(
        &self,
        menu: &GroupContextMenu,
        shell_w: f32,
        shell_h: f32,
        p: Palette,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let en = self.en();
        let menu_h = 84.0f32;
        let (raw_x, raw_y) = if let Some(shell) = self.shell_bounds.get() {
            (
                f32::from(menu.pos.x - shell.origin.x),
                f32::from(menu.pos.y - shell.origin.y),
            )
        } else {
            (
                f32::from(menu.pos.x) - SHELL_SHADOW_INSET,
                f32::from(menu.pos.y) - SHELL_SHADOW_INSET,
            )
        };
        let (left, top) =
            clamp_menu_position(raw_x, raw_y, GROUP_MENU_W, menu_h, shell_w, shell_h, 8.0);
        let end_r = nested_corner_radius(CARD_RADIUS, CONTROL, 7.0, 28.0);
        let group_rename = menu.group.clone();
        let group_delete = menu.group.clone();

        col()
            .id("group-ctx-menu")
            .absolute()
            .left(px(left))
            .top(px(top))
            .w(px(GROUP_MENU_W))
            .p(px(6.))
            .gap(px(2.))
            .rounded(px(CARD_RADIUS))
            .bg(p.card)
            .border_1()
            .border_color(p.line)
            .shadow(vec![p.popover_shadow()])
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
            .child(
                row()
                    .id("grp-ctx-rename")
                    .h(px(28.))
                    .px(px(10.))
                    .rounded_tl(px(end_r))
                    .rounded_tr(px(end_r))
                    .rounded_bl(px(CONTROL))
                    .rounded_br(px(CONTROL))
                    .cursor_pointer()
                    .text_size(px(12.))
                    .text_color(p.ink)
                    .hover(move |s| s.bg(p.hover).text_color(p.brand))
                    .child(tr(en, "重命名分组", "Rename group"))
                    .on_click(cx.listener(move |this, _, w, cx| {
                        cx.stop_propagation();
                        this.open_group_prompt(
                            GroupPromptKind::Rename {
                                from: group_rename.clone(),
                            },
                            w,
                            cx,
                        );
                    })),
            )
            .child(
                col()
                    .id("grp-ctx-delete")
                    .px(px(10.))
                    .py(px(6.))
                    .rounded_tl(px(CONTROL))
                    .rounded_tr(px(CONTROL))
                    .rounded_bl(px(end_r))
                    .rounded_br(px(end_r))
                    .cursor_pointer()
                    .hover(move |s| s.bg(p.hover))
                    .child(div().text_size(px(12.)).text_color(p.danger).child(tr(
                        en,
                        "删除分组",
                        "Delete group",
                    )))
                    .child(div().text_size(px(10.)).text_color(p.muted).child(tr(
                        en,
                        "不删除卡片，归入未分组",
                        "Cards move to Ungrouped",
                    )))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        this.close_popovers();
                        let _ = this.settings.delete_custom_group(&group_delete);
                        let _ = this.actions.send(Action::DeleteGroup(group_delete.clone()));
                        if this.custom_group_filter
                            == CustomGroupFilter::Group(group_delete.clone())
                        {
                            this.custom_group_filter = CustomGroupFilter::All;
                        }
                        cx.notify();
                    })),
            )
    }

    fn text_editor_overlay_el(
        &self,
        ed: &TextEditorOverlay,
        shell_w: f32,
        shell_h: f32,
        p: Palette,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let en = self.en();
        let compact_h = shell_h <= 336.0;
        let narrow_w = shell_w < 460.0;
        let modal_pad = if compact_h { 10.0 } else { 12.0 };
        let modal_gap = if compact_h { 6.0 } else { 8.0 };
        let backdrop_pad = if compact_h { 6.0 } else { 10.0 };
        // §5.2.1：父容器 R=14、s=1、p=modal_pad => d=modal_pad+1，按公式计算嵌套圆角
        let child_r = nested_corner_radius(CARD_RADIUS, CONTROL, modal_pad + 1.0, 28.0);
        let textarea_for_pretty = ed.textarea.clone();
        let textarea_for_minify = ed.textarea.clone();
        let textarea_for_trim = ed.textarea.clone();
        let textarea_for_copy = ed.textarea.clone();
        let textarea_for_paste = ed.textarea.clone();

        let tool_btn = |id: &'static str, label: &'static str| {
            row()
                .id(id)
                .flex_none()
                .h(px(24.))
                .px(px(8.))
                .rounded(px(child_r))
                .bg(p.track)
                .border_1()
                .border_color(p.line)
                .text_size(px(SMALL))
                .font_weight(FontWeight::MEDIUM)
                .text_color(p.ink)
                .cursor_pointer()
                .whitespace_nowrap()
                .hover(move |s| s.bg(p.hover).border_color(p.brand).text_color(p.brand))
                .active(move |s| s.bg(p.pressed))
                .child(label)
        };

        let toolbar_actions = row()
            .flex_wrap()
            .gap(px(4.))
            .child(
                tool_btn("ed-json-pretty", tr(en, "格式化 JSON", "Format JSON")).on_click(
                    cx.listener(move |this, _, w, cx| {
                        let cur = textarea_for_pretty.read(cx).value().to_string();
                        match smart_actions::format_json_pretty(&cur) {
                            Ok(pretty) => {
                                textarea_for_pretty.update(cx, |s, cx| {
                                    s.set_value(pretty, w, cx);
                                });
                            }
                            Err(_) => {
                                this.show_toast_styled(
                                    tr(
                                        this.en(),
                                        "内容不是合法的 JSON",
                                        "Content is not valid JSON",
                                    ),
                                    true,
                                    w,
                                    cx,
                                );
                            }
                        }
                    }),
                ),
            )
            .child(
                tool_btn("ed-json-minify", tr(en, "压缩 JSON", "Minify JSON")).on_click(
                    cx.listener(move |this, _, w, cx| {
                        let cur = textarea_for_minify.read(cx).value().to_string();
                        match smart_actions::minify_json(&cur) {
                            Ok(compact) => {
                                textarea_for_minify.update(cx, |s, cx| {
                                    s.set_value(compact, w, cx);
                                });
                            }
                            Err(_) => {
                                this.show_toast_styled(
                                    tr(
                                        this.en(),
                                        "内容不是合法的 JSON",
                                        "Content is not valid JSON",
                                    ),
                                    true,
                                    w,
                                    cx,
                                );
                            }
                        }
                    }),
                ),
            )
            .child(
                tool_btn("ed-trim", tr(en, "去首尾空白", "Trim")).on_click(cx.listener(
                    move |_, _, w, cx| {
                        let cur = textarea_for_trim.read(cx).value().to_string();
                        let trimmed = smart_actions::trim_clip_text(&cur);
                        textarea_for_trim.update(cx, |s, cx| {
                            s.set_value(trimmed, w, cx);
                        });
                    },
                )),
            );

        let title_el = div()
            .text_size(px(BASE))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(p.ink)
            .child(tr(en, "查看与编辑全文", "View & edit text"));

        div()
            .id("text-editor-backdrop")
            .absolute()
            .inset_0()
            .p(px(backdrop_pad))
            .flex()
            .items_center()
            .justify_center()
            .bg(rgba(if p.dark { 0x161514b8 } else { 0x26252144 }))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, w, cx| {
                    cx.stop_propagation();
                    this.text_editor = None;
                    this.focus(w, cx);
                    cx.notify();
                }),
            )
            .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
            .child(
                col()
                    .id("text-editor-modal")
                    .w_full()
                    .max_w(px(580.))
                    .h_full()
                    .max_h(px(440.))
                    .p(px(modal_pad))
                    .gap(px(modal_gap))
                    .rounded(px(CARD_RADIUS))
                    .bg(p.card)
                    .border_1()
                    .border_color(p.line)
                    .shadow(vec![p.popover_shadow()])
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(if narrow_w {
                        col()
                            .flex_none()
                            .gap(px(6.))
                            .child(title_el)
                            .child(toolbar_actions)
                    } else {
                        row()
                            .flex_none()
                            .justify_between()
                            .gap(px(6.))
                            .child(title_el)
                            .child(toolbar_actions)
                    })
                    .child(
                        div()
                            .flex_1()
                            .min_h_0()
                            .w_full()
                            .rounded(px(child_r))
                            .bg(p.solid)
                            .border_1()
                            .border_color(p.line)
                            .overflow_hidden()
                            .child(
                                Textarea::new(&ed.textarea)
                                    .appearance(false)
                                    .bordered(false)
                                    .h_full()
                                    .font(code_font())
                                    .text_size(px(12.)),
                            ),
                    )
                    .child(
                        row()
                            .flex_none()
                            .justify_end()
                            .gap(px(8.))
                            .child(
                                row()
                                    .id("ed-cancel")
                                    .h(px(28.))
                                    .px(px(12.))
                                    .rounded(px(child_r))
                                    .bg(p.track)
                                    .text_size(px(12.))
                                    .text_color(p.ink)
                                    .cursor_pointer()
                                    .hover(move |s| s.bg(p.hover))
                                    .child(tr(en, "取消", "Cancel"))
                                    .on_click(cx.listener(|this, _, w, cx| {
                                        this.text_editor = None;
                                        this.focus(w, cx);
                                        cx.notify();
                                    })),
                            )
                            .child(
                                row()
                                    .id("ed-copy-only")
                                    .h(px(28.))
                                    .px(px(12.))
                                    .rounded(px(child_r))
                                    .bg(p.card)
                                    .border_1()
                                    .border_color(p.line)
                                    .text_size(px(12.))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(p.ink)
                                    .cursor_pointer()
                                    .hover(move |s| {
                                        s.bg(p.hover).border_color(p.brand).text_color(p.brand)
                                    })
                                    .child(tr(en, "仅复制", "Copy only"))
                                    .on_click(cx.listener(move |this, _, w, cx| {
                                        let text = textarea_for_copy.read(cx).value().to_string();
                                        let msg =
                                            tr(this.en(), "已复制编辑后文本", "Copied edited text");
                                        let _ = this.actions.send(Action::CopyTextDirect {
                                            text,
                                            paste: false,
                                            toast: Some(msg.into()),
                                            record_in_history: true,
                                        });
                                        this.text_editor = None;
                                        this.focus(w, cx);
                                        cx.notify();
                                    })),
                            )
                            .child(
                                row()
                                    .id("ed-save-paste")
                                    .h(px(28.))
                                    .px(px(14.))
                                    .rounded(px(child_r))
                                    .bg(p.brand)
                                    .text_size(px(12.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(p.switch_fg)
                                    .cursor_pointer()
                                    .hover(|s| s.opacity(0.92))
                                    .child(tr(en, "保存并粘贴", "Save & paste"))
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        let text = textarea_for_paste.read(cx).value().to_string();
                                        this.text_editor = None;
                                        let _ = this.actions.send(Action::CopyTextDirect {
                                            text,
                                            paste: true,
                                            toast: None,
                                            record_in_history: true,
                                        });
                                        cx.notify();
                                    })),
                            ),
                    ),
            )
    }

    fn meta_editor_overlay_el(
        &self,
        meta: &MetaEditorOverlay,
        shell_h: f32,
        p: Palette,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let en = self.en();
        let compact_h = shell_h <= 336.0;
        let backdrop_pad = if compact_h { 6.0 } else { 10.0 };
        let modal_pad = if compact_h { 10.0 } else { 12.0 };
        let modal_gap = if compact_h { 6.0 } else { 8.0 };
        let max_modal_h = (shell_h - 2.0 * backdrop_pad).max(160.0);
        // §5.2.1：父容器 R=14、s=1、p=modal_pad => d=modal_pad+1
        let child_r = nested_corner_radius(CARD_RADIUS, CONTROL, modal_pad + 1.0, 28.0);
        let groups = self.visible_groups();
        let clip_id = meta.clip_id;
        let title_input = meta.title_input.clone();
        let board_input = meta.board_input.clone();
        let board_clear = meta.board_input.clone();
        let keep_pinned = meta.keep_pinned;

        div()
            .id("meta-editor-backdrop")
            .absolute()
            .inset_0()
            .p(px(backdrop_pad))
            .flex()
            .items_center()
            .justify_center()
            .bg(rgba(if p.dark { 0x161514b8 } else { 0x26252144 }))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, w, cx| {
                    cx.stop_propagation();
                    this.meta_editor = None;
                    this.focus(w, cx);
                    cx.notify();
                }),
            )
            .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
            .child(
                col()
                    .id("meta-editor-modal")
                    .w_full()
                    .max_w(px(390.))
                    .max_h(px(max_modal_h))
                    .overflow_y_scroll()
                    .p(px(modal_pad))
                    .gap(px(modal_gap))
                    .rounded(px(CARD_RADIUS))
                    .bg(p.card)
                    .border_1()
                    .border_color(p.line)
                    .shadow(vec![p.popover_shadow()])
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(
                        div()
                            .flex_none()
                            .text_size(px(BASE))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(p.ink)
                            .child(tr(en, "编辑备注与分组", "Edit note & group")),
                    )
                    .child(
                        row()
                            .flex_none()
                            .h(px(30.))
                            .px(px(10.))
                            .rounded(px(child_r))
                            .bg(p.solid)
                            .border_1()
                            .border_color(p.line)
                            .child(
                                div().flex_1().min_w_0().child(
                                    Input::new(&meta.title_input)
                                        .appearance(false)
                                        .bordered(false)
                                        .text_size(px(12.)),
                                ),
                            ),
                    )
                    .child(
                        row()
                            .flex_none()
                            .gap(px(6.))
                            .child(
                                row()
                                    .flex_1()
                                    .min_w_0()
                                    .h(px(30.))
                                    .px(px(10.))
                                    .rounded(px(child_r))
                                    .bg(p.solid)
                                    .border_1()
                                    .border_color(p.line)
                                    .child(
                                        div().flex_1().min_w_0().child(
                                            Input::new(&meta.board_input)
                                                .appearance(false)
                                                .bordered(false)
                                                .text_size(px(12.)),
                                        ),
                                    ),
                            )
                            .child(
                                row()
                                    .id("meta-clear-board")
                                    .flex_none()
                                    .h(px(30.))
                                    .px(px(10.))
                                    .rounded(px(child_r))
                                    .bg(p.track)
                                    .text_size(px(SMALL))
                                    .text_color(p.muted)
                                    .cursor_pointer()
                                    .hover(move |s| s.bg(p.hover).text_color(p.ink))
                                    .child(tr(en, "清除分组", "Clear"))
                                    .on_click(cx.listener(move |_, _, w, cx| {
                                        board_clear.update(cx, |inp, cx| inp.set_value("", w, cx));
                                    })),
                            ),
                    )
                    .when(!groups.is_empty(), |v| {
                        let board_pick = meta.board_input.clone();
                        v.child(
                            row()
                                .id("meta-grp-scroll")
                                .flex_none()
                                .w_full()
                                .flex_wrap()
                                .gap(px(4.))
                                .children(groups.into_iter().enumerate().map(move |(idx, g)| {
                                    let b_inp = board_pick.clone();
                                    let g_val = g.clone();
                                    row()
                                        .id(("meta-grp-pick", idx))
                                        .flex_none()
                                        .h(px(22.))
                                        .px(px(8.))
                                        .rounded_full()
                                        .bg(p.track)
                                        .border_1()
                                        .border_color(p.line)
                                        .text_size(px(10.))
                                        .text_color(p.muted)
                                        .cursor_pointer()
                                        .hover(move |s| {
                                            s.bg(p.hover).border_color(p.brand).text_color(p.brand)
                                        })
                                        .child(g)
                                        .on_click(cx.listener(move |_, _, w, cx| {
                                            b_inp.update(cx, |inp, cx| {
                                                inp.set_value(g_val.clone(), w, cx);
                                            });
                                        }))
                                })),
                        )
                    })
                    .child(
                        row()
                            .id("meta-keep-pin")
                            .flex_none()
                            .gap(px(6.))
                            .cursor_pointer()
                            .child(
                                row()
                                    .size(px(14.))
                                    .justify_center()
                                    .rounded(px(3.))
                                    .border_1()
                                    .border_color(if keep_pinned {
                                        p.brand
                                    } else {
                                        p.border_strong
                                    })
                                    .when(keep_pinned, |v| {
                                        v.bg(p.brand)
                                            .child(icon(TICK02, 10.).text_color(p.switch_fg))
                                    }),
                            )
                            .child(div().text_size(px(11.)).text_color(p.muted).child(tr(
                                en,
                                "同时保持置顶（存入自定义）",
                                "Keep pinned (in Custom)",
                            )))
                            .on_click(cx.listener(|this, _, _, cx| {
                                if let Some(ref mut m) = this.meta_editor {
                                    m.keep_pinned = !m.keep_pinned;
                                    cx.notify();
                                }
                            })),
                    )
                    .child(
                        row()
                            .flex_none()
                            .justify_end()
                            .gap(px(8.))
                            .child(
                                row()
                                    .id("meta-cancel")
                                    .h(px(28.))
                                    .px(px(12.))
                                    .rounded(px(child_r))
                                    .bg(p.track)
                                    .text_size(px(12.))
                                    .text_color(p.ink)
                                    .cursor_pointer()
                                    .hover(move |s| s.bg(p.hover))
                                    .child(tr(en, "取消", "Cancel"))
                                    .on_click(cx.listener(|this, _, w, cx| {
                                        this.meta_editor = None;
                                        this.focus(w, cx);
                                        cx.notify();
                                    })),
                            )
                            .child(
                                row()
                                    .id("meta-save")
                                    .h(px(28.))
                                    .px(px(14.))
                                    .rounded(px(child_r))
                                    .bg(p.brand)
                                    .text_size(px(12.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(p.switch_fg)
                                    .cursor_pointer()
                                    .hover(|s| s.opacity(0.92))
                                    .child(tr(en, "保存", "Save"))
                                    .on_click(cx.listener(move |this, _, w, cx| {
                                        let raw_title = title_input.read(cx).value().to_string();
                                        let raw_board = board_input.read(cx).value().to_string();
                                        let title =
                                            orava_core::normalize_clip_title(Some(&raw_title));
                                        let board =
                                            orava_core::normalize_clip_board(Some(&raw_board));
                                        let pin_opt =
                                            this.meta_editor.as_ref().map(|m| m.keep_pinned);
                                        this.meta_editor = None;
                                        let _ = this.actions.send(Action::UpdateClipMeta {
                                            id: clip_id,
                                            title,
                                            board,
                                            pin: pin_opt,
                                        });
                                        this.focus(w, cx);
                                        cx.notify();
                                    })),
                            ),
                    ),
            )
    }

    fn group_prompt_overlay_el(
        &self,
        prompt: &GroupPromptOverlay,
        shell_h: f32,
        p: Palette,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let en = self.en();
        let compact_h = shell_h <= 336.0;
        let backdrop_pad = if compact_h { 6.0 } else { 10.0 };
        let modal_pad = if compact_h { 10.0 } else { 12.0 };
        let child_r = nested_corner_radius(CARD_RADIUS, CONTROL, modal_pad + 1.0, 28.0);
        let title = match &prompt.kind {
            GroupPromptKind::Create => tr(en, "新建分组", "New group"),
            GroupPromptKind::Rename { .. } => tr(en, "重命名分组", "Rename group"),
        };
        div()
            .id("group-prompt-backdrop")
            .absolute()
            .inset_0()
            .p(px(backdrop_pad))
            .flex()
            .items_center()
            .justify_center()
            .bg(rgba(if p.dark { 0x161514b8 } else { 0x26252144 }))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, w, cx| {
                    cx.stop_propagation();
                    this.group_prompt = None;
                    this.focus(w, cx);
                    cx.notify();
                }),
            )
            .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
            .child(
                col()
                    .id("group-prompt-modal")
                    .w_full()
                    .max_w(px(320.))
                    .max_h(px((shell_h - 2.0 * backdrop_pad).max(120.0)))
                    .overflow_y_scroll()
                    .p(px(modal_pad))
                    .gap(px(8.))
                    .rounded(px(CARD_RADIUS))
                    .bg(p.card)
                    .border_1()
                    .border_color(p.line)
                    .shadow(vec![p.popover_shadow()])
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(
                        div()
                            .text_size(px(BASE))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(p.ink)
                            .child(title),
                    )
                    .child(
                        row()
                            .h(px(32.))
                            .px(px(10.))
                            .rounded(px(child_r))
                            .bg(p.solid)
                            .border_1()
                            .border_color(p.line)
                            .child(
                                div().flex_1().min_w_0().child(
                                    Input::new(&prompt.input)
                                        .appearance(false)
                                        .bordered(false)
                                        .text_size(px(12.)),
                                ),
                            ),
                    )
                    .child(
                        row()
                            .justify_end()
                            .gap(px(8.))
                            .child(
                                row()
                                    .id("gp-cancel")
                                    .h(px(28.))
                                    .px(px(12.))
                                    .rounded(px(child_r))
                                    .bg(p.track)
                                    .text_size(px(12.))
                                    .text_color(p.ink)
                                    .cursor_pointer()
                                    .hover(move |s| s.bg(p.hover))
                                    .child(tr(en, "取消", "Cancel"))
                                    .on_click(cx.listener(|this, _, w, cx| {
                                        this.group_prompt = None;
                                        this.focus(w, cx);
                                        cx.notify();
                                    })),
                            )
                            .child(
                                row()
                                    .id("gp-confirm")
                                    .h(px(28.))
                                    .px(px(14.))
                                    .rounded(px(child_r))
                                    .bg(p.brand)
                                    .text_size(px(12.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(p.switch_fg)
                                    .cursor_pointer()
                                    .hover(|s| s.opacity(0.92))
                                    .child(tr(en, "确定", "Confirm"))
                                    .on_click(cx.listener(|this, _, w, cx| {
                                        this.submit_group_prompt(w, cx);
                                    })),
                            ),
                    ),
            )
    }

    /// 严格对齐 app/src/windows/panel/Panel.tsx & panel.css (84-97)：
    /// 横卡模式采用三栏等权居中（左 flex-1 占位 | 中间 SearchBox + 7 类 KindFilter | 右 flex-1 靠右状态区）；
    /// 居中列表模式采用 SearchBox(flex-1) + KindSelect + 右状态区；
    /// 顶栏空白区域（含顶部留白、控件间隙、左右留白与计数标签）支持原生拖动，所有交互控件独立阻断冒泡不误拖。
    fn header(
        &self,
        count: usize,
        tab_lens: Option<(f32, f32)>,
        p: Palette,
        w: &Window,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let en = self.en();
        let is_list = self.is_list();
        let compact = self.anchor.compact;
        let shell_w = self.shell_width(w);
        let geom = bottom_toolbar_geometry(shell_w, compact, en);
        let collapsed = geom.collapsed;
        let filled = !self.input.read(cx).value().is_empty();

        let search_box = row()
            .h(px(SEARCH))
            .when(is_list, |v| v.flex_1().min_w(px(160.)))
            .when(!is_list, |v| v.w(px(geom.search_w)).flex_none())
            .px(px(12.))
            .gap(px(6.))
            .rounded_full()
            .bg(p.card)
            .border_1()
            .border_color(p.line)
            .shadow(vec![p.shadow()])
            .text_color(p.muted)
            .cursor_text()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(icon(SEARCH01, 16.).text_color(p.muted))
            .child(
                div().min_w_0().flex_1().child(
                    Input::new(&self.input)
                        .appearance(false)
                        .bordered(false)
                        .text_size(px(BASE)),
                ),
            )
            .when(filled, |v| {
                v.child(
                    icon_button("clear", CANCEL01, ACTION, 13., false, false, p)
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_click(cx.listener(|this, _, w, cx| {
                            this.input.update(cx, |input, cx| {
                                input.set_value("", w, cx);
                                input.focus(w, cx)
                            })
                        })),
                )
            });

        let primary = row()
            .min_w_0()
            .when(is_list, |v| v.flex_1())
            .when(!is_list, |v| v.flex_none())
            .gap(px(8.))
            .child(search_box)
            .when(!is_list, |v| {
                v.child(self.tabs(geom.tab_px, geom.tab_gap, tab_lens, p, cx))
            })
            .when(is_list, |v| v.child(self.kind_select(p, cx)));

        let btn_size = geom.btn_size;
        let count_text = if en {
            format!("{count} items")
        } else {
            format!("{count} 条")
        };
        let resume_tip = tr(en, "恢复记录", "Resume recording");
        let paused_text = tr(en, "已暂停", "Paused");
        let pick_color_text = tr(en, "取色", "Pick");
        let pick_color_tip = tr(en, "屏幕取色", "Pick color from screen");
        let shot_tip = tr(en, "开始截图 · F8", "Start screenshot · F8");
        let settings_tip = tr(en, "Orava 设置", "Orava Settings");

        let status = row()
            .flex_none()
            .gap(px(8.))
            .when(self.tab == 5 && count > 0, |v| {
                v.child(
                    row()
                        .id("panel-color-pick")
                        .flex_none()
                        .h(px(FILTER_H))
                        .px(px(if collapsed { 8. } else { 10. }))
                        .gap(px(4.))
                        .rounded_full()
                        .bg(p.card)
                        .border_1()
                        .border_color(p.line)
                        .shadow(vec![p.shadow()])
                        .cursor_pointer()
                        .text_size(px(SMALL))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(p.ink)
                        .hover(move |s| s.bg(p.hover).border_color(p.brand).text_color(p.brand))
                        .active(move |s| s.bg(p.pressed).mt(px(0.5)).opacity(0.92))
                        .tooltip(move |w, cx| Tooltip::new(pick_color_tip).build(w, cx))
                        .child(icon(COLORPICKER, 13.).text_color(p.brand))
                        .when(!collapsed, |s| s.child(pick_color_text))
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.launch_color_picker(CaptureTrigger::PanelButton, cx);
                        })),
                )
            })
            .when((!collapsed || is_list) && count > 0, |v| {
                v.child(
                    div()
                        .text_size(px(SMALL))
                        .text_color(p.muted)
                        .whitespace_nowrap()
                        .child(count_text),
                )
            })
            .when(self.paused, |v| {
                v.child(
                    row()
                        .id("panel-paused")
                        .flex_none()
                        .h(px(FILTER_H))
                        .px(px(if collapsed { 8. } else { 10. }))
                        .gap(px(4.))
                        .rounded_full()
                        .bg(p.card)
                        .border_1()
                        .border_color(p.line)
                        .shadow(vec![p.shadow()])
                        .cursor_pointer()
                        .text_size(px(SMALL))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(p.warning)
                        .hover(move |s| s.bg(p.hover))
                        .active(move |s| s.bg(p.pressed).mt(px(0.5)).opacity(0.92))
                        .tooltip(move |w, cx| Tooltip::new(resume_tip).build(w, cx))
                        .child(icon(PAUSE, 12.).text_color(p.warning))
                        .when(!collapsed, |s| s.child(paused_text))
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_click(cx.listener(|this, _, _, cx| this.set_paused(false, cx))),
                )
            })
            .child(
                icon_button("panel-screenshot", CROP, btn_size, 17., false, false, p)
                    .tooltip(move |w, cx| Tooltip::new(shot_tip).build(w, cx))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.launch_screenshot(CaptureTrigger::PanelButton, cx);
                    })),
            )
            .child(
                icon_button("panel-settings", SETTINGS01, btn_size, 17., false, false, p)
                    .tooltip(move |w, cx| Tooltip::new(settings_tip).build(w, cx))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(cx.listener(|this, _, w, cx| {
                        this.open_settings_window(SettingsTab::General, w, cx);
                    })),
            );

        let (hdr_pt, hdr_pb) = if is_list {
            (12.0, 8.0)
        } else {
            let v = bottom_panel_vertical_budget(self.metrics().height, self.is_custom_tab());
            (v.header_pt, v.header_pb)
        };
        let bar = row()
            .id("panel-header-drag")
            .w_full()
            .pt(px(hdr_pt))
            .pb(px(hdr_pb))
            .gap(px(8.))
            .flex_none()
            .cursor_grab()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, w, cx| {
                    cx.stop_propagation();
                    if this.kind_menu_open || this.card_menu.is_some() || this.group_menu.is_some()
                    {
                        this.close_popovers();
                        cx.notify();
                    }
                    native::start_window_drag(w);
                }),
            );

        if is_list {
            bar.justify_between().child(primary).child(status)
        } else {
            bar.child(div().flex_1().min_w_0().h(px(SEARCH)))
                .child(primary)
                .child(row().flex_1().h(px(SEARCH)).justify_end().child(status))
        }
    }

    fn menu(&self, p: Palette, cx: &Context<Self>) -> Div {
        let tray = self.view == View::Tray;
        let en = self.en();
        let labels = [
            tr(en, "打开完整面板", "Open full panel"),
            tr(en, "截图", "Screenshot"),
            tr(en, "屏幕取色", "Pick color"),
            tr(en, "设置", "Settings"),
            if self.paused {
                tr(en, "恢复记录", "Resume recording")
            } else {
                tr(en, "暂停记录", "Pause recording")
            },
            if self.dark {
                tr(en, "切换亮色主题", "Switch to Light")
            } else {
                tr(en, "切换暗色主题", "Switch to Dark")
            },
            if native::dock_visible() {
                tr(en, "隐藏悬浮红松鼠", "Hide desktop dock")
            } else {
                tr(en, "显示悬浮红松鼠", "Show desktop dock")
            },
            tr(en, "退出", "Quit"),
        ];
        let items: Vec<(usize, &str)> = labels
            .into_iter()
            .enumerate()
            .filter(|(i, _)| !tray || !matches!(i, 4 | 5))
            .collect();
        let last_pos = items.len().saturating_sub(1);
        // §5.2.1：父菜单壳体 R=16、s=1、p=8 => d=9，首项上两角与末项下两角按公式匹配
        let end_r = nested_corner_radius(16.0, CONTROL, 9.0, TAB);
        col()
            .p(px(8.))
            .gap(px(4.))
            .children(items.into_iter().enumerate().map(|(pos, (i, label))| {
                let top_r = if pos == 0 { end_r } else { CONTROL };
                let bot_r = if pos == last_pos { end_r } else { CONTROL };
                row()
                    .id(("menu", i))
                    .h(px(TAB))
                    .px(px(12.))
                    .rounded_tl(px(top_r))
                    .rounded_tr(px(top_r))
                    .rounded_bl(px(bot_r))
                    .rounded_br(px(bot_r))
                    .text_size(px(12.))
                    .cursor_pointer()
                    .hover(move |v| v.bg(p.card).text_color(p.brand))
                    .active(move |v| v.bg(p.pressed).opacity(0.92))
                    .child(label)
                    .on_click(cx.listener(move |this, _, w, cx| {
                        if i == 0 {
                            this.open(View::Panel, w, cx);
                            return;
                        }
                        if i == 1 {
                            this.dismiss_window_immediate(w, cx);
                            let trigger = if tray {
                                CaptureTrigger::TrayMenu
                            } else {
                                CaptureTrigger::PanelButton
                            };
                            this.launch_screenshot(trigger, cx);
                            return;
                        }
                        if i == 2 {
                            this.dismiss_window_immediate(w, cx);
                            let trigger = if tray {
                                CaptureTrigger::TrayMenu
                            } else {
                                CaptureTrigger::PanelButton
                            };
                            this.launch_color_picker(trigger, cx);
                            return;
                        }
                        if i == 3 {
                            this.open_settings_window(SettingsTab::General, w, cx);
                            return;
                        }
                        if i >= 7 {
                            this.dismiss_window_immediate(w, cx);
                            native::quit(w);
                            cx.quit();
                            return;
                        }
                        this.dismiss_window(w, cx);
                        match i {
                            4 => this.set_paused(!this.paused, cx),
                            5 => {
                                let next_dark = !this.dark;
                                this.set_dark(next_dark, w, cx);
                                let mut next = this.settings.clone();
                                next.theme = if next_dark {
                                    crate::settings_model::ThemeMode::Dark
                                } else {
                                    crate::settings_model::ThemeMode::Light
                                };
                                let _ = this.actions.send(Action::SaveSettings(
                                    Box::new((this.settings.clone(), next)),
                                    0,
                                ));
                            }
                            _ => this.change_dock(!native::dock_visible()),
                        }
                    }))
            }))
    }

    fn drawer(
        &self,
        ids: &[usize],
        dock_lens: Option<(f32, f32)>,
        frame: FrameMotion,
        p: Palette,
        cx: &Context<Self>,
    ) -> Div {
        let en = self.en();
        let pin_tip = if self.drawer_pinned {
            tr(en, "取消固定", "Unpin drawer")
        } else {
            tr(en, "固定窗口", "Pin drawer")
        };
        let expand_tip = tr(en, "打开完整面板", "Open full panel");
        let settings_tip = tr(en, "Orava 设置", "Orava Settings");
        let collapse_tip = tr(en, "收起抽屉", "Collapse drawer");
        let bar = row()
            .flex_none()
            .gap(px(4.))
            .child(
                row()
                    .id("drawer-drag-bar")
                    .flex_1()
                    .h(px(TAB))
                    .gap(px(6.))
                    .cursor_grab()
                    .on_mouse_down(MouseButton::Left, |_, w, cx| {
                        cx.stop_propagation();
                        native::start_window_drag(w);
                    })
                    .child(img(self.images[0].clone()).size(px(24.)))
                    .child(
                        div()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_size(px(15.))
                            .child("Orava"),
                    )
                    .child(div().flex_1()),
            )
            .child(
                icon_button("drawer-pin", PIN, TAB, 15., self.drawer_pinned, false, p)
                    .tooltip(move |w, cx| Tooltip::new(pin_tip).build(w, cx))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(cx.listener(|this, _, w, cx| {
                        this.drawer_pinned = !this.drawer_pinned;
                        let watch = !this.drawer_pinned && native::visible(w);
                        native::set_outside_click_watch(watch);
                        cx.notify();
                    })),
            )
            .child(
                icon_button("expand", ARROWEXPAND01, TAB, 15., false, false, p)
                    .tooltip(move |w, cx| Tooltip::new(expand_tip).build(w, cx))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(cx.listener(|this, _, w, cx| this.open(View::Panel, w, cx))),
            )
            .child(
                icon_button("drawer-settings", SETTINGS01, TAB, 15., false, false, p)
                    .tooltip(move |w, cx| Tooltip::new(settings_tip).build(w, cx))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(cx.listener(|this, _, w, cx| {
                        this.open_settings_window(SettingsTab::General, w, cx);
                    })),
            )
            .child(
                icon_button("collapse", CANCEL01, TAB, 15., false, false, p)
                    .tooltip(move |w, cx| Tooltip::new(collapse_tip).build(w, cx))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(cx.listener(|this, _, w, cx| this.dismiss_window(w, cx))),
            );
        col()
            .size_full()
            .p(px(12.))
            .gap(px(8.))
            .child(bar)
            .child(self.tabs(8., 4., dock_lens, p, cx))
            .when(self.is_custom_tab(), |v| v.child(self.group_bar(p, cx)))
            .child(
                col()
                    .id("drawer")
                    .flex_1()
                    .min_h_0()
                    .gap(px(ROW_GAP))
                    .overflow_y_scroll()
                    .on_scroll(cx.listener(|this, _, _, cx| {
                        this.cancel_hover_preview(cx);
                    }))
                    .when(ids.is_empty(), |v| {
                        v.child(tr(en, "暂无记录", "No clips yet"))
                    })
                    .children(ids.iter().map(|&i| self.card(i, None, frame, p, cx))),
            )
    }
}

fn format_relative_time(ms: u64, en: bool) -> String {
    let diff = cards::now().saturating_sub(ms) / 1000;
    if diff < 45 {
        return tr(en, "刚刚", "Just now").into();
    }
    if diff < 3600 {
        let m = (diff + 30) / 60;
        return if en {
            format!("{m}m ago")
        } else {
            format!("{m}分钟前")
        };
    }
    if let Some(dt) = i64::try_from(ms)
        .ok()
        .and_then(|v| Local.timestamp_millis_opt(v).single())
    {
        let cal_days = (Local::now().date_naive() - dt.date_naive()).num_days();
        if cal_days <= 0 {
            let h = (diff + 1800) / 3600;
            return if en {
                format!("{h}h ago")
            } else {
                format!("{h}小时前")
            };
        }
        if cal_days == 1 {
            return tr(en, "昨天", "Yesterday").into();
        }
        if cal_days < 7 {
            return if en {
                format!("{cal_days}d ago")
            } else {
                format!("{cal_days}天前")
            };
        }
        return if en {
            format!(
                "{:02}/{:02} {:02}:{:02}",
                dt.month(),
                dt.day(),
                dt.hour(),
                dt.minute()
            )
        } else {
            format!(
                "{}月{}日 {:02}:{:02}",
                dt.month(),
                dt.day(),
                dt.hour(),
                dt.minute()
            )
        };
    }
    let h = (diff + 1800) / 3600;
    if en {
        format!("{h}h ago")
    } else {
        format!("{h}小时前")
    }
}

fn format_bytes(bytes: u64) -> String {
    if bytes < 1024 {
        format!("{bytes} B")
    } else if bytes < 1024 * 1024 {
        format!("{:.1} KB", bytes as f64 / 1024.0)
    } else {
        format!("{:.2} MB", bytes as f64 / (1024.0 * 1024.0))
    }
}

fn parse_link(raw: &str) -> (String, String) {
    let trimmed = raw.trim();
    let without_scheme = trimmed.split_once("://").map_or(trimmed, |(_, v)| v);
    let split_at = without_scheme
        .find(['/', '?', '#'])
        .unwrap_or(without_scheme.len());
    let (host, rest) = without_scheme.split_at(split_at);
    let domain = host
        .strip_prefix("www.")
        .or_else(|| host.strip_prefix("WWW."))
        .unwrap_or(host)
        .to_owned();
    let path = rest.trim_end_matches('/').to_owned();
    (
        if domain.is_empty() {
            trimmed.to_owned()
        } else {
            domain
        },
        path,
    )
}

fn parse_task_line(line: &str) -> Option<(bool, &str)> {
    let trimmed = line.trim_start();
    let after_bullet = trimmed
        .strip_prefix("- ")
        .or_else(|| trimmed.strip_prefix("* "))
        .unwrap_or(trimmed);
    if let Some(rest) = after_bullet.strip_prefix("[ ] ") {
        Some((false, rest))
    } else if let Some(rest) = after_bullet
        .strip_prefix("[x] ")
        .or_else(|| after_bullet.strip_prefix("[X] "))
    {
        Some((true, rest))
    } else {
        None
    }
}

fn swatch(value: &str) -> Option<Rgba> {
    let v = value.trim();
    if v.starts_with('#') {
        return Rgba::try_from(v).ok();
    }
    let (name, parts) = v.strip_suffix(')')?.split_once('(')?;
    let nums = parts
        .split([',', ' ', '/'])
        .filter(|v| !v.is_empty())
        .map(|n| {
            n.trim_end_matches("deg")
                .trim_end_matches('%')
                .parse::<f32>()
                .ok()
        })
        .collect::<Option<Vec<_>>>()?;
    let [a, b, c, ..] = nums[..] else { return None };
    let alpha = nums.get(3).copied().unwrap_or(1.).clamp(0., 1.);
    match name.to_ascii_lowercase().as_str() {
        "rgb" | "rgba" => Some(Rgba {
            r: a / 255.,
            g: b / 255.,
            b: c / 255.,
            a: alpha,
        }),
        "hsl" | "hsla" => Some(hsla(a / 360., b / 100., c / 100., alpha).into()),
        _ => None,
    }
}

fn format_image_dims(dims: Option<(u32, u32)>) -> Option<String> {
    dims.map(|(w, h)| format!("{w}×{h}"))
}

fn body(card: &Card, dock: bool, en: bool, p: Palette, m: Metrics) -> Div {
    let c = &card.clip;
    let value = c.preview_text.trim();
    let single_image_path = image_files::single_image_file_path(c);
    let is_image_file = single_image_path.is_some();
    let image_file_name = single_image_path
        .as_ref()
        .and_then(|path| path.file_name())
        .map(|n| n.to_string_lossy().trim().to_owned())
        .filter(|n| !n.is_empty());
    let image_parent_dir = single_image_path
        .as_ref()
        .and_then(|path| path.parent())
        .map(|par| par.display().to_string())
        .filter(|s| !s.is_empty());
    let has_meta = c.title.is_some() || c.board.is_some();
    let meta_row = has_meta.then(|| {
        row()
            .flex_none()
            .w_full()
            .gap(px(4.))
            .mb(px(2.))
            .when_some(c.title.as_ref(), |v, title_str| {
                v.child(
                    div()
                        .min_w_0()
                        .flex_1()
                        .truncate()
                        .text_size(px(if dock { 11. } else { SMALL + 1.0 }))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(p.ink)
                        .child(title_str.clone()),
                )
            })
            .when_some(c.board.as_ref(), |v, board_str| {
                v.child(
                    div()
                        .flex_none()
                        .max_w(px(if dock { 88. } else { 96. }))
                        .truncate()
                        .px(px(6.))
                        .py(px(1.))
                        .rounded_full()
                        .bg(p.nav_active)
                        .text_size(px(10.))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(p.brand)
                        .child(board_str.clone()),
                )
            })
    });
    let body = col()
        .w_full()
        .min_h_0()
        .overflow_hidden()
        .text_size(px(if dock { 12. } else { m.text }))
        .line_height(px(if dock { 16. } else { m.line }))
        .when(!dock, |v| v.flex_1().py(px(if has_meta { 5. } else { 8. })))
        .when_some(meta_row, |v, mr| v.child(mr));
    let title = |s: String| {
        div()
            .truncate()
            .font_weight(FontWeight::SEMIBOLD)
            .text_size(px(if dock { 12. } else { m.title }))
            .child(s)
    };
    if c.kind == Kind::Image || is_image_file {
        let missing_file = is_image_file && card.image_unavailable;
        let size_label = if is_image_file {
            card.file_size.map(format_bytes)
        } else {
            Some(format_bytes(c.total_size))
        };
        let dims_and_size = if missing_file {
            image_parent_dir
                .clone()
                .unwrap_or_else(|| tr(en, "原文件已移动或删除", "File moved or deleted").to_owned())
        } else {
            match (format_image_dims(card.dims), size_label) {
                (Some(dims), Some(sz)) => format!("{dims} · {sz}"),
                (Some(dims), None) => dims,
                (None, Some(sz)) => sz,
                (None, None) => image_parent_dir
                    .clone()
                    .unwrap_or_else(|| tr(en, "本地图片文件", "Local image file").to_owned()),
            }
        };
        let preview_w = if dock {
            40.
        } else {
            m.width - 2. * (m.pad + 1.)
        };
        let preview_h = if dock {
            40.
        } else if is_image_file {
            (m.height - HEAD - m.foot - 54.).max(40.)
        } else {
            (m.height - HEAD - m.foot - 38.).max(48.)
        };
        let img_r = nested_corner_radius(CONTROL, 0., 0., preview_w.min(preview_h));
        let preview = row()
            .flex_none()
            .justify_center()
            .rounded(px(CONTROL))
            .overflow_hidden()
            .bg(p.inset)
            .when(dock, |v| v.size(px(40.)))
            .when(!dock, |v| v.flex_1().min_h_0().w_full())
            .when_some(card.preview.clone(), |v, image| {
                v.child(
                    img(image)
                        .flex_none()
                        .w(px(preview_w))
                        .aspect_ratio(if dock { 1. } else { preview_w / preview_h })
                        .h(px(preview_h))
                        .rounded(px(img_r))
                        .object_fit(ObjectFit::Contain),
                )
            })
            .when(card.preview.is_none(), |v| {
                v.child(
                    icon(
                        if missing_file { FILE01 } else { IMAGE01 },
                        if dock { 18. } else { 22. },
                    )
                    .text_color(p.muted),
                )
            });

        let file_badge = is_image_file.then(|| {
            div()
                .flex_none()
                .px(px(5.))
                .py(px(1.))
                .rounded_full()
                .bg(if missing_file { p.track } else { p.nav_active })
                .text_size(px(9.5))
                .font_weight(FontWeight::MEDIUM)
                .text_color(if missing_file { p.muted } else { p.brand })
                .child(if missing_file {
                    tr(en, "已失效", "Missing")
                } else {
                    tr(en, "文件图", "File")
                })
        });

        if dock {
            return body
                .flex_row()
                .items_center()
                .gap(px(8.))
                .child(preview)
                .child(
                    col()
                        .flex_1()
                        .min_w_0()
                        .gap(px(2.))
                        .when_some(image_file_name, |v, fname| {
                            v.child(
                                row()
                                    .w_full()
                                    .min_w_0()
                                    .gap(px(4.))
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .truncate()
                                            .text_size(px(11.5))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(p.ink)
                                            .child(fname),
                                    )
                                    .when_some(file_badge, |r, b| r.child(b)),
                            )
                        })
                        .child(
                            div()
                                .truncate()
                                .font(code_font())
                                .text_color(p.muted)
                                .text_size(px(SMALL))
                                .line_height(px(14.))
                                .child(dims_and_size),
                        ),
                );
        }

        return body
            .gap(px(4.))
            .child(preview)
            .when_some(image_file_name, |v, fname| {
                v.child(
                    row()
                        .flex_none()
                        .w_full()
                        .min_w_0()
                        .gap(px(4.))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_size(px(SMALL))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(p.ink)
                                .line_height(px(14.))
                                .child(fname),
                        )
                        .when_some(file_badge, |r, b| r.child(b)),
                )
            })
            .child(
                div()
                    .flex_none()
                    .truncate()
                    .font(code_font())
                    .text_color(p.muted)
                    .text_size(px(SMALL))
                    .line_height(px(14.))
                    .child(dims_and_size),
            );
    }

    match c.kind {
        Kind::Image => body,
        Kind::Color => body
            .gap(px(4.))
            .when(dock, |v| v.flex_row().items_center())
            .child(
                div()
                    .bg(swatch(value).unwrap_or(p.inset))
                    .rounded(px(CONTROL))
                    .when(dock, |v| v.size(px(24.)))
                    .when(!dock, |v| v.flex_1()),
            )
            .child(
                div()
                    .truncate()
                    .font(code_font())
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_size(px(if dock { SMALL } else { m.value }))
                    .line_height(px(22.))
                    .child(value.to_owned()),
            ),
        Kind::Link => {
            let (domain, path) = parse_link(value);
            body.gap(px(4.))
                .child(title(domain))
                .when(!path.is_empty(), |v| {
                    v.child(
                        div()
                            .text_color(p.muted)
                            .line_clamp(if dock { 1 } else { 3 })
                            .child(path),
                    )
                })
        }
        Kind::Code => body.font(code_font()).text_color(p.code).child(
            div()
                .line_clamp(if dock { 2 } else { 4 })
                .child(value.to_owned()),
        ),
        _ => {
            let mut lines = value.lines();
            let first = lines.next().unwrap_or_default();
            let rest: Vec<&str> = lines.collect();
            if !dock && !rest.is_empty() && first.chars().count() <= 36 {
                body.gap(px(2.))
                    .child(title(first.to_string()).mb(px(2.)))
                    .children(rest.into_iter().take(4).map(|line| {
                        if let Some((checked, task)) = parse_task_line(line) {
                            row()
                                .gap(px(6.))
                                .child(
                                    row()
                                        .size(px(10.))
                                        .flex_none()
                                        .justify_center()
                                        .rounded(px(2.))
                                        .border_1()
                                        .border_color(p.border_strong)
                                        .when(checked, |v| {
                                            v.child(icon(TICK02, 8.).text_color(p.brand))
                                        }),
                                )
                                .child(div().min_w_0().truncate().child(task.to_owned()))
                        } else {
                            div().truncate().child(line.to_owned())
                        }
                    }))
            } else {
                body.when(dock, |v| v.max_h(px(32.))).child(
                    div()
                        .line_clamp(if dock { 2 } else { 4 })
                        .child(value.to_owned()),
                )
            }
        }
    }
}

impl Panel {
    fn card_hover_t(&self, id: orava_core::ClipId, now: Instant) -> f32 {
        self.card_hover_tweens
            .get(&id)
            .map_or(0.0, |tw| tw.value(now).clamp(0.0, 1.0))
    }

    fn card(
        &self,
        i: usize,
        index: Option<usize>,
        frame: FrameMotion,
        p: Palette,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let selected = index == Some(self.selected);
        let card = &self.cards[i];
        let c = &card.clip;
        let id = c.id;
        let en = self.en();
        let pinned = c.pinned;
        let hover_t = self.card_hover_t(id, frame.now);
        let show_actions = hover_t > 0.01 || self.hovered_clip == Some(id);
        let (glyph, color, label) = p.kind_localized(c.kind, en);
        let m = self.metrics();
        let dock = self.view == View::Drawer;
        let app = c
            .source_app
            .as_deref()
            .unwrap_or(tr(en, "系统剪贴板", "System Clipboard"))
            .rsplit(['/', '\\'])
            .next()
            .unwrap_or_default()
            .trim_end_matches(".exe")
            .to_owned();
        let rel_time = format_relative_time(c.sort_hlc.physical_ms(), en);

        let source_badge = row()
            .flex_none()
            .size(px(16.))
            .justify_center()
            .rounded(px(4.))
            .bg(source_color(&app))
            .text_color(rgb(0xffffff))
            .text_size(px(10.))
            .font_weight(FontWeight::SEMIBOLD)
            .child(source_initial(&app));

        let quick_action = QuickCardAction::for_clip(c);
        let is_image_like = image_files::is_image_like_clip(c);
        let bounds_map = self.card_bounds.clone();
        let more_tip = tr(en, "更多操作", "More actions");
        let pin_tip = if pinned {
            tr(en, "取消置顶", "Unpin")
        } else {
            tr(en, "置顶", "Pin")
        };
        let del_tip = tr(en, "删除", "Delete");

        let head = if dock {
            row()
                .relative()
                .h(px(ACTION))
                .flex_none()
                .gap(px(6.))
                .text_color(p.muted)
                .text_size(px(SMALL))
                .line_height(px(14.))
                .child(icon(glyph, 14.).text_color(color))
                .child(div().min_w_0().flex_1().truncate().child(app.clone()))
                .child(
                    row()
                        .flex_none()
                        .gap(px(4.))
                        .opacity(1.0 - hover_t)
                        .when(pinned, |v| v.child(icon(PIN, 13.).text_color(p.brand)))
                        .child(div().whitespace_nowrap().child(rel_time.clone())),
                )
                .when(show_actions, |v| {
                    v.child(
                        row()
                            .absolute()
                            .right_0()
                            .top_0()
                            .gap(px(2.))
                            .bg(p.card)
                            .rounded_full()
                            .opacity(hover_t)
                            .when_some(quick_action, |r, qa| {
                                let q_tip = qa.tooltip(en);
                                r.child(
                                    icon_button(
                                        ("dock-quick", i),
                                        qa.icon_data(),
                                        ACTION,
                                        14.,
                                        false,
                                        false,
                                        p,
                                    )
                                    .tooltip(move |w, cx| Tooltip::new(q_tip).build(w, cx))
                                    .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                        cx.stop_propagation()
                                    })
                                    .on_click(cx.listener(
                                        move |this, _, w, cx| {
                                            cx.stop_propagation();
                                            this.run_quick_action(id, w, cx);
                                        },
                                    )),
                                )
                            })
                            .child(
                                icon_button(("dock-pin", i), PIN, ACTION, 14., pinned, false, p)
                                    .tooltip(move |w, cx| Tooltip::new(pin_tip).build(w, cx))
                                    .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                        cx.stop_propagation()
                                    })
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        cx.stop_propagation();
                                        this.cancel_hover_preview(cx);
                                        let _ = this.actions.send(Action::Pin(id, !pinned));
                                    })),
                            )
                            .child(
                                icon_button(("dock-del", i), DELETE02, ACTION, 14., false, true, p)
                                    .tooltip(move |w, cx| Tooltip::new(del_tip).build(w, cx))
                                    .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                        cx.stop_propagation()
                                    })
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        cx.stop_propagation();
                                        this.cancel_hover_preview(cx);
                                        let _ = this.actions.send(Action::Delete(id));
                                    })),
                            )
                            .child(
                                icon_button(
                                    ("dock-more", i),
                                    MORE_HORIZONTAL,
                                    ACTION,
                                    14.,
                                    false,
                                    false,
                                    p,
                                )
                                .tooltip(move |w, cx| Tooltip::new(more_tip).build(w, cx))
                                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                                .on_click(cx.listener(
                                    move |this, e: &ClickEvent, _, cx| {
                                        cx.stop_propagation();
                                        this.cancel_hover_preview(cx);
                                        this.close_popovers();
                                        this.card_menu = Some(CardContextMenu {
                                            clip_id: id,
                                            pos: e.position(),
                                        });
                                        cx.notify();
                                    },
                                )),
                            ),
                    )
                })
        } else {
            row()
                .relative()
                .h(px(HEAD))
                .flex_none()
                .gap(px(6.))
                .text_color(p.muted)
                .text_size(px(SMALL))
                .line_height(px(14.))
                .border_b_1()
                .border_color(p.line)
                .child(icon(glyph, 14.).text_color(color))
                .when(c.source_app.is_some(), |v| v.child(source_badge))
                .child(div().min_w_0().flex_1().truncate().child(app.clone()))
                .child(
                    row()
                        .flex_none()
                        .gap(px(4.))
                        .text_color(p.brand)
                        .opacity(1.0 - hover_t)
                        .when(pinned, |v| v.child(icon(PIN, 14.).text_color(p.brand)))
                        .when(selected, |v| {
                            v.child(
                                row()
                                    .size(px(16.))
                                    .justify_center()
                                    .rounded_full()
                                    .child(icon(TICK02, 12.).text_color(p.brand)),
                            )
                        }),
                )
                .when(show_actions, |v| {
                    v.child(
                        row()
                            .absolute()
                            .right_0()
                            .top(px((HEAD - ACTION) / 2.))
                            .gap(px(2.))
                            .bg(p.card)
                            .rounded_full()
                            .opacity(hover_t)
                            .when_some(quick_action, |r, qa| {
                                let q_tip = qa.tooltip(en);
                                r.child(
                                    icon_button(
                                        ("quick", i),
                                        qa.icon_data(),
                                        ACTION,
                                        14.,
                                        false,
                                        false,
                                        p,
                                    )
                                    .tooltip(move |w, cx| Tooltip::new(q_tip).build(w, cx))
                                    .on_click(cx.listener(
                                        move |this, _, w, cx| {
                                            cx.stop_propagation();
                                            if !this.moved {
                                                this.run_quick_action(id, w, cx);
                                            }
                                        },
                                    )),
                                )
                            })
                            .child(
                                icon_button(("pin", i), PIN, ACTION, 14., pinned, false, p)
                                    .tooltip(move |w, cx| Tooltip::new(pin_tip).build(w, cx))
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        cx.stop_propagation();
                                        if !this.moved {
                                            this.cancel_hover_preview(cx);
                                            let _ = this.actions.send(Action::Pin(id, !pinned));
                                        }
                                    })),
                            )
                            .child(
                                icon_button(("delete", i), DELETE02, ACTION, 14., false, true, p)
                                    .tooltip(move |w, cx| Tooltip::new(del_tip).build(w, cx))
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        cx.stop_propagation();
                                        if !this.moved {
                                            this.cancel_hover_preview(cx);
                                            let _ = this.actions.send(Action::Delete(id));
                                        }
                                    })),
                            )
                            .child(
                                icon_button(
                                    ("more", i),
                                    MORE_HORIZONTAL,
                                    ACTION,
                                    14.,
                                    false,
                                    false,
                                    p,
                                )
                                .tooltip(move |w, cx| Tooltip::new(more_tip).build(w, cx))
                                .on_click(cx.listener(
                                    move |this, e: &ClickEvent, _, cx| {
                                        cx.stop_propagation();
                                        if !this.moved {
                                            this.cancel_hover_preview(cx);
                                            this.close_popovers();
                                            this.card_menu = Some(CardContextMenu {
                                                clip_id: id,
                                                pos: e.position(),
                                            });
                                            cx.notify();
                                        }
                                    },
                                )),
                            ),
                    )
                })
        };

        let foot = row()
            .h(px(m.foot))
            .flex_none()
            .justify_between()
            .gap(px(6.))
            .text_size(px(SMALL))
            .line_height(px(14.))
            .text_color(p.muted)
            .border_t_1()
            .border_color(p.line)
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .child(format!("{label} · {rel_time}")),
            )
            .when_some(index.filter(|&n| n < 9), |v, n| {
                v.child(
                    div()
                        .flex_none()
                        .rounded(px(6.))
                        .px(px(6.))
                        .py(px(2.))
                        .bg(p.paper)
                        .border_1()
                        .border_color(if selected { p.brand } else { p.line })
                        .text_color(if selected { p.brand } else { p.muted })
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(format!("Ctrl+{}", n + 1)),
                )
            });

        let border_col = if selected {
            p.brand
        } else {
            lerp_rgba(p.line, p.muted, hover_t)
        };
        let card_shadow = lerp_shadow(p.shadow(), p.hover_shadow(), hover_t);
        let lift_y = if dock || frame.reduce_motion {
            0.0
        } else {
            -2.5 * hover_t
        };

        col()
            .id(("clip", i))
            .relative()
            .top(px(lift_y))
            .flex_none()
            .rounded(px(CARD_RADIUS))
            .bg(p.card)
            .border_1()
            .border_color(border_col)
            .shadow(vec![card_shadow])
            .cursor_pointer()
            .when(!dock, |v| v.w(px(m.width)).h(px(m.height)).px(px(m.pad)))
            .when(dock, |v| v.w_full().py(px(8.)).px(px(12.)).gap(px(4.)))
            .when(selected, |v| {
                v.border_2().border_color(p.brand).px(px(m.pad - 1.))
            })
            .active(move |v| v.bg(p.pressed))
            .on_hover(cx.listener(move |this, hovered: &bool, w, cx| {
                this.set_card_hovered(id, *hovered, w, cx);
            }))
            .when(is_image_like, |v| {
                v.child(
                    canvas(
                        move |bounds, _, _| {
                            bounds_map.borrow_mut().insert(id, bounds);
                        },
                        |_, _, _, _| {},
                    )
                    .absolute()
                    .inset_0()
                    .size_full(),
                )
            })
            .child(head)
            .child(body(card, dock, en, p, m))
            .when(!dock, |v| v.child(foot))
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, e: &MouseDownEvent, _, cx| {
                    cx.stop_propagation();
                    this.cancel_hover_preview(cx);
                    this.close_popovers();
                    if let Some(slot) = index {
                        this.selected = slot;
                    }
                    this.card_menu = Some(CardContextMenu {
                        clip_id: id,
                        pos: e.position,
                    });
                    cx.notify();
                }),
            )
            .on_click(cx.listener(move |this, e: &ClickEvent, _, cx| {
                if this.moved {
                    return;
                }
                this.cancel_hover_preview(cx);
                this.close_popovers();
                if dock || e.click_count() >= 2 {
                    let _ = this.actions.send(Action::Copy(id));
                } else if let Some(slot) = index {
                    this.selected = slot;
                    cx.notify();
                }
            }))
    }

    /// 居中列表单行条目（左栏升级为 48×38 清晰图片缩略图 + 分辨率/文件名/大小/来源/相对时间）。
    fn list_row(
        &self,
        i: usize,
        slot: usize,
        now: Instant,
        p: Palette,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let en = self.en();
        let selected = slot == self.selected;
        let card = &self.cards[i];
        let c = &card.clip;
        let id = c.id;
        let pinned = c.pinned;
        let hover_t = self.card_hover_t(id, now);
        let action_opacity = if selected { 1.0 } else { hover_t };
        let show_actions = selected || hover_t > 0.01 || self.hovered_clip == Some(id);
        let quick_action = QuickCardAction::for_clip(c);
        let is_image_file = image_files::is_single_image_file(c);
        let is_image_like = c.kind == Kind::Image || is_image_file;
        let pin_tip = if pinned {
            tr(en, "取消置顶", "Unpin")
        } else {
            tr(en, "置顶", "Pin")
        };
        let del_tip = tr(en, "删除", "Delete");
        let more_tip = tr(en, "更多操作", "More actions");
        let (glyph, color, label) = p.kind_localized(c.kind, en);
        let m = self.metrics();
        let app = c
            .source_app
            .as_deref()
            .unwrap_or(tr(en, "系统剪贴板", "System Clipboard"))
            .rsplit(['/', '\\'])
            .next()
            .unwrap_or_default()
            .trim_end_matches(".exe")
            .to_owned();
        let rel_time = format_relative_time(c.sort_hlc.physical_ms(), en);
        let value = c.preview_text.trim();

        // §5.2.1 嵌套圆角：父行 R=14、描边 1 + 内距 10 => d=11，短边 38 => 0.5R = 7.0；内图距 1px 描边同心减 1 => 6.0
        let thumb_frame_r = nested_corner_radius(CARD_RADIUS, CONTROL, 11.0, 38.0);
        let thumb_img_r = nested_corner_radius(thumb_frame_r, 0.0, 1.0, 36.0);
        let single_img_path = image_files::single_image_file_path(c);
        let missing_img_file = is_image_file && card.image_unavailable;

        let leading = if is_image_like {
            row()
                .flex_none()
                .w(px(48.))
                .h(px(38.))
                .justify_center()
                .rounded(px(thumb_frame_r))
                .overflow_hidden()
                .bg(p.paper)
                .border_1()
                .border_color(p.line)
                .when_some(card.preview.clone(), |v, image| {
                    v.child(
                        img(image)
                            .w(px(48.))
                            .h(px(38.))
                            .rounded(px(thumb_img_r))
                            .object_fit(ObjectFit::Cover),
                    )
                })
                .when(card.preview.is_none(), |v| {
                    v.child(
                        icon(if missing_img_file { FILE01 } else { IMAGE01 }, 18.)
                            .text_color(color),
                    )
                })
        } else {
            match c.kind {
                Kind::Color => div()
                    .flex_none()
                    .size(px(32.))
                    .rounded(px(CONTROL))
                    .bg(swatch(value).unwrap_or(p.paper))
                    .border_1()
                    .border_color(p.line),
                _ => row()
                    .flex_none()
                    .size(px(32.))
                    .justify_center()
                    .rounded(px(CONTROL))
                    .bg(p.paper)
                    .child(icon(glyph, 16.).text_color(color)),
            }
        };

        let dims_str = format_image_dims(card.dims);
        let size_str = format_bytes(c.total_size);
        let primary_text = if is_image_file {
            let fname = image_files::single_image_file_name(c)
                .unwrap_or_else(|| tr(en, "图片文件", "Image file").to_owned());
            match &dims_str {
                Some(d) => format!("{fname} · {d}"),
                None => fname,
            }
        } else {
            match c.kind {
                Kind::Image => match &dims_str {
                    Some(d) => format!("{app} · {d}"),
                    None => format!("{label} · {size_str}"),
                },
                Kind::Link => {
                    let (domain, path) = parse_link(value);
                    if path.is_empty() {
                        domain
                    } else {
                        format!("{domain}{path}")
                    }
                }
                Kind::Files => {
                    let files = image_files::parse_file_list(value);
                    if files.len() > 1 {
                        if en {
                            format!("{} files", files.len())
                        } else {
                            format!("{} 个文件", files.len())
                        }
                    } else {
                        files
                            .first()
                            .and_then(|p| p.file_name())
                            .map(|n| n.to_string_lossy().into_owned())
                            .unwrap_or_else(|| value.to_owned())
                    }
                }
                _ => value
                    .lines()
                    .find(|l| !l.trim().is_empty())
                    .unwrap_or(value)
                    .trim()
                    .to_owned(),
            }
        };

        let subtitle_text = if is_image_file {
            if missing_img_file {
                let parent = single_img_path
                    .as_ref()
                    .and_then(|par| par.parent())
                    .map(|par| par.display().to_string())
                    .filter(|s| !s.is_empty());
                match parent {
                    Some(dir) => format!("{} · {dir}", tr(en, "已失效", "Missing")),
                    None => format!(
                        "{} · {rel_time}",
                        tr(en, "文件已移动或删除", "File missing")
                    ),
                }
            } else if let Some(fsize) = card.file_size {
                format!(
                    "{} · {} · {rel_time}",
                    tr(en, "文件图", "Image file"),
                    format_bytes(fsize)
                )
            } else {
                format!("{} · {rel_time}", tr(en, "文件图", "Image file"))
            }
        } else if c.kind == Kind::Image {
            format!("{size_str} · {app} · {rel_time}")
        } else {
            format!("{app} · {label} · {rel_time}")
        };

        let row_bg = if selected {
            p.nav_active
        } else {
            lerp_rgba(p.card, p.hover, hover_t)
        };
        let row_border = if selected {
            p.brand
        } else {
            lerp_rgba(p.line, p.muted, hover_t)
        };

        row()
            .id(("list-clip", i))
            .relative()
            .flex_none()
            .w_full()
            .h(px(m.list_row))
            .px(px(10.))
            .gap(px(10.))
            .rounded(px(CARD_RADIUS))
            .bg(row_bg)
            .border_1()
            .border_color(row_border)
            .shadow(vec![p.shadow()])
            .cursor_pointer()
            .active(move |v| v.bg(p.pressed))
            .on_hover(cx.listener(move |this, hovered: &bool, w, cx| {
                this.set_card_hovered(id, *hovered, w, cx);
            }))
            .child(leading)
            .child(
                col()
                    .flex_1()
                    .min_w_0()
                    .gap(px(2.))
                    .child(
                        row()
                            .w_full()
                            .min_w_0()
                            .gap(px(6.))
                            .when_some(c.title.as_ref(), |v, title_str| {
                                v.child(
                                    div()
                                        .max_w(px(150.))
                                        .truncate()
                                        .text_size(px(BASE))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(if selected { p.brand } else { p.ink })
                                        .child(title_str.clone()),
                                )
                            })
                            .when_some(c.board.as_ref(), |v, board_str| {
                                v.child(
                                    div()
                                        .flex_none()
                                        .max_w(px(84.))
                                        .truncate()
                                        .px(px(6.))
                                        .py(px(1.))
                                        .rounded_full()
                                        .bg(p.nav_active)
                                        .text_size(px(10.))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(p.brand)
                                        .child(board_str.clone()),
                                )
                            })
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .when(matches!(c.kind, Kind::Code | Kind::Color), |v| {
                                        v.font(code_font())
                                    })
                                    .text_size(px(if c.title.is_some() {
                                        SMALL + 1.0
                                    } else {
                                        BASE
                                    }))
                                    .font_weight(if c.title.is_some() {
                                        FontWeight::NORMAL
                                    } else {
                                        FontWeight::MEDIUM
                                    })
                                    .text_color(if c.title.is_some() {
                                        p.muted
                                    } else if selected {
                                        p.brand
                                    } else {
                                        p.ink
                                    })
                                    .child(primary_text),
                            ),
                    )
                    .child(
                        div()
                            .truncate()
                            .text_size(px(SMALL))
                            .text_color(p.muted)
                            .child(subtitle_text),
                    ),
            )
            .child(
                row()
                    .flex_none()
                    .gap(px(6.))
                    .opacity(1.0 - action_opacity)
                    .when(pinned, |v| v.child(icon(PIN, 13.).text_color(p.brand)))
                    .when(slot < 9, |v| {
                        v.child(
                            div()
                                .rounded(px(6.))
                                .px(px(6.))
                                .py(px(2.))
                                .bg(p.paper)
                                .border_1()
                                .border_color(if selected { p.brand } else { p.line })
                                .text_size(px(SMALL))
                                .text_color(if selected { p.brand } else { p.muted })
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(format!("Ctrl+{}", slot + 1)),
                        )
                    }),
            )
            .when(show_actions, |v| {
                v.child(
                    row()
                        .absolute()
                        .right(px(10.))
                        .top(px((m.list_row - ACTION) / 2.))
                        .gap(px(2.))
                        .bg(row_bg)
                        .rounded_full()
                        .opacity(action_opacity)
                        .when_some(quick_action, |r, qa| {
                            let q_tip = qa.tooltip(en);
                            r.child(
                                icon_button(
                                    ("lquick", i),
                                    qa.icon_data(),
                                    ACTION,
                                    14.,
                                    false,
                                    false,
                                    p,
                                )
                                .tooltip(move |w, cx| Tooltip::new(q_tip).build(w, cx))
                                .on_click(cx.listener(
                                    move |this, _, w, cx| {
                                        cx.stop_propagation();
                                        this.run_quick_action(id, w, cx);
                                    },
                                )),
                            )
                        })
                        .child(
                            icon_button(("lpin", i), PIN, ACTION, 14., pinned, false, p)
                                .tooltip(move |w, cx| Tooltip::new(pin_tip).build(w, cx))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    let _ = this.actions.send(Action::Pin(id, !pinned));
                                })),
                        )
                        .child(
                            icon_button(("ldel", i), DELETE02, ACTION, 14., false, true, p)
                                .tooltip(move |w, cx| Tooltip::new(del_tip).build(w, cx))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    let _ = this.actions.send(Action::Delete(id));
                                })),
                        )
                        .child(
                            icon_button(
                                ("lmore", i),
                                MORE_HORIZONTAL,
                                ACTION,
                                14.,
                                false,
                                false,
                                p,
                            )
                            .tooltip(move |w, cx| Tooltip::new(more_tip).build(w, cx))
                            .on_click(cx.listener(
                                move |this, e: &ClickEvent, _, cx| {
                                    cx.stop_propagation();
                                    this.close_popovers();
                                    this.selected = slot;
                                    this.card_menu = Some(CardContextMenu {
                                        clip_id: id,
                                        pos: e.position(),
                                    });
                                    cx.notify();
                                },
                            )),
                        ),
                )
            })
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, e: &MouseDownEvent, _, cx| {
                    cx.stop_propagation();
                    this.close_popovers();
                    this.selected = slot;
                    this.card_menu = Some(CardContextMenu {
                        clip_id: id,
                        pos: e.position,
                    });
                    cx.notify();
                }),
            )
            .on_click(cx.listener(move |this, e: &ClickEvent, _, cx| {
                this.close_popovers();
                if e.click_count() >= 2 {
                    let _ = this.actions.send(Action::Copy(id));
                } else {
                    this.selected = slot;
                    cx.notify();
                }
            }))
    }

    fn empty(&self, p: Palette, cx: &Context<Self>) -> Div {
        let en = self.en();
        let query = self.input.read(cx).value();
        let filtered = !query.is_empty() || self.tab != 0;
        let labels = tab_labels(en);
        let text = if self.failed {
            tr(en, "操作失败，请重试", "Action failed, please retry").into()
        } else if filtered {
            let term: String = if !query.is_empty() {
                query.to_string()
            } else if self.tab == 6 {
                match &self.custom_group_filter {
                    CustomGroupFilter::All => labels[6].to_owned(),
                    CustomGroupFilter::Ungrouped => tr(en, "未分组", "Ungrouped").to_owned(),
                    CustomGroupFilter::Group(name) => name.clone(),
                }
            } else {
                labels[self.tab.min(labels.len() - 1)].to_owned()
            };
            if en {
                format!("No clips matching \"{term}\"")
            } else {
                format!("没找到「{term}」相关的内容")
            }
        } else {
            tr(
                en,
                "复制点什么，Orava 会帮你收好",
                "Copy anything and Orava will keep it here",
            )
            .into()
        };
        let hint = if filtered {
            tr(en, "清除筛选", "Clear filters").to_owned()
        } else if en {
            format!("Press {} anytime to toggle panel", self.settings.shortcut)
        } else {
            format!("按下 {} 随时呼出或隐藏面板", self.settings.shortcut)
        };
        let is_color_empty = self.tab == 5 && !self.failed;
        col()
            .size_full()
            .items_center()
            .justify_center()
            .gap(px(8.))
            .child(img(self.images[if filtered { 2 } else { 1 }].clone()).size(px(64.)))
            .child(div().text_size(px(15.)).truncate().child(text))
            .when(is_color_empty, |v| {
                v.child(
                    row()
                        .id("empty-color-pick")
                        .h(px(30.))
                        .px(px(14.))
                        .gap(px(6.))
                        .rounded_full()
                        .bg(p.brand)
                        .text_size(px(12.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(p.switch_fg)
                        .cursor_pointer()
                        .hover(|s| s.opacity(0.92))
                        .active(|s| s.opacity(0.84).mt(px(0.5)))
                        .child(icon(COLORPICKER, 14.).text_color(p.switch_fg))
                        .child(tr(en, "屏幕取色", "Pick color"))
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.launch_color_picker(CaptureTrigger::PanelButton, cx);
                        })),
                )
            })
            .child(
                div()
                    .id("clear-filters")
                    .text_size(px(12.))
                    .text_color(p.muted)
                    .cursor_pointer()
                    .child(hint)
                    .on_click(cx.listener(|this, _, w, cx| {
                        this.tab = 0;
                        this.custom_group_filter = CustomGroupFilter::All;
                        this.input.update(cx, |input, cx| {
                            input.set_value("", w, cx);
                            input.focus(w, cx)
                        });
                        this.reset(cx)
                    })),
            )
    }

    fn shift_with_max(&mut self, x: Pixels, max_scroll: Pixels, cx: &mut Context<Self>) {
        let bound = self.scroll.max_offset().x.max(max_scroll);
        let clamped = x.clamp(-bound, px(0.));
        self.smooth_scroll.snap(f32::from(clamped));
        self.scroll.set_offset(point(clamped, px(0.)));
        cx.notify();
    }

    fn shift_y_with_max(&mut self, y: Pixels, max_scroll: Pixels, cx: &mut Context<Self>) {
        let bound = self.scroll.max_offset().y.max(max_scroll);
        let clamped = y.clamp(-bound, px(0.));
        self.smooth_scroll.snap(f32::from(clamped));
        self.scroll.set_offset(point(px(0.), clamped));
        cx.notify();
    }

    // 左右/上下占位保持滚动范围不变，仅创建可视卡片及相邻的两个缓冲卡位。
    fn visible_range(&self, count: usize, w: &Window) -> std::ops::Range<usize> {
        let m = self.metrics();
        if self.is_list() {
            let list_h =
                centered_list_viewport_height(self.shell_height(w), self.is_custom_tab()).max(1.);
            vertical_visible_range(
                count,
                m.list_row + ROW_GAP,
                -f32::from(self.scroll.offset().y),
                list_h,
            )
        } else {
            let step = px(m.width + m.gap);
            let left = -self.scroll.offset().x;
            let start = ((left / step).floor() as usize)
                .saturating_sub(2)
                .min(count);
            let end = (((left + px(self.shell_width(w))) / step).ceil() as usize + 2).min(count);
            start..end
        }
    }

    fn previews(&mut self, ids: &[usize]) {
        let mut needed = std::collections::HashSet::new();
        for &i in ids {
            let clip = &self.cards[i].clip;
            if image_files::is_image_like_clip(clip)
                && (!clip.sensitive || self.settings.show_sensitive_previews)
            {
                needed.insert(clip.id);
                if !self.requested.contains(&clip.id) {
                    let _ = self.actions.send(Action::Preview(clip.id));
                }
            }
        }
        if self.requested != needed {
            for card in &mut self.cards {
                if !needed.contains(&card.clip.id) {
                    card.preview = None;
                }
            }
            self.requested = needed;
        }
    }

    /// 居中列表右栏实时预览同步：切换选中项或退化单栏时立即 `w.drop_image` 释放旧纹理，按当前选中项后台按需加载高清预览/全文。
    fn sync_split_preview(&mut self, selected_idx: Option<usize>, active: bool, w: &mut Window) {
        if !active {
            if self.split_preview_clip_id.is_some() || self.split_preview_image.is_some() {
                self.clear_split_preview(w);
            }
            return;
        }
        let target_id = selected_idx.map(|idx| self.cards[idx].clip.id);
        if self.split_preview_clip_id == target_id {
            return;
        }
        self.clear_split_preview(w);
        let Some(idx) = selected_idx else {
            return;
        };
        let clip = &self.cards[idx].clip;
        let cid = clip.id;
        self.split_preview_clip_id = Some(cid);
        let req_gen = self.split_preview_gen;
        if clip.sensitive && !self.settings.show_sensitive_previews {
            return;
        }
        if image_files::is_image_like_clip(clip) {
            if !self.cards[idx].image_unavailable {
                let _ = self.actions.send(Action::LoadClipRenderImage {
                    id: cid,
                    target: RenderPreviewTarget::SplitPane(req_gen),
                    max_edge: 1024,
                });
            }
        } else if matches!(
            clip.kind,
            Kind::Text | Kind::RichText | Kind::Code | Kind::Link | Kind::Files
        ) {
            let _ = self.actions.send(Action::LoadSplitText {
                id: cid,
                generation: req_gen,
            });
        }
    }

    /// 居中列表右栏（Raycast / EcoPaste 风格实时预览区）：随 `self.selected` 0ms 切换，严格遵守暖灰暗色 `R >= B` 与 §5.2.1 嵌套圆角。
    fn split_preview_pane(
        &self,
        selected_idx: Option<usize>,
        p: Palette,
        cx: &Context<Self>,
    ) -> Div {
        let en = self.en();
        let pane_pad = 12.0;
        // §5.2.1 嵌套圆角：父面板右栏卡片 R=14、描边 1 + 内距 12 => d=13
        let inner_r = nested_corner_radius(CARD_RADIUS, CONTROL, pane_pad + 1.0, 120.0);
        let btn_r = nested_corner_radius(CARD_RADIUS, CONTROL, pane_pad + 1.0, 28.0);

        let container = col()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .h_full()
            .p(px(pane_pad))
            .gap(px(10.))
            .rounded(px(CARD_RADIUS))
            .bg(p.card)
            .border_1()
            .border_color(p.line)
            .shadow(vec![p.shadow()])
            .overflow_hidden();

        let Some(idx) = selected_idx else {
            return container.items_center().justify_center().child(
                div().text_size(px(12.)).text_color(p.muted).child(tr(
                    en,
                    "选择左侧任意记录实时预览",
                    "Select a clip to preview",
                )),
            );
        };

        let card = &self.cards[idx];
        let c = &card.clip;
        let id = c.id;
        let is_image_file = image_files::is_single_image_file(c);
        let is_image_like = c.kind == Kind::Image || is_image_file;
        let (glyph, kind_color, kind_label) = p.kind_localized(c.kind, en);
        let app = c
            .source_app
            .as_deref()
            .unwrap_or(tr(en, "系统剪贴板", "System Clipboard"))
            .rsplit(['/', '\\'])
            .next()
            .unwrap_or_default()
            .trim_end_matches(".exe")
            .to_owned();
        let rel_time = format_relative_time(c.sort_hlc.physical_ms(), en);
        let size_str = format_bytes(c.total_size);
        let sensitive_hidden = c.sensitive && !self.settings.show_sensitive_previews;

        let action_btn = |el_id: &'static str,
                          glyph_svg: &'static [u8],
                          label: &'static str,
                          primary: bool| {
            row()
                .id(el_id)
                .flex_none()
                .h(px(28.))
                .px(px(10.))
                .gap(px(5.))
                .rounded(px(btn_r))
                .cursor_pointer()
                .text_size(px(SMALL + 0.5))
                .font_weight(if primary {
                    FontWeight::SEMIBOLD
                } else {
                    FontWeight::MEDIUM
                })
                .bg(if primary { p.brand } else { p.track })
                .border_1()
                .border_color(if primary { p.brand } else { p.line })
                .text_color(if primary { p.switch_fg } else { p.ink })
                .hover(move |s| {
                    if primary {
                        s.opacity(0.92)
                    } else {
                        s.bg(p.hover).border_color(p.brand).text_color(p.brand)
                    }
                })
                .active(move |s| s.bg(p.pressed).opacity(0.9))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .child(icon(glyph_svg, 13.).text_color(if primary { p.switch_fg } else { p.brand }))
                .child(label)
        };

        let meta_badges = row()
            .flex_none()
            .w_full()
            .min_w_0()
            .flex_wrap()
            .gap(px(6.))
            .when_some(c.title.as_ref(), |v, t| {
                v.child(
                    div()
                        .max_w(px(200.))
                        .truncate()
                        .text_size(px(12.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(p.ink)
                        .child(t.clone()),
                )
            })
            .when_some(c.board.as_ref(), |v, b| {
                v.child(
                    div()
                        .flex_none()
                        .px(px(7.))
                        .py(px(1.))
                        .rounded_full()
                        .bg(p.nav_active)
                        .text_size(px(10.5))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(p.brand)
                        .child(b.clone()),
                )
            })
            .when(c.pinned, |v| {
                v.child(
                    row()
                        .flex_none()
                        .gap(px(3.))
                        .px(px(6.))
                        .py(px(1.))
                        .rounded_full()
                        .bg(p.track)
                        .text_size(px(10.5))
                        .text_color(p.brand)
                        .child(icon(PIN, 11.).text_color(p.brand))
                        .child(tr(en, "置顶", "Pinned")),
                )
            });

        if is_image_like {
            let single_img_path = image_files::single_image_file_path(c);
            let missing_file = is_image_file && card.image_unavailable;
            let hi_res = self
                .split_preview_image
                .as_ref()
                .filter(|(cid, _, _, _)| *cid == id);
            let dims = hi_res.map(|(_, _, w, h)| (*w, *h)).or(card.dims);
            let dims_text = dims.map(|(w, h)| format!("{w} × {h}"));
            let file_name = single_img_path
                .as_ref()
                .and_then(|path| path.file_name())
                .map(|n| n.to_string_lossy().trim().to_owned())
                .filter(|n| !n.is_empty());
            let full_path_str = single_img_path
                .as_ref()
                .map(|path| path.display().to_string())
                .filter(|s| !s.is_empty());
            let img_inner_r = nested_corner_radius(inner_r, 4.0, 9.0, 120.0);

            let stage = row()
                .flex_1()
                .min_h_0()
                .w_full()
                .justify_center()
                .rounded(px(inner_r))
                .bg(p.paper)
                .border_1()
                .border_color(p.line)
                .overflow_hidden()
                .p(px(8.))
                .when(sensitive_hidden, |v| {
                    v.child(
                        col()
                            .items_center()
                            .gap(px(8.))
                            .child(icon(VIEW_OFF, 28.).text_color(p.muted))
                            .child(div().text_size(px(12.)).text_color(p.muted).child(tr(
                                en,
                                "敏感图片已隐藏",
                                "Sensitive image hidden",
                            ))),
                    )
                })
                .when(!sensitive_hidden && missing_file, |v| {
                    v.child(
                        col()
                            .w_full()
                            .px(px(12.))
                            .items_center()
                            .gap(px(8.))
                            .child(icon(FILE01, 28.).text_color(p.muted))
                            .when_some(file_name.clone(), |c_el, fname| {
                                c_el.child(
                                    div()
                                        .max_w_full()
                                        .truncate()
                                        .text_size(px(BASE))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(p.ink)
                                        .child(fname),
                                )
                            })
                            .child(
                                div()
                                    .text_size(px(11.5))
                                    .text_color(p.muted)
                                    .text_center()
                                    .child(tr(
                                        en,
                                        "原图片文件已移动、删除或超出 20 MB 预览限制",
                                        "Image file moved, deleted, or exceeds 20 MB preview limit",
                                    )),
                            )
                            .when_some(full_path_str.clone(), |c_el, fpath| {
                                c_el.child(
                                    div()
                                        .w_full()
                                        .px(px(10.))
                                        .py(px(6.))
                                        .rounded(px(6.))
                                        .bg(p.card)
                                        .border_1()
                                        .border_color(p.line)
                                        .font(code_font())
                                        .text_size(px(10.5))
                                        .text_color(p.muted)
                                        .child(fpath),
                                )
                            }),
                    )
                })
                .when(!sensitive_hidden && !missing_file, |v| {
                    if let Some((_, render_img, _, _)) = hi_res {
                        v.child(
                            img(render_img.clone())
                                .size_full()
                                .rounded(px(img_inner_r))
                                .object_fit(ObjectFit::Contain),
                        )
                    } else if let Some(thumb) = card.preview.clone() {
                        v.child(
                            img(thumb)
                                .size_full()
                                .rounded(px(img_inner_r))
                                .object_fit(ObjectFit::Contain),
                        )
                    } else {
                        v.child(icon(IMAGE01, 32.).text_color(p.muted))
                    }
                });

            let mut info_parts = Vec::new();
            if let Some(d) = dims_text {
                info_parts.push(d);
            }
            if is_image_file {
                if let Some(fsize) = card.file_size {
                    info_parts.push(format_bytes(fsize));
                }
            } else {
                info_parts.push(size_str);
            }
            if let Some(fname) = file_name {
                info_parts.push(fname);
            } else {
                info_parts.push(app);
            }
            info_parts.push(rel_time);

            return container
                .child(stage)
                .when(c.title.is_some() || c.board.is_some() || c.pinned, |v| {
                    v.child(meta_badges)
                })
                .child(
                    div()
                        .flex_none()
                        .truncate()
                        .font(code_font())
                        .text_size(px(SMALL))
                        .text_color(p.muted)
                        .child(info_parts.join(" · ")),
                )
                .when(!missing_file, |v| {
                    v.child(
                        row()
                            .flex_none()
                            .w_full()
                            .flex_wrap()
                            .gap(px(6.))
                            .child(
                                action_btn(
                                    "split-img-ocr",
                                    OCR_SCAN,
                                    tr(en, "提字 OCR", "OCR"),
                                    false,
                                )
                                .on_click(cx.listener(
                                    move |this, _, w, cx| {
                                        cx.stop_propagation();
                                        this.dismiss_for_external_card_action(w, cx);
                                        let _ = this.actions.send(Action::OcrClip {
                                            id,
                                            silent_copy: false,
                                        });
                                    },
                                )),
                            )
                            .child(
                                action_btn("split-img-pin", PIN, tr(en, "钉到桌面", "Pin"), false)
                                    .on_click(cx.listener(move |this, _, w, cx| {
                                        cx.stop_propagation();
                                        this.dismiss_for_external_card_action(w, cx);
                                        let _ = this.actions.send(Action::PinImageClip(id));
                                    })),
                            )
                            .child(
                                action_btn(
                                    "split-img-zoom",
                                    ARROWEXPAND01,
                                    tr(en, "查看大图", "Zoom"),
                                    true,
                                )
                                .on_click(cx.listener(
                                    move |this, _, _, cx| {
                                        cx.stop_propagation();
                                        let _ = this.actions.send(Action::LoadClipImage(id));
                                    },
                                )),
                            ),
                    )
                });
        }

        if c.kind == Kind::Color {
            let value = c.preview_text.trim();
            let parsed_rgb = smart_actions::parse_color_rgb(value);
            let swatch_bg = swatch(value).unwrap_or(p.paper);
            let color_rows: Vec<(&'static str, String)> = if let Some(rgb_val) = parsed_rgb {
                vec![
                    ("HEX", smart_actions::format_hex(rgb_val)),
                    ("RGB", smart_actions::format_rgb(rgb_val)),
                    ("HSL", smart_actions::format_hsl(rgb_val)),
                ]
            } else {
                vec![("RAW", value.to_owned())]
            };

            return container
                .child(
                    div()
                        .flex_none()
                        .w_full()
                        .h(px(156.))
                        .rounded(px(inner_r))
                        .bg(swatch_bg)
                        .border_1()
                        .border_color(p.line),
                )
                .child(
                    col().flex_1().min_h_0().w_full().gap(px(6.)).children(
                        color_rows
                            .into_iter()
                            .enumerate()
                            .map(|(r_idx, (fmt_label, val))| {
                                let val_copy = val.clone();
                                row()
                                    .id(("split-color-row", r_idx))
                                    .flex_none()
                                    .w_full()
                                    .h(px(34.))
                                    .px(px(10.))
                                    .justify_between()
                                    .gap(px(8.))
                                    .rounded(px(btn_r))
                                    .bg(p.paper)
                                    .border_1()
                                    .border_color(p.line)
                                    .cursor_pointer()
                                    .hover(move |s| s.bg(p.hover).border_color(p.brand))
                                    .active(move |s| s.bg(p.pressed))
                                    .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                        cx.stop_propagation()
                                    })
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        cx.stop_propagation();
                                        let toast = if this.en() {
                                            format!("Copied {fmt_label}: {val_copy}")
                                        } else {
                                            format!("已复制 {fmt_label}：{val_copy}")
                                        };
                                        let _ = this.actions.send(Action::CopyTextDirect {
                                            text: val_copy.clone(),
                                            paste: false,
                                            toast: Some(toast),
                                            record_in_history: false,
                                        });
                                    }))
                                    .child(
                                        div()
                                            .flex_none()
                                            .w(px(34.))
                                            .text_size(px(10.5))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(p.muted)
                                            .child(fmt_label),
                                    )
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .truncate()
                                            .font(code_font())
                                            .text_size(px(12.5))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(p.ink)
                                            .child(val),
                                    )
                                    .child(icon(COPY01, 13.).text_color(p.muted))
                            }),
                    ),
                )
                .when(c.title.is_some() || c.board.is_some() || c.pinned, |v| {
                    v.child(meta_badges)
                })
                .child(
                    div()
                        .flex_none()
                        .truncate()
                        .text_size(px(SMALL))
                        .text_color(p.muted)
                        .child(format!("{app} · {kind_label} · {rel_time}")),
                );
        }

        if c.kind == Kind::Files {
            let full_raw = self
                .split_preview_text
                .as_ref()
                .filter(|(cid, _)| *cid == id)
                .map(|(_, t)| t.as_str())
                .unwrap_or(&c.preview_text);
            let files = image_files::parse_file_list(full_raw);
            let file_count_label = if en {
                format!("{} files", files.len())
            } else {
                format!("{} 个文件", files.len())
            };

            return container
                .child(
                    row()
                        .flex_none()
                        .gap(px(6.))
                        .child(icon(glyph, 15.).text_color(kind_color))
                        .child(
                            div()
                                .text_size(px(BASE))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(p.ink)
                                .child(file_count_label),
                        ),
                )
                .child(
                    col()
                        .id("split-files-scroll")
                        .flex_1()
                        .min_w_0()
                        .min_h_0()
                        .w_full()
                        .p(px(8.))
                        .gap(px(6.))
                        .rounded(px(inner_r))
                        .bg(p.paper)
                        .border_1()
                        .border_color(p.line)
                        .track_scroll(&self.split_preview_scroll)
                        .overflow_y_scroll()
                        .children(files.into_iter().enumerate().map(|(f_idx, path)| {
                            let fname = path
                                .file_name()
                                .map(|n| n.to_string_lossy().into_owned())
                                .unwrap_or_else(|| path.display().to_string());
                            let parent = path
                                .parent()
                                .map(|par| par.display().to_string())
                                .unwrap_or_default();
                            row()
                                .id(("split-file-row", f_idx))
                                .flex_none()
                                .w_full()
                                .gap(px(8.))
                                .p(px(6.))
                                .rounded(px(6.))
                                .bg(p.card)
                                .border_1()
                                .border_color(p.line)
                                .child(icon(FILE01, 15.).text_color(kind_color))
                                .child(
                                    col()
                                        .flex_1()
                                        .min_w_0()
                                        .gap(px(1.))
                                        .child(
                                            div()
                                                .truncate()
                                                .text_size(px(12.))
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(p.ink)
                                                .child(fname),
                                        )
                                        .when(!parent.is_empty(), |v| {
                                            v.child(
                                                div()
                                                    .truncate()
                                                    .font(code_font())
                                                    .text_size(px(10.5))
                                                    .text_color(p.muted)
                                                    .child(parent),
                                            )
                                        }),
                                )
                        })),
                )
                .when(c.title.is_some() || c.board.is_some() || c.pinned, |v| {
                    v.child(meta_badges)
                })
                .child(
                    div()
                        .flex_none()
                        .truncate()
                        .text_size(px(SMALL))
                        .text_color(p.muted)
                        .child(format!("{app} · {size_str} · {rel_time}")),
                );
        }

        // 文本 / 富文本 / 代码 / 链接：实时展示完整多行内容 + 字符数/来源 + 编辑/打开动作
        let full_text = if sensitive_hidden {
            tr(en, "敏感内容已隐藏", "Sensitive content hidden").to_owned()
        } else {
            self.split_preview_text
                .as_ref()
                .filter(|(cid, _)| *cid == id)
                .map(|(_, t)| t.clone())
                .unwrap_or_else(|| c.preview_text.clone())
        };
        let char_count = full_text.chars().count();
        let count_str = if en {
            format!("{char_count} chars")
        } else {
            format!("{char_count} 字符")
        };
        let is_code = c.kind == Kind::Code;
        let is_link = c.kind == Kind::Link;

        container
            .when(is_link && !sensitive_hidden, |v| {
                let (domain, _) = parse_link(&full_text);
                v.child(
                    row()
                        .flex_none()
                        .gap(px(6.))
                        .child(icon(glyph, 15.).text_color(kind_color))
                        .child(
                            div()
                                .min_w_0()
                                .flex_1()
                                .truncate()
                                .text_size(px(14.))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(p.ink)
                                .child(domain),
                        ),
                )
            })
            .child(
                div()
                    .id("split-text-scroll")
                    .flex_1()
                    .min_w_0()
                    .min_h_0()
                    .w_full()
                    .p(px(10.))
                    .rounded(px(inner_r))
                    .bg(p.paper)
                    .border_1()
                    .border_color(p.line)
                    .track_scroll(&self.split_preview_scroll)
                    .overflow_y_scroll()
                    .when(is_code || is_link, |v| v.font(code_font()))
                    .text_size(px(if is_code { 12. } else { BASE }))
                    .line_height(px(if is_code { 18. } else { 20. }))
                    .text_color(if sensitive_hidden {
                        p.muted
                    } else if is_code {
                        p.code
                    } else {
                        p.ink
                    })
                    .child(full_text),
            )
            .when(c.title.is_some() || c.board.is_some() || c.pinned, |v| {
                v.child(meta_badges)
            })
            .child(
                row()
                    .flex_none()
                    .w_full()
                    .justify_between()
                    .gap(px(8.))
                    .child(
                        div()
                            .min_w_0()
                            .flex_1()
                            .truncate()
                            .text_size(px(SMALL))
                            .text_color(p.muted)
                            .child(format!("{count_str} · {app} · {rel_time}")),
                    )
                    .child(
                        row()
                            .flex_none()
                            .gap(px(6.))
                            .when(is_link, |v| {
                                v.child(
                                    action_btn(
                                        "split-open-link",
                                        LINK_SQUARE02,
                                        tr(en, "浏览器打开", "Open"),
                                        true,
                                    )
                                    .on_click(cx.listener(
                                        move |this, _, w, cx| {
                                            cx.stop_propagation();
                                            this.dismiss_for_external_card_action(w, cx);
                                            let _ = this.actions.send(Action::OpenLink(id));
                                        },
                                    )),
                                )
                            })
                            .when(!is_link, |v| {
                                v.child(
                                    action_btn(
                                        "split-edit-text",
                                        PENCIL,
                                        tr(en, "编辑", "Edit"),
                                        false,
                                    )
                                    .on_click(cx.listener(
                                        move |this, _, _, cx| {
                                            cx.stop_propagation();
                                            let _ = this.actions.send(Action::LoadClipText(id));
                                        },
                                    )),
                                )
                            }),
                    ),
            )
    }

    fn strip(
        &self,
        ids: &[usize],
        range: std::ops::Range<usize>,
        max_scroll: f32,
        frame: FrameMotion,
        p: Palette,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let m = self.metrics();
        let blank = |slots: usize| {
            div()
                .flex_none()
                .w(px((m.width + m.gap) * slots as f32 - m.gap))
        };
        let strip_h = bottom_panel_vertical_budget(m.height, self.is_custom_tab()).strip_h;
        row()
            .id("history")
            .flex_none()
            .w_full()
            .h(px(strip_h))
            .gap(px(m.gap))
            .track_scroll(&self.scroll)
            .overflow_x_scroll()
            .on_scroll(cx.listener(move |this, e: &ScrollEvent, _, cx| {
                this.cancel_hover_preview(cx);
                let d = e.delta.pixel_delta(px(48.));
                cx.stop_propagation();
                let delta = f32::from(if d.y.abs() > d.x.abs() { d.y } else { d.x });
                let bound = f32::from(this.scroll.max_offset().x).max(max_scroll);
                let reduce = motion::should_reduce_motion(cx);
                let now = Instant::now();
                if !this.smooth_scroll.is_active() {
                    this.smooth_scroll.snap(f32::from(this.scroll.offset().x));
                }
                this.smooth_scroll
                    .add_delta(delta, -bound, 0.0, now, reduce);
                if reduce {
                    this.scroll
                        .set_offset(point(px(this.smooth_scroll.current()), px(0.)));
                }
                cx.notify();
            }))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, e: &MouseDownEvent, _, cx| {
                    this.cancel_hover_preview(cx);
                    let cur_x = this.scroll.offset().x;
                    this.smooth_scroll.snap(f32::from(cur_x));
                    this.drag = Some((e.position.x, cur_x));
                    this.moved = false;
                }),
            )
            .when(ids.is_empty(), |v| v.child(self.empty(p, cx)))
            .when(range.start > 0, |v| v.child(blank(range.start)))
            .children(
                range
                    .clone()
                    .map(|n| self.card(ids[n], Some(n), frame, p, cx)),
            )
            .when(range.end < ids.len(), |v| {
                v.child(blank(ids.len() - range.end))
            })
    }

    fn list_strip(
        &self,
        ids: &[usize],
        range: std::ops::Range<usize>,
        max_scroll: f32,
        now: Instant,
        p: Palette,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let m = self.metrics();
        let blank = |slots: usize| {
            div()
                .flex_none()
                .h(px((m.list_row + ROW_GAP) * slots as f32 - ROW_GAP))
        };
        col()
            .id("list-history")
            .flex_1()
            .min_w_0()
            .min_h_0()
            .h_full()
            .gap(px(ROW_GAP))
            .track_scroll(&self.scroll)
            .overflow_y_scroll()
            .on_scroll(cx.listener(move |this, e: &ScrollEvent, _, cx| {
                this.cancel_hover_preview(cx);
                let d = e.delta.pixel_delta(px(48.));
                cx.stop_propagation();
                let delta = f32::from(d.y);
                let bound = f32::from(this.scroll.max_offset().y).max(max_scroll);
                let reduce = motion::should_reduce_motion(cx);
                let now = Instant::now();
                if !this.smooth_scroll.is_active() {
                    this.smooth_scroll.snap(f32::from(this.scroll.offset().y));
                }
                this.smooth_scroll
                    .add_delta(delta, -bound, 0.0, now, reduce);
                if reduce {
                    this.scroll
                        .set_offset(point(px(0.), px(this.smooth_scroll.current())));
                }
                cx.notify();
            }))
            .when(ids.is_empty(), |v| v.child(self.empty(p, cx)))
            .when(range.start > 0, |v| v.child(blank(range.start)))
            .children(range.clone().map(|n| self.list_row(ids[n], n, now, p, cx)))
            .when(range.end < ids.len(), |v| {
                v.child(blank(ids.len() - range.end))
            })
    }

    /// 居中列表右侧竖向时间轴（严格对照 `timeline.css` `[data-orientation='vertical']`）。
    fn vertical_timeline(
        &self,
        model: &TimelineModel,
        max_scroll: f32,
        p: Palette,
        w: &Window,
        cx: &Context<Self>,
    ) -> Div {
        let en = self.en();
        let enabled = model.count > 1 && max_scroll > 1.0;
        let rail = self.rail_length(w);
        let origin_y = self.vertical_track_origin_y();
        let offset = (-f32::from(self.scroll.offset().y)).clamp(0., max_scroll);
        let position = if enabled {
            model.position_for_index((offset / max_scroll) * (model.count - 1) as f32)
        } else {
            0.0
        };
        let span = model.span().max(1) as f32;
        let tick_gap = model.tick_gap(rail);
        let label_gap = model.vertical_label_gap(rail);
        let thumb_y = rail * position;
        let (thumb_w, thumb_h) = if self.seeking {
            (10.0, 24.0)
        } else {
            (8.0, 20.0)
        };
        let show_bubble = enabled && (self.seeking || self.timeline_hover);
        let bubble_text = model.bubble_text_lang(position, en);

        let mut marks = Vec::new();
        let mut labels = Vec::new();
        if enabled {
            for (idx, bucket) in model.buckets.iter().enumerate() {
                if idx % tick_gap != 0 {
                    continue;
                }
                let frac = (idx as f32 / span).clamp(0.0, 1.0);
                let my = rail * frac;
                let is_month = bucket.tier == Tier::Month;
                let ring = if is_month { 7.0 } else { 6.0 };
                marks.push(
                    div()
                        .absolute()
                        .left(px(2.0 - ring / 2.0))
                        .top(px(my - ring / 2.0))
                        .size(px(ring))
                        .rounded_full()
                        .bg(if is_month { p.code } else { p.edge })
                        .border_1()
                        .border_color(p.solid),
                );
                if idx % label_gap == 0 && (frac < 0.96 || idx == 0) {
                    let short = model.short_label_lang(bucket, en);
                    labels.push(
                        div()
                            .absolute()
                            .right(px(16.))
                            .top(px((12. + my - 7.).clamp(2., (rail + 4.).max(2.))))
                            .text_size(px(10.))
                            .line_height(px(14.))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(p.muted)
                            .whitespace_nowrap()
                            .child(short),
                    );
                }
            }
        }

        let track = div()
            .relative()
            .ml(px(TIMELINE_SIDE_W - 12.))
            .my(px(12.))
            .w(px(4.))
            .h(px(rail))
            .rounded_full()
            .bg(p.track)
            .border_1()
            .border_color(p.line)
            .child(
                div()
                    .absolute()
                    .top_0()
                    .left_0()
                    .right_0()
                    .h(px(thumb_y))
                    .rounded_full()
                    .bg(p.brand)
                    .opacity(0.72),
            )
            .children(marks)
            .child(
                col()
                    .absolute()
                    .left(px(2.0 - thumb_w / 2.0))
                    .top(px(thumb_y - thumb_h / 2.0))
                    .w(px(thumb_w))
                    .h(px(thumb_h))
                    .rounded_full()
                    .bg(if self.seeking { p.pressed } else { p.card })
                    .border_1()
                    .border_color(p.edge)
                    .shadow(vec![p.shadow()])
                    .items_center()
                    .justify_center()
                    .gap(px(2.))
                    .children((0..3).map(|_| div().w(px(4.)).h(px(1.)).bg(p.brand))),
            );

        let model_click = model.clone();
        div()
            .relative()
            .flex_none()
            .w(px(TIMELINE_SIDE_W))
            .h_full()
            .when(enabled, |v| {
                v.child(
                    div()
                        .id("vertical-timeline")
                        .relative()
                        .size_full()
                        .when(self.seeking, |s| s.cursor_grabbing())
                        .when(!self.seeking, |s| s.cursor_grab())
                        .on_hover(cx.listener(|this, hovered: &bool, _, cx| {
                            if this.timeline_hover != *hovered {
                                this.timeline_hover = *hovered;
                                cx.notify();
                            }
                        }))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, e: &MouseDownEvent, _, cx| {
                                cx.stop_propagation();
                                this.seeking = true;
                                let raw =
                                    ((f32::from(e.position.y) - origin_y) / rail).clamp(0.0, 1.0);
                                this.set_timeline_position(&model_click, raw, max_scroll, cx);
                            }),
                        )
                        .child(track)
                        .children(labels)
                        .when(show_bubble, |s| {
                            s.child(
                                div()
                                    .absolute()
                                    .right(px(TIMELINE_SIDE_W + 4.))
                                    .top(px((12. + thumb_y - 14.).clamp(4., (rail - 16.).max(4.))))
                                    .px(px(12.))
                                    .py(px(4.))
                                    .rounded_full()
                                    .bg(p.card)
                                    .border_1()
                                    .border_color(p.line)
                                    .shadow(vec![p.popover_shadow()])
                                    .text_size(px(12.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(p.ink)
                                    .whitespace_nowrap()
                                    .child(bubble_text),
                            )
                        }),
                )
            })
    }

    /// 严格对照 ClipTimeline.tsx / timelineScale.ts / timeline.css：保留固定 32px 高度，渲染轨道、进度填充、日期刻度、日期标签、抓手滑块及上方气泡。
    fn timeline(
        &self,
        model: &TimelineModel,
        max_scroll: f32,
        p: Palette,
        w: &Window,
        cx: &Context<Self>,
    ) -> Div {
        let enabled = model.count > 1 && max_scroll > 1.0;
        let rail = self.rail_length(w);
        let track_origin_x = self.horizontal_track_origin_x(w);
        let offset = (-f32::from(self.scroll.offset().x)).clamp(0., max_scroll);
        let position = if enabled {
            model.position_for_index((offset / max_scroll) * (model.count - 1) as f32)
        } else {
            0.0
        };
        let span = model.span().max(1) as f32;
        let tick_gap = model.tick_gap(rail);
        let label_gap = model.label_gap(rail);
        let thumb_x = rail * position;
        let (thumb_w, thumb_h) = if self.seeking {
            (29.28, 14.64)
        } else {
            (24.0, 12.0)
        };
        let grip_h = if self.seeking { 7.5 } else { 6.0 };
        let en = self.en();
        let show_bubble = enabled && (self.seeking || self.timeline_hover);
        let bubble_text = model.bubble_text_lang(position, en);
        let row_w = rail + 24.;
        let bubble_center_x = (12. + thumb_x).clamp(96., (row_w - 96.).max(96.));

        let mut marks = Vec::new();
        let mut labels = Vec::new();
        if enabled {
            for (idx, bucket) in model.buckets.iter().enumerate() {
                if idx % tick_gap != 0 {
                    continue;
                }
                let frac = (idx as f32 / span).clamp(0.0, 1.0);
                let mx = rail * frac;
                let is_month = bucket.tier == Tier::Month;
                let dot = if is_month { 5.0 } else { 4.0 };
                let ring = dot + 2.0;
                marks.push(
                    div()
                        .absolute()
                        .left(px(mx - ring / 2.0))
                        .top(px(2.0 - ring / 2.0))
                        .size(px(ring))
                        .rounded_full()
                        .bg(if is_month { p.code } else { p.edge })
                        .border_1()
                        .border_color(p.solid),
                );
                let show_label = idx % label_gap == 0 && (frac < 0.96 || idx == 0);
                if show_label {
                    let short = model.short_label_lang(bucket, en);
                    let label_el = if idx == 0 {
                        div()
                            .absolute()
                            .left(px(12. + mx))
                            .top(px(16.))
                            .text_size(px(SMALL))
                            .line_height(px(14.))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(p.muted)
                            .whitespace_nowrap()
                            .child(short)
                    } else {
                        row()
                            .absolute()
                            .left(px((12. + mx - 32.).clamp(12., (row_w - 76.).max(12.))))
                            .top(px(16.))
                            .w(px(64.))
                            .justify_center()
                            .text_size(px(SMALL))
                            .line_height(px(14.))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(p.muted)
                            .whitespace_nowrap()
                            .child(short)
                    };
                    labels.push(label_el);
                }
            }
        }

        let track = div()
            .relative()
            .mx(px(12.))
            .mt(px(8.))
            .h(px(4.))
            .rounded_full()
            .bg(p.track)
            .border_1()
            .border_color(p.line)
            .child(
                div()
                    .absolute()
                    .top_0()
                    .bottom_0()
                    .left_0()
                    .w(px(thumb_x))
                    .rounded_full()
                    .bg(p.brand)
                    .opacity(0.72),
            )
            .children(marks)
            .child(
                row()
                    .absolute()
                    .left(px(thumb_x - thumb_w / 2.0))
                    .top(px(2.0 - thumb_h / 2.0))
                    .w(px(thumb_w))
                    .h(px(thumb_h))
                    .rounded_full()
                    .bg(if self.seeking { p.pressed } else { p.card })
                    .border_1()
                    .border_color(p.edge)
                    .shadow(vec![p.shadow()])
                    .justify_center()
                    .gap(px(2.))
                    .children((0..3).map(|_| div().w(px(1.)).h(px(grip_h)).bg(p.brand))),
            );

        let tl_h =
            bottom_panel_vertical_budget(self.metrics().height, self.is_custom_tab()).timeline_h;
        let model_click = model.clone();
        div()
            .relative()
            .h(px(tl_h))
            .flex_none()
            .mx(px(8.))
            .when(enabled, |v| {
                v.child(
                    div()
                        .id("timeline")
                        .relative()
                        .size_full()
                        .when(self.seeking, |s| s.cursor_grabbing())
                        .when(!self.seeking, |s| s.cursor_grab())
                        .on_hover(cx.listener(|this, hovered: &bool, _, cx| {
                            if this.timeline_hover != *hovered {
                                this.timeline_hover = *hovered;
                                cx.notify();
                            }
                        }))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, e: &MouseDownEvent, _, cx| {
                                cx.stop_propagation();
                                this.cancel_hover_preview(cx);
                                this.seeking = true;
                                let raw = ((f32::from(e.position.x) - track_origin_x) / rail)
                                    .clamp(0.0, 1.0);
                                this.set_timeline_position(&model_click, raw, max_scroll, cx);
                            }),
                        )
                        .child(track)
                        .children(labels)
                        .when(show_bubble, |s| {
                            s.child(
                                row()
                                    .absolute()
                                    .bottom(px(TIMELINE + 2.))
                                    .left(px(bubble_center_x - 120.))
                                    .w(px(240.))
                                    .justify_center()
                                    .child(
                                        div()
                                            .px(px(12.))
                                            .py(px(4.))
                                            .rounded_full()
                                            .bg(p.card)
                                            .border_1()
                                            .border_color(p.line)
                                            .shadow(vec![p.popover_shadow()])
                                            .text_size(px(12.))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(p.ink)
                                            .whitespace_nowrap()
                                            .child(bubble_text),
                                    ),
                            )
                        }),
                )
            })
    }
}

impl Render for Panel {
    fn render(&mut self, w: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let now = Instant::now();
        let reduce_motion = motion::should_reduce_motion(cx);
        let p = Palette::new(self.dark);
        let ids = self.filtered(cx);
        self.selected = self.selected.min(ids.len().saturating_sub(1));
        let is_list = self.is_list();
        let win_visible = native::visible(w);
        let can_animate = win_visible
            || matches!(
                self.lifecycle.phase,
                VisibilityPhase::Entering | VisibilityPhase::Exiting
            );

        let mut any_anim_active = false;

        // 1. 呼出 / 收起动效采样（退出动画结束时在同帧收口隐藏窗口）
        let (shell_opacity, shell_offset_y, vis_active, finished_exit) = self.lifecycle.sample(now);
        if let Some(done_gen) = finished_exit {
            self.finish_exit(done_gen, w, cx);
        } else if vis_active {
            any_anim_active = true;
        }

        // 2. 面板宽度伸缩（220ms ease_panel_width，减少动态或隐藏态直接落位）
        let target_w = self.anchor.limit(self.metrics().panel(ids.len()));
        if self.view == View::Panel && self.ready && !is_list {
            if !can_animate || reduce_motion {
                self.width_tween.snap(target_w);
                self.width = target_w;
            } else {
                if (self.width_tween.target() - target_w).abs() > 0.5 {
                    self.width_tween.retarget(
                        target_w,
                        now,
                        DURATION_PANEL_WIDTH_MS,
                        Easing::PanelWidth,
                    );
                }
                let (w_val, w_active) = self.width_tween.sample(now);
                self.width = w_val;
                if w_active {
                    any_anim_active = true;
                }
            }
        }

        // 3. 滚轮 / 键盘选中平滑阻尼滚动（拖动卡片条或时间轴时已 snap 停帧）
        let max_scroll = self.max_scroll_for(ids.len(), w);
        if self.view == View::Panel && self.smooth_scroll.is_active() {
            let bound = if is_list {
                f32::from(self.scroll.max_offset().y).max(max_scroll)
            } else {
                f32::from(self.scroll.max_offset().x).max(max_scroll)
            };
            self.smooth_scroll.clamp_bounds(-bound, 0.0);
            if !can_animate || reduce_motion {
                let target_pos = self.smooth_scroll.target();
                self.smooth_scroll.snap(target_pos);
                if is_list {
                    self.scroll.set_offset(point(px(0.), px(target_pos)));
                } else {
                    self.scroll.set_offset(point(px(target_pos), px(0.)));
                }
            } else {
                let (pos, scroll_active) = self.smooth_scroll.step(now);
                if is_list {
                    self.scroll.set_offset(point(px(0.), px(pos)));
                } else {
                    self.scroll.set_offset(point(px(pos), px(0.)));
                }
                if scroll_active {
                    any_anim_active = true;
                }
            }
        }

        // 4. 筛选药丸滑行胶囊（180ms ease_standard）
        let panel_lens = if self.view == View::Panel && !is_list {
            let geom = bottom_toolbar_geometry(self.shell_width(w), self.anchor.compact, self.en());
            if (geom.tab_px - self.last_tab_px).abs() > 0.1 {
                self.last_tab_px = geom.tab_px;
                if can_animate {
                    any_anim_active = true;
                }
            }
            let (lens, active) =
                self.panel_tab_lens
                    .sync_and_sample(self.tab, now, reduce_motion || !can_animate);
            if active {
                any_anim_active = true;
            }
            lens
        } else {
            None
        };
        let dock_lens = if self.view == View::Drawer {
            let (lens, active) = self.dock_tab_lens.sync_and_sample(
                self.dock_tab,
                now,
                reduce_motion || !can_animate,
            );
            if active {
                any_anim_active = true;
            }
            lens
        } else {
            None
        };

        // 5. 卡片悬停微抬与操作按钮淡入（80ms ease_standard，结束且归零自动清理）
        if !can_animate {
            self.hovered_clip = None;
            self.card_hover_tweens.clear();
        } else {
            let mut stale = Vec::new();
            for (&clip_id, tw) in &mut self.card_hover_tweens {
                let (val, active) = tw.sample(now);
                if active {
                    any_anim_active = true;
                } else if val <= 0.001 && self.hovered_clip != Some(clip_id) {
                    stale.push(clip_id);
                }
            }
            for clip_id in stale {
                self.card_hover_tweens.remove(&clip_id);
            }
        }

        if any_anim_active && can_animate {
            w.request_animation_frame();
        }

        let range = self.visible_range(ids.len(), w);
        match self.view {
            View::Panel => self.previews(&ids[range.clone()]),
            View::Drawer => self.previews(&ids),
            _ => {}
        }
        let has_list_timeline = is_list && ids.len() > 1 && max_scroll > 1.0;
        let split_geom = compute_centered_list_split(self.shell_width(w), has_list_timeline);
        let selected_card_idx = ids.get(self.selected).copied();
        let split_active = self.view == View::Panel
            && is_list
            && win_visible
            && split_geom.split_active
            && !ids.is_empty();
        self.sync_split_preview(selected_card_idx, split_active, w);
        let rail = self.rail_length(w);
        let h_origin_x = self.horizontal_track_origin_x(w);
        let v_origin_y = self.vertical_track_origin_y();
        let timeline_model = if self.view == View::Panel {
            Some(self.timeline_model(&ids))
        } else {
            None
        };
        let move_model = timeline_model.clone();
        let up_model = timeline_model.clone();
        let shell_w = self.shell_width(w);
        let shell_h = height_for(self.settings.density, self.anchor.compact);
        let shell_bounds_slot = self.shell_bounds.clone();

        let backdrop = div()
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .font(ui_font())
            .text_size(px(BASE))
            .text_color(p.ink)
            .track_focus(&self.focus)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, w, cx| {
                    if should_dismiss_on_backdrop_click(this.view, this.drawer_pinned) {
                        this.dismiss_window(w, cx);
                    }
                }),
            )
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|this, _, w, cx| {
                    if should_dismiss_on_backdrop_click(this.view, this.drawer_pinned) {
                        this.dismiss_window(w, cx);
                    }
                }),
            )
            .on_mouse_move(cx.listener(move |this, e: &MouseMoveEvent, _, cx| {
                if e.pressed_button != Some(MouseButton::Left) {
                    this.drag = None;
                    if this.seeking {
                        this.seeking = false;
                        cx.notify();
                    }
                }
                if this.seeking
                    && let Some(ref model) = move_model
                {
                    let raw = if is_list {
                        ((f32::from(e.position.y) - v_origin_y) / rail).clamp(0.0, 1.0)
                    } else {
                        ((f32::from(e.position.x) - h_origin_x) / rail).clamp(0.0, 1.0)
                    };
                    this.set_timeline_position(model, raw, max_scroll, cx);
                }
                if !is_list && let Some((start, offset)) = this.drag {
                    let d = e.position.x - start;
                    if this.moved || d.abs() > px(4.) {
                        if !this.moved {
                            this.cancel_hover_preview(cx);
                        }
                        this.moved = true;
                        this.shift_with_max(offset + d, px(max_scroll), cx);
                    }
                }
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(move |this, e: &MouseUpEvent, _, cx| {
                    this.drag = None;
                    if this.seeking {
                        this.seeking = false;
                        if let Some(ref model) = up_model {
                            let raw = if is_list {
                                ((f32::from(e.position.y) - v_origin_y) / rail).clamp(0.0, 1.0)
                            } else {
                                ((f32::from(e.position.x) - h_origin_x) / rail).clamp(0.0, 1.0)
                            };
                            let settled = model.settled_position(raw, SNAP_RADIUS / rail);
                            this.set_timeline_position(model, settled, max_scroll, cx);
                            if model.count > 0 {
                                this.selected =
                                    (model.index_at(settled).round() as usize).min(model.count - 1);
                            }
                        }
                        cx.notify();
                    }
                }),
            );

        let is_menu = matches!(self.view, View::Menu | View::Tray);
        let shell_radius = if is_menu { 16. } else { RADIUS };
        let frame = FrameMotion { now, reduce_motion };
        let shell_base = col()
            .relative()
            .top(px(shell_offset_y))
            .opacity(shell_opacity)
            .overflow_hidden()
            .rounded(px(shell_radius))
            .border_1()
            .border_color(p.shell_border())
            .bg(p.frost)
            .shadow(if is_menu {
                p.compact_shell_shadows()
            } else {
                p.shell_shadows()
            })
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    cx.stop_propagation();
                    if this.kind_menu_open || this.card_menu.is_some() || this.group_menu.is_some()
                    {
                        this.close_popovers();
                        cx.notify();
                    }
                }),
            )
            .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation());

        let toast_el = |toast: &Option<(u64, SharedString, bool)>, right_pad: f32| {
            toast.as_ref().map(|(_, msg, is_error)| {
                row()
                    .absolute()
                    .right(px(right_pad))
                    .bottom(px(12.))
                    .gap(px(6.))
                    .px(px(12.))
                    .py(px(4.))
                    .rounded_full()
                    .bg(p.card)
                    .border_1()
                    .border_color(if *is_error { p.danger } else { p.line })
                    .shadow(vec![p.popover_shadow()])
                    .text_size(px(SMALL))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(p.ink)
                    .child(
                        div()
                            .flex_none()
                            .size(px(6.))
                            .rounded_full()
                            .bg(if *is_error { p.danger } else { p.brand }),
                    )
                    .child(msg.clone())
            })
        };

        let render_shell_overlays = |el: Div, sw: f32, sh: f32, cx: &Context<Self>| -> Div {
            let mut el = el;
            if let Some(ref menu) = self.card_menu
                && let Some(m) = self.card_context_menu_el(menu, sw, sh, p, cx)
            {
                el = el.child(m);
            }
            if let Some(ref menu) = self.group_menu {
                el = el.child(self.group_context_menu_el(menu, sw, sh, p, cx));
            }
            if let Some(ref ed) = self.text_editor {
                el = el.child(self.text_editor_overlay_el(ed, sw, sh, p, cx));
            }
            if let Some(ref meta) = self.meta_editor {
                el = el.child(self.meta_editor_overlay_el(meta, sh, p, cx));
            }
            if let Some(ref gp) = self.group_prompt {
                el = el.child(self.group_prompt_overlay_el(gp, sh, p, cx));
            }
            el
        };

        match self.view {
            View::Panel => {
                let model = timeline_model.unwrap_or(TimelineModel {
                    count: 0,
                    today: Local::now().date_naive(),
                    buckets: Vec::new(),
                });
                let cur_shell_h = if is_list {
                    self.shell_height(w)
                } else {
                    shell_h
                };
                let shell_pb = if is_list {
                    12.0
                } else {
                    bottom_panel_vertical_budget(self.metrics().height, self.is_custom_tab())
                        .shell_pb
                };
                let shell = shell_base
                    .when(is_list, |v| v.size_full())
                    .when(!is_list, |v| v.w(px(shell_w)).h(px(shell_h)).flex_none())
                    .px(px(PAD))
                    .pb(px(shell_pb))
                    .child(
                        canvas(
                            move |bounds, _, _| {
                                shell_bounds_slot.set(Some(bounds));
                            },
                            |_, _, _, _| {},
                        )
                        .absolute()
                        .inset_0()
                        .size_full(),
                    )
                    .child(self.header(ids.len(), panel_lens, p, w, cx))
                    .when(self.is_custom_tab(), |v| v.child(self.group_bar(p, cx)));
                let shell = if is_list {
                    if ids.is_empty() {
                        shell.child(div().flex_1().min_h_0().w_full().child(self.empty(p, cx)))
                    } else if split_geom.split_active {
                        shell.child(
                            row()
                                .flex_1()
                                .min_h_0()
                                .w_full()
                                .gap(px(10.))
                                .items_stretch()
                                .child(
                                    row()
                                        .flex_none()
                                        .w(px(split_geom.left_group_w()))
                                        .h_full()
                                        .gap(px(6.))
                                        .items_stretch()
                                        .child(self.list_strip(&ids, range, max_scroll, now, p, cx))
                                        .when(has_list_timeline, |v| {
                                            v.child(
                                                self.vertical_timeline(
                                                    &model, max_scroll, p, w, cx,
                                                ),
                                            )
                                        }),
                                )
                                .child(self.split_preview_pane(selected_card_idx, p, cx)),
                        )
                    } else {
                        shell.child(
                            row()
                                .flex_1()
                                .min_h_0()
                                .w_full()
                                .gap(px(6.))
                                .items_stretch()
                                .child(self.list_strip(&ids, range, max_scroll, now, p, cx))
                                .when(has_list_timeline, |v| {
                                    v.child(self.vertical_timeline(&model, max_scroll, p, w, cx))
                                }),
                        )
                    }
                } else {
                    shell
                        .child(self.strip(&ids, range, max_scroll, frame, p, cx))
                        .child(self.timeline(&model, max_scroll, p, w, cx))
                };
                let shell = shell.when(is_list && self.kind_menu_open, |v| {
                    v.child(self.kind_dropdown_popover(shell_w, p, cx))
                });
                let shell = render_shell_overlays(shell, shell_w, cur_shell_h, cx)
                    .when_some(toast_el(&self.toast, PAD), |v, t| v.child(t));
                if is_list {
                    backdrop.p(px(SHELL_SHADOW_INSET)).child(shell)
                } else {
                    backdrop
                        .justify_end()
                        .items_center()
                        .py(px(SHELL_SHADOW_INSET))
                        .child(shell)
                }
            }
            View::Drawer => {
                let dw = (f32::from(w.viewport_size().width) - 2. * SHELL_SHADOW_INSET).max(200.);
                let dh = (f32::from(w.viewport_size().height) - 2. * SHELL_SHADOW_INSET).max(200.);
                let drawer_shell = shell_base
                    .size_full()
                    .child(
                        canvas(
                            move |bounds, _, _| {
                                shell_bounds_slot.set(Some(bounds));
                            },
                            |_, _, _, _| {},
                        )
                        .absolute()
                        .inset_0()
                        .size_full(),
                    )
                    .child(self.drawer(&ids, dock_lens, frame, p, cx));
                let drawer_shell = render_shell_overlays(drawer_shell, dw, dh, cx)
                    .when_some(toast_el(&self.toast, 12.), |v, t| v.child(t));
                backdrop.p(px(SHELL_SHADOW_INSET)).child(drawer_shell)
            }
            _ => backdrop
                .p(px(MENU_SHADOW_INSET))
                .child(shell_base.size_full().child(self.menu(p, cx))),
        }
    }
}

/// 居中列表虚拟化可见行区间计算（纯函数，含前后 2 行缓冲）。
pub(crate) fn vertical_visible_range(
    count: usize,
    row_stride: f32,
    scroll_top: f32,
    viewport_height: f32,
) -> std::ops::Range<usize> {
    if count == 0 || row_stride <= 0.0 {
        return 0..0;
    }
    let top = scroll_top.max(0.0);
    let start = ((top / row_stride).floor() as usize)
        .saturating_sub(2)
        .min(count);
    let end = (((top + viewport_height.max(0.0)) / row_stride).ceil() as usize + 2).min(count);
    start..end
}

#[cfg(test)]
mod tests {
    use super::{
        DEACTIVATE_GRACE_MS, KIND_POPOVER_W, bottom_toolbar_geometry, format_relative_time,
        kind_popover_anchor, should_dismiss_after_copy, should_dismiss_on_backdrop_click,
        should_dismiss_on_deactivate, should_hide_floating_on_open_settings,
        vertical_visible_range,
    };
    use crate::{
        cards::{self, View, tab_labels},
        settings_model::DensityMode,
        theme::{Metrics, PAD, ROW_GAP},
    };
    use gpui::{Bounds, point, px, size};

    #[test]
    fn centered_list_virtualization_and_density_stride() {
        let compact = Metrics::for_density(DensityMode::Compact, false);
        let default = Metrics::for_density(DensityMode::Default, false);
        let comfortable = Metrics::for_density(DensityMode::Comfortable, false);
        assert_eq!(compact.list_row, 52.0);
        assert_eq!(default.list_row, 60.0);
        assert_eq!(comfortable.list_row, 68.0);

        let stride = default.list_row + ROW_GAP; // 66px
        let r0 = vertical_visible_range(100, stride, 0.0, 480.0);
        assert_eq!(r0.start, 0);
        assert!(r0.end <= 12 && r0.end >= 8);

        let r_mid = vertical_visible_range(100, stride, 660.0, 480.0);
        assert_eq!(r_mid.start, 8); // 10 - 2 buffer
        assert_eq!(r_mid.end, 20); // ceil(1140/66)=18 + 2 buffer
    }

    #[test]
    fn bilingual_relative_time_and_tabs_localize_cleanly() {
        let now_ms = cards::now();
        assert_eq!(format_relative_time(now_ms, false), "刚刚");
        assert_eq!(format_relative_time(now_ms, true), "Just now");
        assert_eq!(format_relative_time(now_ms - 180_000, false), "3分钟前");
        assert_eq!(format_relative_time(now_ms - 180_000, true), "3m ago");
        assert_eq!(tab_labels(false)[0], "全部");
        assert_eq!(tab_labels(true)[0], "All");
        assert_eq!(tab_labels(false)[6], "自定义");
        assert_eq!(tab_labels(true)[6], "Custom");
    }

    #[test]
    fn centered_list_kind_popover_aligns_below_trigger_and_clamps_right_edge() {
        let shell = Bounds::new(point(px(16.), px(16.)), size(px(640.), px(580.)));
        let trigger = Bounds::new(point(px(386.), px(32.)), size(px(116.), px(40.)));
        let (left, top) = kind_popover_anchor(Some(trigger), Some(shell), KIND_POPOVER_W, 640.);
        // 相对壳体左上角：386 - 16 = 370，正下方 4px：(32 + 40 - 16) + 4 = 60
        assert!((left - 370.0).abs() < 0.01, "expected left=370, got {left}");
        assert!((top - 60.0).abs() < 0.01, "expected top=60, got {top}");

        // 触发按钮靠近右边界时，弹层右边界绝不超出壳体内边距
        let right_trigger = Bounds::new(point(px(560.), px(32.)), size(px(116.), px(40.)));
        let (clamped_left, _) =
            kind_popover_anchor(Some(right_trigger), Some(shell), KIND_POPOVER_W, 640.);
        assert!((clamped_left - (640.0 - PAD - KIND_POPOVER_W)).abs() < 0.01);
    }

    #[test]
    fn opening_settings_always_hides_floating_panel_drawer_and_menus() {
        assert!(should_hide_floating_on_open_settings(View::Panel));
        assert!(should_hide_floating_on_open_settings(View::Drawer));
        assert!(should_hide_floating_on_open_settings(View::Menu));
        assert!(should_hide_floating_on_open_settings(View::Tray));
    }

    #[test]
    fn deactivate_dismiss_respects_grace_ime_drag_screenshot_and_pin_guards() {
        assert!(!should_dismiss_on_deactivate(
            Some(DEACTIVATE_GRACE_MS.saturating_sub(1)),
            false,
            false,
            false,
            false
        ));
        assert!(should_dismiss_on_deactivate(
            Some(DEACTIVATE_GRACE_MS),
            false,
            false,
            false,
            false
        ));
        assert!(!should_dismiss_on_deactivate(
            Some(500),
            true,
            false,
            false,
            false
        ));
        assert!(!should_dismiss_on_deactivate(
            Some(500),
            false,
            true,
            false,
            false
        ));
        assert!(!should_dismiss_on_deactivate(
            Some(500),
            false,
            false,
            true,
            false
        ));
        assert!(!should_dismiss_on_deactivate(
            Some(500),
            false,
            false,
            false,
            true
        ));
        assert!(should_dismiss_on_deactivate(
            None, false, false, false, false
        ));
    }

    #[test]
    fn pinned_drawer_keeps_open_on_backdrop_and_copy() {
        // 固定抽屉下点击留白与粘贴后均保持打开
        assert!(!should_dismiss_on_backdrop_click(View::Drawer, true));
        assert!(!should_dismiss_after_copy(View::Drawer, true));

        // 取消固定后恢复自动收起
        assert!(should_dismiss_on_backdrop_click(View::Drawer, false));
        assert!(should_dismiss_after_copy(View::Drawer, false));

        // 主面板即使残留 pinned 标志也不受影响
        assert!(should_dismiss_on_backdrop_click(View::Panel, true));
        assert!(should_dismiss_after_copy(View::Panel, true));
    }

    #[test]
    fn bottom_toolbar_geometry_adapts_from_narrow_three_cards_to_wide() {
        let narrow = bottom_toolbar_geometry(682., false, false);
        assert!(narrow.collapsed);
        assert!(narrow.search_w >= 116. && narrow.search_w <= 140.);
        assert!(narrow.tab_px <= 5.);

        let compact3 = bottom_toolbar_geometry(550., true, true);
        assert!(compact3.collapsed);
        assert!(compact3.search_w >= 104. && compact3.search_w <= 140.);
        assert_eq!(compact3.btn_size, 34.);

        let wide = bottom_toolbar_geometry(1600., false, false);
        assert!(!wide.collapsed);
        assert_eq!(wide.search_w, 160.);
        assert_eq!(wide.tab_px, 8.);
        assert_eq!(wide.btn_size, 40.);
    }

    #[test]
    fn autostart_launch_keeps_panel_hidden_in_tray() {
        use super::should_show_panel_on_startup;
        assert!(!should_show_panel_on_startup(true, false));
        assert!(!should_show_panel_on_startup(true, true));
        assert!(!should_show_panel_on_startup(false, true));
        assert!(should_show_panel_on_startup(false, false));
    }

    #[test]
    fn exit_animation_interruption_guards_against_stale_hide_and_allows_reopen() {
        use super::{ExitDecision, PanelLifecycle, VisibilityPhase};
        use std::time::{Duration, Instant};

        let t0 = Instant::now();
        let mut life = PanelLifecycle::new();

        // 1. 正常呼出：首帧透明度 >= 0.60，180ms 后进入 Visible 并停帧
        life.begin_open(14.0, t0, false);
        assert_eq!(life.phase, VisibilityPhase::Entering);
        let (op0, dy0, active0, done0) = life.sample(t0);
        assert!((0.60..=1.0).contains(&op0));
        assert!((dy0 - 14.0).abs() < 0.1);
        assert!(active0);
        assert!(done0.is_none());

        let t_vis = t0 + Duration::from_millis(200);
        let (op1, dy1, active1, _) = life.sample(t_vis);
        assert_eq!(op1, 1.0);
        assert_eq!(dy1, 0.0);
        assert!(!active1);
        assert_eq!(life.phase, VisibilityPhase::Visible);
        assert!(life.can_toggle_close(true));

        // 2. 启动 120ms 退出动画
        let t_exit = t_vis + Duration::from_millis(10);
        let exit_gen = match life.begin_exit(t_exit, false) {
            ExitDecision::Started(g) => g,
            other => panic!("expected Started, got {other:?}"),
        };
        assert_eq!(life.phase, VisibilityPhase::Exiting);
        assert!(life.should_finish_exit(exit_gen));
        // 退出途中再次触发 Toggle 应当走重开，而非关闭
        assert!(!life.can_toggle_close(true));

        // 3. 退出中途（50ms）立即重开：必须立即取消退出并使旧 exit_gen 失效，防止闪回隐藏
        let t_reopen = t_exit + Duration::from_millis(50);
        let reopen_gen = life.begin_open(14.0, t_reopen, false);
        assert_ne!(reopen_gen, exit_gen);
        assert_eq!(life.phase, VisibilityPhase::Entering);
        assert!(!life.should_finish_exit(exit_gen));
        let (reopen_op, _, reopen_active, _) = life.sample(t_reopen);
        assert!(reopen_op >= 0.60);
        assert!(reopen_active);

        // 4. 减少动态效果：呼出无位移、80ms 淡入；退出 0ms 立即隐藏
        let mut rm = PanelLifecycle::new();
        rm.begin_open(14.0, t0, true);
        let (rm_op, rm_dy, _, _) = rm.sample(t0);
        assert!(rm_op >= 0.60);
        assert_eq!(rm_dy, 0.0);
        let (_, _, rm_active_after, _) = rm.sample(t0 + Duration::from_millis(100));
        assert!(!rm_active_after);
        assert_eq!(
            rm.begin_exit(t0 + Duration::from_millis(120), true),
            ExitDecision::HideImmediate
        );
        assert_eq!(rm.phase, VisibilityPhase::Hidden);
    }

    #[test]
    fn tab_lens_glides_on_first_switch_after_initial_paint_and_realigns_on_layout_shift() {
        use super::TabLens;
        use gpui::{Bounds, point, px, size};
        use std::time::{Duration, Instant};

        let t0 = Instant::now();
        let mut lens = TabLens::<3>::new();

        // 帧 1：首帧尚未完成 canvas 测量，记录 last_active=0，返回 None
        let (rect0, active0) = lens.sync_and_sample(0, t0, false);
        assert!(rect0.is_none());
        assert!(!active0);

        // 模拟帧 1 paint 写入测量边界
        lens.track_bounds.set(Some(Bounds::new(
            point(px(10.0), px(0.0)),
            size(px(200.0), px(32.0)),
        )));
        lens.item_bounds[0].set(Some(Bounds::new(
            point(px(14.0), px(0.0)),
            size(px(50.0), px(32.0)),
        )));
        lens.item_bounds[1].set(Some(Bounds::new(
            point(px(70.0), px(0.0)),
            size(px(64.0), px(32.0)),
        )));

        // 帧 2：首次点击切换到 tab 1，应从 prev(4, 50) 平滑滑向 (60, 64)，而非直接瞬移
        let (rect1, active1) = lens.sync_and_sample(1, t0, false);
        assert!(active1);
        let (x1, w1) = rect1.expect("measured lens");
        assert!((x1 - 4.0).abs() < 0.1);
        assert!((w1 - 50.0).abs() < 0.1);

        // 中途响应宽度变化导致 tab 1 边界左移并收窄，应同步更新终点并最终对齐停帧
        let t_mid = t0 + Duration::from_millis(90);
        lens.item_bounds[1].set(Some(Bounds::new(
            point(px(58.0), px(0.0)),
            size(px(56.0), px(32.0)),
        )));
        let (_, active_mid) = lens.sync_and_sample(1, t_mid, false);
        assert!(active_mid);

        let t_done = t_mid + Duration::from_millis(220);
        let (rect_done, active_done) = lens.sync_and_sample(1, t_done, false);
        assert!(!active_done);
        let (xd, wd) = rect_done.expect("settled lens");
        assert!((xd - 48.0).abs() < 0.1);
        assert!((wd - 56.0).abs() < 0.1);

        // 减少动态效果：立即落位不请求帧
        let (rect_rm, active_rm) = lens.sync_and_sample(0, t_done, true);
        assert!(!active_rm);
        let (xr, wr) = rect_rm.expect("reduced motion lens");
        assert!((xr - 4.0).abs() < 0.1);
        assert!((wr - 50.0).abs() < 0.1);
    }

    #[test]
    fn bottom_custom_group_bar_fits_within_shell_height_and_preserves_timeline_labels() {
        use super::bottom_panel_vertical_budget;
        use crate::theme::height_for;

        for (density, auto_compact) in [
            (DensityMode::Compact, false),
            (DensityMode::Default, true),
            (DensityMode::Default, false),
            (DensityMode::Comfortable, false),
        ] {
            let m = Metrics::for_density(density, auto_compact);
            let shell_h = height_for(density, auto_compact);
            let normal = bottom_panel_vertical_budget(m.height, false);
            let custom = bottom_panel_vertical_budget(m.height, true);
            assert!(
                normal.total_height() <= shell_h + 0.01,
                "normal total {} exceeded shell_h {shell_h}",
                normal.total_height()
            );
            assert!(
                custom.total_height() <= shell_h + 0.01,
                "custom total {} exceeded shell_h {shell_h} for {density:?}",
                custom.total_height()
            );
            // 时间轴日期标签 top=16 + line_height=14 => 需要至少 30px，绝不裁切下半截
            assert!(custom.timeline_h >= 30.0);
            // 卡片条需要给悬停上浮 (-2.5px) 与阴影留足空间
            assert!(custom.strip_h >= m.height + 6.0);
        }
    }

    #[test]
    fn centered_list_viewport_height_deducts_group_bar_and_space_shortcut_respects_search() {
        use super::{centered_list_viewport_height, should_trigger_full_text_space_shortcut};
        use orava_core::Kind;

        let h_normal = centered_list_viewport_height(580.0, false);
        let h_custom = centered_list_viewport_height(580.0, true);
        assert!((h_normal - 498.0).abs() < 0.01);
        assert!((h_normal - h_custom - 30.0).abs() < 0.01);

        // 搜索框为空按 Space 打开全文编辑；搜索框有词时普通 Space 绝不误触；Shift+Space 允许快速预览
        assert!(should_trigger_full_text_space_shortcut(
            true,
            false,
            false,
            Kind::Text
        ));
        assert!(!should_trigger_full_text_space_shortcut(
            false,
            false,
            false,
            Kind::Text
        ));
        assert!(should_trigger_full_text_space_shortcut(
            false,
            true,
            false,
            Kind::Code
        ));
        // 弹层/右键菜单开启或文件/颜色/链接类型绝不触发
        assert!(!should_trigger_full_text_space_shortcut(
            true,
            false,
            true,
            Kind::Text
        ));
        assert!(!should_trigger_full_text_space_shortcut(
            true,
            false,
            false,
            Kind::Image
        ));

        // 图片卡片按 Space / Shift+Space 触发高清大图预览，且搜索框非空时普通 Space 不抢输入
        use super::{
            SpaceShortcutAction, resolve_space_shortcut, should_dismiss_on_external_card_action,
        };
        assert_eq!(
            resolve_space_shortcut(true, false, false, Kind::Image),
            Some(SpaceShortcutAction::ImagePreview)
        );
        assert_eq!(
            resolve_space_shortcut(false, false, false, Kind::Image),
            None
        );
        assert_eq!(
            resolve_space_shortcut(false, true, false, Kind::Image),
            Some(SpaceShortcutAction::ImagePreview)
        );
        assert_eq!(resolve_space_shortcut(true, false, true, Kind::Image), None);
        assert_eq!(resolve_space_shortcut(true, false, false, Kind::Link), None);

        // 主面板与未固定抽屉触发外跳动作立刻收起；固定态抽屉保持打开
        assert!(should_dismiss_on_external_card_action(View::Panel, false));
        assert!(should_dismiss_on_external_card_action(View::Panel, true));
        assert!(should_dismiss_on_external_card_action(View::Drawer, false));
        assert!(!should_dismiss_on_external_card_action(View::Drawer, true));
    }

    #[test]
    fn centered_list_split_geometry_degrades_cleanly_below_700px() {
        use super::compute_centered_list_split;
        use crate::theme::{
            LIST_LEFT_PANE_WIDTH, LIST_SPLIT_MIN_WIDTH, LIST_WINDOW_WIDTH, PAD, TIMELINE_SIDE_W,
        };

        assert_eq!(LIST_WINDOW_WIDTH, 840.0);
        assert_eq!(LIST_SPLIT_MIN_WIDTH, 700.0);

        // 标准 840px 居中列表启用左右分栏，竖向时间轴紧贴在左侧 list_strip 与右侧预览区之间
        let wide = compute_centered_list_split(840.0, true);
        let inner_840 = 840.0 - 2.0 * (PAD + 1.0);
        assert!(wide.split_active);
        assert!((wide.left_w - LIST_LEFT_PANE_WIDTH).abs() < 1.0);
        assert!((wide.timeline_w - (TIMELINE_SIDE_W + 6.0)).abs() < 0.01);
        assert!((wide.left_group_w() - (wide.left_w + wide.timeline_w)).abs() < 0.01);
        assert!(wide.right_w >= 360.0);
        assert!(wide.left_group_w() + 10.0 + wide.right_w <= inner_840 + 0.01);

        // 无滚动条时 timeline_w 为 0，释放空间给右栏预览
        let wide_no_tl = compute_centered_list_split(840.0, false);
        assert!(wide_no_tl.split_active);
        assert_eq!(wide_no_tl.timeline_w, 0.0);
        assert!(wide_no_tl.right_w > wide.right_w);

        // 700px 临界宽度（含/不含竖向时间轴）均启用左右分栏且绝不越界裁切
        let edge = compute_centered_list_split(700.0, false);
        assert!(edge.split_active);
        assert!(edge.left_w >= 260.0);
        assert!(edge.right_w >= 240.0);

        let inner_700 = 700.0 - 2.0 * (PAD + 1.0);
        let edge_tl = compute_centered_list_split(700.0, true);
        assert!(edge_tl.split_active);
        assert!(edge_tl.left_w >= 260.0);
        assert!(edge_tl.right_w >= 240.0);
        assert!(edge_tl.left_group_w() + 10.0 + edge_tl.right_w <= inner_700 + 0.01);

        // < 700px 窄屏自动退化为单栏防挤压，同时保留左侧列表右侧的竖向时间轴占位
        let narrow = compute_centered_list_split(699.0, true);
        assert!(!narrow.split_active);
        assert_eq!(narrow.right_w, 0.0);
        assert!((narrow.timeline_w - (TIMELINE_SIDE_W + 6.0)).abs() < 0.01);
        assert!(narrow.left_w > 500.0);
    }

    #[test]
    fn top_cards_update_resets_selection_only_when_top_changes_without_overlay() {
        use super::{
            SpaceShortcutAction, resolve_space_shortcut_for_clip,
            should_reset_to_top_on_cards_update,
        };
        use orava_core::{ClipId, ClipSummary, Hlc, Kind};

        let id1 = ClipId::from_bytes([1; 16]);
        let id2 = ClipId::from_bytes([2; 16]);
        let h1 = Hlc::new(1000, 0).unwrap_or_else(|e| panic!("hlc: {e}"));
        let h2 = Hlc::new(2000, 0).unwrap_or_else(|e| panic!("hlc: {e}"));

        // 顶部换新记录或同一条记录被重新触碰刷新 sort_hlc => 重置到第 0 位
        assert!(should_reset_to_top_on_cards_update(
            Some((id1, h1)),
            Some((id2, h2)),
            false
        ));
        assert!(should_reset_to_top_on_cards_update(
            Some((id1, h1)),
            Some((id1, h2)),
            false
        ));
        // 顶部未变化 => 不重置
        assert!(!should_reset_to_top_on_cards_update(
            Some((id1, h1)),
            Some((id1, h1)),
            false
        ));
        // 弹层/右键菜单开启时绝不打断重置
        assert!(!should_reset_to_top_on_cards_update(
            Some((id1, h1)),
            Some((id2, h2)),
            true
        ));

        // 单张图片文件支持 Space 大图预览；多文件或非图片文件不触发
        let single_img = ClipSummary {
            id: id1,
            kind: Kind::Files,
            preview_text: r"C:\Users\demo\发票.jpg".to_owned(),
            source_app: Some("explorer.exe".to_owned()),
            created_hlc: h1,
            sort_hlc: h1,
            total_size: 4096,
            pinned: false,
            sensitive: false,
            title: None,
            board: None,
        };
        assert_eq!(
            resolve_space_shortcut_for_clip(true, false, false, &single_img),
            Some(SpaceShortcutAction::ImagePreview)
        );
        let multi_files = ClipSummary {
            preview_text: "C:\\a.jpg\nC:\\b.png".to_owned(),
            ..single_img
        };
        assert_eq!(
            resolve_space_shortcut_for_clip(true, false, false, &multi_files),
            None
        );

        // 右栏实时预览异步响应守卫：严格校验 ClipId、代际与敏感策略，且文本编辑变更后自动刷新
        use super::{
            should_accept_split_preview_response, split_preview_needs_refresh_on_cards_update,
        };
        assert!(should_accept_split_preview_response(
            Some(id1),
            5,
            id1,
            5,
            false,
            false
        ));
        assert!(!should_accept_split_preview_response(
            Some(id2),
            6,
            id1,
            5,
            false,
            false
        ));
        assert!(!should_accept_split_preview_response(
            Some(id1),
            6,
            id1,
            5,
            false,
            false
        ));
        assert!(!should_accept_split_preview_response(
            Some(id1),
            5,
            id1,
            5,
            true,
            false
        ));
        assert!(should_accept_split_preview_response(
            Some(id1),
            5,
            id1,
            5,
            true,
            true
        ));

        assert!(!split_preview_needs_refresh_on_cards_update(
            Some(("same", 10)),
            Some(("same", 10))
        ));
        assert!(split_preview_needs_refresh_on_cards_update(
            Some(("old text", 8)),
            Some(("edited text", 11))
        ));
        assert!(split_preview_needs_refresh_on_cards_update(
            Some(("deleted", 7)),
            None
        ));
    }
}
