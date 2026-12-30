//! 滚动长截图独立 GPUI 覆盖层子系统（v0.1.12）：
//! - 单例状态机（`Idle` / `Active` / `Finishing`），与 `recording_overlay` 双向互斥；
//! - 严格遵守远程桌面可见性红线（方案 A）：3 个窗口一律不启用 `WDA_EXCLUDEFROMCAPTURE`，
//!   边框外扩 `3px` + 挖空选区实现跨进程点击穿透，控制条与侧边预览条置于选区外不入画；
//! - ① `ScrollFrameView`：选区外扩 `3px` 点击穿透细边框窗；
//! - ② `ScrollBarView`：框外迷你控制条（实时计数芯片、2A 自动滚动开关、撤回上一屏、1A 一步直出）；
//! - ③ `ScrollPreviewStripView`：侧边实时长图缩略预览条（~196px 宽，右侧放不下自动翻左侧，太窄自动隐藏）；
//! - 严格遵守 `docs/ui-design.md` §3.1 暖灰色板（`R >= B`）、§5.2.1 嵌套圆角公式、§9 零空闲 CPU。

use crate::{
    cards::{Action, ScrollFinishTarget},
    hover_preview_window::decode_png_render_image,
    icons::{CANCEL01, DOWNLOAD01, PIN, PLAY, SCROLL_LONG, TICK02, UNDO02},
    native,
    recording_overlay::{
        FRAME_BORDER_LOGICAL_PX, PAUSED_AMBER_RGB, READY_ORANGE_RGB, bar_button_radius,
        compute_recording_bar_rect, compute_recording_frame_rect,
    },
    settings_model::GpuiSettings,
    theme::{BASE, CONTROL, Palette, SMALL, code_font, nested_corner_radius, ui_font},
    toast_window,
};
use gpui::{prelude::*, *};
use gpui_component::{Root, tooltip::Tooltip};
use orava_platform::screenshot::ScreenRect;
use orava_platform::scroll_capture::ScrollDirection;
use std::{
    cell::RefCell,
    sync::{Arc, mpsc::Sender},
};

const BAR_SHADOW_INSET: f32 = 8.0;
const BAR_OUTER_RADIUS: f32 = 14.0;
const BAR_INNER_PAD: f32 = 6.0;

const BAR_ACTIVE_W_ZH: f32 = 852.0;
const BAR_ACTIVE_W_EN: f32 = 868.0;
const BAR_ACTIVE_H: f32 = 58.0;

const BAR_FINISHING_W: f32 = 300.0;
const BAR_FINISHING_H: f32 = 56.0;

const PREVIEW_STRIP_SHELL_W: f32 = 196.0;
const PREVIEW_STRIP_SHADOW_INSET: f32 = 8.0;
const PREVIEW_STRIP_GAP: f32 = 10.0;
const PREVIEW_STRIP_MIN_H: f32 = 160.0;
const PREVIEW_STRIP_HEADER_H: f32 = 28.0;
const PREVIEW_STRIP_RADIUS: f32 = 14.0;
const PREVIEW_STRIP_PAD: f32 = 6.0;

/// 自动滚动活跃态柔和暖绿边框色（语义绿）。
const AUTO_SCROLL_GREEN_DARK: u32 = 0xa0c47a;
const AUTO_SCROLL_GREEN_LIGHT: u32 = 0x52752d;

/// 后台进度快照载荷（传给 [`on_progress`] 更新覆盖层三窗状态）。
pub struct ScrollProgressUpdate {
    pub width: u32,
    pub height: u32,
    pub segments: u32,
    pub direction: Option<ScrollDirection>,
    pub auto_scroll_direction: ScrollDirection,
    pub auto_scrolling: bool,
    pub super_long: bool,
    pub limit_reached: bool,
    pub stalled_hint: bool,
    pub preview_png: Option<Vec<u8>>,
}

/// 滚动长截图覆盖层单例状态机相位。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ScrollPhase {
    Idle,
    Active {
        region: ScreenRect,
        width: u32,
        height: u32,
        segments: u32,
        direction: Option<ScrollDirection>,
        auto_scroll_direction: ScrollDirection,
        auto_scrolling: bool,
        super_long: bool,
        limit_reached: bool,
        stalled_hint: bool,
        dash_phase: u32,
    },
    Finishing {
        region: ScreenRect,
        target: ScrollFinishTarget,
        width: u32,
        height: u32,
        segments: u32,
    },
}

impl ScrollPhase {
    pub fn is_active(&self) -> bool {
        !matches!(self, Self::Idle)
    }

    pub fn is_super_long(&self) -> bool {
        matches!(
            self,
            Self::Active {
                super_long: true,
                ..
            }
        )
    }

    #[cfg(test)]
    pub fn is_finishing(&self) -> bool {
        matches!(self, Self::Finishing { .. })
    }

    pub fn enter_active(&mut self, region: ScreenRect) -> bool {
        if self.is_active() {
            return false;
        }
        *self = Self::Active {
            region,
            width: region.width.max(1),
            height: region.height.max(1),
            segments: 1,
            direction: None,
            auto_scroll_direction: ScrollDirection::Down,
            auto_scrolling: false,
            super_long: false,
            limit_reached: false,
            stalled_hint: false,
            dash_phase: 0,
        };
        true
    }

    #[allow(clippy::too_many_arguments)]
    pub fn apply_progress(
        &mut self,
        width: u32,
        height: u32,
        segments: u32,
        direction: Option<ScrollDirection>,
        auto_scroll_direction: ScrollDirection,
        auto_scrolling: bool,
        super_long: bool,
        limit_reached: bool,
        stalled_hint: bool,
    ) -> bool {
        match self {
            Self::Active {
                width: cur_w,
                height: cur_h,
                segments: cur_seg,
                direction: cur_dir,
                auto_scroll_direction: cur_auto_dir,
                auto_scrolling: cur_auto,
                super_long: cur_super,
                limit_reached: cur_limit,
                stalled_hint: cur_stalled,
                dash_phase,
                ..
            } => {
                *cur_w = width.max(1);
                *cur_h = height.max(1);
                *cur_seg = segments.max(1);
                *cur_dir = direction;
                *cur_auto_dir = auto_scroll_direction;
                *cur_auto = auto_scrolling;
                *cur_super = super_long;
                *cur_limit = limit_reached;
                *cur_stalled = stalled_hint;
                *dash_phase = dash_phase.wrapping_add(1);
                true
            }
            Self::Idle | Self::Finishing { .. } => false,
        }
    }

    pub fn enter_finishing(&mut self, target: ScrollFinishTarget) -> bool {
        let Self::Active {
            region,
            width,
            height,
            segments,
            ..
        } = *self
        else {
            return false;
        };
        *self = Self::Finishing {
            region,
            target,
            width,
            height,
            segments,
        };
        true
    }

    pub fn reset_idle(&mut self) {
        *self = Self::Idle;
    }
}

/// 纯函数：计算侧边实时长图缩略预览条的物理像素矩形。
/// - 优先贴选区右侧留 `10px` 间距（可见宽度 `196px`，高与选区对齐并钳位工作区）；
/// - 右侧放不下时自动翻到选区左侧；
/// - 若两侧均放不下（如全屏选区或窄屏），返回 `None` 优雅隐藏预览条，绝不遮挡选区；
/// - 完整兼容多屏异 DPI 与负坐标副屏。
pub fn compute_scroll_preview_strip_rect(
    region: ScreenRect,
    work: ScreenRect,
    scale: f32,
) -> Option<ScreenRect> {
    let s = scale.clamp(1.0, 4.0);
    let inset_phys = (PREVIEW_STRIP_SHADOW_INSET * s).round() as i32;
    let gap_phys = (PREVIEW_STRIP_GAP * s).round() as i32;
    let margin_phys = (8.0 * s).round() as i32;
    let shell_w_phys = (PREVIEW_STRIP_SHELL_W * s).round().max(1.0) as i32;
    let win_w_phys = shell_w_phys + 2 * inset_phys;

    let work_left = work.x;
    let work_right = work.x.saturating_add(work.width as i32);
    let work_top = work.y;
    let work_bottom = work.y.saturating_add(work.height as i32);

    let region_right = region.x.saturating_add(region.width as i32);
    let right_shell_x = region_right.saturating_add(gap_phys);
    let left_shell_x = region
        .x
        .saturating_sub(gap_phys)
        .saturating_sub(shell_w_phys);

    let shell_x =
        if right_shell_x.saturating_add(shell_w_phys) <= work_right.saturating_sub(margin_phys) {
            right_shell_x
        } else if left_shell_x >= work_left.saturating_add(margin_phys) {
            left_shell_x
        } else {
            return None;
        };

    let min_shell_h_phys = (PREVIEW_STRIP_MIN_H * s).round() as i32;
    let max_shell_h_phys =
        (work.height as i32 - 2 * margin_phys - 2 * inset_phys).max(min_shell_h_phys);
    let shell_h_phys = (region.height as i32).clamp(min_shell_h_phys, max_shell_h_phys);
    let win_h_phys = (shell_h_phys + 2 * inset_phys)
        .min(work.height as i32)
        .max(1);

    let raw_win_x = shell_x.saturating_sub(inset_phys);
    let raw_win_y = region.y.saturating_sub(inset_phys);
    let max_win_x = work_right.saturating_sub(win_w_phys);
    let max_win_y = work_bottom.saturating_sub(win_h_phys);

    Some(ScreenRect {
        x: raw_win_x.clamp(work_left, max_win_x.max(work_left)),
        y: raw_win_y.clamp(work_top, max_win_y.max(work_top)),
        width: win_w_phys.min(work.width as i32).max(1) as u32,
        height: win_h_phys as u32,
    })
}

fn bar_logical_size(phase: &ScrollPhase, en: bool) -> (f32, f32) {
    match phase {
        ScrollPhase::Active { .. } => (
            if en { BAR_ACTIVE_W_EN } else { BAR_ACTIVE_W_ZH },
            BAR_ACTIVE_H,
        ),
        ScrollPhase::Finishing { .. } | ScrollPhase::Idle => (BAR_FINISHING_W, BAR_FINISHING_H),
    }
}

fn format_scroll_finished_toast(
    target: ScrollFinishTarget,
    width: u32,
    height: u32,
    en: bool,
) -> Option<String> {
    match target {
        ScrollFinishTarget::Copy => Some(if en {
            format!("Scroll screenshot copied ({width}×{height})")
        } else {
            format!("已复制长截图（{width}×{height}）")
        }),
        ScrollFinishTarget::SavePng => Some(if en {
            format!("Scroll screenshot saved ({width}×{height})")
        } else {
            format!("已保存长截图（{width}×{height}）")
        }),
        ScrollFinishTarget::Pin => None,
    }
}

struct ScrollSession {
    phase: ScrollPhase,
    frame_window: Option<WindowHandle<Root>>,
    frame_view: Option<Entity<ScrollFrameView>>,
    bar_window: Option<WindowHandle<Root>>,
    bar_view: Option<Entity<ScrollBarView>>,
    preview_window: Option<WindowHandle<Root>>,
    preview_view: Option<Entity<ScrollPreviewStripView>>,
    session_gen: u64,
    started: bool,
    preview_gen: u64,
    cancelling: bool,
    actions: Option<Sender<Action>>,
    dark: bool,
    en: bool,
}

impl Default for ScrollSession {
    fn default() -> Self {
        Self {
            phase: ScrollPhase::Idle,
            frame_window: None,
            frame_view: None,
            bar_window: None,
            bar_view: None,
            preview_window: None,
            preview_view: None,
            session_gen: 0,
            started: false,
            preview_gen: 0,
            cancelling: false,
            actions: None,
            dark: true,
            en: false,
        }
    }
}

thread_local! {
    static SESSION: RefCell<ScrollSession> = RefCell::new(ScrollSession::default());
}

/// 当前是否处于滚动长截图活跃或收尾态。
pub fn is_active() -> bool {
    SESSION.with(|s| {
        let st = s.borrow();
        st.cancelling || st.phase.is_active()
    })
}

/// 当前滚动长截图是否已进入 L2 超长模式（仅允许另存 PNG）。
pub fn is_super_long() -> bool {
    SESSION.with(|s| s.borrow().phase.is_super_long())
}

/// 同步语言与主题。
pub fn sync_settings(settings: &GpuiSettings, dark: bool) {
    SESSION.with(|s| {
        let mut st = s.borrow_mut();
        st.en = settings.is_english();
        st.dark = dark;
    });
}

struct RecoveredScrollWindows {
    frame: Option<WindowHandle<Root>>,
    bar: Option<WindowHandle<Root>>,
    preview: Option<WindowHandle<Root>>,
    preview_view: Option<Entity<ScrollPreviewStripView>>,
}

/// 极端异常兜底：当控制条句柄缺失或失效时，取消后台长截图并安全复位回 `Idle`。
fn recover_missing_bar() -> RecoveredScrollWindows {
    SESSION.with(|s| {
        let mut st = s.borrow_mut();
        if st.phase.is_active() {
            st.cancelling = st.started
                && st
                    .actions
                    .as_ref()
                    .is_some_and(|tx| tx.send(Action::CancelScrollCapture).is_ok());
        }
        st.started = false;
        st.phase.reset_idle();
        st.preview_gen = st.preview_gen.wrapping_add(1).max(1);
        st.frame_view = None;
        st.bar_view = None;
        let preview_view = st.preview_view.take();
        RecoveredScrollWindows {
            frame: st.frame_window.take(),
            bar: st.bar_window.take(),
            preview: st.preview_window.take(),
            preview_view,
        }
    })
}

/// 若控制条窗口存在，调用 `native::bring_to_front` 将其拉回最前并返回 `true`；
/// 若句柄丢失或窗口失效，则自动取消后台并安全复位回 `Idle` 返回 `false`（防止卡死）。
pub fn focus_bar(cx: &mut App) -> bool {
    let bar = SESSION.with(|s| s.borrow().bar_window);
    if let Some(h) = bar
        && h.update(cx, |_, window, _| native::bring_to_front(window))
            .is_ok()
    {
        return true;
    }
    let recovered = recover_missing_bar();
    if let Some(h) = recovered.frame {
        let _ = h.update(cx, |_, w, _| w.remove_window());
    }
    if let Some(h) = recovered.bar {
        let _ = h.update(cx, |_, w, _| w.remove_window());
    }
    if let Some(h) = recovered.preview {
        let _ = h.update(cx, |_, w, cx| {
            if let Some(view) = recovered.preview_view.as_ref() {
                view.update(cx, |this, _| this.drop_texture(w));
            }
            w.remove_window();
        });
    }
    native::refresh_dock();
    false
}

/// 外部入口（如托盘菜单）完成并复制当前长截图（若已进入超长模式则自动转另存 PNG）。
pub fn finish_copy_from_external(cx: &mut App) {
    let target = if is_super_long() {
        ScrollFinishTarget::SavePng
    } else {
        ScrollFinishTarget::Copy
    };
    finish_with_target(target, cx);
}

/// 外部入口（如托盘菜单）另存当前超长截图为 PNG。
pub fn finish_save_from_external(cx: &mut App) {
    finish_with_target(ScrollFinishTarget::SavePng, cx);
}

/// 外部入口（如托盘菜单或应用退出）取消当前滚动长截图并关闭全部覆盖窗。
pub fn cancel_from_external(cx: &mut App) {
    let active = SESSION.with(|s| {
        let st = s.borrow();
        st.phase.is_active() || st.cancelling
    });
    if active {
        cancel_windows(cx);
    }
}

/// `main.rs` 的 `on_window_closed` 退出守卫：匹配边框窗、控制条窗或侧边预览条窗时清理句柄并返回 `true`。
pub fn clear_if_scroll_window(id: WindowId, cx: &mut App) -> bool {
    let (matched, unexpected) = SESSION.with(|s| {
        let mut st = s.borrow_mut();
        let bar = st.bar_window.is_some_and(|h| h.window_id() == id);
        let frame = st.frame_window.is_some_and(|h| h.window_id() == id);
        let preview = st.preview_window.is_some_and(|h| h.window_id() == id);
        if bar {
            st.bar_window = None;
            st.bar_view = None;
        }
        if frame {
            st.frame_window = None;
            st.frame_view = None;
        }
        if preview {
            st.preview_gen = st.preview_gen.wrapping_add(1);
            st.preview_window = None;
            st.preview_view = None;
        }
        (
            bar || frame || preview,
            (bar || frame) && st.phase.is_active(),
        )
    });
    if unexpected {
        cancel_windows(cx);
    }
    matched
}

fn close_frame_and_preview_windows(cx: &mut App) {
    let (frame, preview, preview_view) = SESSION.with(|s| {
        let mut st = s.borrow_mut();
        st.preview_gen = st.preview_gen.wrapping_add(1).max(1);
        st.frame_view = None;
        (
            st.frame_window.take(),
            st.preview_window.take(),
            st.preview_view.take(),
        )
    });
    if let Some(h) = frame {
        let _ = h.update(cx, |_, w, _| w.remove_window());
    }
    if let Some(h) = preview {
        let _ = h.update(cx, |_, w, cx| {
            if let Some(view) = preview_view.as_ref() {
                view.update(cx, |this, _| this.drop_texture(w));
            }
            w.remove_window();
        });
    }
}

fn close_all_scroll_windows(cx: &mut App) {
    let (frame, bar, preview, preview_view) = SESSION.with(|s| {
        let mut st = s.borrow_mut();
        st.started = false;
        st.phase.reset_idle();
        st.preview_gen = st.preview_gen.wrapping_add(1).max(1);
        st.frame_view = None;
        st.bar_view = None;
        (
            st.frame_window.take(),
            st.bar_window.take(),
            st.preview_window.take(),
            st.preview_view.take(),
        )
    });
    if let Some(h) = frame {
        let _ = h.update(cx, |_, w, _| w.remove_window());
    }
    if let Some(h) = bar {
        let _ = h.update(cx, |_, w, _| w.remove_window());
    }
    if let Some(h) = preview {
        let _ = h.update(cx, |_, w, cx| {
            if let Some(view) = preview_view.as_ref() {
                view.update(cx, |this, _| this.drop_texture(w));
            }
            w.remove_window();
        });
    }
    native::refresh_dock();
}

fn cancel_windows(cx: &mut App) {
    SESSION.with(|s| {
        let mut st = s.borrow_mut();
        if st.phase.is_active() {
            st.cancelling = st.started
                && st
                    .actions
                    .as_ref()
                    .is_some_and(|tx| tx.send(Action::CancelScrollCapture).is_ok());
        }
    });
    close_all_scroll_windows(cx);
}

fn finish_with_target(target: ScrollFinishTarget, cx: &mut App) {
    if target != ScrollFinishTarget::SavePng
        && let Some((msg, dark)) = SESSION.with(|s| {
            let st = s.borrow();
            let ScrollPhase::Active {
                width,
                height,
                super_long,
                ..
            } = st.phase
            else {
                return None;
            };
            if super_long {
                let msg = if st.en {
                    "Super-long mode (>15,000 px or 36M px) only supports Save PNG."
                } else {
                    "超长模式（超过 15,000px 或 3,600 万像素）仅支持另存为 PNG"
                };
                return Some((msg, st.dark));
            }
            if target == ScrollFinishTarget::Pin {
                let msg = if width.max(height) > crate::screenshot_pin::PIN_MAX_EDGE {
                    if st.en {
                        "Image exceeds 4096 px. Copy or save it instead."
                    } else {
                        "长图超过 4096 像素，请改用复制或另存"
                    }
                } else if !crate::screenshot_pin::can_accept_new_pin() {
                    crate::screenshot_pin::PinLimitError::TooManyPins.message(st.en)
                } else {
                    return None;
                };
                return Some((msg, st.dark));
            }
            None
        })
    {
        toast_window::show_global_toast(msg, true, dark, cx);
        return;
    }
    let sent = SESSION.with(|s| {
        let mut st = s.borrow_mut();
        if !st.started || !st.phase.enter_finishing(target) {
            return None;
        }
        Some(
            st.actions
                .as_ref()
                .is_some_and(|tx| tx.send(Action::FinishScrollCapture(target)).is_ok()),
        )
    });
    let Some(sent) = sent else {
        return;
    };
    if !sent {
        close_all_scroll_windows(cx);
        return;
    }
    close_frame_and_preview_windows(cx);
    notify_bar_and_frame(cx, true);
}

fn notify_bar_and_frame(cx: &mut App, resize_bar: bool) {
    let (frame_view, bar_view, bar_win, phase, en) = SESSION.with(|s| {
        let st = s.borrow();
        (
            st.frame_view.clone(),
            st.bar_view.clone(),
            st.bar_window,
            st.phase.clone(),
            st.en,
        )
    });
    if let Some(fv) = frame_view {
        fv.update(cx, |view, cx| {
            view.phase = phase.clone();
            cx.notify();
        });
    }
    if let Some(bv) = bar_view {
        bv.update(cx, |view, cx| {
            view.phase = phase.clone();
            cx.notify();
        });
    }
    if resize_bar && let Some(bw) = bar_win {
        let region = match phase {
            ScrollPhase::Active { region, .. } | ScrollPhase::Finishing { region, .. } => {
                Some(region)
            }
            ScrollPhase::Idle => None,
        };
        if let Some(region) = region {
            let (bw_log, bh_log) = bar_logical_size(&phase, en);
            let center_x = region.x.saturating_add(region.width as i32 / 2);
            let center_y = region.y.saturating_add(region.height as i32 / 2);
            let (work, dpi) = native::monitor_work_area_for_point(center_x, center_y);
            let next_rect = compute_recording_bar_rect(region, work, bw_log, bh_log, dpi);
            let _ = bw.update(cx, |_, window, _| {
                native::schedule_scroll_bar_bounds(window, next_rect);
            });
        }
    }
}

fn overlaps(a: ScreenRect, b: ScreenRect) -> bool {
    a.x < b.x.saturating_add_unsigned(b.width)
        && b.x < a.x.saturating_add_unsigned(a.width)
        && a.y < b.y.saturating_add_unsigned(b.height)
        && b.y < a.y.saturating_add_unsigned(a.height)
}

fn opening(session_gen: u64) -> bool {
    SESSION.with(|s| {
        let st = s.borrow();
        st.session_gen == session_gen && matches!(st.phase, ScrollPhase::Active { .. })
    })
}

/// 启动滚动长截图覆盖层：打开 3px 外扩点击穿透细框 + 框外迷你控制条 + 侧边实时缩略预览条，
/// 并向 Runtime 发送 `Action::StartScrollCapture { region }`。
/// 与 `recording_overlay` 双向互斥；若已有活跃录屏或长截屏返回 `false`。
pub fn open(
    actions: Sender<Action>,
    region: ScreenRect,
    dark: bool,
    en: bool,
    cx: &mut App,
) -> bool {
    if crate::recording_overlay::is_active()
        || orava_platform::scroll_capture::validate_scroll_region(region).is_err()
    {
        return false;
    }
    let entered = SESSION.with(|s| {
        let mut st = s.borrow_mut();
        if st.cancelling || !st.phase.enter_active(region) {
            return false;
        }
        st.session_gen = st.session_gen.wrapping_add(1);
        st.started = false;
        st.actions = Some(actions.clone());
        st.dark = dark;
        st.en = en;
        st.preview_gen = st.preview_gen.wrapping_add(1).max(1);
        true
    });
    if !entered {
        return false;
    }

    toast_window::dismiss_active_toast(cx);
    native::refresh_dock();

    let center_x = region.x.saturating_add(region.width as i32 / 2);
    let center_y = region.y.saturating_add(region.height as i32 / 2);
    let (work, dpi) = native::monitor_work_area_for_point(center_x, center_y);
    let scale = dpi.clamp(1.0, 4.0);
    let border_phys = (FRAME_BORDER_LOGICAL_PX * scale).round().max(3.0) as i32;
    let frame_rect = compute_recording_frame_rect(region, border_phys);

    let phase_snapshot = SESSION.with(|s| s.borrow().phase.clone());
    let (bar_w_log, bar_h_log) = bar_logical_size(&phase_snapshot, en);
    let bar_rect = compute_recording_bar_rect(region, work, bar_w_log, bar_h_log, scale);
    if overlaps(bar_rect, region) || bar_rect.width < (bar_w_log * scale).round() as u32 {
        close_all_scroll_windows(cx);
        return false;
    }
    let preview_rect = compute_scroll_preview_strip_rect(region, work, scale)
        .filter(|r| !overlaps(*r, bar_rect) && !overlaps(*r, region));
    let session_gen = SESSION.with(|s| s.borrow().session_gen);

    // 1. 外扩 3px 点击穿透细边框窗（不启用 WDA_EXCLUDEFROMCAPTURE）
    let frame_bounds = Bounds::new(
        point(
            px(frame_rect.x as f32 / scale),
            px(frame_rect.y as f32 / scale),
        ),
        size(
            px(frame_rect.width as f32 / scale),
            px(frame_rect.height as f32 / scale),
        ),
    );
    let frame_phase = phase_snapshot.clone();
    let frame_task = cx.open_window(
        WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(frame_bounds)),
            titlebar: None,
            kind: WindowKind::PopUp,
            is_resizable: false,
            is_minimizable: false,
            is_movable: false,
            show: false,
            focus: false,
            window_background: WindowBackgroundAppearance::Transparent,
            ..Default::default()
        },
        move |window, cx| {
            window.set_window_title("Orava · Scroll Frame");
            if !opening(session_gen) {
                window.remove_window();
            } else if !native::configure_scroll_frame_window(window, frame_rect, border_phys) {
                window.remove_window();
                cx.defer(move |cx| {
                    if opening(session_gen) {
                        cancel_windows(cx);
                        toast_window::show_global_toast(
                            if en {
                                "Could not initialize scroll capture controls"
                            } else {
                                "长截屏窗口初始化失败"
                            },
                            true,
                            dark,
                            cx,
                        );
                    }
                });
            }
            let view = cx.new(|_| ScrollFrameView {
                phase: frame_phase,
                dark,
            });
            let view_clone = view.clone();
            SESSION.with(|s| {
                let mut st = s.borrow_mut();
                if st.session_gen != session_gen || !st.phase.is_active() {
                    return;
                }
                st.frame_window = window.window_handle().downcast::<Root>();
                st.frame_view = Some(view_clone);
            });
            cx.new(|cx| Root::new(view, window, cx).bg(transparent_black()))
        },
    );

    // 2. 框外迷你控制条窗（不启用 WDA_EXCLUDEFROMCAPTURE）
    let bar_bounds = Bounds::new(
        point(px(bar_rect.x as f32 / scale), px(bar_rect.y as f32 / scale)),
        size(px(bar_w_log), px(bar_h_log)),
    );
    let bar_phase = phase_snapshot;
    let bar_actions = actions.clone();
    let bar_task = cx.open_window(
        WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bar_bounds)),
            titlebar: None,
            kind: WindowKind::PopUp,
            is_resizable: false,
            is_minimizable: false,
            is_movable: false,
            show: false,
            focus: true,
            window_background: WindowBackgroundAppearance::Transparent,
            ..Default::default()
        },
        move |window, cx| {
            window.set_window_title("Orava · Scroll Controls");
            if !opening(session_gen) {
                window.remove_window();
            } else if !native::configure_scroll_bar_window(window, bar_rect) {
                window.remove_window();
                cx.defer(move |cx| {
                    if opening(session_gen) {
                        cancel_windows(cx);
                        toast_window::show_global_toast(
                            if en {
                                "Could not initialize scroll capture controls"
                            } else {
                                "长截屏窗口初始化失败"
                            },
                            true,
                            dark,
                            cx,
                        );
                    }
                });
            }
            let view =
                cx.new(|cx| ScrollBarView::new(bar_actions, bar_phase, dark, en, window, cx));
            let view_clone = view.clone();
            SESSION.with(|s| {
                let mut st = s.borrow_mut();
                if st.session_gen != session_gen || !st.phase.is_active() {
                    return;
                }
                st.bar_window = window.window_handle().downcast::<Root>();
                st.bar_view = Some(view_clone);
            });
            cx.new(|cx| Root::new(view, window, cx).bg(transparent_black()))
        },
    );

    // 3. 侧边实时长图缩略预览条（若屏幕太窄两侧都放不下则优雅隐藏，不遮挡选区）
    let preview_task = preview_rect.map(|strip_rect| {
        let strip_bounds = Bounds::new(
            point(
                px(strip_rect.x as f32 / scale),
                px(strip_rect.y as f32 / scale),
            ),
            size(
                px(strip_rect.width as f32 / scale),
                px(strip_rect.height as f32 / scale),
            ),
        );
        cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(strip_bounds)),
                titlebar: None,
                kind: WindowKind::PopUp,
                is_resizable: false,
                is_minimizable: false,
                is_movable: false,
                show: false,
                focus: false,
                window_background: WindowBackgroundAppearance::Transparent,
                ..Default::default()
            },
            move |window, cx| {
                window.set_window_title("Orava · Scroll Preview");
                if !opening(session_gen)
                    || !native::configure_scroll_preview_window(window, strip_rect)
                {
                    window.remove_window();
                }
                let view = cx.new(|_| ScrollPreviewStripView {
                    image: None,
                    img_w: region.width.max(1),
                    img_h: region.height.max(1),
                    segments: 1,
                    direction: None,
                    super_long: false,
                    stalled_hint: false,
                    dark,
                    en,
                });
                let weak = view.downgrade();
                window.on_window_should_close(cx, move |window, cx| {
                    if let Some(view) = weak.upgrade() {
                        view.update(cx, |this, _| this.drop_texture(window));
                    }
                    true
                });
                let view_clone = view.clone();
                SESSION.with(|s| {
                    let mut st = s.borrow_mut();
                    if st.session_gen != session_gen || !st.phase.is_active() {
                        return;
                    }
                    st.preview_window = window.window_handle().downcast::<Root>();
                    st.preview_view = Some(view_clone);
                });
                cx.new(|cx| Root::new(view, window, cx).bg(transparent_black()))
            },
        )
    });

    // 等编辑器退场、覆盖窗完成注册后再采首帧，避免采到遮罩或丢失首张预览。
    cx.spawn(async move |cx| {
        let frame = frame_task.await;
        let bar = bar_task.await;
        if let Some(pt) = preview_task {
            let _ = pt.await;
        }
        cx.update(|cx| {
            if !opening(session_gen) {
                return;
            }
            if frame.is_err()
                || bar.is_err()
                || actions.send(Action::StartScrollCapture { region }).is_err()
            {
                cancel_windows(cx);
                toast_window::show_global_toast(
                    if en {
                        "Could not open scroll capture controls"
                    } else {
                        "无法打开长截屏控制条"
                    },
                    true,
                    dark,
                    cx,
                );
            } else {
                SESSION.with(|s| s.borrow_mut().started = true);
            }
        });
    })
    .detach();

    true
}

/// 收到后台 `Event::ScrollCaptureProgress`：更新计数芯片、方向、超长态、滞后提示与侧边缩略预览条。
pub fn on_progress(update: ScrollProgressUpdate, cx: &mut App) {
    let ScrollProgressUpdate {
        width,
        height,
        segments,
        direction,
        auto_scroll_direction,
        auto_scrolling,
        super_long,
        limit_reached,
        stalled_hint,
        preview_png,
    } = update;
    let changed = SESSION.with(|s| {
        s.borrow_mut().phase.apply_progress(
            width,
            height,
            segments,
            direction,
            auto_scroll_direction,
            auto_scrolling,
            super_long,
            limit_reached,
            stalled_hint,
        )
    });
    if !changed {
        return;
    }
    notify_bar_and_frame(cx, false);

    // 同步预览条的方向锚定与超长/滞后状态，即使本帧未重绘缩略图也立即刷新头部状态。
    let preview_target = SESSION.with(|s| {
        let st = s.borrow();
        Some((st.preview_window?, st.preview_view.clone()?))
    });
    if let Some((win, view)) = preview_target {
        let _ = win.update(cx, |_, _, cx| {
            view.update(cx, |this, cx| {
                this.direction = direction;
                this.super_long = super_long;
                this.stalled_hint = stalled_hint;
                cx.notify();
            });
        });
    }

    if let Some(png) = preview_png {
        let has_preview = SESSION.with(|s| s.borrow().preview_window.is_some());
        if !has_preview {
            return;
        }
        let epoch = SESSION.with(|s| {
            let mut st = s.borrow_mut();
            st.preview_gen = st.preview_gen.wrapping_add(1).max(1);
            st.preview_gen
        });
        let bg = cx.background_executor().clone();
        cx.spawn(async move |cx| {
            let decoded = bg.spawn(async move { decode_png_render_image(&png) }).await;
            let Some(render_img) = decoded else {
                return;
            };
            cx.update(|cx| {
                let target = SESSION.with(|s| {
                    let st = s.borrow();
                    if st.preview_gen != epoch || !st.phase.is_active() {
                        return None;
                    }
                    Some((st.preview_window?, st.preview_view.clone()?))
                });
                if let Some((win, view)) = target {
                    let _ = win.update(cx, |_, window, cx| {
                        view.update(cx, |this, cx| {
                            this.update_preview(
                                render_img,
                                width,
                                height,
                                segments,
                                direction,
                                super_long,
                                stalled_hint,
                                window,
                                cx,
                            );
                        });
                    });
                }
            });
        })
        .detach();
    }
}

/// 收到后台 `Event::ScrollCaptureFinished`：关闭全部覆盖窗并弹出对应轻提示。
pub fn on_finished(
    target: ScrollFinishTarget,
    width: u32,
    height: u32,
    dark: bool,
    en: bool,
    cx: &mut App,
) {
    let cancelled = SESSION.with(|s| std::mem::take(&mut s.borrow_mut().cancelling));
    close_all_scroll_windows(cx);
    if !cancelled && let Some(msg) = format_scroll_finished_toast(target, width, height, en) {
        toast_window::show_global_toast(msg, false, dark, cx);
    }
}

/// 收到后台 `Event::ScrollCaptureFailed`：关闭全部覆盖窗并弹出错误轻提示。
pub fn on_failed(msg: String, dark: bool, _en: bool, cx: &mut App) {
    let cancelled = SESSION.with(|s| std::mem::take(&mut s.borrow_mut().cancelling));
    close_all_scroll_windows(cx);
    if !cancelled {
        toast_window::show_global_toast(msg, true, dark, cx);
    }
}

/// 收到后台 `Event::ScrollCaptureCancelled`：静默清理全部覆盖窗。
pub fn on_cancelled(cx: &mut App) {
    let unsaved = SESSION.with(|s| {
        let mut st = s.borrow_mut();
        st.cancelling = false;
        matches!(
            st.phase,
            ScrollPhase::Finishing {
                target: ScrollFinishTarget::SavePng,
                ..
            }
        )
        .then_some((st.en, st.dark))
    });
    close_all_scroll_windows(cx);
    if let Some((en, dark)) = unsaved {
        toast_window::show_global_toast(
            if en {
                "Capture ended without saving."
            } else {
                "长截屏已结束，图片未保存"
            },
            false,
            dark,
            cx,
        );
    }
}

// ---------------------------------------------------------------------------
// ① 选区外扩 3px 点击穿透细边框视图（ScrollFrameView）
// ---------------------------------------------------------------------------

struct ScrollFrameView {
    phase: ScrollPhase,
    dark: bool,
}

impl Render for ScrollFrameView {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        let (border_col, dashed) = match &self.phase {
            ScrollPhase::Active {
                auto_scrolling,
                limit_reached,
                stalled_hint,
                dash_phase,
                ..
            } => {
                if *limit_reached {
                    (rgb(PAUSED_AMBER_RGB), false)
                } else if *stalled_hint {
                    (rgb(PAUSED_AMBER_RGB), true)
                } else if *auto_scrolling {
                    let base = if self.dark {
                        AUTO_SCROLL_GREEN_DARK
                    } else {
                        AUTO_SCROLL_GREEN_LIGHT
                    };
                    let col = if native::prefers_reduced_motion() || dash_phase.is_multiple_of(2) {
                        rgb(base)
                    } else {
                        rgba((base << 8) | 0xcc)
                    };
                    (col, true)
                } else {
                    let col = if native::prefers_reduced_motion() || dash_phase.is_multiple_of(2) {
                        rgb(READY_ORANGE_RGB)
                    } else {
                        rgba((READY_ORANGE_RGB << 8) | 0xd0)
                    };
                    (col, true)
                }
            }
            ScrollPhase::Finishing { .. } | ScrollPhase::Idle => return div().size_full(),
        };

        let border_canvas = canvas(
            |_, _, _| {},
            move |bounds, _, window, _| {
                let sw = FRAME_BORDER_LOGICAL_PX;
                let half = sw * 0.5;
                let x0 = f32::from(bounds.origin.x) + half;
                let y0 = f32::from(bounds.origin.y) + half;
                let x1 = (f32::from(bounds.origin.x) + f32::from(bounds.size.width) - half).max(x0);
                let y1 =
                    (f32::from(bounds.origin.y) + f32::from(bounds.size.height) - half).max(y0);

                let mut pb = PathBuilder::stroke(px(sw));
                if dashed {
                    pb = pb.dash_array(&[px(8.0), px(5.0)]);
                }
                pb.move_to(point(px(x0), px(y0)));
                pb.line_to(point(px(x1), px(y0)));
                pb.line_to(point(px(x1), px(y1)));
                pb.line_to(point(px(x0), px(y1)));
                pb.close();
                if let Ok(path) = pb.build() {
                    window.paint_path(path, border_col);
                }
            },
        )
        .absolute()
        .inset_0();

        div().relative().size_full().child(border_canvas)
    }
}

// ---------------------------------------------------------------------------
// ② 框外迷你控制条视图（ScrollBarView）
// ---------------------------------------------------------------------------

struct ScrollBarView {
    _keys: Subscription,
    actions: Sender<Action>,
    phase: ScrollPhase,
    dark: bool,
    en: bool,
    focus: FocusHandle,
}

impl ScrollBarView {
    fn new(
        actions: Sender<Action>,
        phase: ScrollPhase,
        dark: bool,
        en: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let focus = cx.focus_handle();
        focus.focus(window, cx);
        let weak = cx.weak_entity();
        let my_id = window.window_handle().window_id();
        let keys = cx.intercept_keystrokes(move |event, w, cx| {
            if w.window_handle().window_id() != my_id {
                return;
            }
            if let Some(view) = weak.upgrade() {
                view.update(cx, |this, cx| this.on_key(event, cx));
            }
        });
        Self {
            _keys: keys,
            actions,
            phase,
            dark,
            en,
            focus,
        }
    }

    fn on_key(&mut self, event: &KeystrokeEvent, cx: &mut Context<Self>) {
        let key = event.keystroke.key.to_ascii_lowercase();
        let mods = event.keystroke.modifiers;
        let ctrl = mods.control || mods.platform;
        match key.as_str() {
            "escape" => {
                cx.stop_propagation();
                cx.defer(cancel_windows);
            }
            "enter" if !ctrl && !mods.alt => {
                if let ScrollPhase::Active { super_long, .. } = self.phase {
                    cx.stop_propagation();
                    let target = if super_long {
                        ScrollFinishTarget::SavePng
                    } else {
                        ScrollFinishTarget::Copy
                    };
                    cx.defer(move |cx| finish_with_target(target, cx));
                }
            }
            "z" if !ctrl && !mods.alt => {
                if let ScrollPhase::Active { segments, .. } = self.phase
                    && segments > 1
                {
                    cx.stop_propagation();
                    let _ = self.actions.send(Action::UndoScrollCapture);
                }
            }
            "a" if !ctrl && !mods.alt => {
                if let ScrollPhase::Active {
                    auto_scrolling,
                    limit_reached,
                    ..
                } = self.phase
                    && (!limit_reached || auto_scrolling)
                {
                    cx.stop_propagation();
                    let _ = self
                        .actions
                        .send(Action::SetScrollAutoScroll(!auto_scrolling));
                }
            }
            _ => {}
        }
    }
}

impl Render for ScrollBarView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = Palette::new(self.dark);
        let en = self.en;
        let btn_r = bar_button_radius(30.0);

        let content = match &self.phase {
            ScrollPhase::Active {
                width,
                height,
                segments,
                direction,
                auto_scroll_direction,
                auto_scrolling,
                super_long,
                limit_reached,
                stalled_hint,
                ..
            } => {
                let segs = *segments;
                let locked_dir = *direction;
                let auto_dir = *auto_scroll_direction;
                let auto_on = *auto_scrolling;
                let is_super_long = *super_long;
                let at_limit = *limit_reached;
                let stalled = *stalled_hint;
                let undo_disabled = segs <= 1;
                let auto_disabled = at_limit && !auto_on;
                let dir_toggle_locked = locked_dir.is_some();

                let dir_tag = match locked_dir {
                    None => {
                        if en {
                            "↕ Any"
                        } else {
                            "上下皆可"
                        }
                    }
                    Some(ScrollDirection::Down) => {
                        if en {
                            "↓ Down"
                        } else {
                            "↓ 向下"
                        }
                    }
                    Some(ScrollDirection::Up) => {
                        if en {
                            "↑ Up"
                        } else {
                            "↑ 向上"
                        }
                    }
                };
                let stats_text = if en {
                    format!("{segs} seg · {width}×{height} · {dir_tag}")
                } else {
                    format!("已拼 {segs} 段 · {width}×{height} · {dir_tag}")
                };
                let auto_label = if auto_on {
                    if en { "Stop" } else { "停滚" }
                } else if en {
                    "Auto"
                } else {
                    "自动滚"
                };
                let auto_dir_glyph = match auto_dir {
                    ScrollDirection::Down => "↓",
                    ScrollDirection::Up => "↑",
                };
                let next_auto_dir = match auto_dir {
                    ScrollDirection::Down => ScrollDirection::Up,
                    ScrollDirection::Up => ScrollDirection::Down,
                };
                let auto_green = rgb(if self.dark {
                    AUTO_SCROLL_GREEN_DARK
                } else {
                    AUTO_SCROLL_GREEN_LIGHT
                });
                let amber_badge: Option<&'static str> = if at_limit {
                    Some(if en { "Limit" } else { "已达上限" })
                } else if stalled {
                    Some(if en {
                        "Too fast · scroll back"
                    } else {
                        "滚太快，请略微回滚"
                    })
                } else if is_super_long {
                    Some(if en {
                        "Super-long · Save only"
                    } else {
                        "超长模式 · 仅另存"
                    })
                } else {
                    None
                };

                div()
                    .w_full()
                    .h_full()
                    .px(px(BAR_INNER_PAD))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(5.))
                    // 左侧：实时计数芯片 + 方向态 + 暖琥珀提示徽标
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .items_center()
                            .gap(px(5.))
                            .child(
                                div()
                                    .h(px(28.))
                                    .px(px(8.))
                                    .flex()
                                    .items_center()
                                    .gap(px(5.))
                                    .rounded(px(btn_r))
                                    .bg(p.track)
                                    .child(div().size(px(7.)).flex_none().rounded_full().bg(
                                        if at_limit || stalled || is_super_long {
                                            rgb(PAUSED_AMBER_RGB)
                                        } else if auto_on {
                                            auto_green
                                        } else {
                                            rgb(READY_ORANGE_RGB)
                                        },
                                    ))
                                    .child(
                                        div()
                                            .font(code_font())
                                            .text_size(px(11.5))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(p.ink)
                                            .whitespace_nowrap()
                                            .child(stats_text),
                                    ),
                            )
                            .when_some(amber_badge, |v, badge_text| {
                                v.child(
                                    div()
                                        .h(px(24.))
                                        .px(px(7.))
                                        .flex()
                                        .items_center()
                                        .rounded_full()
                                        .bg(rgba((PAUSED_AMBER_RGB << 8) | 0x2a))
                                        .border_1()
                                        .border_color(rgb(PAUSED_AMBER_RGB))
                                        .text_size(px(11.))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(rgb(PAUSED_AMBER_RGB))
                                        .whitespace_nowrap()
                                        .child(badge_text),
                                )
                            }),
                    )
                    // 右侧：自动滚动 + 方向切换 + 撤回 + 1A 一步直出（钉图 / 另存 / 取消 / 完成复制）
                    .child(
                        div()
                            .flex_none()
                            .flex()
                            .items_center()
                            .gap(px(4.))
                            // 自动滚动开关
                            .child(
                                div()
                                    .id("scroll-auto-btn")
                                    .h(px(30.))
                                    .px(px(8.))
                                    .flex()
                                    .items_center()
                                    .gap(px(4.))
                                    .rounded(px(btn_r))
                                    .bg(if auto_on {
                                        rgba((AUTO_SCROLL_GREEN_DARK << 8) | 0x28)
                                    } else {
                                        p.card
                                    })
                                    .border_1()
                                    .border_color(if auto_on { auto_green } else { p.line })
                                    .text_size(px(12.))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(if auto_on { auto_green } else { p.ink })
                                    .whitespace_nowrap()
                                    .when(auto_disabled, |v| v.opacity(0.4))
                                    .when(!auto_disabled, |v| {
                                        v.cursor_pointer()
                                            .hover(move |s| s.bg(p.hover).border_color(p.brand))
                                            .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                                cx.stop_propagation();
                                            })
                                            .on_click(cx.listener(move |this, _, _, _| {
                                                let _ = this
                                                    .actions
                                                    .send(Action::SetScrollAutoScroll(!auto_on));
                                            }))
                                    })
                                    .tooltip(move |w, cx| {
                                        Tooltip::new(if en {
                                            "Toggle auto scroll · A"
                                        } else {
                                            "切换自动滚动 · A"
                                        })
                                        .build(w, cx)
                                    })
                                    .child(
                                        svg()
                                            .data(if auto_on { SCROLL_LONG } else { PLAY })
                                            .size(px(13.))
                                            .text_color(if auto_on { auto_green } else { p.ink }),
                                    )
                                    .child(auto_label),
                            )
                            // 紧凑方向切换按钮（↓ / ↑）
                            .child(
                                div()
                                    .id("scroll-dir-btn")
                                    .w(px(26.))
                                    .h(px(30.))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .rounded(px(btn_r))
                                    .bg(p.card)
                                    .border_1()
                                    .border_color(p.line)
                                    .font(code_font())
                                    .text_size(px(12.5))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(p.ink)
                                    .when(dir_toggle_locked, |v| v.opacity(0.48))
                                    .when(!dir_toggle_locked, |v| {
                                        v.cursor_pointer()
                                            .hover(move |s| {
                                                s.bg(p.hover)
                                                    .border_color(p.brand)
                                                    .text_color(p.brand)
                                            })
                                            .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                                cx.stop_propagation();
                                            })
                                            .on_click(cx.listener(move |this, _, _, _| {
                                                let _ = this.actions.send(
                                                    Action::SetScrollAutoScrollDirection(
                                                        next_auto_dir,
                                                    ),
                                                );
                                            }))
                                    })
                                    .tooltip(move |w, cx| {
                                        Tooltip::new(if dir_toggle_locked {
                                            if en {
                                                "Direction locked — undo to first screen to switch"
                                            } else {
                                                "方向已锁定，撤回至首屏可切换"
                                            }
                                        } else if en {
                                            "Switch auto-scroll direction (Down / Up)"
                                        } else {
                                            "切换自动滚动方向（向下 / 向上）"
                                        })
                                        .build(w, cx)
                                    })
                                    .child(auto_dir_glyph),
                            )
                            // 撤回上一屏
                            .child(
                                div()
                                    .id("scroll-undo-btn")
                                    .h(px(30.))
                                    .px(px(7.))
                                    .flex()
                                    .items_center()
                                    .gap(px(4.))
                                    .rounded(px(btn_r))
                                    .bg(p.card)
                                    .border_1()
                                    .border_color(p.line)
                                    .text_size(px(12.))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(p.ink)
                                    .whitespace_nowrap()
                                    .when(undo_disabled, |v| v.opacity(0.38))
                                    .when(!undo_disabled, |v| {
                                        v.cursor_pointer()
                                            .hover(move |s| {
                                                s.bg(p.hover)
                                                    .border_color(p.brand)
                                                    .text_color(p.brand)
                                            })
                                            .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                                cx.stop_propagation();
                                            })
                                            .on_click(cx.listener(|this, _, _, _| {
                                                let _ =
                                                    this.actions.send(Action::UndoScrollCapture);
                                            }))
                                    })
                                    .tooltip(move |w, cx| {
                                        Tooltip::new(if en {
                                            "Undo last segment · Z"
                                        } else {
                                            "撤回上一屏 · Z"
                                        })
                                        .build(w, cx)
                                    })
                                    .child(svg().data(UNDO02).size(px(14.)).text_color(p.ink))
                                    .child(if en { "Undo" } else { "撤回" }),
                            )
                            // 分隔线
                            .child(div().w(px(1.)).h(px(18.)).bg(p.divider))
                            // 钉图（L2 超长模式下置灰禁用）
                            .child(
                                div()
                                    .id("scroll-pin-btn")
                                    .h(px(30.))
                                    .px(px(7.))
                                    .flex()
                                    .items_center()
                                    .gap(px(4.))
                                    .rounded(px(btn_r))
                                    .bg(p.card)
                                    .border_1()
                                    .border_color(p.line)
                                    .text_size(px(12.))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(p.ink)
                                    .whitespace_nowrap()
                                    .when(is_super_long, |v| v.opacity(0.36))
                                    .when(!is_super_long, |v| {
                                        v.cursor_pointer()
                                            .hover(move |s| {
                                                s.bg(p.hover)
                                                    .border_color(p.brand)
                                                    .text_color(p.brand)
                                            })
                                            .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                                cx.stop_propagation();
                                            })
                                            .on_click(cx.listener(|_, _, _, cx| {
                                                cx.defer(|cx| {
                                                    finish_with_target(
                                                        ScrollFinishTarget::Pin,
                                                        cx,
                                                    );
                                                });
                                            }))
                                    })
                                    .tooltip(move |w, cx| {
                                        Tooltip::new(if is_super_long {
                                            if en {
                                                "Super-long mode (>15,000 px or 36M px): Save PNG only"
                                            } else {
                                                "超过 15,000px 或 3,600 万像素已进入超长模式，仅支持另存 PNG"
                                            }
                                        } else if en {
                                            "Pin to desktop"
                                        } else {
                                            "钉到桌面"
                                        })
                                        .build(w, cx)
                                    })
                                    .child(svg().data(PIN).size(px(14.)).text_color(p.ink))
                                    .child(if en { "Pin" } else { "钉图" }),
                            )
                            // 另存 PNG（L2 超长模式下升格为主高亮按钮，Enter 触发）
                            .child(
                                div()
                                    .id("scroll-save-btn")
                                    .h(px(30.))
                                    .px(px(if is_super_long { 10. } else { 7. }))
                                    .flex()
                                    .items_center()
                                    .gap(px(4.))
                                    .rounded(px(btn_r))
                                    .bg(if is_super_long { p.brand } else { p.card })
                                    .border_1()
                                    .border_color(if is_super_long { p.brand } else { p.line })
                                    .text_size(px(12.))
                                    .font_weight(if is_super_long {
                                        FontWeight::SEMIBOLD
                                    } else {
                                        FontWeight::MEDIUM
                                    })
                                    .text_color(if is_super_long { p.switch_fg } else { p.ink })
                                    .whitespace_nowrap()
                                    .cursor_pointer()
                                    .hover(move |s| {
                                        if is_super_long {
                                            s.opacity(0.92)
                                        } else {
                                            s.bg(p.hover)
                                                .border_color(p.brand)
                                                .text_color(p.brand)
                                        }
                                    })
                                    .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                        cx.stop_propagation();
                                    })
                                    .on_click(cx.listener(|_, _, _, cx| {
                                        cx.defer(|cx| {
                                            finish_with_target(ScrollFinishTarget::SavePng, cx);
                                        });
                                    }))
                                    .tooltip(move |w, cx| {
                                        Tooltip::new(if is_super_long {
                                            if en {
                                                "Save super-long PNG · Enter"
                                            } else {
                                                "另存超长 PNG · Enter"
                                            }
                                        } else if en {
                                            "Save as PNG"
                                        } else {
                                            "另存为 PNG"
                                        })
                                        .build(w, cx)
                                    })
                                    .child(svg().data(DOWNLOAD01).size(px(14.)).text_color(
                                        if is_super_long { p.switch_fg } else { p.ink },
                                    ))
                                    .child(if is_super_long {
                                        if en { "Save PNG" } else { "另存 PNG" }
                                    } else if en {
                                        "Save"
                                    } else {
                                        "另存"
                                    }),
                            )
                            // 取消 (Esc)
                            .child(
                                div()
                                    .id("scroll-cancel-btn")
                                    .size(px(30.))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .rounded(px(btn_r))
                                    .bg(p.card)
                                    .border_1()
                                    .border_color(p.line)
                                    .cursor_pointer()
                                    .hover(move |s| s.bg(p.hover).border_color(p.danger))
                                    .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                        cx.stop_propagation();
                                    })
                                    .on_click(cx.listener(|_, _, _, cx| {
                                        cx.defer(cancel_windows);
                                    }))
                                    .tooltip(move |w, cx| {
                                        Tooltip::new(if en {
                                            "Cancel · Esc"
                                        } else {
                                            "取消 · Esc"
                                        })
                                        .build(w, cx)
                                    })
                                    .child(svg().data(CANCEL01).size(px(14.)).text_color(p.muted)),
                            )
                            // 完成并复制（L2 超长模式下置灰禁用）
                            .child(
                                div()
                                    .id("scroll-copy-btn")
                                    .h(px(30.))
                                    .px(px(10.))
                                    .flex()
                                    .items_center()
                                    .gap(px(4.))
                                    .rounded(px(btn_r))
                                    .bg(if is_super_long { p.card } else { p.brand })
                                    .border_1()
                                    .border_color(if is_super_long { p.line } else { p.brand })
                                    .text_size(px(12.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(if is_super_long { p.muted } else { p.switch_fg })
                                    .whitespace_nowrap()
                                    .when(is_super_long, |v| v.opacity(0.38))
                                    .when(!is_super_long, |v| {
                                        v.cursor_pointer()
                                            .hover(|s| s.opacity(0.92))
                                            .active(|s| s.opacity(0.84))
                                            .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                                cx.stop_propagation();
                                            })
                                            .on_click(cx.listener(|_, _, _, cx| {
                                                cx.defer(|cx| {
                                                    finish_with_target(
                                                        ScrollFinishTarget::Copy,
                                                        cx,
                                                    );
                                                });
                                            }))
                                    })
                                    .tooltip(move |w, cx| {
                                        Tooltip::new(if is_super_long {
                                            if en {
                                                "Super-long mode (>15,000 px or 36M px): Save PNG only"
                                            } else {
                                                "超过 15,000px 或 3,600 万像素已进入超长模式，仅支持另存 PNG"
                                            }
                                        } else if en {
                                            "Finish & Copy · Enter"
                                        } else {
                                            "完成并复制 · Enter"
                                        })
                                        .build(w, cx)
                                    })
                                    .child(svg().data(TICK02).size(px(14.)).text_color(
                                        if is_super_long { p.muted } else { p.switch_fg },
                                    ))
                                    .child(if en { "Copy" } else { "完成复制" }),
                            ),
                    )
            }
            ScrollPhase::Finishing { target, .. } => {
                let label = match target {
                    ScrollFinishTarget::Copy => {
                        if en {
                            "Copying scroll screenshot…"
                        } else {
                            "正在合成并复制长截图…"
                        }
                    }
                    ScrollFinishTarget::Pin => {
                        if en {
                            "Preparing pin window…"
                        } else {
                            "正在生成钉图…"
                        }
                    }
                    ScrollFinishTarget::SavePng => {
                        if en {
                            "Saving PNG…"
                        } else {
                            "正在保存长截图…"
                        }
                    }
                };
                div()
                    .w_full()
                    .h_full()
                    .px(px(12.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .gap(px(8.))
                    .child(svg().data(SCROLL_LONG).size(px(15.)).text_color(p.brand))
                    .child(
                        div()
                            .text_size(px(12.))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(p.ink)
                            .child(label),
                    )
            }
            ScrollPhase::Idle => div().size_full(),
        };

        div()
            .id("scroll-bar-root")
            .size_full()
            .p(px(BAR_SHADOW_INSET))
            .font(ui_font())
            .text_size(px(BASE))
            .text_color(p.ink)
            .track_focus(&self.focus)
            .child(
                div()
                    .size_full()
                    .rounded(px(BAR_OUTER_RADIUS))
                    .bg(p.frost)
                    .border_1()
                    .border_color(p.shell_border())
                    .shadow(p.compact_shell_shadows())
                    .child(content),
            )
    }
}

// ---------------------------------------------------------------------------
// ③ 侧边实时长图缩略预览条视图（ScrollPreviewStripView）
// ---------------------------------------------------------------------------

struct ScrollPreviewStripView {
    image: Option<Arc<RenderImage>>,
    img_w: u32,
    img_h: u32,
    segments: u32,
    direction: Option<ScrollDirection>,
    super_long: bool,
    stalled_hint: bool,
    dark: bool,
    en: bool,
}

impl ScrollPreviewStripView {
    fn drop_texture(&mut self, w: &mut Window) {
        if let Some(old) = self.image.take() {
            let _ = w.drop_image(old);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn update_preview(
        &mut self,
        image: Arc<RenderImage>,
        img_w: u32,
        img_h: u32,
        segments: u32,
        direction: Option<ScrollDirection>,
        super_long: bool,
        stalled_hint: bool,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.drop_texture(w);
        self.image = Some(image);
        self.img_w = img_w.max(1);
        self.img_h = img_h.max(1);
        self.segments = segments.max(1);
        self.direction = direction;
        self.super_long = super_long;
        self.stalled_hint = stalled_hint;
        cx.notify();
    }
}

impl Render for ScrollPreviewStripView {
    fn render(&mut self, w: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        let p = Palette::new(self.dark);
        let vp = w.viewport_size();
        let shell_w = (f32::from(vp.width) - 2.0 * PREVIEW_STRIP_SHADOW_INSET - 2.0).max(60.0);
        let shell_h = (f32::from(vp.height) - 2.0 * PREVIEW_STRIP_SHADOW_INSET - 2.0).max(80.0);
        let inner_w = (shell_w - 2.0 * PREVIEW_STRIP_PAD).max(40.0);
        let inner_h = (shell_h - PREVIEW_STRIP_HEADER_H - 2.0 * PREVIEW_STRIP_PAD).max(40.0);

        // 保持长图真实比例并撑满预览条宽度；向上模式锚定顶部、向下模式锚定底部显示最新拼接进展
        let ratio = (self.img_h.max(1) as f32) / (self.img_w.max(1) as f32);
        let disp_w = inner_w;
        let disp_h = (inner_w * ratio).max(24.0);
        let inner_r = nested_corner_radius(
            PREVIEW_STRIP_RADIUS,
            CONTROL,
            1.0 + PREVIEW_STRIP_PAD,
            inner_w.min(inner_h),
        );
        let anchor_top = self.direction == Some(ScrollDirection::Up);

        let dir_arrow = match self.direction {
            Some(ScrollDirection::Down) => " ↓",
            Some(ScrollDirection::Up) => " ↑",
            None => "",
        };
        let header_label = if self.en {
            format!("Preview · {}{dir_arrow}", self.segments)
        } else {
            format!("长图预览 · {} 段{dir_arrow}", self.segments)
        };
        let hint_text: Option<(&'static str, bool)> = if self.stalled_hint {
            Some((
                if self.en {
                    "Too fast — scroll back"
                } else {
                    "滚太快，请略微回滚"
                },
                true,
            ))
        } else if self.segments == 1 {
            Some((
                if self.en {
                    "Scroll inside frame"
                } else {
                    "在框内上下滚即可拼接"
                },
                false,
            ))
        } else {
            None
        };

        div()
            .size_full()
            .p(px(PREVIEW_STRIP_SHADOW_INSET))
            .font(ui_font())
            .text_color(p.ink)
            .child(
                div()
                    .size_full()
                    .flex()
                    .flex_col()
                    .overflow_hidden()
                    .rounded(px(PREVIEW_STRIP_RADIUS))
                    .bg(p.frost)
                    .border_1()
                    .border_color(if self.stalled_hint {
                        rgb(PAUSED_AMBER_RGB)
                    } else {
                        p.shell_border()
                    })
                    .shadow(p.compact_shell_shadows())
                    .child(
                        div()
                            .flex_none()
                            .h(px(PREVIEW_STRIP_HEADER_H))
                            .px(px(10.))
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(px(4.))
                            .border_b_1()
                            .border_color(p.divider)
                            .child(
                                div()
                                    .font(code_font())
                                    .text_size(px(SMALL))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(p.muted)
                                    .truncate()
                                    .child(header_label),
                            )
                            .when(self.super_long, |v| {
                                v.child(
                                    div()
                                        .flex_none()
                                        .px(px(5.))
                                        .py(px(1.))
                                        .rounded_full()
                                        .bg(rgba((PAUSED_AMBER_RGB << 8) | 0x2a))
                                        .text_size(px(10.))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(rgb(PAUSED_AMBER_RGB))
                                        .child(if self.en { "L2" } else { "超长" }),
                                )
                            }),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_h_0()
                            .w_full()
                            .p(px(PREVIEW_STRIP_PAD))
                            .flex()
                            .flex_col()
                            .gap(px(4.))
                            .child(
                                div()
                                    .flex_1()
                                    .min_h_0()
                                    .w_full()
                                    .overflow_hidden()
                                    .rounded_t(px(CONTROL))
                                    .rounded_b(px(inner_r))
                                    .bg(p.paper)
                                    .border_1()
                                    .border_color(p.line)
                                    .flex()
                                    .flex_col()
                                    .when(anchor_top, |v| v.justify_start())
                                    .when(!anchor_top, |v| v.justify_end())
                                    .items_center()
                                    .when_some(self.image.clone(), |v, render_img| {
                                        v.child(
                                            img(render_img)
                                                .flex_none()
                                                .w(px(disp_w))
                                                .h(px(disp_h))
                                                .object_fit(ObjectFit::Fill),
                                        )
                                    }),
                            )
                            .when_some(hint_text, |v, (text, is_warn)| {
                                v.child(
                                    div()
                                        .flex_none()
                                        .px(px(4.))
                                        .text_size(px(10.5))
                                        .font_weight(if is_warn {
                                            FontWeight::SEMIBOLD
                                        } else {
                                            FontWeight::NORMAL
                                        })
                                        .text_color(if is_warn {
                                            rgb(PAUSED_AMBER_RGB)
                                        } else {
                                            p.muted
                                        })
                                        .truncate()
                                        .child(text),
                                )
                            }),
                    ),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::{
        PREVIEW_STRIP_RADIUS, PREVIEW_STRIP_SHELL_W, ScrollPhase, ScrollProgressUpdate,
        compute_scroll_preview_strip_rect, format_scroll_finished_toast, is_active,
        recover_missing_bar,
    };
    use crate::{
        cards::ScrollFinishTarget,
        recording_overlay::{PAUSED_AMBER_RGB, READY_ORANGE_RGB},
        theme::{CONTROL, Palette, nested_corner_radius},
    };
    use orava_platform::{screenshot::ScreenRect, scroll_capture::ScrollDirection};

    // 独立测试进程，仅合成进度，不启动 Runtime、监听器、热键或真实输入。
    #[test]
    #[ignore = "需要交互桌面，单独运行以验证系统关窗"]
    fn isolated_scroll_overlay_system_close() {
        use crate::cards::Action;
        use std::time::Duration;
        let dark = std::env::var("ORAVA_TEST_THEME").as_deref() != Ok("light");
        let (result, done) = std::sync::mpsc::channel();
        gpui_platform::application()
            .with_quit_mode(gpui::QuitMode::Explicit)
            .run(move |cx| {
                gpui_component::init(cx);
                cx.on_window_closed(|cx, id| {
                    super::clear_if_scroll_window(id, cx);
                })
                .detach();
                let (tx, rx) = std::sync::mpsc::channel();
                let region = ScreenRect {
                    x: 160,
                    y: 120,
                    width: 400,
                    height: 256,
                };
                let opened = super::open(tx, region, dark, false, cx);
                let png = crate::screenshot::render::encode_png(&image::RgbaImage::from_pixel(
                    40,
                    51,
                    image::Rgba([186, 140, 110, 255]),
                ))
                .unwrap();
                cx.spawn(async move |cx| {
                    let mut started = false;
                    let mut cancelled = false;
                    for tick in 0..100 {
                        if tick == 22
                            && let Some(bar) = super::SESSION.with(|s| s.borrow().bar_window)
                        {
                            cx.update(|cx| {
                                let _ = bar.update(cx, |_, w, _| {
                                    crate::native::request_test_window_close(w)
                                });
                            });
                        }
                        cx.background_executor()
                            .timer(Duration::from_millis(100))
                            .await;
                        match rx.try_recv() {
                            Ok(Action::StartScrollCapture { .. }) => {
                                started = true;
                                cx.update(|cx| {
                                    super::on_progress(
                                        ScrollProgressUpdate {
                                            width: 400,
                                            height: 512,
                                            segments: 2,
                                            direction: Some(ScrollDirection::Down),
                                            auto_scroll_direction: ScrollDirection::Down,
                                            auto_scrolling: true,
                                            super_long: false,
                                            limit_reached: false,
                                            stalled_hint: false,
                                            preview_png: Some(png.clone()),
                                        },
                                        cx,
                                    );
                                    super::on_progress(
                                        ScrollProgressUpdate {
                                            width: 400,
                                            height: 600,
                                            segments: 3,
                                            direction: Some(ScrollDirection::Down),
                                            auto_scroll_direction: ScrollDirection::Down,
                                            auto_scrolling: true,
                                            super_long: false,
                                            limit_reached: false,
                                            stalled_hint: false,
                                            preview_png: Some(png.clone()),
                                        },
                                        cx,
                                    );
                                });
                            }
                            Ok(Action::CancelScrollCapture) => {
                                cancelled = true;
                                break;
                            }
                            _ => {}
                        }
                    }
                    let clean = super::SESSION.with(|s| {
                        let st = s.borrow();
                        !st.phase.is_active()
                            && st.frame_window.is_none()
                            && st.preview_window.is_none()
                            && st.bar_window.is_none()
                    });
                    let _ = result.send((opened, started, cancelled, clean));
                    cx.update(|cx| cx.quit());
                })
                .detach();
            });
        assert_eq!(done.try_recv().unwrap(), (true, true, true, true));
    }

    #[test]
    fn scroll_phase_state_machine_transitions_and_guards() {
        let region = ScreenRect {
            x: 100,
            y: 120,
            width: 800,
            height: 600,
        };
        let mut phase = ScrollPhase::Idle;
        assert!(!phase.is_active());
        assert!(!phase.is_super_long());
        assert!(!phase.is_finishing());
        assert!(!phase.apply_progress(
            800,
            900,
            2,
            Some(ScrollDirection::Down),
            ScrollDirection::Down,
            false,
            false,
            false,
            false
        ));
        assert!(!phase.enter_finishing(ScrollFinishTarget::Copy));

        // 进入活跃态后拒绝重复进入
        assert!(phase.enter_active(region));
        assert!(phase.is_active());
        assert!(!phase.enter_active(region));

        // 进度更新、D1 向上方向、滞后提示与 L2 超长模式切换与回落
        assert!(phase.apply_progress(
            800,
            1400,
            3,
            Some(ScrollDirection::Up),
            ScrollDirection::Up,
            true,
            false,
            false,
            true
        ));
        assert!(matches!(
            phase,
            ScrollPhase::Active {
                width: 800,
                height: 1400,
                segments: 3,
                direction: Some(ScrollDirection::Up),
                auto_scroll_direction: ScrollDirection::Up,
                auto_scrolling: true,
                super_long: false,
                limit_reached: false,
                stalled_hint: true,
                ..
            }
        ));
        assert!(phase.apply_progress(
            800,
            16_000,
            30,
            Some(ScrollDirection::Up),
            ScrollDirection::Up,
            false,
            true,
            false,
            false
        ));
        assert!(phase.is_super_long());
        assert!(phase.apply_progress(
            800,
            14_800,
            29,
            Some(ScrollDirection::Up),
            ScrollDirection::Up,
            false,
            false,
            false,
            false
        ));
        assert!(!phase.is_super_long());

        assert!(phase.apply_progress(
            800,
            50_000,
            120,
            Some(ScrollDirection::Up),
            ScrollDirection::Up,
            false,
            true,
            true,
            false
        ));
        assert!(matches!(
            phase,
            ScrollPhase::Active {
                super_long: true,
                limit_reached: true,
                auto_scrolling: false,
                ..
            }
        ));

        // 进入收尾态后忽略迟到的进度更新
        assert!(phase.enter_finishing(ScrollFinishTarget::SavePng));
        assert!(phase.is_finishing());
        assert!(!phase.apply_progress(
            800,
            50_000,
            121,
            Some(ScrollDirection::Up),
            ScrollDirection::Up,
            false,
            true,
            true,
            false
        ));
        assert!(!phase.enter_finishing(ScrollFinishTarget::Pin));

        phase.reset_idle();
        assert!(!phase.is_active());
    }

    #[test]
    fn full_monitor_selection_cannot_hide_the_controls_inside_capture() {
        let work = ScreenRect {
            x: -1920,
            y: -100,
            width: 1920,
            height: 1040,
        };
        let bar = super::compute_recording_bar_rect(work, work, 720., 58., 1.5);
        assert!(super::overlaps(bar, work));
        let region = ScreenRect {
            height: 800,
            ..work
        };
        assert!(!super::overlaps(
            super::compute_recording_bar_rect(region, work, 720., 58., 1.5),
            region
        ));
    }

    #[test]
    fn preview_strip_prefers_right_flips_left_and_hides_when_too_narrow() {
        let work = ScreenRect {
            x: 0,
            y: 0,
            width: 1920,
            height: 1040,
        };
        // 1. 选区居中偏左：优先贴右侧
        let center_region = ScreenRect {
            x: 300,
            y: 120,
            width: 800,
            height: 600,
        };
        let right = compute_scroll_preview_strip_rect(center_region, work, 1.0)
            .expect("should fit on right");
        assert!(right.x >= center_region.x + center_region.width as i32);
        assert!(right.x + right.width as i32 <= work.x + work.width as i32);

        // 2. 选区贴右边缘：自动翻到左侧
        let right_region = ScreenRect {
            x: 1080,
            y: 120,
            width: 800,
            height: 600,
        };
        let left = compute_scroll_preview_strip_rect(right_region, work, 1.0)
            .expect("should flip to left");
        assert!(left.x + left.width as i32 <= right_region.x + 8);
        assert!(left.x >= work.x);

        // 3. 全屏选区两侧都放不下：优雅返回 None 隐藏预览条不遮挡选区
        let full_region = ScreenRect {
            x: 20,
            y: 20,
            width: 1880,
            height: 1000,
        };
        assert_eq!(
            compute_scroll_preview_strip_rect(full_region, work, 1.0),
            None
        );

        // 4. 负坐标副屏 150% DPI 严格钳位在工作区内
        let neg_work = ScreenRect {
            x: -2560,
            y: -120,
            width: 2560,
            height: 1400,
        };
        let neg_region = ScreenRect {
            x: -2200,
            y: 100,
            width: 1000,
            height: 700,
        };
        let neg_strip = compute_scroll_preview_strip_rect(neg_region, neg_work, 1.5)
            .expect("should fit on negative HiDPI monitor");
        assert!(neg_strip.x >= neg_work.x);
        assert!(neg_strip.x + neg_strip.width as i32 <= neg_work.x + neg_work.width as i32);
        assert!(neg_strip.y >= neg_work.y);
        assert!(neg_strip.y + neg_strip.height as i32 <= neg_work.y + neg_work.height as i32);
        assert!(neg_strip.width >= (PREVIEW_STRIP_SHELL_W * 1.5) as u32);
    }

    #[test]
    fn missing_bar_recovery_resets_stuck_scroll_session_to_idle() {
        let region = ScreenRect {
            x: 10,
            y: 20,
            width: 400,
            height: 300,
        };
        let (tx, rx) = std::sync::mpsc::channel();
        super::SESSION.with(|s| {
            let mut st = s.borrow_mut();
            st.phase = ScrollPhase::Idle;
            st.cancelling = false;
            st.started = true;
            st.actions = Some(tx);
            assert!(st.phase.enter_active(region));
        });
        assert!(is_active());
        let _ = recover_missing_bar();
        super::SESSION.with(|s| {
            let mut st = s.borrow_mut();
            assert_eq!(st.phase, ScrollPhase::Idle);
            assert!(st.cancelling);
            st.cancelling = false;
        });
        assert!(!is_active());
        assert!(matches!(
            rx.try_recv(),
            Ok(crate::cards::Action::CancelScrollCapture)
        ));
    }

    #[test]
    fn finished_toast_and_warm_gray_nested_radius_hold() {
        assert_eq!(
            format_scroll_finished_toast(ScrollFinishTarget::Copy, 800, 4200, false).as_deref(),
            Some("已复制长截图（800×4200）")
        );
        assert_eq!(
            format_scroll_finished_toast(ScrollFinishTarget::SavePng, 800, 4200, false).as_deref(),
            Some("已保存长截图（800×4200）")
        );
        assert_eq!(
            format_scroll_finished_toast(ScrollFinishTarget::Pin, 800, 4200, false),
            None
        );

        for rgb in [
            super::AUTO_SCROLL_GREEN_DARK,
            super::AUTO_SCROLL_GREEN_LIGHT,
        ] {
            assert!(rgb >> 16 >= rgb & 255, "cold tint {rgb:#x}");
        }
        let dark = Palette::new(true);
        assert!(dark.frost.r >= dark.frost.b);
        assert!(dark.paper.r >= dark.paper.b);
        const {
            assert!(((READY_ORANGE_RGB >> 16) & 0xff) >= (READY_ORANGE_RGB & 0xff));
            assert!(((PAUSED_AMBER_RGB >> 16) & 0xff) >= (PAUSED_AMBER_RGB & 0xff));
        }
        assert!(
            (nested_corner_radius(PREVIEW_STRIP_RADIUS, CONTROL, 7.0, 120.0) - 7.0).abs() < 1e-4
        );
    }
}
