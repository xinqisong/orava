//! 1:1 复刻桌面钉图窗口（Screenshot Pin）：
//! - 对照 `ScreenshotPin.tsx`、`screenshotPin.css`、`pinControls.ts` 与 `app/src-tauri/src/screenshot/pin.rs`
//! - 最多同时 3 个独立置顶无边框钉图窗口，总图片载荷预算上限 64 MiB
//! - 左键按住自由拖动、滚轮锚点缩放（25% – 400% + 短暂角标）、Alt+滚轮/右键菜单调透明度（20% – 100%）
//! - 悬停底部毛玻璃操作栏与右键菜单支持复制、另存为 PNG、重置 100%、调透明度、关闭；双击或 Esc 立即销毁释放位图

use crate::{
    cards::Action,
    icons::*,
    native,
    theme::{
        BASE, CONTROL, PIN_RADIUS, PIN_SHADOW_INSET, Palette, SMALL, code_font,
        nested_corner_radius, ui_font,
    },
};
use gpui::{prelude::*, *};
use gpui_component::Root;
use image::{Frame, RgbaImage};
use orava_platform::screenshot::ScreenRect;
use std::{
    cell::RefCell,
    collections::HashMap,
    sync::{Arc, mpsc::Sender},
    time::Duration,
};

pub const MAX_PINS: usize = 3;
pub const MAX_PIN_BYTES: usize = 64 * 1024 * 1024;
pub const PIN_ZOOM_MIN: f64 = 0.25;
pub const PIN_ZOOM_MAX: f64 = 4.0;
pub const PIN_ZOOM_STEP: f64 = 0.10;
pub const PIN_OPACITY_MIN: f32 = 0.20;
pub const PIN_OPACITY_MAX: f32 = 1.00;
pub const PIN_OPACITY_STEP: f32 = 0.10;
pub const PIN_MAX_EDGE: u32 = 4096;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PinLimitError {
    TooManyPins,
    MemoryBudgetExceeded,
    InvalidImage,
}

impl PinLimitError {
    pub const fn message(self, en: bool) -> &'static str {
        match (self, en) {
            (Self::TooManyPins, false) => "最多同时钉住 3 张截图，请先关闭一张。",
            (Self::TooManyPins, true) => "Up to 3 pinned screenshots allowed. Close one first.",
            (Self::MemoryBudgetExceeded, false) => {
                "钉图总图片载荷已达 64 MiB 上限，请先关闭其他钉图。"
            }
            (Self::MemoryBudgetExceeded, true) => {
                "Pinned images reached the 64 MiB memory budget. Close an existing pin."
            }
            (Self::InvalidImage, false) => "无法解码钉图 PNG 数据。",
            (Self::InvalidImage, true) => "Could not decode pinned PNG image.",
        }
    }
}

/// 钉图会话资源账本：严格保护窗口数上限（≤ 3）与总载荷预算（≤ 64 MiB）。
#[derive(Default, Debug)]
pub struct PinRegistry {
    entries: HashMap<u64, (Option<WindowId>, usize)>,
    next_id: u64,
}

impl PinRegistry {
    pub fn count(&self) -> usize {
        self.entries.len()
    }

    pub fn total_bytes(&self) -> usize {
        self.entries.values().map(|(_, bytes)| *bytes).sum()
    }

    pub fn can_accept(&self, bytes: usize) -> Result<(), PinLimitError> {
        if self.entries.len() >= MAX_PINS {
            return Err(PinLimitError::TooManyPins);
        }
        if bytes == 0 || self.total_bytes().saturating_add(bytes) > MAX_PIN_BYTES {
            return Err(PinLimitError::MemoryBudgetExceeded);
        }
        Ok(())
    }

    pub fn reserve(&mut self, bytes: usize) -> Result<u64, PinLimitError> {
        self.can_accept(bytes)?;
        self.next_id = self.next_id.wrapping_add(1).max(1);
        let id = self.next_id;
        self.entries.insert(id, (None, bytes));
        Ok(id)
    }

    pub fn attach_window(&mut self, pin_id: u64, win_id: WindowId) {
        if let Some(entry) = self.entries.get_mut(&pin_id) {
            entry.0 = Some(win_id);
        }
    }

    pub fn release_by_id(&mut self, pin_id: u64) -> bool {
        self.entries.remove(&pin_id).is_some()
    }

    pub fn release_by_window(&mut self, win_id: WindowId) -> bool {
        let found = self
            .entries
            .iter()
            .find_map(|(&pid, &(wid, _))| (wid == Some(win_id)).then_some(pid));
        if let Some(pid) = found {
            self.entries.remove(&pid);
            true
        } else {
            false
        }
    }
}

thread_local! {
    static PIN_REGISTRY: RefCell<PinRegistry> = RefCell::new(PinRegistry::default());
}

/// 钉图右键菜单估算总高度：
/// 边框 2px + 上下 padding 12px + 5 个 28px 动作项（复制/提字/另存/重置/关闭）
/// + 2 条 5px 分割线 + 28px 透明度行 + 7 个 2px 间距 = 206px，取 208px 留 2px 安全余量。
const fn pin_context_menu_height() -> f32 {
    2.0 + 12.0 + 5.0 * 28.0 + 2.0 * 5.0 + 28.0 + 7.0 * 2.0 + 2.0
}

pub fn can_accept_new_pin() -> bool {
    PIN_REGISTRY.with(|r| r.borrow().count() < MAX_PINS)
}

pub fn clear_if_pin_window(id: WindowId) -> bool {
    PIN_REGISTRY.with(|r| r.borrow_mut().release_by_window(id))
}

/// 钉图缩放与边界几何计算（纯函数，含外圈透明阴影物理边距，不依赖原生窗口，便于单元测试全覆盖）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PinWorkArea {
    pub rect: ScreenRect,
    pub minimum: u32,
    pub inset_px: u32,
}

impl PinWorkArea {
    pub fn from_scale(rect: ScreenRect, scale_factor: f32) -> Self {
        let minimum = (46.0 * f64::from(scale_factor)).ceil().clamp(46.0, 368.0) as u32;
        let inset_px = (f64::from(PIN_SHADOW_INSET) * f64::from(scale_factor))
            .round()
            .max(0.0) as u32;
        Self {
            rect,
            minimum,
            inset_px,
        }
    }

    pub fn clamp_scale(scale: f64) -> f64 {
        scale.clamp(PIN_ZOOM_MIN, PIN_ZOOM_MAX)
    }

    pub fn clamp_opacity(opacity: f32) -> f32 {
        (opacity * 100.0)
            .round()
            .clamp(PIN_OPACITY_MIN * 100.0, PIN_OPACITY_MAX * 100.0)
            / 100.0
    }

    /// 计算目标缩放倍率对应的内层图片物理像素尺寸（扣除双侧阴影边距并在工作区内等比夹紧）。
    pub fn content_size_for_scale(self, src_w: u32, src_h: u32, scale: f64) -> (u32, u32) {
        let pad = self.inset_px.saturating_mul(2);
        let avail_w = self.rect.width.saturating_sub(pad).max(1);
        let avail_h = self.rect.height.saturating_sub(pad).max(1);
        let max_w = avail_w.min(PIN_MAX_EDGE);
        let max_h = avail_h.min(PIN_MAX_EDGE);
        let clamped = Self::clamp_scale(scale);
        let fit = clamped
            .min(f64::from(max_w) / f64::from(src_w.max(1)))
            .min(f64::from(max_h) / f64::from(src_h.max(1)))
            .max(0.0);
        let side = |length: u32, edge: u32| -> u32 {
            ((f64::from(length) * fit).round() as u32)
                .max(self.minimum.min(edge))
                .min(edge)
        };
        (side(src_w, avail_w), side(src_h, avail_h))
    }

    /// 返回包含双侧透明阴影边距的钉图窗口总物理像素尺寸。
    pub fn size_for_scale(self, src_w: u32, src_h: u32, scale: f64) -> (u32, u32) {
        let pad = self.inset_px.saturating_mul(2);
        let (img_w, img_h) = self.content_size_for_scale(src_w, src_h, scale);
        (
            img_w.saturating_add(pad).min(self.rect.width),
            img_h.saturating_add(pad).min(self.rect.height),
        )
    }

    /// 根据当前窗口总物理矩形反推内层图片实际缩放倍率（先扣除双侧阴影边距）。
    pub fn scale_for_frame(self, src_w: u32, src_h: u32, frame: ScreenRect) -> f64 {
        let pad = self.inset_px.saturating_mul(2);
        let img_w = frame.width.saturating_sub(pad).max(1);
        let img_h = frame.height.saturating_sub(pad).max(1);
        (f64::from(img_w) / f64::from(src_w.max(1))).min(f64::from(img_h) / f64::from(src_h.max(1)))
    }

    pub fn initial_frame(self, source: ScreenRect) -> ScreenRect {
        let initial_scale = (960.0 / f64::from(source.width.max(1)))
            .min(640.0 / f64::from(source.height.max(1)))
            .min(1.0);
        let (w, h) = self.size_for_scale(source.width, source.height, initial_scale);
        let inset = i32::try_from(self.inset_px).unwrap_or(0);
        self.inside(ScreenRect {
            x: source.x.saturating_add(48).saturating_sub(inset),
            y: source.y.saturating_add(48).saturating_sub(inset),
            width: w,
            height: h,
        })
    }

    pub fn zoomed(
        self,
        src_w: u32,
        src_h: u32,
        current: ScreenRect,
        target_scale: f64,
        anchor: (f64, f64),
    ) -> ScreenRect {
        let pad = self.inset_px.saturating_mul(2);
        let (width, height) = self.size_for_scale(src_w, src_h, target_scale);
        let cur_img_w = current.width.saturating_sub(pad);
        let cur_img_h = current.height.saturating_sub(pad);
        let new_img_w = width.saturating_sub(pad);
        let new_img_h = height.saturating_sub(pad);
        let ax = anchor.0.clamp(0.0, 1.0);
        let ay = anchor.1.clamp(0.0, 1.0);
        let dx = ((f64::from(cur_img_w) - f64::from(new_img_w)) * ax).round() as i32;
        let dy = ((f64::from(cur_img_h) - f64::from(new_img_h)) * ay).round() as i32;
        self.inside(ScreenRect {
            x: current.x.saturating_add(dx),
            y: current.y.saturating_add(dy),
            width,
            height,
        })
    }

    pub fn nudged(self, current: ScreenRect, dx: i32, dy: i32) -> ScreenRect {
        self.inside(ScreenRect {
            x: current.x.saturating_add(dx),
            y: current.y.saturating_add(dy),
            ..current
        })
    }

    pub fn inside(self, rect: ScreenRect) -> ScreenRect {
        let clamp_axis = |pos: i32, low: i32, avail: u32, size: u32| -> i32 {
            let high = low.saturating_add_unsigned(avail.saturating_sub(size));
            pos.clamp(low, high)
        };
        ScreenRect {
            x: clamp_axis(rect.x, self.rect.x, self.rect.width, rect.width),
            y: clamp_axis(rect.y, self.rect.y, self.rect.height, rect.height),
            ..rect
        }
    }
}

fn decode_png_to_render_image(png: &[u8]) -> Result<(u32, u32, Arc<RenderImage>), PinLimitError> {
    let img = image::load_from_memory_with_format(png, image::ImageFormat::Png)
        .map_err(|_| PinLimitError::InvalidImage)?
        .into_rgba8();
    let (w, h) = (img.width(), img.height());
    let mut bgra = img.into_raw();
    for px in bgra.as_chunks_mut::<4>().0 {
        px.swap(0, 2);
    }
    let bgra_img = RgbaImage::from_raw(w, h, bgra).ok_or(PinLimitError::InvalidImage)?;
    Ok((w, h, Arc::new(RenderImage::new(vec![Frame::new(bgra_img)]))))
}

pub struct PreparedPin {
    bytes: Arc<[u8]>,
    image: Arc<RenderImage>,
    width: u32,
    height: u32,
    cost: usize,
}

pub fn prepare_pin(bytes: Vec<u8>) -> Result<PreparedPin, PinLimitError> {
    let (width, height, image) = decode_png_to_render_image(&bytes)?;
    let cost = pin_cost(width, height, bytes.len())?;
    Ok(PreparedPin {
        bytes: Arc::from(bytes),
        image,
        width,
        height,
        cost,
    })
}

fn pin_cost(width: u32, height: u32, encoded: usize) -> Result<usize, PinLimitError> {
    (width as usize)
        .checked_mul(height as usize)
        .and_then(|p| p.checked_mul(4))
        .and_then(|p| p.checked_add(encoded))
        .filter(|&n| n <= MAX_PIN_BYTES)
        .ok_or(PinLimitError::MemoryBudgetExceeded)
}

/// 打开一个新的置顶桌面钉图窗口（受 3 窗与 64 MiB 载荷预算保护）。
pub fn open_pin(
    actions: Sender<Action>,
    source_rect: ScreenRect,
    pin: PreparedPin,
    dark: bool,
    en: bool,
    cx: &mut App,
) -> Result<Task<bool>, PinLimitError> {
    let PreparedPin {
        bytes: png_arc,
        image: render_image,
        width: src_w,
        height: src_h,
        cost,
    } = pin;
    let pin_id = PIN_REGISTRY.with(|r| r.borrow_mut().reserve(cost))?;

    let (work_rect, dpi_scale) = native::monitor_work_area_for_point(
        source_rect.x.saturating_add(48),
        source_rect.y.saturating_add(48),
    );
    let area = PinWorkArea::from_scale(work_rect, dpi_scale);
    let initial_rect = area.initial_frame(ScreenRect {
        width: src_w,
        height: src_h,
        ..source_rect
    });

    let bounds = Bounds::new(
        point(
            px(initial_rect.x as f32 / dpi_scale),
            px(initial_rect.y as f32 / dpi_scale),
        ),
        size(
            px(initial_rect.width as f32 / dpi_scale),
            px(initial_rect.height as f32 / dpi_scale),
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
            focus: true,
            window_background: WindowBackgroundAppearance::Transparent,
            ..Default::default()
        },
        move |window, cx| {
            PIN_REGISTRY.with(|r| {
                r.borrow_mut()
                    .attach_window(pin_id, window.window_handle().window_id())
            });
            window.set_window_title(if en {
                "Orava · Pinned image"
            } else {
                "Orava · 桌面钉图"
            });
            native::configure_pin_window(window, initial_rect, 1.0);
            let view = cx.new(|cx| {
                ScreenshotPinView::new(
                    actions,
                    src_w,
                    src_h,
                    initial_rect,
                    area,
                    png_arc,
                    render_image,
                    dark,
                    en,
                    window,
                    cx,
                )
            });
            cx.new(|cx| Root::new(view, window, cx).bg(transparent_black()))
        },
    );

    Ok(cx.spawn(async move |_| {
        if task.await.is_err() {
            PIN_REGISTRY.with(|r| r.borrow_mut().release_by_id(pin_id));
            return false;
        }
        true
    }))
}

struct DragOrigin {
    cursor_start: (i32, i32),
    win_start: ScreenRect,
}

struct ScreenshotPinView {
    _keys: Subscription,
    actions: Sender<Action>,
    src_w: u32,
    src_h: u32,
    frame_rect: ScreenRect,
    area: PinWorkArea,
    png_bytes: Option<Arc<[u8]>>,
    image: Option<Arc<RenderImage>>,
    opacity: f32,
    dark: bool,
    en: bool,
    hovered: bool,
    drag: Option<DragOrigin>,
    context_menu: Option<Point<Pixels>>,
    hud_badge: Option<(u64, SharedString)>,
    hud_seq: u64,
    focus: FocusHandle,
}

impl ScreenshotPinView {
    #[allow(clippy::too_many_arguments)]
    fn new(
        actions: Sender<Action>,
        src_w: u32,
        src_h: u32,
        initial_rect: ScreenRect,
        area: PinWorkArea,
        png_bytes: Arc<[u8]>,
        image: Arc<RenderImage>,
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
            if let Some(pin) = weak.upgrade() {
                pin.update(cx, |this, cx| this.on_key(event, w, cx));
            }
        });

        Self {
            _keys: keys,
            actions,
            src_w,
            src_h,
            frame_rect: initial_rect,
            area,
            png_bytes: Some(png_bytes),
            image: Some(image),
            opacity: 1.0,
            dark,
            en,
            hovered: false,
            drag: None,
            context_menu: None,
            hud_badge: None,
            hud_seq: 0,
            focus,
        }
    }

    fn current_scale(&self) -> f64 {
        self.area
            .scale_for_frame(self.src_w, self.src_h, self.frame_rect)
    }

    fn zoom_percent(&self) -> u32 {
        (self.current_scale() * 100.0).round().max(1.0) as u32
    }

    fn flash_hud(&mut self, text: impl Into<SharedString>, w: &mut Window, cx: &mut Context<Self>) {
        self.hud_seq = self.hud_seq.wrapping_add(1);
        let seq = self.hud_seq;
        self.hud_badge = Some((seq, text.into()));
        cx.notify();
        cx.spawn_in(w, async move |weak, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(1200))
                .await;
            let _ = weak.update_in(cx, |this, _, cx| {
                if this.hud_badge.as_ref().is_some_and(|(s, _)| *s == seq) {
                    this.hud_badge = None;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn work_area(&self) -> PinWorkArea {
        let cx = self
            .frame_rect
            .x
            .saturating_add((self.frame_rect.width / 2) as i32);
        let cy = self
            .frame_rect
            .y
            .saturating_add((self.frame_rect.height / 2) as i32);
        let (work, scale) = native::monitor_work_area_for_point(cx, cy);
        PinWorkArea::from_scale(work, scale)
    }

    fn apply_zoom(
        &mut self,
        target_scale: f64,
        anchor: (f64, f64),
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // 仅在没有待执行的异步 PIN_FIT 时回读原生窗口物理矩形，避免连续滚轮吞掉尚未生效的缩放。
        if !native::has_pending_pin_bounds(w)
            && let Some(actual) = native::window_physical_rect(w)
        {
            self.frame_rect = actual;
        }
        let area = self.work_area();
        self.area = area;
        let next = area.zoomed(
            self.src_w,
            self.src_h,
            self.frame_rect,
            target_scale,
            anchor,
        );
        self.frame_rect = next;
        native::schedule_pin_bounds(w, next);
        let pct = self.zoom_percent();
        self.flash_hud(format!("{pct}%"), w, cx);
    }

    fn apply_opacity(&mut self, next_opacity: f32, w: &mut Window, cx: &mut Context<Self>) {
        let clamped = PinWorkArea::clamp_opacity(next_opacity);
        self.opacity = clamped;
        native::set_window_opacity(w, clamped);
        let pct = (clamped * 100.0).round() as u32;
        let label = if self.en {
            format!("Opacity {pct}%")
        } else {
            format!("透明度 {pct}%")
        };
        self.flash_hud(label, w, cx);
    }

    fn nudge(&mut self, dx: i32, dy: i32, w: &mut Window, cx: &mut Context<Self>) {
        if !native::has_pending_pin_bounds(w)
            && let Some(actual) = native::window_physical_rect(w)
        {
            self.frame_rect = actual;
        }
        let next = self.work_area().nudged(self.frame_rect, dx, dy);
        self.frame_rect = next;
        native::move_pin_pos(w, next.x, next.y);
        cx.notify();
    }

    fn copy_to_clipboard(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let Some(ref bytes) = self.png_bytes else {
            return;
        };
        let owner_hwnd = native::panel_hwnd();
        let (done, rx) = tokio::sync::oneshot::channel();
        let _ = self.actions.send(Action::CopyRawPng {
            png: bytes.clone(),
            owner_hwnd,
            done,
        });
        self.context_menu = None;
        cx.notify();
        cx.spawn_in(w, async move |weak, cx| {
            let ok = rx.await == Ok(true);
            let _ = weak.update_in(cx, |this, w, cx| {
                let text = match (ok, this.en) {
                    (true, true) => "Copied",
                    (true, false) => "已复制图片",
                    (false, true) => "Copy failed",
                    (false, false) => "复制失败",
                };
                this.flash_hud(text, w, cx);
            });
        })
        .detach();
    }

    fn extract_text_ocr(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let Some(ref bytes) = self.png_bytes else {
            return;
        };
        let png = Arc::clone(bytes);
        let actions = self.actions.clone();
        self.context_menu = None;
        cx.notify();
        cx.spawn_in(w, async move |weak, cx| {
            let decoded = cx
                .background_executor()
                .spawn(async move {
                    image::load_from_memory_with_format(&png, image::ImageFormat::Png)
                        .ok()
                        .map(|img| {
                            let rgba = img.into_rgba8();
                            (rgba.width(), rgba.height(), rgba.into_raw())
                        })
                })
                .await;
            if let Some((width, height, rgba)) = decoded {
                let _ = actions.send(Action::OcrRgba {
                    width,
                    height,
                    rgba,
                    silent_copy: false,
                });
            } else {
                let _ = weak.update_in(cx, |this, w, cx| {
                    this.flash_hud(
                        if this.en {
                            "Text recognition failed"
                        } else {
                            "文字识别失败"
                        },
                        w,
                        cx,
                    );
                });
            }
        })
        .detach();
    }

    fn save_as_png(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let Some(ref bytes) = self.png_bytes else {
            return;
        };
        let png = Arc::clone(bytes);
        let owner_hwnd = native::hwnd_of(w);
        let en = self.en;
        self.context_menu = None;
        cx.notify();
        cx.spawn_in(w, async move |weak, cx| {
            let default_name = format!(
                "Orava-pin-{}.png",
                chrono::Local::now().format("%Y%m%d-%H%M%S")
            );
            let res = cx
                .background_executor()
                .spawn(async move {
                    if let Some(path) = native::pick_png_save_path(owner_hwnd, &default_name) {
                        std::fs::write(&path, &png).map(|()| true)
                    } else {
                        Ok(false)
                    }
                })
                .await;
            if res.is_err() {
                let _ = weak.update_in(cx, |this, w, cx| {
                    this.flash_hud(if en { "Save failed" } else { "保存失败" }, w, cx)
                });
            } else if let Ok(true) = res {
                let _ = weak.update_in(cx, |this, w, cx| {
                    this.flash_hud(if en { "Saved PNG" } else { "已保存 PNG" }, w, cx);
                });
            }
        })
        .detach();
    }

    fn close_pin(&mut self, w: &mut Window, _cx: &mut Context<Self>) {
        // 系统关窗与主动关闭统一由 on_window_closed 归还额度。
        self.png_bytes = None;
        self.image = None;
        self.drag = None;
        self.context_menu = None;

        w.remove_window();
    }

    fn on_key(&mut self, event: &KeystrokeEvent, w: &mut Window, cx: &mut Context<Self>) {
        let key = event.keystroke.key.to_ascii_lowercase();
        let mods = event.keystroke.modifiers;
        let ctrl = mods.control || mods.platform;
        match key.as_str() {
            "escape" => {
                cx.stop_propagation();
                if self.context_menu.is_some() {
                    self.context_menu = None;
                    cx.notify();
                } else {
                    self.close_pin(w, cx);
                }
            }
            "c" if ctrl => {
                cx.stop_propagation();
                self.copy_to_clipboard(w, cx);
            }
            "s" if ctrl => {
                cx.stop_propagation();
                self.save_as_png(w, cx);
            }
            "0" if !ctrl => {
                cx.stop_propagation();
                self.apply_zoom(1.0, (0.5, 0.5), w, cx);
            }
            "+" | "=" if !ctrl => {
                cx.stop_propagation();
                let step = if mods.alt { 0.01 } else { PIN_ZOOM_STEP };
                self.apply_zoom(self.current_scale() + step, (0.5, 0.5), w, cx);
            }
            "-" if !ctrl => {
                cx.stop_propagation();
                let step = if mods.alt { 0.01 } else { PIN_ZOOM_STEP };
                self.apply_zoom(self.current_scale() - step, (0.5, 0.5), w, cx);
            }
            "left" => {
                cx.stop_propagation();
                self.nudge(-1, 0, w, cx);
            }
            "right" => {
                cx.stop_propagation();
                self.nudge(1, 0, w, cx);
            }
            "up" => {
                cx.stop_propagation();
                self.nudge(0, -1, w, cx);
            }
            "down" => {
                cx.stop_propagation();
                self.nudge(0, 1, w, cx);
            }
            _ => {}
        }
    }
}

impl Render for ScreenshotPinView {
    fn render(&mut self, w: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = Palette::new(self.dark);
        let en = self.en;
        let vp = w.viewport_size();
        let vp_w = f32::from(vp.width).max(1.0);
        let vp_h = f32::from(vp.height).max(1.0);
        let frame_w = (vp_w - 2.0 * PIN_SHADOW_INSET).max(1.0);
        let frame_h = (vp_h - 2.0 * PIN_SHADOW_INSET).max(1.0);
        let pct = self.zoom_percent();

        let dock_bar = div()
            .id("pin-dock")
            .absolute()
            .bottom(px(8.))
            .left(px(((frame_w - 252.0) * 0.5).max(4.0)))
            .flex()
            .items_center()
            .gap(px(2.))
            .p(px(4.))
            .rounded(px(10.))
            .bg(p.card)
            .border_1()
            .border_color(p.line)
            .shadow(vec![p.popover_shadow()])
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
            .when(frame_w >= 195.0, |v| {
                v.child(
                    div()
                        .id("pin-zoom-out")
                        .size(px(26.))
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded(px(6.))
                        .cursor_pointer()
                        .hover(move |s| s.bg(p.hover))
                        .child(svg().data(MINUSSIGN).size(px(15.)).text_color(p.ink))
                        .on_click(cx.listener(|this, _, w, cx| {
                            this.apply_zoom(
                                this.current_scale() - PIN_ZOOM_STEP,
                                (0.5, 0.5),
                                w,
                                cx,
                            );
                        })),
                )
            })
            .when(frame_w >= 116.0, |v| {
                v.child(
                    div()
                        .id("pin-zoom-reset")
                        .h(px(26.))
                        .px(px(6.))
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded(px(6.))
                        .font(code_font())
                        .text_size(px(12.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(p.brand)
                        .cursor_pointer()
                        .hover(move |s| s.bg(p.hover))
                        .child(format!("{pct}%"))
                        .on_click(cx.listener(|this, _, w, cx| {
                            this.apply_zoom(1.0, (0.5, 0.5), w, cx);
                        })),
                )
            })
            .when(frame_w >= 195.0, |v| {
                v.child(
                    div()
                        .id("pin-zoom-in")
                        .size(px(26.))
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded(px(6.))
                        .cursor_pointer()
                        .hover(move |s| s.bg(p.hover))
                        .child(svg().data(PLUS_SIGN).size(px(15.)).text_color(p.ink))
                        .on_click(cx.listener(|this, _, w, cx| {
                            this.apply_zoom(
                                this.current_scale() + PIN_ZOOM_STEP,
                                (0.5, 0.5),
                                w,
                                cx,
                            );
                        })),
                )
                .child(div().w(px(1.)).h(px(14.)).mx(px(2.)).bg(p.line))
                .child(
                    div()
                        .id("pin-copy")
                        .size(px(26.))
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded(px(6.))
                        .cursor_pointer()
                        .hover(move |s| s.bg(p.hover))
                        .child(svg().data(COPY01).size(px(15.)).text_color(p.ink))
                        .on_click(cx.listener(|this, _, w, cx| this.copy_to_clipboard(w, cx))),
                )
                .child(
                    div()
                        .id("pin-save")
                        .size(px(26.))
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded(px(6.))
                        .cursor_pointer()
                        .hover(move |s| s.bg(p.hover))
                        .child(svg().data(DOWNLOAD01).size(px(15.)).text_color(p.ink))
                        .on_click(cx.listener(|this, _, w, cx| this.save_as_png(w, cx))),
                )
            })
            .child(div().w(px(1.)).h(px(14.)).mx(px(2.)).bg(p.line))
            .child(
                div()
                    .id("pin-close")
                    .size(px(26.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(px(6.))
                    .cursor_pointer()
                    .hover(move |s| s.bg(p.nav_active).text_color(p.danger))
                    .child(svg().data(CANCEL01).size(px(15.)).text_color(p.ink))
                    .on_click(cx.listener(|this, _, w, cx| this.close_pin(w, cx))),
            );

        let context_menu_el = self.context_menu.map(|pos| {
            let menu_w = 164.0f32;
            let menu_h = pin_context_menu_height();
            let max_menu_h = (frame_h - 12.0).max(40.0);
            let effective_h = menu_h.min(max_menu_h);
            let mx =
                (f32::from(pos.x) - PIN_SHADOW_INSET).clamp(6.0, (frame_w - menu_w - 6.0).max(6.0));
            let my = (f32::from(pos.y) - PIN_SHADOW_INSET)
                .clamp(6.0, (frame_h - effective_h - 6.0).max(6.0));
            // §5.2.1：钉图右键菜单父圆角 R=10、s=1、p=6 => d=7，仅首项上两角与末项下两角匹配内圆角
            let item_b = 6.0f32;
            let end_r = nested_corner_radius(10.0, item_b, 7.0, 28.0);
            let menu_item = |id: &'static str,
                             label: &'static str,
                             danger: bool,
                             is_first: bool,
                             is_last: bool| {
                let top_r = if is_first { end_r } else { item_b };
                let bot_r = if is_last { end_r } else { item_b };
                div()
                    .id(id)
                    .h(px(28.))
                    .px(px(10.))
                    .flex()
                    .items_center()
                    .rounded_tl(px(top_r))
                    .rounded_tr(px(top_r))
                    .rounded_bl(px(bot_r))
                    .rounded_br(px(bot_r))
                    .text_size(px(12.))
                    .text_color(if danger { p.danger } else { p.ink })
                    .cursor_pointer()
                    .hover(move |s| {
                        s.bg(p.hover)
                            .text_color(if danger { p.danger } else { p.brand })
                    })
                    .child(label)
            };

            let opacities = [(1.0f32, "100%"), (0.8, "80%"), (0.6, "60%"), (0.4, "40%")];
            div()
                .id("pin-ctx-menu")
                .absolute()
                .left(px(mx))
                .top(px(my))
                .w(px(menu_w))
                .max_h(px(max_menu_h))
                .overflow_y_scroll()
                .p(px(6.))
                .flex()
                .flex_col()
                .gap(px(2.))
                .rounded(px(10.))
                .bg(p.card)
                .border_1()
                .border_color(p.line)
                .shadow(vec![p.popover_shadow()])
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
                .child(
                    menu_item(
                        "pin-ctx-copy",
                        if en { "Copy image" } else { "复制图片" },
                        false,
                        true,
                        false,
                    )
                    .on_click(cx.listener(|this, _, w, cx| this.copy_to_clipboard(w, cx))),
                )
                .child(
                    menu_item(
                        "pin-ctx-ocr",
                        if en { "Extract text" } else { "提取文字" },
                        false,
                        false,
                        false,
                    )
                    .on_click(cx.listener(|this, _, w, cx| this.extract_text_ocr(w, cx))),
                )
                .child(
                    menu_item(
                        "pin-ctx-save",
                        if en {
                            "Save as PNG…"
                        } else {
                            "另存为 PNG…"
                        },
                        false,
                        false,
                        false,
                    )
                    .on_click(cx.listener(|this, _, w, cx| this.save_as_png(w, cx))),
                )
                .child(
                    menu_item(
                        "pin-ctx-reset",
                        if en {
                            "Reset 100%"
                        } else {
                            "重置 100% 尺寸"
                        },
                        false,
                        false,
                        false,
                    )
                    .on_click(cx.listener(|this, _, w, cx| {
                        this.context_menu = None;
                        this.apply_zoom(1.0, (0.5, 0.5), w, cx);
                    })),
                )
                .child(div().h(px(1.)).my(px(2.)).bg(p.line))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .px(px(6.))
                        .py(px(3.))
                        .gap(px(3.))
                        .children(opacities.into_iter().map(|(val, lbl)| {
                            let active = (self.opacity - val).abs() < 0.05;
                            div()
                                .id(("pin-op", (val * 100.0) as usize))
                                .flex_1()
                                .h(px(22.))
                                .flex()
                                .items_center()
                                .justify_center()
                                .rounded(px(CONTROL))
                                .text_size(px(10.))
                                .font_weight(if active {
                                    FontWeight::SEMIBOLD
                                } else {
                                    FontWeight::NORMAL
                                })
                                .bg(if active { p.nav_active } else { p.track })
                                .text_color(if active { p.brand } else { p.muted })
                                .cursor_pointer()
                                .child(lbl)
                                .on_click(cx.listener(move |this, _, w, cx| {
                                    this.context_menu = None;
                                    this.apply_opacity(val, w, cx);
                                }))
                        })),
                )
                .child(div().h(px(1.)).my(px(2.)).bg(p.line))
                .child(
                    menu_item(
                        "pin-ctx-close",
                        if en { "Close pin" } else { "关闭钉图" },
                        true,
                        false,
                        true,
                    )
                    .on_click(cx.listener(|this, _, w, cx| this.close_pin(w, cx))),
                )
        });

        // §5.2.1：钉图内图与 12px 外框之间隔 1px 边框（d=1），同心弧半径 11px
        let img_radius = nested_corner_radius(PIN_RADIUS, 0.0, 1.0, frame_w.min(frame_h));
        let frame = div()
            .id("pin-frame")
            .relative()
            .size_full()
            .overflow_hidden()
            .rounded(px(PIN_RADIUS))
            .bg(rgb(0x1c1b1a))
            .border_1()
            .border_color(p.shell_border())
            .shadow(p.compact_shell_shadows())
            .opacity(self.opacity)
            .font(ui_font())
            .text_size(px(BASE))
            .track_focus(&self.focus)
            .when(self.drag.is_some(), |v| v.cursor_grabbing())
            .when(self.drag.is_none(), |v| v.cursor_grab())
            .on_hover(cx.listener(|this, &hovered, _, cx| {
                if this.hovered != hovered {
                    this.hovered = hovered;
                    cx.notify();
                }
            }))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, e: &MouseDownEvent, w, cx| {
                    this.context_menu = None;
                    if e.click_count >= 2 {
                        this.close_pin(w, cx);
                        return;
                    }
                    if !native::has_pending_pin_bounds(w)
                        && let Some(actual) = native::window_physical_rect(w)
                    {
                        this.frame_rect = actual;
                    }
                    this.drag = Some(DragOrigin {
                        cursor_start: native::cursor_physical_pos(),
                        win_start: this.frame_rect,
                    });
                    cx.notify();
                }),
            )
            .on_mouse_down(
                MouseButton::Middle,
                cx.listener(|this, _, w, cx| {
                    this.context_menu = None;
                    this.apply_zoom(1.0, (0.5, 0.5), w, cx);
                }),
            )
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|this, e: &MouseDownEvent, _, cx| {
                    this.context_menu = Some(e.position);
                    cx.notify();
                }),
            )
            .on_mouse_move(cx.listener(|this, e: &MouseMoveEvent, w, cx| {
                let Some(ref origin) = this.drag else {
                    return;
                };
                if e.pressed_button != Some(MouseButton::Left) {
                    this.drag = None;
                    cx.notify();
                    return;
                }
                let (cx_now, cy_now) = native::cursor_physical_pos();
                let dx = cx_now - origin.cursor_start.0;
                let dy = cy_now - origin.cursor_start.1;
                let next = ScreenRect {
                    x: origin.win_start.x.saturating_add(dx),
                    y: origin.win_start.y.saturating_add(dy),
                    ..origin.win_start
                };
                this.frame_rect = next;
                native::move_pin_pos(w, next.x, next.y);
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    if this.drag.take().is_some() {
                        cx.notify();
                    }
                }),
            )
            .on_scroll(cx.listener(move |this, e: &ScrollEvent, w, cx| {
                let dy = f32::from(e.delta.pixel_delta(px(30.)).y);
                if dy.abs() < 0.01 {
                    return;
                }
                let dir = if dy > 0.0 { 1.0 } else { -1.0 };
                if e.modifiers.alt {
                    this.apply_opacity(this.opacity + dir as f32 * PIN_OPACITY_STEP, w, cx);
                    return;
                }
                let ax = (f64::from(f32::from(e.position.x) - PIN_SHADOW_INSET)
                    / f64::from(frame_w))
                .clamp(0.0, 1.0);
                let ay = (f64::from(f32::from(e.position.y) - PIN_SHADOW_INSET)
                    / f64::from(frame_h))
                .clamp(0.0, 1.0);
                let next_scale = this.current_scale() + dir * PIN_ZOOM_STEP;
                this.apply_zoom(next_scale, (ax, ay), w, cx);
            }))
            .when_some(self.image.clone(), |v, render_img| {
                v.child(
                    img(render_img)
                        .absolute()
                        .inset_0()
                        .size_full()
                        .rounded(px(img_radius))
                        .object_fit(ObjectFit::Contain),
                )
            })
            .when(self.hovered && self.context_menu.is_none(), |v| {
                v.child(dock_bar)
            })
            .when_some(self.hud_badge.as_ref().map(|(_, t)| t.clone()), |v, msg| {
                v.child(
                    div()
                        .absolute()
                        .top(px(10.))
                        .left(px(((frame_w - 86.0) * 0.5).max(4.0)))
                        .px(px(10.))
                        .py(px(4.))
                        .rounded_full()
                        .bg(rgba(0x242221eb))
                        .font(code_font())
                        .text_size(px(SMALL))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(0xffffff))
                        .child(msg),
                )
            })
            .when_some(context_menu_el, |v, menu| v.child(menu));

        div().size_full().p(px(PIN_SHADOW_INSET)).child(frame)
    }
}

#[cfg(test)]
mod tests {

    #[test]
    fn pin_cost_includes_decoded_bitmap() {
        assert!(super::pin_cost(4096, 4096, 1).is_err());
        assert!(super::pin_cost(u32::MAX, u32::MAX, 1).is_err());
        assert_eq!(super::pin_cost(10, 20, 45), Ok(845));
    }
    #[test]
    fn review_release_by_window_is_idempotent_and_reclaims_quota() {
        let mut reg = PinRegistry::default();
        let id = reg
            .reserve(MAX_PIN_BYTES)
            .unwrap_or_else(|e| panic!("{e:?}"));
        reg.attach_window(id, gpui::WindowId::from(42));
        assert!(!reg.release_by_window(gpui::WindowId::from(43)));
        assert!(reg.release_by_window(gpui::WindowId::from(42)));
        assert!(!reg.release_by_window(gpui::WindowId::from(42)));
        assert_eq!(reg.total_bytes(), 0);
        assert!(reg.reserve(MAX_PIN_BYTES).is_ok());
    }
    use super::{
        MAX_PIN_BYTES, PIN_OPACITY_MAX, PIN_OPACITY_MIN, PIN_ZOOM_MAX, PIN_ZOOM_MIN, PinLimitError,
        PinRegistry, PinWorkArea,
    };
    use image::RgbaImage;
    use orava_platform::screenshot::ScreenRect;

    #[test]
    fn pin_registry_enforces_three_window_limit_and_64mib_budget() {
        let mut reg = PinRegistry::default();
        let p1 = reg
            .reserve(20 * 1024 * 1024)
            .unwrap_or_else(|e| panic!("{e:?}"));
        let p2 = reg
            .reserve(20 * 1024 * 1024)
            .unwrap_or_else(|e| panic!("{e:?}"));
        assert_eq!(reg.count(), 2);
        assert_eq!(reg.total_bytes(), 40 * 1024 * 1024);

        // 第 3 张超 64 MiB 预算被拒绝
        assert_eq!(
            reg.reserve(25 * 1024 * 1024),
            Err(PinLimitError::MemoryBudgetExceeded)
        );
        // 预算内第 3 张允许
        let p3 = reg
            .reserve(24 * 1024 * 1024)
            .unwrap_or_else(|e| panic!("{e:?}"));
        assert_eq!(reg.count(), 3);
        assert_eq!(reg.total_bytes(), MAX_PIN_BYTES);

        // 第 4 张即使只有 1 字节也被 3 窗上限拒绝
        assert_eq!(reg.reserve(1), Err(PinLimitError::TooManyPins));

        // 销毁一张后立即释放名额与内存预算
        assert!(reg.release_by_id(p2));
        assert_eq!(reg.count(), 2);
        assert_eq!(reg.total_bytes(), 44 * 1024 * 1024);
        assert!(reg.reserve(10 * 1024 * 1024).is_ok());
        assert!(reg.release_by_id(p1));
        assert!(reg.release_by_id(p3));
    }

    #[test]
    fn pin_zoom_clamps_25_to_400_percent_and_stays_in_work_area() {
        let work = ScreenRect {
            x: 0,
            y: 0,
            width: 1920,
            height: 1040,
        };
        let area = PinWorkArea::from_scale(work, 1.0);
        assert_eq!(area.inset_px, 8);
        assert_eq!(PinWorkArea::clamp_scale(0.05), PIN_ZOOM_MIN);
        assert_eq!(PinWorkArea::clamp_scale(8.5), PIN_ZOOM_MAX);
        assert_eq!(PinWorkArea::clamp_opacity(0.05), PIN_OPACITY_MIN);
        assert_eq!(PinWorkArea::clamp_opacity(1.5), PIN_OPACITY_MAX);

        let src = ScreenRect {
            x: 100,
            y: 100,
            width: 400,
            height: 200,
        };
        // 100% 含双侧 8px 阴影边距 -> 416×216，反推倍率精确为 1.0
        let init = area.initial_frame(src);
        assert_eq!((init.width, init.height), (416, 216));
        assert!((area.scale_for_frame(400, 200, init) - 1.0).abs() < 1e-6);

        // 50% / 150% / 200% 尺寸、比例精度与 current_scale 往返一致性
        for (target, want_img) in [(0.5, (200, 100)), (1.5, (600, 300)), (2.0, (800, 400))] {
            let r = area.zoomed(400, 200, init, target, (0.5, 0.5));
            assert_eq!((r.width, r.height), (want_img.0 + 16, want_img.1 + 16));
            let back = area.scale_for_frame(400, 200, r);
            assert!(
                (back - target).abs() < 1e-6,
                "target={target}, roundtrip={back}"
            );
        }

        // 25% -> 内图 100×50，总窗 116×66
        let small = area.zoomed(400, 200, init, 0.25, (0.5, 0.5));
        assert_eq!((small.width, small.height), (116, 66));
        assert!((area.scale_for_frame(400, 200, small) - 0.25).abs() < 1e-6);

        // 400% -> 内图 1600×800，总窗 1616×816（在 1920×1040 工作区内）
        let large = area.zoomed(400, 200, init, 4.0, (0.5, 0.5));
        assert_eq!((large.width, large.height), (1616, 816));
        assert!(large.x >= 0 && large.y >= 0);
        assert!(large.x + large.width as i32 <= 1920);
        assert!(large.y + large.height as i32 <= 1040);

        // 150% DPI（inset_px = 12，pad = 24）下同样严格 1:1 往返与边界夹紧
        let hidpi = PinWorkArea::from_scale(work, 1.5);
        assert_eq!(hidpi.inset_px, 12);
        let hi_init = hidpi.initial_frame(src);
        assert_eq!((hi_init.width, hi_init.height), (424, 224));
        assert!((hidpi.scale_for_frame(400, 200, hi_init) - 1.0).abs() < 1e-6);

        // 1px 方向键微调越界自动夹紧
        let nudged = area.nudged(
            ScreenRect {
                x: 0,
                y: 0,
                width: 416,
                height: 216,
            },
            -10,
            -10,
        );
        assert_eq!((nudged.x, nudged.y), (0, 0));
    }

    #[test]
    fn pin_png_decode_and_bilingual_limit_messages() {
        let img = RgbaImage::from_pixel(12, 8, image::Rgba([0xaa, 0xbb, 0xcc, 255]));
        let png = crate::screenshot::render::encode_png(&img)
            .unwrap_or_else(|e| panic!("encode png: {e}"));
        let (w, h, _) = super::decode_png_to_render_image(&png).unwrap_or_else(|e| panic!("{e:?}"));
        assert_eq!((w, h), (12, 8));
        assert_eq!(
            super::decode_png_to_render_image(b"bad-png").err(),
            Some(PinLimitError::InvalidImage)
        );
        assert!(PinLimitError::TooManyPins.message(false).contains('3'));
        assert!(PinLimitError::TooManyPins.message(true).contains('3'));
        assert!(
            PinLimitError::MemoryBudgetExceeded
                .message(false)
                .contains("64")
        );
        assert!(
            PinLimitError::MemoryBudgetExceeded
                .message(true)
                .contains("64")
        );
        // 钉图右键菜单含 5 项动作（含提取文字）+ 2 分割线 + 透明度行，高度必须覆盖全部内容（>= 206px）
        assert!(super::pin_context_menu_height() >= 206.0);
    }
}
