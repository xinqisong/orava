//! 三形态统一的满幅无留白点击穿透悬停高清预览浮窗（居中列表 / 底部横卡 / 红松鼠抽屉）。
//! - 单例透明圆角浮窗：`WS_EX_NOACTIVATE | WS_EX_TRANSPARENT` + `HTTRANSPARENT` + `MA_NOACTIVATE`，绝不抢焦点或吞鼠标事件；
//! - 满幅贴合原图真实长宽比（仅 1px 细腻边框 + 规范圆角），图片底角叠加紧凑半透明暖灰浮标条（`rgba(28,27,26,0.78)`）；
//! - 居中列表外侧上限 `640×480`（优先贴右侧 12px，右侧不足自动切左侧），底部横卡与红松鼠抽屉上限 `560×380`；
//! - 关闭即销毁并调用 `w.drop_image` 释放 GPU 纹理，绝不退出主进程；
//! - 静息态零定时器、0% 空闲 CPU；
//! - 严格遵守 `docs/ui-design.md` §3.1 暖灰色板（暗色 `R >= B`）与 §5.2.1 嵌套圆角公式。

use crate::{
    image_files::PreviewMedia,
    motion, native,
    theme::{
        CARD_RADIUS, CONTROL, MENU_SHADOW_INSET, Palette, SMALL, code_font, nested_corner_radius,
        ui_font,
    },
};
use gpui::{prelude::*, *};
use gpui_component::Root;
use image::{Frame, RgbaImage};
use orava_core::ClipId;
use orava_platform::screenshot::ScreenRect;
use std::{
    cell::{Cell, RefCell},
    sync::Arc,
    time::Duration,
};

pub const HOVER_PREVIEW_DELAY_MS: u64 = 250;
pub const HOVER_LIST_MOUSE_DELAY_MS: u64 = 200;
pub const HOVER_LIST_KEY_DELAY_MS: u64 = 150;

pub const HOVER_LIST_MAX_W: f32 = 640.0;
pub const HOVER_LIST_MAX_H: f32 = 480.0;
pub const HOVER_COMPACT_MAX_W: f32 = 560.0;
pub const HOVER_COMPACT_MAX_H: f32 = 380.0;

const HOVER_BORDER: f32 = 1.0;
const HOVER_GAP: f32 = 10.0;
const HOVER_LIST_GAP: f32 = 12.0;
const HOVER_SCREEN_MARGIN: f32 = 8.0;
const HOVER_SHADOW_INSET: f32 = MENU_SHADOW_INSET;
const HOVER_BADGE_H: f32 = 22.0;
const HOVER_BADGE_INSET: f32 = 8.0;
const HOVER_BADGE_MIN_W: f32 = 140.0;
const HOVER_BADGE_OVERLAY_MIN_H: f32 = 84.0;
const HOVER_MIN_SHELL_SIDE: f32 = 32.0;
const HOVER_LIST_MIN_SIDE_FIT_W: f32 = 220.0;

/// 满幅浮窗底部半透明暖灰浮标条色板（严格满足 `R >= B`，无偏蓝）。
/// `0x1c1b1ac7` 对应 `rgba(28, 27, 26, 0.78)`。
const HOVER_BADGE_BG_HEX: u32 = 0x1c1b_1ac7;
const HOVER_BADGE_BORDER_HEX: u32 = 0xf4f0_ed24;
const HOVER_BADGE_FG_HEX: u32 = 0x00f3_f1ed;
const HOVER_BADGE_MUTED_HEX: u32 = 0x00d0_ccc4;
/// 动图左上角暖橙小圆点（严格满足 `R >= B`）。
const HOVER_GIF_DOT_HEX: u32 = 0x00f1_824c;

/// 纯函数：计算循环播放时的下一帧索引。
pub(crate) const fn next_gif_frame_index(current: usize, frame_count: usize) -> usize {
    if frame_count <= 1 {
        0
    } else {
        (current + 1) % frame_count
    }
}

/// 纯函数：判断是否应启动 GIF 动图独立播放定时器（遵循系统减少动态效果与静息零定时器原则）。
pub(crate) const fn should_run_gif_timer(
    frame_count: usize,
    paused: bool,
    reduce_motion: bool,
) -> bool {
    frame_count > 1 && !paused && !reduce_motion
}

/// 悬停预览浮窗的锚定方向与尺寸上限模式。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HoverAnchorMode {
    /// 底部横卡：最大内容区 `560×380`，默认弹出在卡片正上方（空间不足时安全回退下方并钳位在工作区内）。
    AboveCard,
    /// 红松鼠抽屉：最大内容区 `560×380`，贴右侧时弹在抽屉左侧（屏幕内侧），贴左侧时弹在抽屉右侧（屏幕内侧）。
    BesideDrawer,
    /// 居中列表：最大内容区 `640×480`，优先紧贴 `640px` 列表右侧弹出（间距 `12px`），右侧空间不足自动切换至左侧。
    BesideList,
}

impl HoverAnchorMode {
    /// 对应形态的最大逻辑内容区尺寸 `(max_w, max_h)`。
    pub const fn max_content_size(self) -> (f32, f32) {
        match self {
            Self::BesideList => (HOVER_LIST_MAX_W, HOVER_LIST_MAX_H),
            Self::AboveCard | Self::BesideDrawer => (HOVER_COMPACT_MAX_W, HOVER_COMPACT_MAX_H),
        }
    }

    /// 对应形态的后台高清解码上限（2× 高分屏锐利清晰度，仍受 128 MiB 解码内存限制保护）。
    pub const fn decode_max_size(self) -> (u32, u32) {
        match self {
            Self::BesideList => (1280, 960),
            Self::AboveCard | Self::BesideDrawer => (1120, 760),
        }
    }
}

/// 底部紧凑暖灰浮标条的自适应排布策略：
/// - `Overlay`：常规图片直接叠加在底角，保持图片 100% 满幅铺满圆角浮窗；
/// - `BelowImage`：极矮横幅图（宽度足够但高度 `< 84px`）外置到图片正下方 22px 紧凑底条，不遮死图片主体；
/// - `Hidden`：超窄竖条或极小图标（宽度 `< 140px`）隐藏浮标条，保持主体清晰无遮挡。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum HoverBadgePlacement {
    Overlay,
    BelowImage,
    Hidden,
}

/// 纯状态机：以单调递增 `generation` 守卫悬停/键盘延迟与后台异步解码，彻底杜绝过期弹出。
#[derive(Default)]
pub struct HoverPreviewScheduler {
    generation: u64,
    pending: Option<(u64, ClipId)>,
}

impl HoverPreviewScheduler {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn begin_hover(&mut self, clip_id: ClipId) -> u64 {
        self.generation = self.generation.wrapping_add(1).max(1);
        self.pending = Some((self.generation, clip_id));
        self.generation
    }

    pub fn cancel(&mut self) -> u64 {
        self.generation = self.generation.wrapping_add(1).max(1);
        self.pending = None;
        self.generation
    }

    pub fn should_fire(&self, generation: u64, clip_id: ClipId) -> bool {
        self.generation == generation && self.pending == Some((generation, clip_id))
    }

    #[cfg(test)]
    pub fn current_generation(&self) -> u64 {
        self.generation
    }
}

/// 悬停预览浮窗布局计算结果（物理窗口矩形 + 逻辑壳体与图片绘制尺寸 + 浮标排布策略）。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct HoverPreviewLayout {
    pub window_phys: ScreenRect,
    pub shell_w_logical: f32,
    pub shell_h_logical: f32,
    pub image_w_logical: f32,
    pub image_h_logical: f32,
    pub(crate) badge_placement: HoverBadgePlacement,
}

/// 纯函数：计算满幅悬停预览浮窗在目标显示器物理工作区内的精确位置、比例贴合尺寸与浮标排布。
/// - 支持多屏异 DPI（`scale: 1.0..=4.0`）与左侧/上方副屏负坐标（`work.x < 0` / `work.y < 0`）；
/// - 居中列表外侧内容区上限 `640 × 480`，底部横卡与红松鼠抽屉上限 `560 × 380`；
/// - 严格按原图真实长宽比计算贴合壳体尺寸（仅 1px 细腻边框，无大块四周留白与黑边裁切，小图不强行放大模糊）；
/// - `BesideList` 优先贴列表右侧 `12px` 弹出，右侧放不下时自动切换至列表左侧；若双侧均略窄于上限但足够清晰展示，按可用侧宽等比贴合避免遮盖列表；
/// - `AboveCard` 默认居于卡片正上方，顶部放不下时自动翻转至下方并钳位工作区；
/// - `BesideDrawer` 自动避开屏幕外侧边缘，弹出在抽屉面向屏幕内侧的一边并垂直居中对齐卡片。
pub fn compute_hover_preview_rect(
    card_phys: ScreenRect,
    panel_phys: ScreenRect,
    work: ScreenRect,
    scale: f32,
    img_w: u32,
    img_h: u32,
    mode: HoverAnchorMode,
) -> HoverPreviewLayout {
    let s = scale.clamp(1.0, 4.0);
    let inset_log = HOVER_SHADOW_INSET;
    let chrome = 2.0 * HOVER_BORDER;
    let (mode_max_w, mode_max_h) = mode.max_content_size();

    let work_w_log = (work.width as f32 / s).max(120.0);
    let work_h_log = (work.height as f32 / s).max(120.0);

    let edge_margin_log = inset_log.max(HOVER_SCREEN_MARGIN);
    let avail_shell_w = (work_w_log - 2.0 * edge_margin_log).max(64.0);
    let avail_shell_h = (work_h_log - 2.0 * edge_margin_log).max(48.0);

    let mut max_img_w = mode_max_w.min((avail_shell_w - chrome).max(48.0));
    let max_img_h = mode_max_h.min((avail_shell_h - chrome).max(48.0));

    let nat_w = (img_w.max(1) as f32) / s;
    let nat_h = (img_h.max(1) as f32) / s;
    let fit_dims = |mw: f32, mh: f32| -> (f32, f32) {
        let fit = (mw / nat_w).min(mh / nat_h).min(1.0);
        ((nat_w * fit).max(1.0), (nat_h * fit).max(1.0))
    };

    let inset_phys = (inset_log * s).round() as i32;
    let edge_phys = (edge_margin_log * s).round() as i32;
    let gap_phys = (HOVER_GAP * s).round() as i32;
    let list_gap_phys = (HOVER_LIST_GAP * s).round() as i32;
    let margin_phys = (HOVER_SCREEN_MARGIN * s).round() as i32;

    let panel_inset = (crate::theme::SHELL_SHADOW_INSET * s).round() as i32;
    let panel_left = panel_phys.x.saturating_add(panel_inset);
    let panel_right = panel_phys
        .x
        .saturating_add(panel_phys.width as i32)
        .saturating_sub(panel_inset);

    let mut beside_list_on_right = true;
    if mode == HoverAnchorMode::BesideList {
        let (full_w, _) = fit_dims(max_img_w, max_img_h);
        let needed_shell_w = (full_w + chrome).max(HOVER_MIN_SHELL_SIDE);

        let right_space_phys = work
            .x
            .saturating_add(work.width as i32)
            .saturating_sub(edge_phys)
            .saturating_sub(panel_right.saturating_add(list_gap_phys));
        let left_space_phys = panel_left
            .saturating_sub(list_gap_phys)
            .saturating_sub(work.x.saturating_add(edge_phys));

        let right_space_log = (right_space_phys as f32 / s).max(0.0);
        let left_space_log = (left_space_phys as f32 / s).max(0.0);

        if right_space_log >= needed_shell_w {
            beside_list_on_right = true;
        } else if left_space_log >= needed_shell_w {
            beside_list_on_right = false;
        } else {
            beside_list_on_right = right_space_log >= left_space_log;
            let best_space_log = if beside_list_on_right {
                right_space_log
            } else {
                left_space_log
            };
            if best_space_log >= HOVER_LIST_MIN_SIDE_FIT_W {
                max_img_w = max_img_w.min((best_space_log - chrome).max(48.0));
            }
        }
    }

    let (image_w_logical, image_h_logical) = fit_dims(max_img_w, max_img_h);

    let badge_placement = if image_w_logical < HOVER_BADGE_MIN_W {
        HoverBadgePlacement::Hidden
    } else if image_h_logical < HOVER_BADGE_OVERLAY_MIN_H
        && image_h_logical + HOVER_BADGE_H + chrome <= avail_shell_h
    {
        HoverBadgePlacement::BelowImage
    } else if image_h_logical < HOVER_BADGE_OVERLAY_MIN_H {
        HoverBadgePlacement::Hidden
    } else {
        HoverBadgePlacement::Overlay
    };

    let extra_h = if badge_placement == HoverBadgePlacement::BelowImage {
        HOVER_BADGE_H
    } else {
        0.0
    };

    let shell_w_logical = (image_w_logical + chrome)
        .max(HOVER_MIN_SHELL_SIDE.min(avail_shell_w))
        .min(avail_shell_w);
    let shell_h_logical = (image_h_logical + extra_h + chrome)
        .max(HOVER_MIN_SHELL_SIDE.min(avail_shell_h))
        .min(avail_shell_h);

    let shell_w_phys = (shell_w_logical * s).round().max(1.0) as i32;
    let shell_h_phys = (shell_h_logical * s).round().max(1.0) as i32;

    let win_w = ((shell_w_phys + 2 * inset_phys).max(1) as u32).min(work.width.max(1));
    let win_h = ((shell_h_phys + 2 * inset_phys).max(1) as u32).min(work.height.max(1));

    let card_cx = card_phys.x.saturating_add((card_phys.width as i32) / 2);
    let card_cy = card_phys.y.saturating_add((card_phys.height as i32) / 2);

    let (raw_shell_x, raw_shell_y) = match mode {
        HoverAnchorMode::AboveCard => {
            let sx = card_cx.saturating_sub(shell_w_phys / 2);
            let above_y = card_phys.y.saturating_sub(gap_phys + shell_h_phys);
            let min_shell_y = work.y.saturating_add(margin_phys);
            let sy = if above_y >= min_shell_y {
                above_y
            } else {
                card_phys
                    .y
                    .saturating_add(card_phys.height as i32)
                    .saturating_add(gap_phys)
            };
            (sx, sy)
        }
        HoverAnchorMode::BesideDrawer => {
            let work_center_x = work.x.saturating_add((work.width as i32) / 2);
            let drawer_center_x = (panel_left + panel_right) / 2;

            let min_shell_x = work.x.saturating_add(edge_phys);
            let max_shell_x = work
                .x
                .saturating_add(work.width as i32)
                .saturating_sub(edge_phys + shell_w_phys);

            let prefer_left = drawer_center_x >= work_center_x;
            let left_x = panel_left.saturating_sub(gap_phys + shell_w_phys);
            let right_x = panel_right.saturating_add(gap_phys);

            let sx = if prefer_left {
                if left_x >= min_shell_x {
                    left_x
                } else if right_x <= max_shell_x {
                    right_x
                } else {
                    left_x
                }
            } else if right_x <= max_shell_x {
                right_x
            } else if left_x >= min_shell_x {
                left_x
            } else {
                right_x
            };
            let sy = card_cy.saturating_sub(shell_h_phys / 2);
            (sx, sy)
        }
        HoverAnchorMode::BesideList => {
            let sx = if beside_list_on_right {
                panel_right.saturating_add(list_gap_phys)
            } else {
                panel_left.saturating_sub(list_gap_phys + shell_w_phys)
            };
            let sy = card_cy.saturating_sub(shell_h_phys / 2);
            (sx, sy)
        }
    };

    let raw_win_x = raw_shell_x.saturating_sub(inset_phys);
    let raw_win_y = raw_shell_y.saturating_sub(inset_phys);

    let max_win_x = work.x.saturating_add(work.width as i32 - win_w as i32);
    let max_win_y = work.y.saturating_add(work.height as i32 - win_h as i32);

    let x = raw_win_x.clamp(work.x, max_win_x.max(work.x));
    let y = raw_win_y.clamp(work.y, max_win_y.max(work.y));

    HoverPreviewLayout {
        window_phys: ScreenRect {
            x,
            y,
            width: win_w,
            height: win_h,
        },
        shell_w_logical,
        shell_h_logical,
        image_w_logical,
        image_h_logical,
        badge_placement,
    }
}

#[derive(Clone)]
pub(crate) struct DecodedPreviewMedia {
    pub frames: Vec<(Arc<RenderImage>, u32)>,
    pub total_frames: usize,
    is_gif: bool,
}

struct PendingHoverPreview {
    req_gen: u64,
    media: DecodedPreviewMedia,
    shell_w: f32,
    shell_h: f32,
    img_w: f32,
    img_h: f32,
    badge_placement: HoverBadgePlacement,
    meta_line: SharedString,
    sub_line: Option<SharedString>,
    phys_rect: ScreenRect,
    dark: bool,
}

/// 纯函数：判定异步开窗完成时的去留策略（彻底消除快速划过 + 取消场景下的幽灵窗或句柄悬挂）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum HoverOpenDecision {
    /// 当前打开请求仍是最新代际，保留并展示本次内容。
    KeepCurrent,
    /// 打开期间来了更新的悬停请求且该请求仍是最新代际，复用窗口立即切换至 pending 内容。
    ApplyPending,
    /// 已被移出/滚动/隐藏/更晚请求取消，立即销毁窗口并释放纹理。
    DiscardAndClose,
}

pub(crate) const fn decide_hover_window_open(
    req_gen: u64,
    current_gen: u64,
    pending_gen: Option<u64>,
) -> HoverOpenDecision {
    if let Some(pg) = pending_gen
        && pg == current_gen
    {
        return HoverOpenDecision::ApplyPending;
    }
    if req_gen == current_gen {
        return HoverOpenDecision::KeepCurrent;
    }
    HoverOpenDecision::DiscardAndClose
}

thread_local! {
    static HOVER_HANDLE: RefCell<Option<WindowHandle<Root>>> = const { RefCell::new(None) };
    static HOVER_VIEW: RefCell<Option<WeakEntity<HoverPreviewView>>> = const { RefCell::new(None) };
    static HOVER_OPENING: Cell<bool> = const { Cell::new(false) };
    static HOVER_GEN: Cell<u64> = const { Cell::new(0) };
    static PENDING_HOVER: RefCell<Option<PendingHoverPreview>> = const { RefCell::new(None) };
}

pub fn clear_if_hover_preview_window(id: WindowId) -> bool {
    HOVER_HANDLE.with(|cell| {
        let mut slot = cell.borrow_mut();
        if slot.as_ref().is_some_and(|h| h.window_id() == id) {
            *slot = None;
            HOVER_GEN.set(HOVER_GEN.get().wrapping_add(1));
            HOVER_VIEW.with(|v| *v.borrow_mut() = None);
            PENDING_HOVER.with(|p| *p.borrow_mut() = None);
            true
        } else {
            false
        }
    })
}

/// 立即取消待显示的悬停预览、关闭浮窗并释放 GPU 纹理。
pub fn dismiss(cx: &mut App) {
    HOVER_GEN.with(|g| {
        g.set(g.get().wrapping_add(1).max(1));
    });
    PENDING_HOVER.with(|p| *p.borrow_mut() = None);
    let handle = HOVER_HANDLE.with(|cell| cell.borrow_mut().take());
    let weak = HOVER_VIEW.with(|cell| cell.borrow_mut().take());
    if let Some(handle) = handle {
        let _ = cx.update_window(handle.into(), |_, window, cx| {
            native::cancel_hover_preview_bounds(window);
            if let Some(view) = weak.and_then(|w| w.upgrade()) {
                view.update(cx, |this, _| this.drop_texture(window));
            }
            window.remove_window();
        });
    }
}

pub(crate) fn decode_png_render_image(png: &[u8]) -> Option<Arc<RenderImage>> {
    let mut reader =
        image::ImageReader::with_format(std::io::Cursor::new(png), image::ImageFormat::Png);
    let mut limits = image::Limits::default();
    limits.max_alloc = Some(128 * 1024 * 1024);
    reader.limits(limits);
    let img = reader.decode().ok()?.into_rgba8();
    let (w, h) = (img.width(), img.height());
    if w == 0 || h == 0 {
        return None;
    }
    let mut bgra = img.into_raw();
    for px in bgra.as_chunks_mut::<4>().0 {
        px.swap(0, 2);
    }
    let bgra_img = RgbaImage::from_raw(w, h, bgra)?;
    Some(Arc::new(RenderImage::new(vec![Frame::new(bgra_img)])))
}

pub(crate) fn decode_preview_media(
    media: PreviewMedia,
    is_gif_file: bool,
) -> Option<DecodedPreviewMedia> {
    match media {
        PreviewMedia::StaticPng(png) => {
            let img = decode_png_render_image(&png)?;
            Some(DecodedPreviewMedia {
                frames: vec![(img, 0)],
                total_frames: 1,
                is_gif: is_gif_file,
            })
        }
        PreviewMedia::AnimatedGif {
            frames,
            total_frames,
        } => {
            let mut decoded = Vec::with_capacity(frames.len());
            for frame in frames {
                let bgra_img = RgbaImage::from_raw(frame.width, frame.height, frame.bgra)?;
                decoded.push((
                    Arc::new(RenderImage::new(vec![Frame::new(bgra_img)])),
                    frame
                        .delay_ms
                        .max(crate::image_files::MIN_GIF_FRAME_DELAY_MS),
                ));
            }
            if decoded.is_empty() {
                return None;
            }
            Some(DecodedPreviewMedia {
                total_frames: total_frames.max(decoded.len()),
                is_gif: is_gif_file || decoded.len() > 1,
                frames: decoded,
            })
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub fn show_or_update(
    media: PreviewMedia,
    orig_w: u32,
    orig_h: u32,
    is_gif_file: bool,
    meta_line: impl Into<SharedString>,
    sub_line: Option<SharedString>,
    card_phys: ScreenRect,
    panel_phys: ScreenRect,
    mode: HoverAnchorMode,
    dark: bool,
    cx: &mut App,
) {
    let req_gen = HOVER_GEN.with(|g| {
        let next = g.get().wrapping_add(1).max(1);
        g.set(next);
        next
    });
    let meta_line: SharedString = meta_line.into();
    let bg = cx.background_executor().clone();

    cx.spawn(async move |cx| {
        let decoded = bg
            .spawn(async move { decode_preview_media(media, is_gif_file) })
            .await;
        cx.update(|cx| {
            if HOVER_GEN.with(|g| g.get()) != req_gen {
                return;
            }
            let Some(decoded_media) = decoded else {
                return;
            };
            present_hover_preview(
                req_gen,
                decoded_media,
                orig_w,
                orig_h,
                meta_line,
                sub_line,
                card_phys,
                panel_phys,
                mode,
                dark,
                cx,
            );
        });
    })
    .detach();
}

#[allow(clippy::too_many_arguments)]
fn present_hover_preview(
    req_gen: u64,
    media: DecodedPreviewMedia,
    orig_w: u32,
    orig_h: u32,
    meta_line: SharedString,
    sub_line: Option<SharedString>,
    card_phys: ScreenRect,
    panel_phys: ScreenRect,
    mode: HoverAnchorMode,
    dark: bool,
    cx: &mut App,
) {
    let anchor_x = card_phys.x.saturating_add((card_phys.width as i32) / 2);
    let anchor_y = card_phys.y.saturating_add((card_phys.height as i32) / 2);
    let (work, dpi) = native::monitor_work_area_for_point(anchor_x, anchor_y);
    let layout = compute_hover_preview_rect(card_phys, panel_phys, work, dpi, orig_w, orig_h, mode);
    let phys_rect = layout.window_phys;
    let scale = dpi.clamp(1.0, 4.0);

    let existing_handle = HOVER_HANDLE.with(|cell| *cell.borrow());
    let existing_view = HOVER_VIEW.with(|cell| cell.borrow().clone());
    if let (Some(handle), Some(weak)) = (existing_handle, existing_view) {
        let updated = cx
            .update_window(handle.into(), |_, window, cx| {
                if let Some(view) = weak.upgrade() {
                    view.update(cx, |this, cx| {
                        this.update_content(
                            media.clone(),
                            layout.shell_w_logical,
                            layout.shell_h_logical,
                            layout.image_w_logical,
                            layout.image_h_logical,
                            layout.badge_placement,
                            meta_line.clone(),
                            sub_line.clone(),
                            dark,
                            window,
                            cx,
                        );
                    });
                    native::schedule_hover_preview_bounds(window, phys_rect);
                    true
                } else {
                    false
                }
            })
            .unwrap_or(false);
        if updated {
            return;
        }
        HOVER_HANDLE.with(|cell| *cell.borrow_mut() = None);
        HOVER_VIEW.with(|cell| *cell.borrow_mut() = None);
    }

    if HOVER_OPENING.with(|f| f.replace(true)) {
        PENDING_HOVER.with(|slot| {
            *slot.borrow_mut() = Some(PendingHoverPreview {
                req_gen,
                media,
                shell_w: layout.shell_w_logical,
                shell_h: layout.shell_h_logical,
                img_w: layout.image_w_logical,
                img_h: layout.image_h_logical,
                badge_placement: layout.badge_placement,
                meta_line,
                sub_line,
                phys_rect,
                dark,
            });
        });
        return;
    }

    let bounds = Bounds::new(
        point(
            px(phys_rect.x as f32 / scale),
            px(phys_rect.y as f32 / scale),
        ),
        size(
            px(phys_rect.width as f32 / scale),
            px(phys_rect.height as f32 / scale),
        ),
    );

    let task = cx.open_window(
        WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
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
            let current_gen = HOVER_GEN.with(|g| g.get());
            let pending_gen = PENDING_HOVER.with(|p| p.borrow().as_ref().map(|item| item.req_gen));
            let decision = decide_hover_window_open(req_gen, current_gen, pending_gen);
            match decision {
                HoverOpenDecision::KeepCurrent => {
                    native::configure_hover_preview_window(window, phys_rect);
                }
                HoverOpenDecision::ApplyPending => {
                    native::configure_hover_preview_window_hidden(window);
                }
                HoverOpenDecision::DiscardAndClose => {
                    native::cancel_hover_preview_bounds(window);
                    window.remove_window();
                }
            }
            let view = cx.new(|cx| {
                let mut v = HoverPreviewView {
                    frames: if decision == HoverOpenDecision::KeepCurrent {
                        media.frames
                    } else {
                        Vec::new()
                    },
                    frame_index: 0,
                    _total_frames: media.total_frames,
                    is_gif: media.is_gif,
                    anim_task: None,
                    anim_gen: 0,
                    shell_w: layout.shell_w_logical,
                    shell_h: layout.shell_h_logical,
                    img_w: layout.image_w_logical,
                    img_h: layout.image_h_logical,
                    badge_placement: layout.badge_placement,
                    meta_line,
                    sub_line,
                    dark,
                };
                if decision == HoverOpenDecision::KeepCurrent {
                    v.restart_animation(cx);
                }
                v
            });
            if decision != HoverOpenDecision::DiscardAndClose {
                let weak = view.downgrade();
                window.on_window_should_close(cx, move |window, cx| {
                    native::cancel_hover_preview_bounds(window);
                    if let Some(view) = weak.upgrade() {
                        view.update(cx, |this, _| this.drop_texture(window));
                    }
                    true
                });
                HOVER_VIEW.with(|slot| *slot.borrow_mut() = Some(view.downgrade()));
            }
            cx.new(|cx| Root::new(view, window, cx).bg(transparent_black()))
        },
    );

    cx.spawn(async move |cx| {
        let opened = task.await;
        HOVER_OPENING.with(|f| f.set(false));
        if let Ok(handle) = opened {
            let current_gen = HOVER_GEN.with(|g| g.get());
            let pending = PENDING_HOVER.with(|slot| slot.borrow_mut().take());
            let decision =
                decide_hover_window_open(req_gen, current_gen, pending.as_ref().map(|p| p.req_gen));
            match decision {
                HoverOpenDecision::DiscardAndClose => {
                    let weak = HOVER_VIEW.with(|slot| slot.borrow_mut().take());
                    let _ = cx.update_window(handle.into(), |_, window, cx| {
                        native::cancel_hover_preview_bounds(window);
                        if let Some(view) = weak.and_then(|w| w.upgrade()) {
                            view.update(cx, |this, _| this.drop_texture(window));
                        }
                        window.remove_window();
                    });
                }
                HoverOpenDecision::KeepCurrent => {
                    HOVER_HANDLE.with(|cell| *cell.borrow_mut() = Some(handle));
                }
                HoverOpenDecision::ApplyPending => {
                    let Some(next) = pending else {
                        return;
                    };
                    let weak = HOVER_VIEW.with(|cell| cell.borrow().clone());
                    let applied = cx
                        .update_window(handle.into(), |_, window, cx| {
                            if let Some(view) = weak.and_then(|w| w.upgrade()) {
                                view.update(cx, |this, cx| {
                                    this.update_content(
                                        next.media,
                                        next.shell_w,
                                        next.shell_h,
                                        next.img_w,
                                        next.img_h,
                                        next.badge_placement,
                                        next.meta_line,
                                        next.sub_line,
                                        next.dark,
                                        window,
                                        cx,
                                    );
                                });
                                native::schedule_hover_preview_bounds(window, next.phys_rect);
                                true
                            } else {
                                native::cancel_hover_preview_bounds(window);
                                window.remove_window();
                                false
                            }
                        })
                        .unwrap_or(false);
                    if applied {
                        HOVER_HANDLE.with(|cell| *cell.borrow_mut() = Some(handle));
                    } else {
                        HOVER_VIEW.with(|slot| *slot.borrow_mut() = None);
                    }
                }
            }
        } else {
            PENDING_HOVER.with(|slot| *slot.borrow_mut() = None);
        }
    })
    .detach();
}

struct HoverPreviewView {
    frames: Vec<(Arc<RenderImage>, u32)>,
    frame_index: usize,
    _total_frames: usize,
    is_gif: bool,
    anim_task: Option<Task<()>>,
    anim_gen: u64,
    shell_w: f32,
    shell_h: f32,
    img_w: f32,
    img_h: f32,
    badge_placement: HoverBadgePlacement,
    meta_line: SharedString,
    sub_line: Option<SharedString>,
    dark: bool,
}

impl HoverPreviewView {
    fn stop_animation(&mut self) {
        self.anim_gen = self.anim_gen.wrapping_add(1).max(1);
        self.anim_task = None;
    }

    fn restart_animation(&mut self, cx: &mut Context<Self>) {
        self.stop_animation();
        let reduce = motion::should_reduce_motion(cx);
        if !should_run_gif_timer(self.frames.len(), false, reduce) {
            return;
        }
        let epoch = self.anim_gen;
        self.anim_task = Some(cx.spawn(async move |weak, cx| {
            loop {
                let delay_ms = match weak.read_with(cx, |this, _| {
                    if this.anim_gen != epoch || this.frames.len() <= 1 {
                        return None;
                    }
                    this.frames
                        .get(this.frame_index)
                        .or_else(|| this.frames.first())
                        .map(|(_, d)| (*d).max(crate::image_files::MIN_GIF_FRAME_DELAY_MS))
                }) {
                    Ok(Some(ms)) => ms,
                    _ => break,
                };
                cx.background_executor()
                    .timer(Duration::from_millis(u64::from(delay_ms)))
                    .await;
                let keep_going = weak
                    .update(cx, |this, cx| {
                        if this.anim_gen != epoch || this.frames.len() <= 1 {
                            return false;
                        }
                        this.frame_index =
                            next_gif_frame_index(this.frame_index, this.frames.len());
                        cx.notify();
                        true
                    })
                    .unwrap_or(false);
                if !keep_going {
                    break;
                }
            }
        }));
    }

    fn drop_texture(&mut self, w: &mut Window) {
        self.stop_animation();
        for (frame, _) in self.frames.drain(..) {
            let _ = w.drop_image(frame);
        }
        self.frame_index = 0;
    }

    #[allow(clippy::too_many_arguments)]
    fn update_content(
        &mut self,
        media: DecodedPreviewMedia,
        shell_w: f32,
        shell_h: f32,
        img_w: f32,
        img_h: f32,
        badge_placement: HoverBadgePlacement,
        meta_line: SharedString,
        sub_line: Option<SharedString>,
        dark: bool,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.drop_texture(w);
        self.frames = media.frames;
        self.frame_index = 0;
        self._total_frames = media.total_frames;
        self.is_gif = media.is_gif;
        self.shell_w = shell_w;
        self.shell_h = shell_h;
        self.img_w = img_w;
        self.img_h = img_h;
        self.badge_placement = badge_placement;
        self.meta_line = meta_line;
        self.sub_line = sub_line;
        self.dark = dark;
        self.restart_animation(cx);
        cx.notify();
    }

    fn current_frame(&self) -> Option<Arc<RenderImage>> {
        self.frames
            .get(self.frame_index)
            .or_else(|| self.frames.first())
            .map(|(img, _)| Arc::clone(img))
    }

    fn badge_content(&self) -> Div {
        div()
            .min_w_0()
            .flex()
            .items_center()
            .gap(px(5.))
            .child(
                div()
                    .flex_none()
                    .font(code_font())
                    .text_size(px(SMALL))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(rgb(HOVER_BADGE_FG_HEX))
                    .child(self.meta_line.clone()),
            )
            .when_some(self.sub_line.clone(), |v, sub| {
                v.child(
                    div()
                        .flex_none()
                        .text_size(px(SMALL))
                        .text_color(rgb(HOVER_BADGE_MUTED_HEX))
                        .child("·"),
                )
                .child(
                    div()
                        .min_w_0()
                        .flex_1()
                        .truncate()
                        .text_size(px(SMALL))
                        .text_color(rgb(HOVER_BADGE_MUTED_HEX))
                        .child(sub),
                )
            })
    }
}

impl Render for HoverPreviewView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.anim_task.is_some() && motion::should_reduce_motion(cx) {
            self.stop_animation();
        }
        let p = Palette::new(self.dark);
        let shell_short = self.shell_w.min(self.shell_h).max(8.0);
        let shell_r = CARD_RADIUS.min(shell_short * 0.5);
        // §5.2.1 嵌套圆角：内图紧贴 1px 外框描边（d = s + p = 1.0），呈严格同心圆弧
        let img_r = nested_corner_radius(
            shell_r,
            0.0,
            HOVER_BORDER,
            self.img_w.min(self.img_h).max(8.0),
        );
        // §5.2.1 嵌套圆角：底角毛玻璃浮标距壳体外缘 d = 1 + 8 = 9px
        let badge_r = nested_corner_radius(
            shell_r,
            CONTROL,
            HOVER_BORDER + HOVER_BADGE_INSET,
            HOVER_BADGE_H,
        );
        let is_below = self.badge_placement == HoverBadgePlacement::BelowImage;

        let show_gif_pill = self.is_gif && self.img_w >= 64.0 && self.img_h >= 40.0;

        let stage = div()
            .relative()
            .flex_1()
            .min_h_0()
            .w_full()
            .flex()
            .items_center()
            .justify_center()
            .overflow_hidden()
            .when(is_below, |v| v.rounded_tl(px(img_r)).rounded_tr(px(img_r)))
            .when(!is_below, |v| v.rounded(px(img_r)))
            .when_some(self.current_frame(), |v, render_img| {
                v.child(
                    img(render_img)
                        .w(px(self.img_w))
                        .h(px(self.img_h))
                        .object_fit(ObjectFit::Contain),
                )
            })
            .when(show_gif_pill, |v| {
                v.child(
                    div()
                        .absolute()
                        .left(px(HOVER_BADGE_INSET))
                        .top(px(HOVER_BADGE_INSET))
                        .h(px(20.))
                        .px(px(7.))
                        .flex()
                        .items_center()
                        .gap(px(5.))
                        .rounded_full()
                        .bg(rgba(HOVER_BADGE_BG_HEX))
                        .border_1()
                        .border_color(rgba(HOVER_BADGE_BORDER_HEX))
                        .child(div().size(px(6.)).rounded_full().bg(rgb(HOVER_GIF_DOT_HEX)))
                        .child(
                            div()
                                .font(code_font())
                                .text_size(px(10.5))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(HOVER_BADGE_FG_HEX))
                                .child("GIF"),
                        ),
                )
            })
            .when(self.badge_placement == HoverBadgePlacement::Overlay, |v| {
                v.child(
                    div()
                        .absolute()
                        .left(px(HOVER_BADGE_INSET))
                        .bottom(px(HOVER_BADGE_INSET))
                        .max_w(px((self.img_w - 2.0 * HOVER_BADGE_INSET).max(48.0)))
                        .h(px(HOVER_BADGE_H))
                        .px(px(8.))
                        .flex()
                        .items_center()
                        .overflow_hidden()
                        .rounded(px(badge_r))
                        .bg(rgba(HOVER_BADGE_BG_HEX))
                        .border_1()
                        .border_color(rgba(HOVER_BADGE_BORDER_HEX))
                        .child(self.badge_content()),
                )
            });

        div()
            .size_full()
            .p(px(HOVER_SHADOW_INSET))
            .font(ui_font())
            .text_color(p.ink)
            .child(
                div()
                    .relative()
                    .size_full()
                    .flex()
                    .flex_col()
                    .overflow_hidden()
                    .rounded(px(shell_r))
                    .bg(p.card)
                    .border_1()
                    .border_color(p.shell_border())
                    .shadow(p.compact_shell_shadows())
                    .child(stage)
                    .when(is_below, |v| {
                        v.child(
                            div()
                                .flex_none()
                                .w_full()
                                .h(px(HOVER_BADGE_H))
                                .px(px(8.))
                                .flex()
                                .items_center()
                                .overflow_hidden()
                                .bg(rgba(HOVER_BADGE_BG_HEX))
                                .border_t_1()
                                .border_color(rgba(HOVER_BADGE_BORDER_HEX))
                                .child(self.badge_content()),
                        )
                    }),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::{
        HOVER_BADGE_BG_HEX, HOVER_BADGE_BORDER_HEX, HOVER_BADGE_FG_HEX, HOVER_BADGE_H,
        HOVER_BADGE_INSET, HOVER_BADGE_MUTED_HEX, HOVER_BORDER, HOVER_COMPACT_MAX_H,
        HOVER_COMPACT_MAX_W, HOVER_LIST_GAP, HOVER_LIST_MAX_H, HOVER_LIST_MAX_W,
        HOVER_SHADOW_INSET, HoverAnchorMode, HoverBadgePlacement, HoverPreviewScheduler,
        compute_hover_preview_rect,
    };
    use crate::theme::{CARD_RADIUS, CONTROL, Palette, SHELL_SHADOW_INSET, nested_corner_radius};
    use orava_core::ClipId;
    use orava_platform::screenshot::ScreenRect;

    #[test]
    fn full_bleed_sizing_respects_aspect_ratio_caps_tiny_and_extreme_images() {
        let wide_work = ScreenRect {
            x: 0,
            y: 0,
            width: 2560,
            height: 1400,
        };
        let list_panel = ScreenRect {
            x: 944, // visible shell: 960..1600 (640px centered on 2560)
            y: 400,
            width: 672,
            height: 612,
        };
        let row_rect = ScreenRect {
            x: 970,
            y: 520,
            width: 600,
            height: 60,
        };

        // 1. 居中列表 16:9 大图：严格贴合 640×360，壳体仅加 2px 边框，零黑边裁切，底角叠加浮标
        let list_hd = compute_hover_preview_rect(
            row_rect,
            list_panel,
            wide_work,
            1.0,
            1920,
            1080,
            HoverAnchorMode::BesideList,
        );
        assert_eq!(HOVER_LIST_MAX_W, 640.0);
        assert_eq!(HOVER_LIST_MAX_H, 480.0);
        assert!((list_hd.image_w_logical - 640.0).abs() < 0.01);
        assert!((list_hd.image_h_logical - 360.0).abs() < 0.01);
        assert!((list_hd.shell_w_logical - 642.0).abs() < 0.01);
        assert!((list_hd.shell_h_logical - 362.0).abs() < 0.01);
        assert_eq!(list_hd.badge_placement, HoverBadgePlacement::Overlay);

        // 2. 底部横卡 / 红松鼠抽屉上限 560×380，按 4:3 竖/横比例精确封顶
        let compact_hd = compute_hover_preview_rect(
            row_rect,
            list_panel,
            wide_work,
            1.0,
            2400,
            1800,
            HoverAnchorMode::AboveCard,
        );
        assert_eq!(HOVER_COMPACT_MAX_W, 560.0);
        assert_eq!(HOVER_COMPACT_MAX_H, 380.0);
        assert!(compact_hd.image_w_logical <= HOVER_COMPACT_MAX_W + 0.01);
        assert!((compact_hd.image_h_logical - 380.0).abs() < 0.01);
        let ratio_got = compact_hd.image_w_logical / compact_hd.image_h_logical;
        assert!((ratio_got - (4.0 / 3.0)).abs() < 0.01);
        assert!((compact_hd.shell_w_logical - (compact_hd.image_w_logical + 2.0)).abs() < 0.01);
        assert!((compact_hd.shell_h_logical - (compact_hd.image_h_logical + 2.0)).abs() < 0.01);

        // 3. 超小图（48×48）：保持 1:1 原尺寸不模糊放大，隐藏浮标防遮死图标
        let tiny = compute_hover_preview_rect(
            row_rect,
            list_panel,
            wide_work,
            1.0,
            48,
            48,
            HoverAnchorMode::BesideList,
        );
        assert!((tiny.image_w_logical - 48.0).abs() < 0.01);
        assert!((tiny.image_h_logical - 48.0).abs() < 0.01);
        assert!((tiny.shell_w_logical - 50.0).abs() < 0.01);
        assert!((tiny.shell_h_logical - 50.0).abs() < 0.01);
        assert_eq!(tiny.badge_placement, HoverBadgePlacement::Hidden);

        // 4. 极矮超宽图（2400×120 -> 640×32）：保持精确 20:1 比例无黑边，浮标自动外置到图片下方 22px 防止遮挡横幅
        let ultra_wide = compute_hover_preview_rect(
            row_rect,
            list_panel,
            wide_work,
            1.0,
            2400,
            120,
            HoverAnchorMode::BesideList,
        );
        assert!((ultra_wide.image_w_logical - 640.0).abs() < 0.01);
        assert!((ultra_wide.image_h_logical - 32.0).abs() < 0.01);
        assert_eq!(ultra_wide.badge_placement, HoverBadgePlacement::BelowImage);
        assert!((ultra_wide.shell_h_logical - (32.0 + HOVER_BADGE_H + 2.0)).abs() < 0.01);

        // 5. 超长竖图（120×2400 -> 24×480）：高度封顶 480 且保持精确比例，宽度不足 140 时自动隐藏浮标
        let ultra_tall = compute_hover_preview_rect(
            row_rect,
            list_panel,
            wide_work,
            1.0,
            120,
            2400,
            HoverAnchorMode::BesideList,
        );
        assert!((ultra_tall.image_w_logical - 24.0).abs() < 0.01);
        assert!((ultra_tall.image_h_logical - 480.0).abs() < 0.01);
        assert_eq!(ultra_tall.badge_placement, HoverBadgePlacement::Hidden);
    }

    #[test]
    fn beside_list_prefers_right_falls_back_to_left_and_clamps_negative_hidpi_monitors() {
        // 1. 2560×1400 宽屏：居中列表右侧空间充足，优先紧贴列表右侧 12px 弹出
        let work = ScreenRect {
            x: 0,
            y: 0,
            width: 2560,
            height: 1400,
        };
        let centered_panel = ScreenRect {
            x: 944, // visible shell: 960..1600
            y: 380,
            width: 672,
            height: 612,
        };
        let row_rect = ScreenRect {
            x: 974,
            y: 500,
            width: 612,
            height: 60,
        };
        let right_layout = compute_hover_preview_rect(
            row_rect,
            centered_panel,
            work,
            1.0,
            1920,
            1080,
            HoverAnchorMode::BesideList,
        );
        let list_visible_right =
            centered_panel.x + centered_panel.width as i32 - SHELL_SHADOW_INSET as i32;
        let preview_visible_left = right_layout.window_phys.x + HOVER_SHADOW_INSET as i32;
        assert_eq!(
            preview_visible_left - list_visible_right,
            HOVER_LIST_GAP as i32,
            "should sit cleanly 12px to the right of centered list"
        );
        assert!(
            right_layout.window_phys.x + right_layout.window_phys.width as i32
                <= work.x + work.width as i32
        );

        // 2. 右侧空间不足时自动切换至列表左侧弹出（间距 12px）
        let right_shifted_panel = ScreenRect {
            x: 1700, // visible shell: 1716..2356, right space ~192px < 642px, left space ~1692px
            y: 380,
            width: 672,
            height: 612,
        };
        let right_shifted_row = ScreenRect {
            x: 1730,
            y: 500,
            width: 612,
            height: 60,
        };
        let left_fallback = compute_hover_preview_rect(
            right_shifted_row,
            right_shifted_panel,
            work,
            1.0,
            1920,
            1080,
            HoverAnchorMode::BesideList,
        );
        let list_visible_left = right_shifted_panel.x + SHELL_SHADOW_INSET as i32;
        let preview_visible_right = left_fallback.window_phys.x
            + left_fallback.window_phys.width as i32
            - HOVER_SHADOW_INSET as i32;
        assert_eq!(
            list_visible_left - preview_visible_right,
            HOVER_LIST_GAP as i32,
            "should flip cleanly to 12px left of centered list when right lacks space"
        );
        assert!(left_fallback.window_phys.x >= work.x);

        // 3. 1920×1080 150% DPI 负坐标左侧副屏：两侧逻辑空间约 300px，自动按可用侧宽等比贴合且绝不出屏、不遮挡列表
        let neg_hidpi_work = ScreenRect {
            x: -1920,
            y: -200,
            width: 1920,
            height: 1040,
        };
        let neg_panel_w = ((640.0 + 2.0 * SHELL_SHADOW_INSET) * 1.5).round() as u32;
        let neg_panel_h = ((580.0 + 2.0 * SHELL_SHADOW_INSET) * 1.5).round() as u32;
        let neg_panel = ScreenRect {
            x: neg_hidpi_work.x + ((neg_hidpi_work.width - neg_panel_w) / 2) as i32,
            y: neg_hidpi_work.y + ((neg_hidpi_work.height - neg_panel_h) / 2) as i32,
            width: neg_panel_w,
            height: neg_panel_h,
        };
        let neg_row = ScreenRect {
            x: neg_panel.x + 36,
            y: neg_panel.y + 120,
            width: neg_panel.width - 72,
            height: 90,
        };
        let neg_layout = compute_hover_preview_rect(
            neg_row,
            neg_panel,
            neg_hidpi_work,
            1.5,
            1920,
            1080,
            HoverAnchorMode::BesideList,
        );
        let r = neg_layout.window_phys;
        assert!(r.x >= neg_hidpi_work.x);
        assert!(r.x + r.width as i32 <= neg_hidpi_work.x + neg_hidpi_work.width as i32);
        assert!(r.y >= neg_hidpi_work.y);
        assert!(r.y + r.height as i32 <= neg_hidpi_work.y + neg_hidpi_work.height as i32);
        let neg_list_right =
            neg_panel.x + neg_panel.width as i32 - (SHELL_SHADOW_INSET * 1.5).round() as i32;
        let neg_preview_left = r.x + (HOVER_SHADOW_INSET * 1.5).round() as i32;
        assert!(
            neg_preview_left >= neg_list_right + (HOVER_LIST_GAP * 1.5).round() as i32 - 1,
            "should sit cleanly outside list without overlapping it on 150% negative monitor"
        );
    }

    #[test]
    fn hover_preview_anchors_above_bottom_card_and_clamps_on_negative_hidpi_monitors() {
        // 左侧负坐标副屏 150% DPI：卡片位于面板底部，浮窗稳定弹出在卡片正上方且不出屏
        let work = ScreenRect {
            x: -2560,
            y: -120,
            width: 2560,
            height: 1400,
        };
        let panel = ScreenRect {
            x: -2560,
            y: 780,
            width: 2560,
            height: 500,
        };
        let card = ScreenRect {
            x: -2530, // 贴近最左侧边界，测试左边界钳位
            y: 860,
            width: 315,
            height: 270,
        };
        let layout = compute_hover_preview_rect(
            card,
            panel,
            work,
            1.5,
            1920,
            1080,
            HoverAnchorMode::AboveCard,
        );
        let r = layout.window_phys;
        assert!(
            r.x >= work.x,
            "must not overflow left edge of negative screen"
        );
        assert!(
            r.x + r.width as i32 <= work.x + work.width as i32,
            "must not overflow right edge"
        );
        assert!(r.y >= work.y, "must not overflow top edge");
        assert!(
            r.y + r.height as i32 <= card.y + (HOVER_SHADOW_INSET * 1.5).round() as i32,
            "bubble should sit above card"
        );
        assert!(layout.image_w_logical <= HOVER_COMPACT_MAX_W);
        assert!(layout.image_h_logical <= HOVER_COMPACT_MAX_H);
    }

    #[test]
    fn hover_preview_anchors_inside_screen_for_left_and_right_dock_drawers() {
        let work = ScreenRect {
            x: 0,
            y: 0,
            width: 1920,
            height: 1040,
        };

        // 1. 抽屉贴右边缘：浮窗必须弹出在抽屉左侧（屏幕内侧）
        let right_drawer = ScreenRect {
            x: 1920 - 416,
            y: 200,
            width: 416,
            height: 542,
        };
        let right_card = ScreenRect {
            x: 1920 - 390,
            y: 340,
            width: 360,
            height: 90,
        };
        let left_layout = compute_hover_preview_rect(
            right_card,
            right_drawer,
            work,
            1.0,
            1600,
            900,
            HoverAnchorMode::BesideDrawer,
        );
        assert!(
            left_layout.window_phys.x + (left_layout.window_phys.width as i32)
                <= right_drawer.x + (SHELL_SHADOW_INSET as i32) + (HOVER_SHADOW_INSET as i32),
            "right-docked drawer should pop hover preview to the left (inner side), got {:?}",
            left_layout.window_phys
        );
        assert!(left_layout.window_phys.x >= work.x);

        // 2. 抽屉贴左边缘：浮窗必须弹出在抽屉右侧（屏幕内侧）
        let left_drawer = ScreenRect {
            x: 0,
            y: 200,
            width: 416,
            height: 542,
        };
        let left_card = ScreenRect {
            x: 24,
            y: 340,
            width: 360,
            height: 90,
        };
        let right_layout = compute_hover_preview_rect(
            left_card,
            left_drawer,
            work,
            1.0,
            900,
            1600,
            HoverAnchorMode::BesideDrawer,
        );
        assert!(
            right_layout.window_phys.x >= left_drawer.x + (left_drawer.width as i32) - 40,
            "left-docked drawer should pop hover preview to the right (inner side), got {:?}",
            right_layout.window_phys
        );
        assert!(
            right_layout.window_phys.x + right_layout.window_phys.width as i32
                <= work.x + work.width as i32
        );
    }

    #[test]
    fn hover_scheduler_generation_blocks_stale_popup_and_warm_gray_nested_radius_hold() {
        let mut sched = HoverPreviewScheduler::new();
        let a = ClipId::from_bytes([1; 16]);
        let b = ClipId::from_bytes([2; 16]);

        let g1 = sched.begin_hover(a);
        assert!(sched.should_fire(g1, a));
        assert!(!sched.should_fire(g1, b));

        // 移出卡片 / 滚动 / 按键取消后，旧代际立即失效
        let g_cancel = sched.cancel();
        assert!(g_cancel > g1);
        assert!(!sched.should_fire(g1, a));
        assert_eq!(sched.current_generation(), g_cancel);

        // 快速划过 A -> B：仅最新代际 B 允许弹出
        let g2 = sched.begin_hover(b);
        assert!(!sched.should_fire(g1, a));
        assert!(sched.should_fire(g2, b));

        // §5.2.1 嵌套圆角校验：
        // - 满幅内图紧贴 1px 外描边：R=14, d=1 => 同心 13.0
        let img_r = nested_corner_radius(CARD_RADIUS, 0.0, HOVER_BORDER, 360.0);
        assert!((img_r - 13.0).abs() < 1e-4);
        // - 底部毛玻璃浮标距壳体外缘 d = 1 + 8 = 9 => 0.5R = 7.0
        let badge_r = nested_corner_radius(
            CARD_RADIUS,
            CONTROL,
            HOVER_BORDER + HOVER_BADGE_INSET,
            HOVER_BADGE_H,
        );
        assert!((badge_r - 7.0).abs() < 1e-4);

        // §3.1 暗色暖灰 R >= B 校验（含底部浮标条 rgba(28,27,26,0.78)）
        let dark = Palette::new(true);
        assert!(dark.card.r >= dark.card.b);
        assert!(dark.paper.r >= dark.paper.b);
        let bg_r = (HOVER_BADGE_BG_HEX >> 24) & 0xff;
        let bg_g = (HOVER_BADGE_BG_HEX >> 16) & 0xff;
        let bg_b = (HOVER_BADGE_BG_HEX >> 8) & 0xff;
        assert_eq!((bg_r, bg_g, bg_b), (28, 27, 26));
        assert!(bg_r >= bg_b);
        for hex in [HOVER_BADGE_FG_HEX, HOVER_BADGE_MUTED_HEX] {
            let r = (hex >> 16) & 0xff;
            let b = hex & 0xff;
            assert!(r >= b, "badge text color {hex:#x} has blue cast");
        }
        let bd_r = (HOVER_BADGE_BORDER_HEX >> 24) & 0xff;
        let bd_b = (HOVER_BADGE_BORDER_HEX >> 8) & 0xff;
        assert!(bd_r >= bd_b);

        // 解码清晰度上限校验（2× 高分屏）
        assert_eq!(HoverAnchorMode::BesideList.decode_max_size(), (1280, 960));
        assert_eq!(HoverAnchorMode::AboveCard.decode_max_size(), (1120, 760));
        assert_eq!(HoverAnchorMode::BesideDrawer.decode_max_size(), (1120, 760));

        // 异步开窗竞态决策：正常保活 / 被新悬停接管 / 被 dismiss 或更晚请求淘汰
        assert_eq!(
            super::decide_hover_window_open(1, 1, None),
            super::HoverOpenDecision::KeepCurrent
        );
        assert_eq!(
            super::decide_hover_window_open(1, 2, Some(2)),
            super::HoverOpenDecision::ApplyPending
        );
        // 快速划过 A(1) -> B(2) -> dismiss(3)：即使 pending 中残留 B(2) 也绝不弹出幽灵窗
        assert_eq!(
            super::decide_hover_window_open(1, 3, Some(2)),
            super::HoverOpenDecision::DiscardAndClose
        );
        assert_eq!(
            super::decide_hover_window_open(1, 2, None),
            super::HoverOpenDecision::DiscardAndClose
        );
    }

    #[test]
    fn gif_playback_timer_guard_frame_advance_and_badge_dot_warm_color() {
        use super::{HOVER_GIF_DOT_HEX, next_gif_frame_index, should_run_gif_timer};

        assert_eq!(next_gif_frame_index(0, 0), 0);
        assert_eq!(next_gif_frame_index(0, 1), 0);
        assert_eq!(next_gif_frame_index(0, 3), 1);
        assert_eq!(next_gif_frame_index(2, 3), 0);

        assert!(should_run_gif_timer(2, false, false));
        assert!(!should_run_gif_timer(1, false, false));
        assert!(!should_run_gif_timer(12, true, false));
        assert!(!should_run_gif_timer(12, false, true));

        let dot_r = (HOVER_GIF_DOT_HEX >> 16) & 0xff;
        let dot_b = HOVER_GIF_DOT_HEX & 0xff;
        assert!(dot_r >= dot_b, "GIF dot must stay warm (R >= B)");
    }
}
