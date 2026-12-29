//! QuickLook 风格独立高清大图预览窗：
//! - 单例窗口，关闭即销毁释放位图且绝不退出主进程
//! - 自适应光标所在屏工作区（最大占屏 ~80%，小图默认 100% 居中不过度放大）
//! - 支持鼠标滚轮缩放（25% – 400%）与顶栏「适应 / 1:1」切换
//! - 底部 3 个极简动作：「提取文字 (OCR)」、「钉到桌面」、「复制图片」
//! - 按 `Space` 或 `Esc` 立即关闭

use crate::{
    cards::{self, Action, Event, Events},
    icons::{CANCEL01, COPY01, OCR_SCAN, PIN},
    native,
    theme::{
        BASE, CARD_RADIUS, CONTROL, Palette, RADIUS, SETTINGS_SHADOW_INSET, SMALL, code_font,
        nested_corner_radius, sync_component_theme, ui_font,
    },
};
use gpui::{prelude::*, *};
use gpui_component::Root;
use image::{Frame, RgbaImage};
use orava_core::ClipId;
use orava_platform::screenshot::ScreenRect;
use std::{
    cell::{Cell, RefCell},
    sync::{Arc, mpsc::Sender},
};

pub const PREVIEW_ZOOM_MIN: f32 = 0.25;
pub const PREVIEW_ZOOM_MAX: f32 = 4.0;
const PREVIEW_ZOOM_STEP: f32 = 0.12;
const PREVIEW_MIN_W: f32 = 520.0;
const PREVIEW_MIN_H: f32 = 340.0;
const PREVIEW_HEADER_H: f32 = 42.0;
const PREVIEW_FOOTER_H: f32 = 54.0;
const PREVIEW_CANVAS_PAD: f32 = 12.0;
const PREVIEW_SHADOW_INSET: f32 = SETTINGS_SHADOW_INSET;

struct PendingPreview {
    clip_id: ClipId,
    render_image: Arc<RenderImage>,
    width: u32,
    height: u32,
    title: Option<String>,
    phys_rect: ScreenRect,
    dark: bool,
    en: bool,
}

thread_local! {
    static PREVIEW_HANDLE: RefCell<Option<WindowHandle<Root>>> = const { RefCell::new(None) };
    static PREVIEW_VIEW: RefCell<Option<WeakEntity<ImagePreviewWindow>>> = const { RefCell::new(None) };
    static PREVIEW_OPENING: Cell<bool> = const { Cell::new(false) };
    static PREVIEW_GEN: Cell<u64> = const { Cell::new(0) };
    static PENDING_PREVIEW: RefCell<Option<PendingPreview>> = const { RefCell::new(None) };
}

pub fn clear_if_preview_window(id: WindowId) -> bool {
    PREVIEW_HANDLE.with(|cell| {
        let mut slot = cell.borrow_mut();
        if slot.as_ref().is_some_and(|h| h.window_id() == id) {
            *slot = None;
            PREVIEW_VIEW.with(|v| *v.borrow_mut() = None);
            PENDING_PREVIEW.with(|p| *p.borrow_mut() = None);
            true
        } else {
            false
        }
    })
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ZoomMode {
    Fit,
    Manual(f32),
}

pub fn clamp_preview_zoom(zoom: f32) -> f32 {
    zoom.clamp(PREVIEW_ZOOM_MIN, PREVIEW_ZOOM_MAX)
}

/// 纯函数：计算大图预览窗在目标显示器工作区内的自适应物理像素矩形。
/// - 最多占用光标所在屏工作区 ~80%；
/// - 小图默认 100% 居中不过度放大，同时保底最小宽/高以便顶栏与底部按钮布局舒展；
/// - 完整兼容多屏异 DPI 与负坐标副屏。
pub(crate) fn compute_preview_window_rect(
    work: ScreenRect,
    scale: f32,
    img_w: u32,
    img_h: u32,
) -> ScreenRect {
    let s = scale.clamp(1.0, 4.0);
    let pad = 2.0 * PREVIEW_SHADOW_INSET;
    let work_w_log = (work.width as f32 / s).max(1.0);
    let work_h_log = (work.height as f32 / s).max(1.0);

    let max_shell_w = (work_w_log * 0.80).min((work_w_log - pad).max(200.0));
    let max_shell_h = (work_h_log * 0.80).min((work_h_log - pad).max(200.0));
    let min_shell_w = PREVIEW_MIN_W.min(max_shell_w);
    let min_shell_h = PREVIEW_MIN_H.min(max_shell_h);

    let chrome_w = 2.0 * PREVIEW_CANVAS_PAD + 4.0;
    let chrome_h = PREVIEW_HEADER_H + PREVIEW_FOOTER_H + 2.0 * PREVIEW_CANVAS_PAD + 4.0;

    // 图像在逻辑像素下的 1:1 尺寸（按屏幕 DPI 换算，使小图清晰 100% 展示不过度拉伸）
    let img_log_w = (img_w.max(1) as f32) / s;
    let img_log_h = (img_h.max(1) as f32) / s;

    let max_canvas_w = (max_shell_w - chrome_w).max(120.0);
    let max_canvas_h = (max_shell_h - chrome_h).max(120.0);
    let fit = (max_canvas_w / img_log_w)
        .min(max_canvas_h / img_log_h)
        .min(1.0);
    let desired_shell_w = (img_log_w * fit + chrome_w).clamp(min_shell_w, max_shell_w);
    let desired_shell_h = (img_log_h * fit + chrome_h).clamp(min_shell_h, max_shell_h);

    let phys_w = (((desired_shell_w + pad) * s).round() as u32).min(work.width.max(1));
    let phys_h = (((desired_shell_h + pad) * s).round() as u32).min(work.height.max(1));
    let x = work
        .x
        .saturating_add(((work.width as i32 - phys_w as i32) / 2).max(0));
    let y = work
        .y
        .saturating_add(((work.height as i32 - phys_h as i32) / 2).max(0));
    ScreenRect {
        x,
        y,
        width: phys_w,
        height: phys_h,
    }
}

/// 纯函数：计算在给定画布尺寸下图片「适应」时的缩放倍率（小图不放大超过 100%，超宽/超长图也不被 25% 下限裁切）。
pub(crate) fn compute_fit_zoom(
    img_w: u32,
    img_h: u32,
    canvas_w: f32,
    canvas_h: f32,
    scale: f32,
) -> f32 {
    let s = scale.clamp(1.0, 4.0);
    let img_log_w = (img_w.max(1) as f32) / s;
    let img_log_h = (img_h.max(1) as f32) / s;
    let fit = (canvas_w.max(1.0) / img_log_w)
        .min(canvas_h.max(1.0) / img_log_h)
        .min(1.0);
    fit.clamp(0.01, 1.0)
}

/// 纯函数：计算滚轮或键盘步进缩放后的安全倍率，兼顾 `25%–400%` 手动区间与超长/超宽图的自适应下限。
pub(crate) fn step_preview_zoom(current: f32, fit_zoom: f32, delta: f32) -> f32 {
    let fit = fit_zoom.clamp(0.01, 1.0);
    if fit >= PREVIEW_ZOOM_MIN {
        clamp_preview_zoom(current + delta)
    } else {
        (current + delta).clamp(fit, PREVIEW_ZOOM_MAX)
    }
}

fn decode_png_render_image(png: &[u8]) -> Option<Arc<RenderImage>> {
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

fn decode_media_first_frame(media: crate::image_files::PreviewMedia) -> Option<Arc<RenderImage>> {
    match media {
        crate::image_files::PreviewMedia::StaticPng(png) => decode_png_render_image(&png),
        crate::image_files::PreviewMedia::AnimatedGif { frames, .. } => {
            let first = frames.into_iter().next()?;
            let bgra_img = RgbaImage::from_raw(first.width, first.height, first.bgra)?;
            Some(Arc::new(RenderImage::new(vec![Frame::new(bgra_img)])))
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub fn open_or_update(
    actions: Sender<Action>,
    events: Events,
    clip_id: ClipId,
    media: crate::image_files::PreviewMedia,
    width: u32,
    height: u32,
    title: Option<String>,
    _is_gif_file: bool,
    dark: bool,
    en: bool,
    cx: &mut App,
) {
    let req_gen = PREVIEW_GEN.with(|g| {
        let next = g.get().wrapping_add(1);
        g.set(next);
        next
    });

    // 在后台线程解码大图并转为 BGRA RenderImage，避免阻塞 GPUI 主线程。
    let bg = cx.background_executor().clone();
    cx.spawn(async move |cx| {
        let decoded = bg
            .spawn(async move { decode_media_first_frame(media) })
            .await;
        cx.update(|cx| {
            if PREVIEW_GEN.with(|g| g.get()) != req_gen {
                return;
            }
            let Some(render_image) = decoded else {
                let _ = events.send(Event::Toast {
                    message: if en {
                        "Could not decode image data".to_owned()
                    } else {
                        "无法解析图片数据".to_owned()
                    },
                    is_error: true,
                });
                return;
            };
            present_decoded_preview(
                actions,
                events,
                clip_id,
                render_image,
                width,
                height,
                title,
                dark,
                en,
                cx,
            );
        });
    })
    .detach();
}

#[allow(clippy::too_many_arguments)]
fn present_decoded_preview(
    actions: Sender<Action>,
    events: Events,
    clip_id: ClipId,
    render_image: Arc<RenderImage>,
    width: u32,
    height: u32,
    title: Option<String>,
    dark: bool,
    en: bool,
    cx: &mut App,
) {
    let (cx_pos, cy_pos) = native::cursor_physical_pos();
    let (work, dpi) = native::monitor_work_area_for_point(cx_pos, cy_pos);
    let phys_rect = compute_preview_window_rect(work, dpi, width, height);
    let scale = dpi.clamp(1.0, 4.0);

    let existing_handle = PREVIEW_HANDLE.with(|cell| *cell.borrow());
    let existing_view = PREVIEW_VIEW.with(|cell| cell.borrow().clone());
    if let (Some(handle), Some(weak)) = (existing_handle, existing_view) {
        let updated = cx
            .update_window(*handle, |_, window, cx| {
                if let Some(view) = weak.upgrade() {
                    view.update(cx, |this, cx| {
                        this.update_image(
                            clip_id,
                            render_image.clone(),
                            width,
                            height,
                            title.clone(),
                            dark,
                            en,
                            window,
                            cx,
                        );
                    });
                    native::schedule_tool_window_bounds(window, phys_rect);
                    window.activate_window();
                    true
                } else {
                    false
                }
            })
            .unwrap_or(false);
        if updated {
            return;
        }
        PREVIEW_HANDLE.with(|cell| *cell.borrow_mut() = None);
        PREVIEW_VIEW.with(|cell| *cell.borrow_mut() = None);
    }

    if PREVIEW_OPENING.with(|f| f.replace(true)) {
        PENDING_PREVIEW.with(|slot| {
            *slot.borrow_mut() = Some(PendingPreview {
                clip_id,
                render_image,
                width,
                height,
                title,
                phys_rect,
                dark,
                en,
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
    let pad = 2.0 * PREVIEW_SHADOW_INSET;

    let task = cx.open_window(
        WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            window_min_size: Some(size(px(PREVIEW_MIN_W + pad), px(PREVIEW_MIN_H + pad))),
            titlebar: None,
            kind: WindowKind::PopUp,
            is_resizable: false,
            is_minimizable: false,
            is_movable: true,
            show: false,
            focus: true,
            window_background: WindowBackgroundAppearance::Transparent,
            ..Default::default()
        },
        move |window, cx| {
            window.set_window_title(if en {
                "Orava · Image preview"
            } else {
                "Orava · 图片预览"
            });
            native::configure_tool_window(
                window,
                phys_rect,
                true,
                false,
                PREVIEW_MIN_W + pad,
                PREVIEW_MIN_H + pad,
            );
            let view = cx.new(|cx| {
                ImagePreviewWindow::new(
                    actions,
                    events,
                    clip_id,
                    render_image,
                    width,
                    height,
                    title,
                    dark,
                    en,
                    window,
                    cx,
                )
            });
            PREVIEW_VIEW.with(|slot| *slot.borrow_mut() = Some(view.downgrade()));
            cx.new(|cx| Root::new(view, window, cx).bg(transparent_black()))
        },
    );

    cx.spawn(async move |cx| {
        let opened = task.await;
        PREVIEW_OPENING.with(|f| f.set(false));
        if let Ok(handle) = opened {
            PREVIEW_HANDLE.with(|cell| *cell.borrow_mut() = Some(handle));
            let pending = PENDING_PREVIEW.with(|slot| slot.borrow_mut().take());
            let weak = PREVIEW_VIEW.with(|cell| cell.borrow().clone());
            let _ = cx.update_window(handle.into(), |_, window, cx| {
                if let Some(next) = pending
                    && let Some(view) = weak.and_then(|w| w.upgrade())
                {
                    view.update(cx, |this, cx| {
                        this.update_image(
                            next.clip_id,
                            next.render_image,
                            next.width,
                            next.height,
                            next.title,
                            next.dark,
                            next.en,
                            window,
                            cx,
                        );
                    });
                    native::schedule_tool_window_bounds(window, next.phys_rect);
                } else {
                    native::bring_to_front(window);
                }
                window.activate_window();
            });
        } else {
            PENDING_PREVIEW.with(|slot| *slot.borrow_mut() = None);
        }
    })
    .detach();
}

struct ImagePreviewWindow {
    _keys: Subscription,
    actions: Sender<Action>,
    events: Events,
    clip_id: ClipId,
    image: Option<Arc<RenderImage>>,
    img_w: u32,
    img_h: u32,
    title: Option<String>,
    zoom_mode: ZoomMode,
    brand_icon: Arc<Image>,
    dark: bool,
    en: bool,
    focus: FocusHandle,
}

impl ImagePreviewWindow {
    #[allow(clippy::too_many_arguments)]
    fn new(
        actions: Sender<Action>,
        events: Events,
        clip_id: ClipId,
        image: Arc<RenderImage>,
        img_w: u32,
        img_h: u32,
        title: Option<String>,
        dark: bool,
        en: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        sync_component_theme(dark, Some(window), cx);
        let focus = cx.focus_handle();
        focus.focus(window, cx);
        let weak = cx.weak_entity();
        let my_id = window.window_handle().window_id();
        let keys = cx.intercept_keystrokes(move |event, w, cx| {
            if w.window_handle().window_id() != my_id {
                return;
            }
            if let Some(view) = weak.upgrade() {
                view.update(cx, |this, cx| this.on_key(event, w, cx));
            }
        });

        Self {
            _keys: keys,
            actions,
            events,
            clip_id,
            image: Some(image),
            img_w,
            img_h,
            title,
            zoom_mode: ZoomMode::Fit,
            brand_icon: cards::png(cards::ICON.to_vec()),
            dark,
            en,
            focus,
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn update_image(
        &mut self,
        clip_id: ClipId,
        image: Arc<RenderImage>,
        img_w: u32,
        img_h: u32,
        title: Option<String>,
        dark: bool,
        en: bool,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(old) = self.image.take() {
            let _ = w.drop_image(old);
        }
        self.clip_id = clip_id;
        self.image = Some(image);
        self.img_w = img_w;
        self.img_h = img_h;
        self.title = title;
        self.zoom_mode = ZoomMode::Fit;
        self.dark = dark;
        self.en = en;
        sync_component_theme(dark, Some(w), cx);
        w.set_window_title(if en {
            "Orava · Image preview"
        } else {
            "Orava · 图片预览"
        });
        self.focus.focus(w, cx);
        cx.notify();
    }

    fn shell_width(w: &Window) -> f32 {
        (f32::from(w.viewport_size().width) - 2.0 * PREVIEW_SHADOW_INSET - 2.0).max(160.0)
    }

    fn canvas_size(&self, w: &Window) -> (f32, f32) {
        let vp = w.viewport_size();
        let shell_w = Self::shell_width(w);
        let shell_h = (f32::from(vp.height) - 2.0 * PREVIEW_SHADOW_INSET - 2.0).max(160.0);
        // 扣除画布内描边 2px，避免 Fit 模式下出现 2px 幽灵滚动条
        let cw = (shell_w - 2.0 * PREVIEW_CANVAS_PAD - 2.0).max(80.0);
        let ch = (shell_h - PREVIEW_HEADER_H - PREVIEW_FOOTER_H - 2.0 * PREVIEW_CANVAS_PAD - 2.0)
            .max(80.0);
        (cw, ch)
    }

    fn fit_zoom(&self, w: &Window) -> f32 {
        let (cw, ch) = self.canvas_size(w);
        compute_fit_zoom(self.img_w, self.img_h, cw, ch, w.scale_factor())
    }

    fn effective_zoom(&self, w: &Window) -> f32 {
        let fit = self.fit_zoom(w);
        match self.zoom_mode {
            ZoomMode::Fit => fit,
            ZoomMode::Manual(z) => step_preview_zoom(z, fit, 0.0),
        }
    }

    fn step_zoom(&mut self, delta: f32, w: &Window, cx: &mut Context<Self>) {
        let fit = self.fit_zoom(w);
        let cur = self.effective_zoom(w);
        self.zoom_mode = ZoomMode::Manual(step_preview_zoom(cur, fit, delta));
        cx.notify();
    }

    fn close_preview(&mut self, w: &mut Window) {
        if let Some(old) = self.image.take() {
            let _ = w.drop_image(old);
        }
        w.remove_window();
    }

    fn on_key(&mut self, event: &KeystrokeEvent, w: &mut Window, cx: &mut Context<Self>) {
        let key = event.keystroke.key.to_ascii_lowercase();
        let mods = event.keystroke.modifiers;
        let ctrl = mods.control || mods.platform;
        match key.as_str() {
            "escape" | "space" => {
                cx.stop_propagation();
                self.close_preview(w);
            }
            "0" if !ctrl => {
                cx.stop_propagation();
                self.zoom_mode = ZoomMode::Fit;
                cx.notify();
            }
            "1" if !ctrl => {
                cx.stop_propagation();
                self.zoom_mode = ZoomMode::Manual(1.0);
                cx.notify();
            }
            "+" | "=" if !ctrl => {
                cx.stop_propagation();
                self.step_zoom(PREVIEW_ZOOM_STEP, w, cx);
            }
            "-" if !ctrl => {
                cx.stop_propagation();
                self.step_zoom(-PREVIEW_ZOOM_STEP, w, cx);
            }
            "c" if ctrl => {
                cx.stop_propagation();
                let id = self.clip_id;
                let _ = self.events.send(Event::DismissPanelImmediate);
                let _ = self.actions.send(Action::CopyOnly(id));
                self.close_preview(w);
            }
            _ => {}
        }
    }
}

impl Render for ImagePreviewWindow {
    fn render(&mut self, w: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = Palette::new(self.dark);
        let en = self.en;
        let (canvas_w, canvas_h) = self.canvas_size(w);
        let zoom = self.effective_zoom(w);
        let pct = (zoom * 100.0).round() as u32;
        let is_fit = matches!(self.zoom_mode, ZoomMode::Fit);
        let is_one_to_one = matches!(self.zoom_mode, ZoomMode::Manual(z) if (z - 1.0).abs() < 0.01);

        let dims_label = format!("{} × {}", self.img_w, self.img_h);
        let heading = self
            .title
            .clone()
            .filter(|t| !t.trim().is_empty())
            .unwrap_or_else(|| dims_label.clone());
        let show_dims_badge = self.title.as_deref().is_some_and(|t| !t.trim().is_empty());

        let shell_w = Self::shell_width(w);
        let show_footer_hint = shell_w >= if en { 640.0 } else { 540.0 };
        let s = w.scale_factor().clamp(1.0, 4.0);
        let disp_w = ((self.img_w.max(1) as f32 / s) * zoom).max(1.0);
        let disp_h = ((self.img_h.max(1) as f32 / s) * zoom).max(1.0);

        // §5.2.1 嵌套圆角：父壳 R=20，1px 描边 + 12px 内边距 => d=13
        let canvas_r = nested_corner_radius(RADIUS, CARD_RADIUS, 13.0, 160.0);
        let btn_r = nested_corner_radius(RADIUS, CONTROL, 13.0, 30.0);
        let close_r = nested_corner_radius(RADIUS, CONTROL, 9.0, 26.0);

        let id = self.clip_id;
        let mode_btn = |el_id: &'static str, label: &'static str, active: bool| {
            div()
                .id(el_id)
                .h(px(24.))
                .px(px(8.))
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(6.))
                .cursor_pointer()
                .text_size(px(11.))
                .font_weight(if active {
                    FontWeight::SEMIBOLD
                } else {
                    FontWeight::MEDIUM
                })
                .bg(if active { p.nav_active } else { p.track })
                .border_1()
                .border_color(if active { p.brand } else { p.line })
                .text_color(if active { p.brand } else { p.muted })
                .hover(move |st| st.bg(p.hover).text_color(p.brand))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .child(label)
        };

        div()
            .id("preview-win-root")
            .size_full()
            .p(px(PREVIEW_SHADOW_INSET))
            .font(ui_font())
            .text_size(px(BASE))
            .text_color(p.ink)
            .track_focus(&self.focus)
            .child(
                div()
                    .size_full()
                    .flex()
                    .flex_col()
                    .overflow_hidden()
                    .rounded(px(RADIUS))
                    .bg(p.frost)
                    .border_1()
                    .border_color(p.shell_border())
                    .shadow(p.shell_shadows())
                    // 顶栏（可拖动）
                    .child(
                        div()
                            .id("preview-titlebar")
                            .flex_none()
                            .h(px(PREVIEW_HEADER_H))
                            .px(px(12.))
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(px(8.))
                            .border_b_1()
                            .border_color(p.divider)
                            .cursor_grab()
                            .on_mouse_down(MouseButton::Left, |_, w, cx| {
                                cx.stop_propagation();
                                native::start_window_drag(w);
                            })
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(8.))
                                    .min_w_0()
                                    .flex_1()
                                    .child(
                                        img(self.brand_icon.clone())
                                            .flex_none()
                                            .size(px(18.))
                                            .rounded(px(4.)),
                                    )
                                    .child(
                                        div()
                                            .min_w_0()
                                            .truncate()
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_size(px(BASE))
                                            .text_color(p.ink)
                                            .child(heading),
                                    )
                                    .when(show_dims_badge, |v| {
                                        v.child(
                                            div()
                                                .flex_none()
                                                .px(px(6.))
                                                .py(px(1.))
                                                .rounded_full()
                                                .bg(p.track)
                                                .font(code_font())
                                                .text_size(px(10.5))
                                                .text_color(p.muted)
                                                .child(dims_label),
                                        )
                                    }),
                            )
                            .child(
                                div()
                                    .flex_none()
                                    .flex()
                                    .items_center()
                                    .gap(px(6.))
                                    .child(
                                        div()
                                            .font(code_font())
                                            .text_size(px(11.))
                                            .text_color(p.muted)
                                            .child(format!("{pct}%")),
                                    )
                                    .child(
                                        mode_btn(
                                            "preview-fit-btn",
                                            if en { "Fit" } else { "适应" },
                                            is_fit,
                                        )
                                        .on_click(
                                            cx.listener(|this, _, _, cx| {
                                                this.zoom_mode = ZoomMode::Fit;
                                                cx.notify();
                                            }),
                                        ),
                                    )
                                    .child(
                                        mode_btn("preview-1to1-btn", "1:1", is_one_to_one)
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.zoom_mode = ZoomMode::Manual(1.0);
                                                cx.notify();
                                            })),
                                    )
                                    .child(
                                        div()
                                            .id("preview-close-x")
                                            .size(px(26.))
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .rounded(px(close_r))
                                            .cursor_pointer()
                                            .hover(move |st| st.bg(p.hover))
                                            .active(move |st| st.bg(p.pressed))
                                            .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                                cx.stop_propagation();
                                            })
                                            .on_click(cx.listener(|this, _, w, _| {
                                                this.close_preview(w);
                                            }))
                                            .child(
                                                svg()
                                                    .data(CANCEL01)
                                                    .size(px(14.))
                                                    .text_color(p.muted),
                                            ),
                                    ),
                            ),
                    )
                    // 居中高清图片视口（支持滚轮缩放 25%–400%）
                    .child(
                        div()
                            .id("preview-canvas-wrap")
                            .flex_1()
                            .min_h_0()
                            .w_full()
                            .p(px(PREVIEW_CANVAS_PAD))
                            .on_scroll(cx.listener(|this, e: &ScrollEvent, w, cx| {
                                let dy = f32::from(e.delta.pixel_delta(px(40.)).y);
                                if dy.abs() < 0.01 {
                                    return;
                                }
                                cx.stop_propagation();
                                let step = if dy > 0.0 {
                                    PREVIEW_ZOOM_STEP
                                } else {
                                    -PREVIEW_ZOOM_STEP
                                };
                                this.step_zoom(step, w, cx);
                            }))
                            .child(
                                div()
                                    .id("preview-canvas")
                                    .size_full()
                                    .rounded(px(canvas_r))
                                    .bg(p.paper)
                                    .border_1()
                                    .border_color(p.line)
                                    .overflow_scroll()
                                    .child(
                                        div()
                                            .min_w(px(canvas_w))
                                            .min_h(px(canvas_h))
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .when_some(self.image.clone(), |v, render_img| {
                                                v.child(
                                                    img(render_img)
                                                        .flex_none()
                                                        .w(px(disp_w))
                                                        .h(px(disp_h))
                                                        .object_fit(ObjectFit::Contain),
                                                )
                                            }),
                                    ),
                            ),
                    )
                    // 底部 3 个极简动作按钮：提取文字 (OCR)、钉到桌面、复制图片
                    .child(
                        div()
                            .flex_none()
                            .h(px(PREVIEW_FOOTER_H))
                            .px(px(12.))
                            .pb(px(12.))
                            .flex()
                            .items_center()
                            .when(show_footer_hint, |v| v.justify_between())
                            .when(!show_footer_hint, |v| v.justify_end())
                            .gap(px(8.))
                            .when(show_footer_hint, |v| {
                                v.child(
                                    div()
                                        .min_w_0()
                                        .truncate()
                                        .text_size(px(SMALL))
                                        .text_color(p.muted)
                                        .child(if en {
                                            "Scroll to zoom · Space / Esc close"
                                        } else {
                                            "滚轮缩放 · Space / Esc 关闭"
                                        }),
                                )
                            })
                            .child(
                                div()
                                    .flex_none()
                                    .flex()
                                    .items_center()
                                    .gap(px(8.))
                                    .child(
                                        div()
                                            .id("preview-ocr-btn")
                                            .flex_none()
                                            .h(px(30.))
                                            .px(px(12.))
                                            .flex()
                                            .items_center()
                                            .gap(px(6.))
                                            .rounded(px(btn_r))
                                            .bg(p.card)
                                            .border_1()
                                            .border_color(p.line)
                                            .text_size(px(12.))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(p.ink)
                                            .whitespace_nowrap()
                                            .cursor_pointer()
                                            .hover(move |st| {
                                                st.bg(p.hover)
                                                    .border_color(p.brand)
                                                    .text_color(p.brand)
                                            })
                                            .active(move |st| st.bg(p.pressed))
                                            .on_click(cx.listener(move |this, _, w, _| {
                                                let _ =
                                                    this.events.send(Event::DismissPanelImmediate);
                                                let _ = this.actions.send(Action::OcrClip {
                                                    id,
                                                    silent_copy: false,
                                                });
                                                this.close_preview(w);
                                            }))
                                            .child(
                                                svg()
                                                    .data(OCR_SCAN)
                                                    .size(px(14.))
                                                    .text_color(p.ink),
                                            )
                                            .child(if en {
                                                "Extract text (OCR)"
                                            } else {
                                                "提取文字 (OCR)"
                                            }),
                                    )
                                    .child(
                                        div()
                                            .id("preview-pin-btn")
                                            .flex_none()
                                            .h(px(30.))
                                            .px(px(12.))
                                            .flex()
                                            .items_center()
                                            .gap(px(6.))
                                            .rounded(px(btn_r))
                                            .bg(p.card)
                                            .border_1()
                                            .border_color(p.line)
                                            .text_size(px(12.))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(p.ink)
                                            .whitespace_nowrap()
                                            .cursor_pointer()
                                            .hover(move |st| {
                                                st.bg(p.hover)
                                                    .border_color(p.brand)
                                                    .text_color(p.brand)
                                            })
                                            .active(move |st| st.bg(p.pressed))
                                            .on_click(cx.listener(move |this, _, w, _| {
                                                let _ =
                                                    this.events.send(Event::DismissPanelImmediate);
                                                let _ = this.actions.send(Action::PinImageClip(id));
                                                this.close_preview(w);
                                            }))
                                            .child(svg().data(PIN).size(px(14.)).text_color(p.ink))
                                            .child(if en {
                                                "Pin to desktop"
                                            } else {
                                                "钉到桌面"
                                            }),
                                    )
                                    .child(
                                        div()
                                            .id("preview-copy-btn")
                                            .flex_none()
                                            .h(px(30.))
                                            .px(px(14.))
                                            .flex()
                                            .items_center()
                                            .gap(px(6.))
                                            .rounded(px(btn_r))
                                            .bg(p.brand)
                                            .text_size(px(12.))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(p.switch_fg)
                                            .whitespace_nowrap()
                                            .cursor_pointer()
                                            .hover(|st| st.opacity(0.92))
                                            .active(|st| st.opacity(0.84))
                                            .on_click(cx.listener(move |this, _, w, _| {
                                                let _ =
                                                    this.events.send(Event::DismissPanelImmediate);
                                                let _ = this.actions.send(Action::CopyOnly(id));
                                                this.close_preview(w);
                                            }))
                                            .child(
                                                svg()
                                                    .data(COPY01)
                                                    .size(px(14.))
                                                    .text_color(p.switch_fg),
                                            )
                                            .child(if en { "Copy image" } else { "复制图片" }),
                                    ),
                            ),
                    ),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::{
        PREVIEW_ZOOM_MAX, PREVIEW_ZOOM_MIN, clamp_preview_zoom, compute_fit_zoom,
        compute_preview_window_rect, step_preview_zoom,
    };
    use crate::theme::{CARD_RADIUS, CONTROL, Palette, RADIUS, nested_corner_radius};
    use orava_platform::screenshot::ScreenRect;

    #[test]
    fn preview_window_adapts_to_cursor_monitor_and_never_upscales_small_images() {
        let primary = ScreenRect {
            x: 0,
            y: 0,
            width: 1920,
            height: 1040,
        };
        // 超大图被约束在工作区 ~80% 以内并安全居中
        let big = compute_preview_window_rect(primary, 1.0, 3840, 2160);
        assert!(big.width <= (1920.0 * 0.80 + 30.0) as u32);
        assert!(big.height <= (1040.0 * 0.80 + 30.0) as u32);
        assert!(big.x >= primary.x && big.y >= primary.y);

        // 小图 fit_zoom 封顶 1.0（不过度放大）
        let fit_small = compute_fit_zoom(240, 160, 600.0, 400.0, 1.0);
        assert!((fit_small - 1.0).abs() < 1e-4);
        let fit_large = compute_fit_zoom(1920, 1080, 960.0, 540.0, 1.0);
        assert!((fit_large - 0.5).abs() < 1e-4);

        // 左侧负坐标副屏与 HiDPI
        let left = ScreenRect {
            x: -2560,
            y: -40,
            width: 2560,
            height: 1400,
        };
        let r_left = compute_preview_window_rect(left, 1.5, 1600, 900);
        assert!(r_left.x >= left.x);
        assert!(r_left.y >= left.y);
        assert!(r_left.x + r_left.width as i32 <= left.x + left.width as i32);
        assert!(r_left.y + r_left.height as i32 <= left.y + left.height as i32);

        // 缩放范围严格限定 25%–400%
        assert_eq!(clamp_preview_zoom(0.05), PREVIEW_ZOOM_MIN);
        assert_eq!(clamp_preview_zoom(9.0), PREVIEW_ZOOM_MAX);
        assert_eq!(clamp_preview_zoom(1.5), 1.5);

        // 暖灰与嵌套圆角守卫
        let dark = Palette::new(true);
        assert!(dark.paper.r >= dark.paper.b);
        assert!(dark.frost.r >= dark.frost.b);
        assert!((nested_corner_radius(RADIUS, CARD_RADIUS, 13.0, 160.0) - 10.0).abs() < 0.01);
        assert!((nested_corner_radius(RADIUS, CONTROL, 13.0, 30.0) - 10.0).abs() < 0.01);
    }

    #[test]
    fn preview_window_handles_extreme_dimensions_without_overflow_or_fit_clipping() {
        let primary = ScreenRect {
            x: 0,
            y: 0,
            width: 1920,
            height: 1040,
        };
        let laptop = ScreenRect {
            x: 0,
            y: 0,
            width: 1366,
            height: 728,
        };

        // 超小图 16x16：不除零、不放大超过 100%，窗口保留最小安全宽高
        let tiny = compute_preview_window_rect(primary, 2.0, 16, 16);
        assert!(tiny.width > 0 && tiny.height > 0);
        assert!(tiny.width <= primary.width && tiny.height <= primary.height);
        assert!((compute_fit_zoom(16, 16, 500.0, 300.0, 2.0) - 1.0).abs() < 1e-4);

        // 极端尺寸 0x0 兜底也不除零
        let zero = compute_preview_window_rect(primary, 1.0, 0, 0);
        assert!(zero.width > 0 && zero.height > 0);
        assert!((compute_fit_zoom(0, 0, 500.0, 300.0, 1.0) - 1.0).abs() < 1e-4);

        // 超宽条图 3840x120 与超长条图 120x3000：Fit 模式下绝不被 25% 下限强行放大裁切
        let wide = compute_preview_window_rect(primary, 1.0, 3840, 120);
        assert!(wide.width <= primary.width && wide.height <= primary.height);
        let tall = compute_preview_window_rect(primary, 1.0, 120, 3000);
        assert!(tall.width <= primary.width && tall.height <= primary.height);

        let tall_fit = compute_fit_zoom(120, 3000, 500.0, 700.0, 1.0);
        assert!(
            tall_fit < PREVIEW_ZOOM_MIN && (tall_fit * 3000.0) <= 700.5,
            "tall strip fit zoom must fit within canvas height, got {tall_fit}"
        );
        // 在 Fit < 25% 时向下滚轮缩小时不会反向跳升到 25%
        assert!(step_preview_zoom(tall_fit, tall_fit, -0.12) <= tall_fit + 1e-4);
        assert!(step_preview_zoom(tall_fit, tall_fit, 0.12) > tall_fit);

        // 4K 大图在 768p 小屏上 Fit 也能完整落入画布
        let four_k_laptop = compute_preview_window_rect(laptop, 1.0, 3840, 2160);
        assert!(four_k_laptop.width <= laptop.width && four_k_laptop.height <= laptop.height);
        let four_k_fit = compute_fit_zoom(3840, 2160, 1000.0, 480.0, 1.0);
        assert!((four_k_fit * 2160.0) <= 480.5);
    }
}
