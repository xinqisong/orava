//! 底部横卡与红松鼠抽屉专用的点击穿透悬停高清预览气泡窗口。
//! - 单例透明圆角浮窗：`WS_EX_NOACTIVATE | WS_EX_TRANSPARENT` + `HTTRANSPARENT` + `MA_NOACTIVATE`，绝不抢焦点或吞鼠标事件；
//! - 关闭即销毁并调用 `w.drop_image` 释放 GPU 纹理，绝不退出主进程；
//! - 静息态零定时器、0% 空闲 CPU；
//! - 严格遵守 `docs/ui-design.md` §3.1 暖灰色板（暗色 `R >= B`）与 §5.2.1 嵌套圆角公式。

use crate::{
    native,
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
};

pub const HOVER_PREVIEW_DELAY_MS: u64 = 250;
pub const HOVER_MAX_W: f32 = 420.0;
pub const HOVER_MAX_H: f32 = 280.0;
const HOVER_MIN_W: f32 = 188.0;
const HOVER_MIN_H: f32 = 104.0;
const HOVER_PAD: f32 = 8.0;
const HOVER_FOOTER_H: f32 = 24.0;
const HOVER_GAP: f32 = 10.0;
const HOVER_SCREEN_MARGIN: f32 = 8.0;
const HOVER_SHADOW_INSET: f32 = MENU_SHADOW_INSET;

/// 悬停预览气泡的锚定方向模式。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HoverAnchorMode {
    /// 底部横卡：默认弹出在卡片正上方（空间不足时安全回退下方并钳位在工作区内）。
    AboveCard,
    /// 红松鼠抽屉：贴右侧时弹在抽屉左侧（屏幕内侧），贴左侧时弹在抽屉右侧（屏幕内侧）。
    BesideDrawer,
}

/// 纯状态机：以单调递增 `generation` 守卫 250ms 悬停延迟与后台异步解码，彻底杜绝过期弹出。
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

/// 悬停预览气泡布局计算结果（物理窗口矩形 + 逻辑图片绘制尺寸）。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct HoverPreviewLayout {
    pub window_phys: ScreenRect,
    pub image_w_logical: f32,
    pub image_h_logical: f32,
}

/// 纯函数：计算悬停预览气泡在目标显示器物理工作区内的精确位置与尺寸。
/// - 支持多屏异 DPI（`scale: 1.0..=4.0`）与左侧/上方副屏负坐标（`work.x < 0` / `work.y < 0`）；
/// - 气泡壳体最大 `420 × 280` 逻辑像素，自适应原图宽高比且小图不过度放大；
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
    let chrome_w = 2.0 * (HOVER_PAD + 1.0);
    let chrome_h = 2.0 * (HOVER_PAD + 1.0) + HOVER_FOOTER_H + 6.0;

    let work_w_log = (work.width as f32 / s).max(120.0);
    let work_h_log = (work.height as f32 / s).max(120.0);

    let max_shell_w = HOVER_MAX_W
        .min((work_w_log - 2.0 * (inset_log + HOVER_SCREEN_MARGIN)).max(140.0))
        .max(140.0);
    let max_shell_h = HOVER_MAX_H
        .min((work_h_log - 2.0 * (inset_log + HOVER_SCREEN_MARGIN)).max(96.0))
        .max(96.0);

    let max_img_w = (max_shell_w - chrome_w).max(64.0);
    let max_img_h = (max_shell_h - chrome_h).max(48.0);

    let nat_w = (img_w.max(1) as f32) / s;
    let nat_h = (img_h.max(1) as f32) / s;
    let fit = (max_img_w / nat_w).min(max_img_h / nat_h).min(1.0);
    let image_w_logical = (nat_w * fit).max(1.0);
    let image_h_logical = (nat_h * fit).max(1.0);

    let shell_w = (image_w_logical + chrome_w).clamp(HOVER_MIN_W.min(max_shell_w), max_shell_w);
    let shell_h = (image_h_logical + chrome_h).clamp(HOVER_MIN_H.min(max_shell_h), max_shell_h);

    let shell_w_phys = (shell_w * s).round().max(1.0) as i32;
    let shell_h_phys = (shell_h * s).round().max(1.0) as i32;
    let inset_phys = (inset_log * s).round() as i32;
    let gap_phys = (HOVER_GAP * s).round() as i32;
    let margin_phys = (HOVER_SCREEN_MARGIN * s).round() as i32;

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
            // 抽屉可视外壳（去除主面板 16px 阴影留白）
            let panel_inset = (crate::theme::SHELL_SHADOW_INSET * s).round() as i32;
            let drawer_left = panel_phys.x.saturating_add(panel_inset);
            let drawer_right = panel_phys
                .x
                .saturating_add(panel_phys.width as i32)
                .saturating_sub(panel_inset);
            let work_center_x = work.x.saturating_add((work.width as i32) / 2);
            let drawer_center_x = (drawer_left + drawer_right) / 2;

            let min_shell_x = work.x.saturating_add(margin_phys);
            let max_shell_x = work
                .x
                .saturating_add(work.width as i32)
                .saturating_sub(margin_phys + shell_w_phys);

            let prefer_left = drawer_center_x >= work_center_x;
            let left_x = drawer_left.saturating_sub(gap_phys + shell_w_phys);
            let right_x = drawer_right.saturating_add(gap_phys);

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
        image_w_logical,
        image_h_logical,
    }
}

struct PendingHoverPreview {
    req_gen: u64,
    render_image: Arc<RenderImage>,
    img_w: f32,
    img_h: f32,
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
            HOVER_VIEW.with(|v| *v.borrow_mut() = None);
            PENDING_HOVER.with(|p| *p.borrow_mut() = None);
            true
        } else {
            false
        }
    })
}

/// 立即取消待显示的悬停预览、关闭气泡窗并释放 GPU 纹理。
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

#[allow(clippy::too_many_arguments)]
pub fn show_or_update(
    png: Vec<u8>,
    orig_w: u32,
    orig_h: u32,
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
        let decoded = bg.spawn(async move { decode_png_render_image(&png) }).await;
        cx.update(|cx| {
            if HOVER_GEN.with(|g| g.get()) != req_gen {
                return;
            }
            let Some(render_image) = decoded else {
                return;
            };
            present_hover_preview(
                req_gen,
                render_image,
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
    render_image: Arc<RenderImage>,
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
                            render_image.clone(),
                            layout.image_w_logical,
                            layout.image_h_logical,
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
                render_image,
                img_w: layout.image_w_logical,
                img_h: layout.image_h_logical,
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
            let view = cx.new(|_| HoverPreviewView {
                image: (decision == HoverOpenDecision::KeepCurrent).then_some(render_image),
                img_w: layout.image_w_logical,
                img_h: layout.image_h_logical,
                meta_line,
                sub_line,
                dark,
            });
            if decision != HoverOpenDecision::DiscardAndClose {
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
                                        next.render_image,
                                        next.img_w,
                                        next.img_h,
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
    image: Option<Arc<RenderImage>>,
    img_w: f32,
    img_h: f32,
    meta_line: SharedString,
    sub_line: Option<SharedString>,
    dark: bool,
}

impl HoverPreviewView {
    fn drop_texture(&mut self, w: &mut Window) {
        if let Some(old) = self.image.take() {
            let _ = w.drop_image(old);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn update_content(
        &mut self,
        image: Arc<RenderImage>,
        img_w: f32,
        img_h: f32,
        meta_line: SharedString,
        sub_line: Option<SharedString>,
        dark: bool,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.drop_texture(w);
        self.image = Some(image);
        self.img_w = img_w;
        self.img_h = img_h;
        self.meta_line = meta_line;
        self.sub_line = sub_line;
        self.dark = dark;
        cx.notify();
    }
}

impl Render for HoverPreviewView {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        let p = Palette::new(self.dark);
        // §5.2.1 嵌套圆角：父壳 R=14，内描边 s=1 + 内边距 p=8 => d=9
        let stage_r = nested_corner_radius(
            CARD_RADIUS,
            CONTROL,
            HOVER_PAD + 1.0,
            self.img_w.min(self.img_h).max(24.0),
        );

        div()
            .size_full()
            .p(px(HOVER_SHADOW_INSET))
            .font(ui_font())
            .text_color(p.ink)
            .child(
                div()
                    .size_full()
                    .flex()
                    .flex_col()
                    .p(px(HOVER_PAD))
                    .gap(px(6.))
                    .overflow_hidden()
                    .rounded(px(CARD_RADIUS))
                    .bg(p.card)
                    .border_1()
                    .border_color(p.shell_border())
                    .shadow(p.compact_shell_shadows())
                    .child(
                        div()
                            .flex_1()
                            .min_h_0()
                            .w_full()
                            .flex()
                            .items_center()
                            .justify_center()
                            .overflow_hidden()
                            .rounded(px(stage_r))
                            .bg(p.paper)
                            .when_some(self.image.clone(), |v, render_img| {
                                v.child(
                                    img(render_img)
                                        .w(px(self.img_w))
                                        .h(px(self.img_h))
                                        .rounded(px(stage_r))
                                        .object_fit(ObjectFit::Contain),
                                )
                            }),
                    )
                    .child(
                        div()
                            .flex_none()
                            .h(px(HOVER_FOOTER_H))
                            .px(px(2.))
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(px(8.))
                            .child(
                                div()
                                    .flex_none()
                                    .font(code_font())
                                    .text_size(px(SMALL))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(p.ink)
                                    .child(self.meta_line.clone()),
                            )
                            .when_some(self.sub_line.clone(), |v, sub| {
                                v.child(
                                    div()
                                        .min_w_0()
                                        .flex_1()
                                        .truncate()
                                        .text_right()
                                        .text_size(px(SMALL))
                                        .text_color(p.muted)
                                        .child(sub),
                                )
                            }),
                    ),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::{
        HOVER_MAX_H, HOVER_MAX_W, HOVER_PAD, HOVER_SHADOW_INSET, HoverAnchorMode,
        HoverPreviewScheduler, compute_hover_preview_rect,
    };
    use crate::theme::{CARD_RADIUS, CONTROL, Palette, nested_corner_radius};
    use orava_core::ClipId;
    use orava_platform::screenshot::ScreenRect;

    #[test]
    fn hover_preview_anchors_above_bottom_card_and_clamps_on_negative_hidpi_monitors() {
        // 1. 左侧负坐标副屏 150% DPI：卡片位于面板底部，气泡稳定弹出在卡片正上方且不出屏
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
        assert!(layout.image_w_logical <= HOVER_MAX_W);
        assert!(layout.image_h_logical <= HOVER_MAX_H);
    }

    #[test]
    fn hover_preview_anchors_inside_screen_for_left_and_right_dock_drawers() {
        let work = ScreenRect {
            x: 0,
            y: 0,
            width: 1920,
            height: 1040,
        };

        // 1. 抽屉贴右边缘：气泡必须弹出在抽屉左侧（屏幕内侧）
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
                <= right_drawer.x
                    + (crate::theme::SHELL_SHADOW_INSET as i32)
                    + (HOVER_SHADOW_INSET as i32),
            "right-docked drawer should pop hover preview to the left (inner side), got {:?}",
            left_layout.window_phys
        );
        assert!(left_layout.window_phys.x >= work.x);

        // 2. 抽屉贴左边缘：气泡必须弹出在抽屉右侧（屏幕内侧）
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

        // §5.2.1 嵌套圆角与 §3.1 暗色暖灰校验
        let stage_r = nested_corner_radius(CARD_RADIUS, CONTROL, HOVER_PAD + 1.0, 120.0);
        // R=14, d=9 => 0.5R < d <= 1.25R => 0.5R = 7.0
        assert!((stage_r - 7.0).abs() < 1e-4);

        let dark = Palette::new(true);
        assert!(dark.card.r >= dark.card.b);
        assert!(dark.paper.r >= dark.paper.b);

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
}
