//! 全屏置顶 GPUI 截图编辑覆盖窗：
//! - 3px 实线窗口识别高亮（悬停实时切换候选窗口，单击确认或拖框自由选区）
//! - 8 向控制柄缩放、选区平移、实时 W×H 像素尺寸角标、像素放大镜与坐标/色值读取
//! - 完整标注工具栏（矩形/椭圆/箭头/画笔/实线/虚线/马赛克/实色遮盖/中文 IME 文字/撤销/重做）
//! - 钉图（Pin）、另存为 PNG、取消（Esc）、完成并复制（Enter）

use crate::{
    cards::Action,
    icons::*,
    native,
    recording_overlay::{self, READY_ORANGE_RGB, RECORD_RED_DARK, RECORD_RED_LIGHT},
    screenshot::{
        geometry::{
            CAPTURE_DIM_RGBA, CAPTURE_FRAME_STROKE, CAPTURE_HANDLE_RGB, CAPTURE_INFO_RGBA,
            CAPTURE_OUTLINE_RGB, CLICK_SLOP, DockPlacement, DragAction, DragState, HANDLE_HIT_SIZE,
            HANDLE_VISUAL_SIZE, Handle, MIN_EDGE, NudgeDir, PANEL_GAP, PixelPoint, PixelRect,
            RectF, SAFE_MARGIN, SizeF, SizePx, adjust_rect, hit_handle, hit_window_candidate,
            nudge_rect, place_dock, place_magnifier, place_size_badge, scale_rect,
            viewport_to_source,
        },
        model::{
            Annotation, CaptureMode, ColorFormat, ColorPickerKeyAction, EditorTool, FONT_DEFAULT,
            FONT_MAX, FONT_MIN, InkColor, MOSAIC_DEFAULT, MOSAIC_MAX, MOSAIC_MIN, MarkHistory,
            STROKE_DEFAULT, STROKE_MAX, STROKE_MIN, ScreenshotCopy, resolve_color_picker_key,
            resolve_ocr_shortcut, resolve_screenshot_color_pick_key,
            should_copy_on_selection_double_click, should_trigger_record_shortcut,
            should_trigger_scroll_shortcut, step_digit_font_size, step_halo_width,
            step_radius_in_source, step_shift_format_toggle,
        },
        render,
    },
    screenshot_pin, scroll_overlay,
    settings_model::GpuiSettings,
    theme::{BASE, CONTROL, Palette, SMALL, code_font, ui_font},
};
use gpui::{prelude::*, *};
use gpui_component::{
    input::{Input, InputEvent, InputState},
    tooltip::Tooltip,
};
use image::RgbaImage;
use orava_platform::screenshot::ScreenRect;
use std::{
    cell::Cell,
    rc::Rc,
    sync::{Arc, mpsc::Sender},
};

const DOCK_BAR_ESTIMATED_W_ZH: f32 = 984.0;
const DOCK_BAR_ESTIMATED_W_EN: f32 = 1050.0;

pub(crate) const fn estimated_dock_bar_width(en: bool) -> f32 {
    if en {
        DOCK_BAR_ESTIMATED_W_EN
    } else {
        DOCK_BAR_ESTIMATED_W_ZH
    }
}

pub(crate) fn effective_dock_bar_width(
    en: bool,
    measured: Option<f32>,
    viewport_width: f32,
) -> f32 {
    let estimated = estimated_dock_bar_width(en);
    let max_w = (viewport_width - 2.0 * SAFE_MARGIN).max(1.0);
    measured
        .filter(|w| w.is_finite() && *w > 100.0)
        .unwrap_or(estimated)
        .min(max_w)
}

#[derive(Clone, Copy)]
struct ActiveDrag {
    state: DragState,
    click_start_logical: Option<PixelPoint>,
    click_moved: bool,
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum ExportTarget {
    Clipboard,
    Pin,
    SavePng,
}

struct TextDraft {
    anchor_source: PixelPoint,
    input: Entity<InputState>,
}

pub struct ScreenshotEditor {
    actions: Sender<Action>,
    mode: CaptureMode,
    monitor_rect: ScreenRect,
    source_size: SizePx,
    source_rgba: Arc<RgbaImage>,
    base_render: Arc<RenderImage>,
    candidates: Vec<PixelRect>,
    settings: GpuiSettings,

    dark: bool,
    en: bool,
    focus: FocusHandle,

    tool: EditorTool,
    color: InkColor,
    color_format: ColorFormat,
    shift_was_down: bool,
    line_width: u32,
    mosaic_size: u32,
    font_size: u32,

    suggestion: Option<PixelRect>,
    crop: Option<PixelRect>,
    draft_crop: Option<PixelRect>,
    drag: Option<ActiveDrag>,
    just_confirmed_click: bool,

    history: MarkHistory,
    drawing: Option<Annotation>,
    dragging_step: Option<(usize, PixelPoint)>,
    text_draft: Option<TextDraft>,

    cursor_logical: Option<PixelPoint>,
    initial_cursor_source: Option<PixelPoint>,
    chrome_hidden: bool,
    peek: bool,
    busy: bool,
    dock_measured_w: Rc<Cell<Option<f32>>>,
    status_msg: Option<(bool, SharedString)>,
    _restore: super::Restore,
    _keys: Subscription,
}

impl ScreenshotEditor {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        actions: Sender<Action>,
        mode: CaptureMode,
        monitor_rect: ScreenRect,
        source_rgba: Arc<RgbaImage>,
        base_render: Arc<RenderImage>,
        candidates: Vec<PixelRect>,
        initial_suggestion: Option<PixelRect>,
        settings: GpuiSettings,
        dark: bool,
        en: bool,
        restore: super::Restore,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let source_size = SizePx::new(source_rgba.width() as i32, source_rgba.height() as i32);
        let (phys_x, phys_y) = native::cursor_physical_pos();
        let initial_cursor_source = Some(PixelPoint::new(
            (phys_x - monitor_rect.x).clamp(0, (source_size.width - 1).max(0)) as f32,
            (phys_y - monitor_rect.y).clamp(0, (source_size.height - 1).max(0)) as f32,
        ));
        let focus = cx.focus_handle();
        focus.focus(window, cx);

        let weak = cx.weak_entity();
        let my_win_id = window.window_handle().window_id();
        let keys = cx.intercept_keystrokes(move |event, w, cx| {
            if w.window_handle().window_id() != my_win_id {
                return;
            }
            if let Some(editor) = weak.upgrade() {
                editor.update(cx, |this, cx| this.handle_keystroke(event, w, cx));
            }
        });

        let suggestion = if mode == CaptureMode::Screenshot {
            initial_suggestion.or_else(|| candidates.first().copied())
        } else {
            None
        };
        Self {
            actions,
            mode,
            monitor_rect,
            source_size,
            source_rgba,
            base_render,
            candidates,
            settings,
            dark,
            en,
            focus,
            tool: EditorTool::Move,
            color: InkColor::Red,
            color_format: ColorFormat::Hex,
            shift_was_down: window.modifiers().shift || native::is_shift_key_down(),
            line_width: STROKE_DEFAULT,
            mosaic_size: MOSAIC_DEFAULT,
            font_size: FONT_DEFAULT,
            suggestion,
            crop: None,
            draft_crop: None,
            drag: None,
            just_confirmed_click: false,
            history: MarkHistory::default(),
            drawing: None,
            dragging_step: None,
            text_draft: None,
            cursor_logical: None,
            initial_cursor_source,
            chrome_hidden: false,
            peek: false,
            busy: false,
            dock_measured_w: Rc::new(Cell::new(None)),
            status_msg: None,
            _restore: restore,
            _keys: keys,
        }
    }

    fn viewport_size(w: &Window) -> SizeF {
        let sz = w.viewport_size();
        SizeF::new(f32::from(sz.width).max(1.0), f32::from(sz.height).max(1.0))
    }

    fn logical_to_source(&self, pt: Point<Pixels>, w: &Window) -> PixelPoint {
        viewport_to_source(
            PixelPoint::new(f32::from(pt.x), f32::from(pt.y)),
            Self::viewport_size(w),
            self.source_size,
        )
    }

    /// 源图物理像素 / 逻辑视口像素的 DPI 缩放比（1.0 / 1.5 / 2.0 等），用于序号标注等尺寸在 HiDPI 下与预览严格 1:1 一致。
    fn source_dpi_scale(&self, w: &Window) -> f32 {
        let vp = Self::viewport_size(w);
        let dx = self.source_size.width.max(1) as f32 / vp.width.max(1.0);
        let dy = self.source_size.height.max(1) as f32 / vp.height.max(1.0);
        ((dx + dy) * 0.5).clamp(1.0, 4.0)
    }

    fn current_cursor_logical(&self, viewport: SizeF) -> Option<PixelPoint> {
        if let Some(pt) = self.cursor_logical {
            return Some(pt);
        }
        let src = self.initial_cursor_source?;
        let sx = if self.source_size.width > 0 {
            viewport.width / self.source_size.width as f32
        } else {
            1.0
        };
        let sy = if self.source_size.height > 0 {
            viewport.height / self.source_size.height as f32
        } else {
            1.0
        };
        Some(PixelPoint::new(
            (src.x * sx).clamp(0.0, viewport.width),
            (src.y * sy).clamp(0.0, viewport.height),
        ))
    }

    fn is_magnifier_visible(&self, viewport: SizeF) -> bool {
        if self.current_cursor_logical(viewport).is_none() {
            return false;
        }
        if self.mode == CaptureMode::ColorPicker {
            return true;
        }
        (self.crop.is_none() || self.draft_crop.is_some() || self.drag.is_some())
            && self.text_draft.is_none()
            && self.drawing.is_none()
    }

    fn sample_cursor_rgb(&self, w: &Window) -> [u8; 3] {
        if self.source_rgba.width() == 0 || self.source_rgba.height() == 0 {
            return [0, 0, 0];
        }
        let viewport = Self::viewport_size(w);
        let src = self
            .current_cursor_logical(viewport)
            .map(|pt| viewport_to_source(pt, viewport, self.source_size))
            .unwrap_or(PixelPoint::new(
                self.source_size.width as f32 * 0.5,
                self.source_size.height as f32 * 0.5,
            ));
        let max_x = self.source_size.width.saturating_sub(1).max(0);
        let max_y = self.source_size.height.saturating_sub(1).max(0);
        let sx = (src.x.round() as i32).clamp(0, max_x) as u32;
        let sy = (src.y.round() as i32).clamp(0, max_y) as u32;
        let p = self.source_rgba.get_pixel(sx, sy).0;
        [p[0], p[1], p[2]]
    }

    fn trigger_pick_color(&mut self, format: ColorFormat, w: &mut Window, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        let rgb_val = self.sample_cursor_rgb(w);
        let text = format.format(rgb_val);
        let copy = ScreenshotCopy::for_lang(self.en);
        let actions = self.actions.clone();
        self.busy = true;
        self.status_msg = None;
        cx.notify();

        cx.spawn_in(w, async move |weak, cx| {
            let (done, rx) = tokio::sync::oneshot::channel();
            let ok = actions
                .send(Action::PublishPickedColor { text, done })
                .is_ok()
                && rx.await == Ok(true);
            let _ = weak.update_in(cx, |this, w, cx| {
                if ok {
                    this.close_editor(w, cx);
                } else {
                    this.busy = false;
                    this.status_msg = Some((true, copy.color_pick_failed.into()));
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn active_region(&self) -> Option<PixelRect> {
        self.draft_crop.or(self.crop)
    }

    fn close_editor(&mut self, w: &mut Window, _cx: &mut Context<Self>) {
        self.text_draft = None;
        self.drawing = None;
        self.drag = None;
        self.dragging_step = None;
        w.remove_window();
    }

    /// 0ms 原地无缝切入屏幕取色模式：直接复用已定格的画面，隐藏暗遮罩与框选工具栏，立即显示 11×11 放大镜。
    fn enter_color_picker_mode(&mut self, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        self.text_draft = None;
        self.drawing = None;
        self.drag = None;
        self.dragging_step = None;
        self.crop = None;
        self.draft_crop = None;
        self.suggestion = None;
        self.chrome_hidden = false;
        self.peek = false;
        self.status_msg = None;
        self.mode = CaptureMode::ColorPicker;
        self.shift_was_down = native::is_shift_key_down();
        cx.notify();
    }

    fn commit_text_draft(&mut self, cx: &mut Context<Self>) {
        let Some(draft) = self.text_draft.take() else {
            return;
        };
        let value = draft.input.read(cx).value().to_string();
        let mark = Annotation::new_text(self.color, self.font_size, draft.anchor_source, value);
        if mark.is_usable() {
            let _ = self.history.push(mark);
        }
        cx.notify();
    }

    fn start_text_draft(&mut self, anchor: PixelPoint, w: &mut Window, cx: &mut Context<Self>) {
        self.commit_text_draft(cx);
        let copy = ScreenshotCopy::for_lang(self.en);
        if !self.history.can_add() {
            self.status_msg = Some((true, copy.limit_reached.into()));
            cx.notify();
            return;
        }
        let input = cx.new(|cx| InputState::new(w, cx).placeholder(copy.text_placeholder));
        input.update(cx, |s, cx| s.focus(w, cx));
        cx.subscribe(&input, |this, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::PressEnter { .. }) {
                this.commit_text_draft(cx);
            }
        })
        .detach();
        self.text_draft = Some(TextDraft {
            anchor_source: anchor,
            input,
        });
        self.status_msg = None;
        cx.notify();
    }

    fn select_tool(&mut self, next: EditorTool, cx: &mut Context<Self>) {
        if self.tool == EditorTool::Text && next != EditorTool::Text {
            self.commit_text_draft(cx);
        }
        self.tool = next;
        self.status_msg = None;
        cx.notify();
    }

    fn reselect(&mut self, cx: &mut Context<Self>) {
        if self.busy
            || self.drag.is_some()
            || self.drawing.is_some()
            || self.dragging_step.is_some()
        {
            return;
        }
        self.commit_text_draft(cx);
        self.dragging_step = None;
        self.crop = None;
        self.draft_crop = None;
        self.suggestion = None;
        self.just_confirmed_click = false;
        self.tool = EditorTool::Move;
        self.chrome_hidden = false;
        self.status_msg = None;
        cx.notify();
    }

    fn undo(&mut self, cx: &mut Context<Self>) {
        self.commit_text_draft(cx);
        self.dragging_step = None;
        if self.history.undo() {
            self.status_msg = None;
            cx.notify();
        }
    }

    fn redo(&mut self, cx: &mut Context<Self>) {
        self.dragging_step = None;
        if self.history.redo() {
            self.status_msg = None;
            cx.notify();
        }
    }

    fn trigger_ocr(&mut self, silent_copy: bool, w: &mut Window, cx: &mut Context<Self>) {
        if self.busy
            || self.text_draft.is_some()
            || self.drag.is_some()
            || self.drawing.is_some()
            || self.dragging_step.is_some()
        {
            return;
        }
        let Some(crop) = self.crop else {
            return;
        };
        let source = Arc::clone(&self.source_rgba);
        let actions = self.actions.clone();
        cx.background_executor()
            .spawn(async move {
                if let Some((width, height, rgba)) = render::extract_crop_rgba(&source, crop) {
                    let _ = actions.send(Action::OcrRgba {
                        width,
                        height,
                        rgba,
                        silent_copy,
                    });
                }
            })
            .detach();
        self.close_editor(w, cx);
    }

    fn trigger_recording(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.busy
            || self.mode != CaptureMode::Screenshot
            || self.text_draft.is_some()
            || self.drag.is_some()
            || self.drawing.is_some()
            || self.dragging_step.is_some()
        {
            return;
        }
        let Some(crop) = self.crop else {
            return;
        };
        if crop.width <= 0 || crop.height <= 0 {
            return;
        }
        let copy = ScreenshotCopy::for_lang(self.en);
        if recording_overlay::is_active() || scroll_overlay::is_active() {
            self.status_msg = Some((true, copy.record_busy.into()));
            cx.notify();
            return;
        }
        let screen_rect = ScreenRect {
            x: self.monitor_rect.x.saturating_add(crop.x),
            y: self.monitor_rect.y.saturating_add(crop.y),
            width: crop.width.max(1) as u32,
            height: crop.height.max(1) as u32,
        };
        // 切入录屏就绪态后绝不弹回主面板或设置窗
        let opened = recording_overlay::open_ready(
            self.actions.clone(),
            screen_rect,
            self.settings.clone(),
            self.dark,
            self.en,
            cx,
        );
        if opened {
            self._restore.suppress();
            self.close_editor(w, cx);
        } else {
            self.status_msg = Some((true, copy.record_busy.into()));
            cx.notify();
        }
    }

    fn trigger_scroll_capture(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.busy
            || self.mode != CaptureMode::Screenshot
            || self.text_draft.is_some()
            || self.drag.is_some()
            || self.drawing.is_some()
            || self.dragging_step.is_some()
        {
            return;
        }
        let Some(crop) = self.crop else {
            return;
        };
        if crop.width <= 0 || crop.height <= 0 {
            return;
        }
        let copy = ScreenshotCopy::for_lang(self.en);
        if recording_overlay::is_active() || scroll_overlay::is_active() {
            self.status_msg = Some((true, copy.scroll_busy.into()));
            cx.notify();
            return;
        }
        let screen_rect = ScreenRect {
            x: self.monitor_rect.x.saturating_add(crop.x),
            y: self.monitor_rect.y.saturating_add(crop.y),
            width: crop.width.max(1) as u32,
            height: crop.height.max(1) as u32,
        };
        let opened =
            scroll_overlay::open(self.actions.clone(), screen_rect, self.dark, self.en, cx);
        if opened {
            self._restore.suppress();
            native::hide(w);
            self.close_editor(w, cx);
        } else {
            self.status_msg = Some((
                true,
                if self.en {
                    "Leave space outside the selection for scroll controls."
                } else {
                    "请缩小选区，为长截屏控制条留出空间"
                }
                .into(),
            ));
            cx.notify();
        }
    }

    fn trigger_export(&mut self, target: ExportTarget, w: &mut Window, cx: &mut Context<Self>) {
        self.commit_text_draft(cx);
        let Some(crop) = self.crop else {
            return;
        };
        if self.busy || self.drag.is_some() || self.drawing.is_some() {
            return;
        }
        let copy = ScreenshotCopy::for_lang(self.en);
        if target == ExportTarget::Pin && !screenshot_pin::can_accept_new_pin() {
            self.status_msg = Some((true, copy.pin_limit_reached.into()));
            cx.notify();
            return;
        }

        self.busy = true;
        self.status_msg = Some((false, copy.working.into()));
        cx.notify();

        let source = Arc::clone(&self.source_rgba);
        let marks = self.history.marks.clone();
        let owner_hwnd = if target == ExportTarget::Clipboard {
            native::panel_hwnd()
        } else {
            native::hwnd_of(w)
        };
        let monitor_rect = self.monitor_rect;
        let dark = self.dark;
        let en = self.en;
        let actions = self.actions.clone();

        cx.spawn_in(w, async move |weak, cx| {
            let png_res = cx
                .background_executor()
                .spawn(async move { render::render_crop_png(&source, crop, &marks) })
                .await;
            let Ok(png) = png_res else {
                let _ = weak.update_in(cx, |this, _, cx| {
                    this.busy = false;
                    this.status_msg = Some((true, copy.finish_failed.into()));
                    cx.notify();
                });
                return;
            };

            if weak.upgrade().is_none() {
                return;
            }
            match target {
                ExportTarget::Clipboard => {
                    let (done, rx) = tokio::sync::oneshot::channel();
                    let copied = actions
                        .send(Action::PublishScreenshot {
                            png,
                            owner_hwnd,
                            done,
                        })
                        .is_ok()
                        && rx.await == Ok(true);
                    let _ = weak.update_in(cx, |this, w, cx| {
                        if copied {
                            this.close_editor(w, cx);
                        } else {
                            this.busy = false;
                            this.status_msg = Some((true, copy.finish_failed.into()));
                            cx.notify();
                        }
                    });
                }
                ExportTarget::Pin => {
                    let pin_rect = ScreenRect {
                        x: monitor_rect.x.saturating_add(crop.x),
                        y: monitor_rect.y.saturating_add(crop.y),
                        width: crop.width.max(1) as u32,
                        height: crop.height.max(1) as u32,
                    };
                    let decoded = cx
                        .background_executor()
                        .spawn(async move { screenshot_pin::prepare_pin(png) })
                        .await;
                    let Ok(opened) = weak.update_in(cx, |_, _, cx| {
                        decoded.and_then(|pin| {
                            screenshot_pin::open_pin(actions, pin_rect, pin, dark, en, cx)
                        })
                    }) else {
                        return;
                    };
                    let error = match opened {
                        Ok(task) => (!task.await).then_some(copy.finish_failed),
                        Err(err) => Some(err.message(en)),
                    };
                    let _ = weak.update_in(cx, |this, w, cx| {
                        if let Some(msg) = error {
                            this.busy = false;
                            this.status_msg = Some((true, msg.into()));
                            cx.notify();
                        } else {
                            this.close_editor(w, cx);
                        }
                    });
                }
                ExportTarget::SavePng => {
                    let default_name = format!(
                        "Orava-screenshot-{}.png",
                        chrono::Local::now().format("%Y%m%d-%H%M%S")
                    );
                    let picked = cx
                        .background_executor()
                        .spawn(async move {
                            let path = native::pick_png_save_path(owner_hwnd, &default_name);
                            if let Some(p) = path {
                                std::fs::write(&p, &png).map(|()| Some(p))
                            } else {
                                Ok(None)
                            }
                        })
                        .await;
                    let _ = weak.update_in(cx, |this, w, cx| match picked {
                        Ok(Some(_)) => {
                            this.close_editor(w, cx);
                        }
                        Ok(None) => {
                            this.busy = false;
                            this.status_msg = None;
                            cx.notify();
                        }
                        Err(_) => {
                            this.busy = false;
                            this.status_msg = Some((true, copy.finish_failed.into()));
                            cx.notify();
                        }
                    });
                }
            }
        })
        .detach();
    }

    fn handle_keystroke(&mut self, event: &KeystrokeEvent, w: &mut Window, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        let key = event.keystroke.key.as_str();
        let lower = key.to_ascii_lowercase();
        let mods = event.keystroke.modifiers;
        let ctrl = mods.control || mods.platform;

        if self.mode == CaptureMode::ColorPicker {
            match resolve_color_picker_key(&lower, mods.shift, ctrl, self.color_format) {
                ColorPickerKeyAction::Cancel => {
                    cx.stop_propagation();
                    self.close_editor(w, cx);
                }
                ColorPickerKeyAction::Pick(fmt) => {
                    cx.stop_propagation();
                    self.trigger_pick_color(fmt, w, cx);
                }
                ColorPickerKeyAction::ToggleFormat => {
                    cx.stop_propagation();
                    self.color_format = self.color_format.toggle();
                    cx.notify();
                }
                ColorPickerKeyAction::Ignore => {}
            }
            return;
        }

        // 文字标注输入期间：尊重中文输入法组合态，仅拦截 Esc 取消与 Enter 确认
        if let Some(ref draft) = self.text_draft {
            if draft.input.read(cx).is_composing() {
                return;
            }
            if lower == "escape" {
                self.text_draft = None;
                self.focus.focus(w, cx);
                cx.stop_propagation();
                cx.notify();
                return;
            }
            if lower == "enter" && !mods.shift {
                self.commit_text_draft(cx);
                self.focus.focus(w, cx);
                cx.stop_propagation();
                return;
            }
            return;
        }

        if lower == "escape" {
            cx.stop_propagation();
            self.close_editor(w, cx);
            return;
        }

        // 截图模式放大镜可见且未拖拽画标注时，按 C 取 #RRGGBB、按 Shift+C 取 rgb(r, g, b)
        let mag_visible = self.is_magnifier_visible(Self::viewport_size(w));
        if let Some(fmt) =
            resolve_screenshot_color_pick_key(&lower, mods.shift, ctrl, mods.alt, mag_visible)
        {
            cx.stop_propagation();
            self.trigger_pick_color(fmt, w, cx);
            return;
        }

        if self.drag.is_some() || self.drawing.is_some() || self.dragging_step.is_some() {
            return;
        }

        if ctrl && lower == "a" {
            cx.stop_propagation();
            self.suggestion = None;
            self.crop = Some(PixelRect::new(
                0,
                0,
                self.source_size.width,
                self.source_size.height,
            ));
            self.chrome_hidden = false;
            cx.notify();
            return;
        }
        let Some(crop) = self.crop else {
            if !ctrl
                && lower == "enter"
                && let Some(sug) = self.suggestion
            {
                cx.stop_propagation();
                self.suggestion = None;
                self.crop = Some(sug);
                self.chrome_hidden = false;
                cx.notify();
            }
            return;
        };

        // 方向键 1px 微调 / Ctrl+方向键外扩 / Shift+方向键内缩
        let nudge_dir = match lower.as_str() {
            "up" => Some(NudgeDir::Up),
            "down" => Some(NudgeDir::Down),
            "left" => Some(NudgeDir::Left),
            "right" => Some(NudgeDir::Right),
            _ => None,
        };
        if let Some(dir) = nudge_dir {
            cx.stop_propagation();
            self.crop = Some(nudge_rect(crop, self.source_size, dir, ctrl, mods.shift));
            cx.notify();
            return;
        }

        if ctrl {
            match lower.as_str() {
                "z" => {
                    cx.stop_propagation();
                    if mods.shift {
                        self.redo(cx);
                    } else {
                        self.undo(cx);
                    }
                }
                "y" => {
                    cx.stop_propagation();
                    self.redo(cx);
                }
                "c" => {
                    cx.stop_propagation();
                    self.trigger_export(ExportTarget::Clipboard, w, cx);
                }
                "t" => {
                    cx.stop_propagation();
                    self.trigger_export(ExportTarget::Pin, w, cx);
                }
                "s" => {
                    cx.stop_propagation();
                    self.trigger_export(ExportTarget::SavePng, w, cx);
                }
                _ => {}
            }
            return;
        }

        if let Some(silent_copy) = resolve_ocr_shortcut(
            &lower,
            mods.shift,
            ctrl,
            mods.alt,
            self.crop.is_some(),
            self.text_draft.is_some(),
            self.busy,
        ) {
            cx.stop_propagation();
            self.trigger_ocr(silent_copy, w, cx);
            return;
        }

        if should_trigger_record_shortcut(
            &lower,
            mods.shift,
            ctrl,
            mods.alt,
            self.mode,
            self.crop.is_some(),
            self.text_draft.is_some(),
            self.busy,
            recording_overlay::is_active() || scroll_overlay::is_active(),
        ) {
            cx.stop_propagation();
            self.trigger_recording(w, cx);
            return;
        }

        if should_trigger_scroll_shortcut(
            &lower,
            mods.shift,
            ctrl,
            mods.alt,
            self.mode,
            self.crop.is_some(),
            self.text_draft.is_some(),
            self.busy,
            recording_overlay::is_active(),
            scroll_overlay::is_active(),
        ) {
            cx.stop_propagation();
            self.trigger_scroll_capture(w, cx);
            return;
        }

        match lower.as_str() {
            "enter" => {
                cx.stop_propagation();
                self.trigger_export(ExportTarget::Clipboard, w, cx);
            }
            "h" => {
                cx.stop_propagation();
                self.chrome_hidden = !self.chrome_hidden;
                cx.notify();
            }
            "space" => {
                cx.stop_propagation();
                self.peek = !self.peek;
                cx.notify();
            }
            other => {
                if let Some(t) = EditorTool::from_shortcut(other) {
                    cx.stop_propagation();
                    let next = if self.tool == t && t != EditorTool::Move {
                        EditorTool::Move
                    } else {
                        t
                    };
                    self.select_tool(next, cx);
                }
            }
        }
    }

    fn on_stage_modifiers_changed(&mut self, e: &ModifiersChangedEvent, cx: &mut Context<Self>) {
        if self.mode != CaptureMode::ColorPicker || self.busy {
            return;
        }
        let other_mods = e.modifiers.control || e.modifiers.alt || e.modifiers.platform;
        if step_shift_format_toggle(&mut self.shift_was_down, e.modifiers.shift, other_mods) {
            self.color_format = self.color_format.toggle();
            cx.notify();
        }
    }

    fn on_stage_mouse_down(&mut self, e: &MouseDownEvent, w: &mut Window, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        if e.button == MouseButton::Right {
            self.close_editor(w, cx);
            return;
        }
        if e.button != MouseButton::Left {
            return;
        }

        let logical = PixelPoint::new(f32::from(e.position.x), f32::from(e.position.y));
        self.cursor_logical = Some(logical);
        if self.mode == CaptureMode::ColorPicker {
            self.trigger_pick_color(self.color_format, w, cx);
            return;
        }
        let src_pt = self.logical_to_source(e.position, w);
        self.status_msg = None;

        let on_handle = !self.chrome_hidden
            && !self.peek
            && self.crop.is_some_and(|c| {
                hit_handle(
                    scale_rect(c, self.source_size, Self::viewport_size(w)),
                    logical,
                )
                .is_some()
            });
        let on_step = self.history.hit_test_step(src_pt).is_some();

        // 移动模式下双击选区内部直接合成复制并关闭（控制柄、序号气泡、标注绘制或打字态绝不误触）
        if e.click_count >= 2 {
            let in_crop = self.crop.is_some_and(|c| c.contains_point(src_pt));
            let allow_copy = should_copy_on_selection_double_click(
                self.tool,
                self.crop.is_some(),
                in_crop,
                on_handle,
                on_step,
                self.text_draft.is_some(),
                self.drawing.is_some(),
                self.just_confirmed_click,
                self.busy,
            );
            self.just_confirmed_click = false;
            if allow_copy {
                self.trigger_export(ExportTarget::Clipboard, w, cx);
                return;
            }
        } else {
            self.just_confirmed_click = false;
        }

        if let Some(crop) = self.crop {
            let visible = scale_rect(crop, self.source_size, Self::viewport_size(w));
            if !self.chrome_hidden
                && !self.peek
                && let Some(h) = hit_handle(visible, logical)
            {
                self.commit_text_draft(cx);
                self.drag = Some(ActiveDrag {
                    state: DragState {
                        at: src_pt,
                        action: DragAction::Handle(h),
                        before: Some(crop),
                    },
                    click_start_logical: None,
                    click_moved: true,
                });
                cx.notify();
                return;
            }

            if crop.contains_point(src_pt) {
                if self.tool == EditorTool::Text {
                    self.start_text_draft(src_pt, w, cx);
                    return;
                }
                if self.tool == EditorTool::Step {
                    self.commit_text_draft(cx);
                    if !self.history.can_add() {
                        let copy = ScreenshotCopy::for_lang(self.en);
                        self.status_msg = Some((true, copy.limit_reached.into()));
                        cx.notify();
                        return;
                    }
                    let number = self.history.next_step_number();
                    let radius = step_radius_in_source(self.font_size, self.source_dpi_scale(w));
                    let mark = Annotation::new_step(src_pt, number, self.color, radius);
                    let _ = self.history.push(mark);
                    cx.notify();
                    return;
                }
                if self.tool != EditorTool::Move {
                    self.commit_text_draft(cx);
                    if !self.history.can_add() {
                        let copy = ScreenshotCopy::for_lang(self.en);
                        self.status_msg = Some((true, copy.limit_reached.into()));
                        cx.notify();
                        return;
                    }
                    self.drawing = Some(Annotation::new_stroke(
                        self.tool,
                        self.color,
                        self.line_width,
                        self.mosaic_size,
                        src_pt,
                    ));
                    cx.notify();
                    return;
                }
                // Move 模式优先拖动命中的序号气泡，未命中时拖动平移整个选区
                if let Some(step_idx) = self.history.hit_test_step(src_pt)
                    && let Some(center) = self.history.marks[step_idx].step_center()
                {
                    let offset = PixelPoint::new(center.x - src_pt.x, center.y - src_pt.y);
                    self.dragging_step = Some((step_idx, offset));
                    cx.notify();
                    return;
                }
                // Move 模式：拖动平移选区
                self.drag = Some(ActiveDrag {
                    state: DragState {
                        at: src_pt,
                        action: DragAction::Move,
                        before: Some(crop),
                    },
                    click_start_logical: None,
                    click_moved: true,
                });
                cx.notify();
                return;
            }

            // 选区外按下：直接重新框选
            self.commit_text_draft(cx);
            let drag = DragState {
                at: src_pt,
                action: DragAction::Select,
                before: None,
            };
            self.draft_crop = Some(adjust_rect(
                drag,
                src_pt,
                self.source_size,
                e.modifiers.shift,
            ));
            self.drag = Some(ActiveDrag {
                state: drag,
                click_start_logical: None,
                click_moved: true,
            });
            cx.notify();
            return;
        }

        // 尚未确定选区：若点在当前 3px 高亮的窗口建议框内，单击确认，拖动则从按点自由重划
        let on_suggestion = self.suggestion.is_some_and(|s| s.contains_point(src_pt));
        let drag = DragState {
            at: src_pt,
            action: DragAction::Select,
            before: None,
        };
        if on_suggestion {
            self.drag = Some(ActiveDrag {
                state: drag,
                click_start_logical: Some(logical),
                click_moved: false,
            });
        } else {
            self.draft_crop = Some(adjust_rect(
                drag,
                src_pt,
                self.source_size,
                e.modifiers.shift,
            ));
            self.drag = Some(ActiveDrag {
                state: drag,
                click_start_logical: None,
                click_moved: true,
            });
        }
        cx.notify();
    }

    fn on_stage_mouse_move(&mut self, e: &MouseMoveEvent, w: &mut Window, cx: &mut Context<Self>) {
        let logical = PixelPoint::new(f32::from(e.position.x), f32::from(e.position.y));
        self.cursor_logical = Some(logical);
        if self.mode == CaptureMode::ColorPicker {
            cx.notify();
            return;
        }
        let src_pt = self.logical_to_source(e.position, w);

        if let Some((step_idx, offset)) = self.dragging_step {
            if e.pressed_button != Some(MouseButton::Left) {
                self.dragging_step = None;
                cx.notify();
                return;
            }
            let raw = PixelPoint::new(src_pt.x + offset.x, src_pt.y + offset.y);
            let next_pt = if let Some(crop) = self.crop {
                crop.clamp_point(raw)
            } else {
                raw
            };
            if let Some(mark) = self.history.marks.get_mut(step_idx) {
                mark.set_step_center(next_pt);
            }
            cx.notify();
            return;
        }

        if let Some(mut active) = self.drag {
            if e.pressed_button != Some(MouseButton::Left) {
                self.drag = None;
                self.draft_crop = None;
                cx.notify();
                return;
            }
            if let Some(start_l) = active.click_start_logical
                && !active.click_moved
            {
                if start_l.dist(logical) < CLICK_SLOP {
                    return;
                }
                active.click_moved = true;
            }
            self.drag = Some(active);
            let next = adjust_rect(active.state, src_pt, self.source_size, e.modifiers.shift);
            self.draft_crop = Some(next);
            cx.notify();
            return;
        }

        if let Some(ref mut mark) = self.drawing {
            if e.pressed_button != Some(MouseButton::Left) {
                self.finish_drawing(cx);
                return;
            }
            let pt = if let Some(crop) = self.crop {
                crop.clamp_point(src_pt)
            } else {
                src_pt
            };
            mark.add_point(pt);
            cx.notify();
            return;
        }

        // 选区未确定前：悬停实时命中下方窗口候选框并高亮 3px 实线边框
        if self.crop.is_none() && self.draft_crop.is_none() {
            let hovered = hit_window_candidate(&self.candidates, src_pt);
            if hovered != self.suggestion {
                self.suggestion = hovered;
            }
            cx.notify();
        }
    }

    fn on_stage_mouse_up(&mut self, e: &MouseUpEvent, w: &mut Window, cx: &mut Context<Self>) {
        if e.button != MouseButton::Left {
            return;
        }
        let src_pt = self.logical_to_source(e.position, w);

        if self.dragging_step.take().is_some() {
            cx.notify();
            return;
        }

        if let Some(active) = self.drag.take() {
            if active.click_start_logical.is_some() && !active.click_moved {
                if let Some(sug) = self.suggestion
                    && sug.contains_point(src_pt)
                {
                    self.crop = Some(sug);
                    self.suggestion = None;
                    self.just_confirmed_click = true;
                    self.chrome_hidden = false;
                }
                self.draft_crop = None;
                cx.notify();
                return;
            }
            let next = adjust_rect(active.state, src_pt, self.source_size, e.modifiers.shift);
            self.draft_crop = None;
            if next.width >= MIN_EDGE && next.height >= MIN_EDGE {
                self.crop = Some(next);
                self.suggestion = None;
                if active.state.action == DragAction::Select {
                    self.tool = EditorTool::Move;
                    self.just_confirmed_click = false;
                }
                self.chrome_hidden = false;
            }
            cx.notify();
            return;
        }

        if self.drawing.is_some() {
            let pt = if let Some(crop) = self.crop {
                crop.clamp_point(src_pt)
            } else {
                src_pt
            };
            if let Some(ref mut mark) = self.drawing {
                mark.add_point(pt);
            }
            self.finish_drawing(cx);
        }
    }

    fn finish_drawing(&mut self, cx: &mut Context<Self>) {
        if let Some(mark) = self.drawing.take() {
            let _ = self.history.push(mark);
        }
        cx.notify();
    }

    fn on_stage_scroll(&mut self, e: &ScrollEvent, cx: &mut Context<Self>) {
        if self.crop.is_none()
            || self.busy
            || !self.tool.has_options()
            || e.modifiers.control
            || e.modifiers.platform
        {
            return;
        }
        let dy = f32::from(e.delta.pixel_delta(px(30.)).y);
        if dy.abs() < 0.01 {
            return;
        }
        let step: i32 = if dy > 0.0 { 1 } else { -1 };
        match self.tool {
            EditorTool::Mosaic => {
                self.mosaic_size = (self.mosaic_size as i32 + step)
                    .clamp(MOSAIC_MIN as i32, MOSAIC_MAX as i32)
                    as u32;
            }
            EditorTool::Text | EditorTool::Step => {
                self.font_size = (self.font_size as i32 + step * 2)
                    .clamp(FONT_MIN as i32, FONT_MAX as i32)
                    as u32;
            }
            _ => {
                self.line_width = (self.line_width as i32 + step)
                    .clamp(STROKE_MIN as i32, STROKE_MAX as i32)
                    as u32;
            }
        }
        cx.notify();
    }

    fn render_scrim_and_frame(&self, region: Option<PixelRect>, viewport: SizeF) -> Div {
        let dim = rgba(CAPTURE_DIM_RGBA);
        let Some(rect) = region else {
            return div().absolute().inset_0().bg(dim);
        };
        let v = scale_rect(rect, self.source_size, viewport);
        let stroke = CAPTURE_FRAME_STROKE;
        let outline = rgb(CAPTURE_OUTLINE_RGB);
        let right = (v.x + v.width).min(viewport.width);
        let bottom = (v.y + v.height).min(viewport.height);

        div()
            .absolute()
            .inset_0()
            // 4 块外围暗遮罩，使选区内部保持 100% 原始亮度
            .child(
                div()
                    .absolute()
                    .left_0()
                    .top_0()
                    .w(px(viewport.width))
                    .h(px(v.y.max(0.0)))
                    .bg(dim),
            )
            .child(
                div()
                    .absolute()
                    .left_0()
                    .top(px(bottom))
                    .w(px(viewport.width))
                    .h(px((viewport.height - bottom).max(0.0)))
                    .bg(dim),
            )
            .child(
                div()
                    .absolute()
                    .left_0()
                    .top(px(v.y))
                    .w(px(v.x.max(0.0)))
                    .h(px(v.height.max(0.0)))
                    .bg(dim),
            )
            .child(
                div()
                    .absolute()
                    .left(px(right))
                    .top(px(v.y))
                    .w(px((viewport.width - right).max(0.0)))
                    .h(px(v.height.max(0.0)))
                    .bg(dim),
            )
            // 严格 3px 实线高亮边框（--capture-frame-stroke: 3px; --capture-outline: #f1824c）
            .child(
                div()
                    .absolute()
                    .left(px(v.x))
                    .top(px(v.y))
                    .w(px(v.width.max(1.0)))
                    .h(px(v.height.max(1.0)))
                    .border(px(stroke))
                    .border_color(outline),
            )
    }

    /// 实时绘制矢量标注、马赛克块与实色遮盖层（零 PNG 重编码，支持 120Hz 流畅绘制）。
    fn render_annotations_canvas(&self, crop: PixelRect, viewport: SizeF) -> impl IntoElement {
        let source = Arc::clone(&self.source_rgba);
        let source_size = self.source_size;
        let mut marks = self.history.marks.clone();
        if let Some(ref draft) = self.drawing {
            marks.push(draft.clone());
        }
        let visible = scale_rect(crop, source_size, viewport);
        let sx = if source_size.width > 0 {
            viewport.width / source_size.width as f32
        } else {
            1.0
        };
        let sy = if source_size.height > 0 {
            viewport.height / source_size.height as f32
        } else {
            1.0
        };

        canvas(
            |_, _, _| {},
            move |bounds, _, window, _| {
                let origin_x = f32::from(bounds.origin.x);
                let origin_y = f32::from(bounds.origin.y);
                let clip_bounds = Bounds::new(
                    point(px(origin_x + visible.x), px(origin_y + visible.y)),
                    size(px(visible.width), px(visible.height)),
                );

                window.with_content_mask(
                    Some(ContentMask {
                        bounds: clip_bounds,
                    }),
                    |window| {
                        let map_pt =
                            |p: PixelPoint| point(px(origin_x + p.x * sx), px(origin_y + p.y * sy));
                        let scale_avg = (sx + sy) * 0.5;

                        // Pass 1: 除 Cover 外的所有标注
                        for mark in &marks {
                            if mark.tool == EditorTool::Cover || mark.tool == EditorTool::Text {
                                continue;
                            }
                            let col = Rgba {
                                r: mark.color[0] as f32 / 255.0,
                                g: mark.color[1] as f32 / 255.0,
                                b: mark.color[2] as f32 / 255.0,
                                a: mark.color[3] as f32 / 255.0,
                            };
                            let sw = (mark.line_width as f32 * scale_avg).max(1.0);

                            match mark.tool {
                                EditorTool::Mosaic => {
                                    if let Some(rect) = mark.rect_in(source_size)
                                        && rect.intersects(crop)
                                    {
                                        let block = (mark.mosaic_size as i32).max(1);
                                        let gl = rect.x.div_euclid(block) * block;
                                        let gt = rect.y.div_euclid(block) * block;
                                        let cols = ((rect.right() - gl) + block - 1) / block;
                                        let rows = ((rect.bottom() - gt) + block - 1) / block;
                                        for r in 0..rows {
                                            let ty0 = gt + r * block;
                                            let ty1 = (ty0 + block).min(source_size.height);
                                            if ty0 >= ty1 {
                                                continue;
                                            }
                                            for c in 0..cols {
                                                let tx0 = gl + c * block;
                                                let tx1 = (tx0 + block).min(source_size.width);
                                                if tx0 >= tx1 {
                                                    continue;
                                                }
                                                let sample_x = ((tx0 + tx1) / 2)
                                                    .clamp(0, source_size.width - 1)
                                                    as u32;
                                                let sample_y = ((ty0 + ty1) / 2)
                                                    .clamp(0, source_size.height - 1)
                                                    as u32;
                                                let px_val = source.get_pixel(sample_x, sample_y).0;
                                                let tile_col = Rgba {
                                                    r: px_val[0] as f32 / 255.0,
                                                    g: px_val[1] as f32 / 255.0,
                                                    b: px_val[2] as f32 / 255.0,
                                                    a: 1.0,
                                                };
                                                let fx0 = tx0.max(rect.x).max(crop.x) as f32 * sx;
                                                let fy0 = ty0.max(rect.y).max(crop.y) as f32 * sy;
                                                let fx1 = tx1.min(rect.right()).min(crop.right())
                                                    as f32
                                                    * sx;
                                                let fy1 = ty1.min(rect.bottom()).min(crop.bottom())
                                                    as f32
                                                    * sy;
                                                if fx1 > fx0 && fy1 > fy0 {
                                                    window.paint_quad(fill(
                                                        Bounds::new(
                                                            point(
                                                                px(origin_x + fx0),
                                                                px(origin_y + fy0),
                                                            ),
                                                            size(px(fx1 - fx0), px(fy1 - fy0)),
                                                        ),
                                                        tile_col,
                                                    ));
                                                }
                                            }
                                        }
                                    }
                                }
                                EditorTool::Rect => {
                                    if let (Some(&a), Some(&b)) =
                                        (mark.points.first(), mark.points.last())
                                    {
                                        let p0 =
                                            map_pt(PixelPoint::new(a.x.min(b.x), a.y.min(b.y)));
                                        let p1 =
                                            map_pt(PixelPoint::new(a.x.max(b.x), a.y.min(b.y)));
                                        let p2 =
                                            map_pt(PixelPoint::new(a.x.max(b.x), a.y.max(b.y)));
                                        let p3 =
                                            map_pt(PixelPoint::new(a.x.min(b.x), a.y.max(b.y)));
                                        let mut pb = PathBuilder::stroke(px(sw));
                                        pb.move_to(p0);
                                        pb.line_to(p1);
                                        pb.line_to(p2);
                                        pb.line_to(p3);
                                        pb.close();
                                        if let Ok(path) = pb.build() {
                                            window.paint_path(path, col);
                                        }
                                    }
                                }
                                EditorTool::Ellipse => {
                                    if let (Some(&a), Some(&b)) =
                                        (mark.points.first(), mark.points.last())
                                    {
                                        let cx = (a.x + b.x) * 0.5;
                                        let cy = (a.y + b.y) * 0.5;
                                        let rx = ((b.x - a.x) * 0.5).abs();
                                        let ry = ((b.y - a.y) * 0.5).abs();
                                        if rx >= 1.0 && ry >= 1.0 {
                                            let steps = 48usize;
                                            let mut pb = PathBuilder::stroke(px(sw));
                                            pb.move_to(map_pt(PixelPoint::new(cx + rx, cy)));
                                            for i in 1..=steps {
                                                let th = (i as f32 / steps as f32)
                                                    * std::f32::consts::TAU;
                                                pb.line_to(map_pt(PixelPoint::new(
                                                    cx + rx * th.cos(),
                                                    cy + ry * th.sin(),
                                                )));
                                            }
                                            pb.close();
                                            if let Ok(path) = pb.build() {
                                                window.paint_path(path, col);
                                            }
                                        }
                                    }
                                }
                                EditorTool::Line | EditorTool::Dash => {
                                    if let (Some(&a), Some(&b)) =
                                        (mark.points.first(), mark.points.last())
                                    {
                                        let mut pb = PathBuilder::stroke(px(sw));
                                        if mark.tool == EditorTool::Dash {
                                            pb = pb.dash_array(&[px(sw * 3.0), px(sw * 2.0)]);
                                        }
                                        pb.move_to(map_pt(a));
                                        pb.line_to(map_pt(b));
                                        if let Ok(path) = pb.build() {
                                            window.paint_path(path, col);
                                        }
                                    }
                                }
                                EditorTool::Arrow => {
                                    if let (Some(&a), Some(&b)) =
                                        (mark.points.first(), mark.points.last())
                                    {
                                        let mut pb = PathBuilder::stroke(px(sw));
                                        pb.move_to(map_pt(a));
                                        pb.line_to(map_pt(b));
                                        let angle = (b.y - a.y).atan2(b.x - a.x);
                                        let len = (a.dist(b) * 0.6)
                                            .min(mark.line_width as f32 * 4.0 + 6.0);
                                        for wing in [
                                            angle - std::f32::consts::FRAC_PI_6,
                                            angle + std::f32::consts::FRAC_PI_6,
                                        ] {
                                            let tip = PixelPoint::new(
                                                b.x - wing.cos() * len,
                                                b.y - wing.sin() * len,
                                            );
                                            pb.move_to(map_pt(b));
                                            pb.line_to(map_pt(tip));
                                        }
                                        if let Ok(path) = pb.build() {
                                            window.paint_path(path, col);
                                        }
                                    }
                                }
                                EditorTool::Pen => {
                                    if let Some(&first) = mark.points.first() {
                                        let mut pb = PathBuilder::stroke(px(sw));
                                        pb.move_to(map_pt(first));
                                        if mark.points.len() == 1 {
                                            pb.line_to(map_pt(PixelPoint::new(
                                                first.x + 0.5,
                                                first.y + 0.5,
                                            )));
                                        } else {
                                            for &pt in &mark.points[1..] {
                                                pb.line_to(map_pt(pt));
                                            }
                                        }
                                        if let Ok(path) = pb.build() {
                                            window.paint_path(path, col);
                                        }
                                    }
                                }
                                EditorTool::Move
                                | EditorTool::Cover
                                | EditorTool::Text
                                | EditorTool::Step => {}
                            }
                        }
                    },
                );
            },
        )
        .absolute()
        .inset_0()
    }

    // 与 PNG 合成顺序一致，文字也必须位于实色遮盖下方。
    fn render_covers(&self, crop: PixelRect, viewport: SizeF) -> Vec<Div> {
        self.history
            .marks
            .iter()
            .chain(self.drawing.iter())
            .filter(|mark| mark.tool == EditorTool::Cover && mark.is_usable())
            .filter_map(|mark| {
                let rect = mark.rect_in(self.source_size)?;
                let left = rect.x.max(crop.x);
                let top = rect.y.max(crop.y);
                let width = rect.right().min(crop.right()) - left;
                let height = rect.bottom().min(crop.bottom()) - top;
                if width <= 0 || height <= 0 {
                    return None;
                }
                let r = scale_rect(
                    PixelRect::new(left, top, width, height),
                    self.source_size,
                    viewport,
                );
                Some(
                    div()
                        .absolute()
                        .left(px(r.x))
                        .top(px(r.y))
                        .w(px(r.width))
                        .h(px(r.height))
                        .bg(rgb(InkColor::Cover.hex())),
                )
            })
            .collect()
    }

    fn render_step_marks(&self, crop: PixelRect, viewport: SizeF) -> Div {
        let visible = scale_rect(crop, self.source_size, viewport);
        let sx = viewport.width / self.source_size.width.max(1) as f32;
        let sy = viewport.height / self.source_size.height.max(1) as f32;
        let scale_avg = (sx + sy) * 0.5;
        let marks: Vec<Div> = self
            .history
            .marks
            .iter()
            .filter(|m| m.tool == EditorTool::Step && m.is_usable())
            .filter_map(|m| {
                let center = m.step_center()?;
                let r = (m.step_radius * scale_avg).max(4.0);
                let halo = (step_halo_width(m.step_radius) * scale_avg).max(1.0);
                let outer_r = r + halo;
                let cx_local = center.x * sx - visible.x;
                let cy_local = center.y * sy - visible.y;
                let bg = Rgba {
                    r: m.color[0] as f32 / 255.0,
                    g: m.color[1] as f32 / 255.0,
                    b: m.color[2] as f32 / 255.0,
                    a: 1.0,
                };
                let is_near_white = m.color[0] > 230 && m.color[1] > 230 && m.color[2] > 230;
                let fg = if is_near_white {
                    rgb(0x18181c)
                } else {
                    rgb(0xffffff)
                };
                let label = m.step_number.to_string();
                let font_log = step_digit_font_size(r, label.len());
                Some(
                    div()
                        .absolute()
                        .left(px(cx_local - outer_r))
                        .top(px(cy_local - outer_r))
                        .size(px(outer_r * 2.0))
                        .rounded_full()
                        .bg(bg)
                        .border(px(halo))
                        .border_color(rgba(0xffffffeb))
                        .flex()
                        .items_center()
                        .justify_center()
                        .font_weight(FontWeight::BOLD)
                        .text_size(px(font_log))
                        .line_height(px(r * 2.0))
                        .text_color(fg)
                        .child(label),
                )
            })
            .collect();

        div()
            .absolute()
            .left(px(visible.x))
            .top(px(visible.y))
            .w(px(visible.width.max(1.0)))
            .h(px(visible.height.max(1.0)))
            .overflow_hidden()
            .children(marks)
    }

    fn render_text_marks(&self, viewport: SizeF) -> Vec<Div> {
        let sx = viewport.width / self.source_size.width.max(1) as f32;
        let sy = viewport.height / self.source_size.height.max(1) as f32;
        let scale_avg = (sx + sy) * 0.5;
        self.history
            .marks
            .iter()
            .filter(|m| m.tool == EditorTool::Text && m.is_usable())
            .filter_map(|m| {
                let &anchor = m.points.first()?;
                let col = Rgba {
                    r: m.color[0] as f32 / 255.0,
                    g: m.color[1] as f32 / 255.0,
                    b: m.color[2] as f32 / 255.0,
                    a: 1.0,
                };
                Some(
                    div()
                        .absolute()
                        .left(px(anchor.x * sx))
                        .top(px(anchor.y * sy))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_size(px((m.font_size as f32 * scale_avg).max(11.0)))
                        .text_color(col)
                        .child(m.text.clone()),
                )
            })
            .collect()
    }

    fn render_handles(&self, visible: RectF) -> Vec<Div> {
        let hit = HANDLE_HIT_SIZE;
        let vis = HANDLE_VISUAL_SIZE;
        Handle::ALL
            .into_iter()
            .map(|h| {
                let (ax, ay) = h.anchor();
                let left = visible.x + visible.width * ax - hit * 0.5;
                let top = visible.y + visible.height * ay - hit * 0.5;
                div()
                    .absolute()
                    .left(px(left))
                    .top(px(top))
                    .size(px(hit))
                    .flex()
                    .items_center()
                    .justify_center()
                    .cursor(h.cursor_style())
                    .child(
                        div()
                            .size(px(vis))
                            .rounded(px(2.0))
                            .bg(rgb(0xffffff))
                            .border_1()
                            .border_color(rgb(CAPTURE_HANDLE_RGB)),
                    )
            })
            .collect()
    }

    fn render_magnifier(&self, cursor: PixelPoint, viewport: SizeF) -> Div {
        let copy = ScreenshotCopy::for_lang(self.en);
        let picker_mode = self.mode == CaptureMode::ColorPicker;
        let src = viewport_to_source(cursor, viewport, self.source_size);
        let sx = src.x.round() as i32;
        let sy = src.y.round() as i32;
        let half = 5i32;
        let side = (half * 2 + 1) as usize;
        let cell = if picker_mode { 12.0f32 } else { 10.0f32 };
        let grid_px = side as f32 * cell;
        let mag_w = if picker_mode {
            grid_px.max(296.0) + 12.0
        } else {
            grid_px.max(132.0) + 10.0
        };
        let mag_h = if picker_mode {
            grid_px + 76.0
        } else {
            grid_px + 48.0
        };
        let (mx, my) = place_magnifier(cursor, viewport, SizeF::new(mag_w, mag_h), SAFE_MARGIN);
        let (grid, center_rgb) = render::sample_magnifier_grid(&self.source_rgba, sx, sy, half);
        let center_rgba = Rgba {
            r: center_rgb[0] as f32 / 255.0,
            g: center_rgb[1] as f32 / 255.0,
            b: center_rgb[2] as f32 / 255.0,
            a: 1.0,
        };
        let formatted = if picker_mode {
            self.color_format.format(center_rgb)
        } else {
            ColorFormat::Hex.format(center_rgb)
        };

        let grid_canvas = canvas(
            |_, _, _| {},
            move |bounds, _, window, _| {
                let ox = f32::from(bounds.origin.x);
                let oy = f32::from(bounds.origin.y);
                for (idx, &[r, g, b]) in grid.iter().enumerate() {
                    let gx = (idx % side) as f32;
                    let gy = (idx / side) as f32;
                    let col = Rgba {
                        r: r as f32 / 255.0,
                        g: g as f32 / 255.0,
                        b: b as f32 / 255.0,
                        a: 1.0,
                    };
                    window.paint_quad(fill(
                        Bounds::new(
                            point(px(ox + gx * cell), px(oy + gy * cell)),
                            size(px(cell), px(cell)),
                        ),
                        col,
                    ));
                }
                // 中心像素准星高亮框
                let cx = ox + half as f32 * cell;
                let cy = oy + half as f32 * cell;
                let mut pb = PathBuilder::stroke(px(1.5));
                pb.move_to(point(px(cx), px(cy)));
                pb.line_to(point(px(cx + cell), px(cy)));
                pb.line_to(point(px(cx + cell), px(cy + cell)));
                pb.line_to(point(px(cx), px(cy + cell)));
                pb.close();
                if let Ok(path) = pb.build() {
                    window.paint_path(path, rgb(CAPTURE_OUTLINE_RGB));
                }
            },
        )
        .w(px(grid_px))
        .h(px(grid_px));

        let card_bg = rgba(0x242221f2);
        let card_border = rgba(0xf4f0ed38);

        if picker_mode {
            div()
                .absolute()
                .left(px(mx))
                .top(px(my))
                .w(px(mag_w))
                .p(px(6.))
                .flex()
                .flex_col()
                .gap(px(6.))
                .rounded(px(10.))
                .bg(card_bg)
                .border_1()
                .border_color(card_border)
                .child(
                    div().w_full().flex().justify_center().child(
                        div()
                            .rounded(px(5.))
                            .overflow_hidden()
                            .border_1()
                            .border_color(rgba(0xf4f0ed2c))
                            .child(grid_canvas),
                    ),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(6.))
                        .px(px(2.))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(6.))
                                .min_w_0()
                                .child(
                                    div()
                                        .flex_none()
                                        .size(px(16.))
                                        .rounded(px(4.))
                                        .bg(center_rgba)
                                        .border_1()
                                        .border_color(rgba(0xf4f0ed55)),
                                )
                                .child(
                                    div()
                                        .font(code_font())
                                        .text_size(px(11.))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(rgb(0xeeedea))
                                        .whitespace_nowrap()
                                        .child(formatted),
                                ),
                        )
                        .child(
                            div()
                                .flex_none()
                                .px(px(5.))
                                .py(px(1.))
                                .rounded(px(4.))
                                .bg(rgba(0xf28c6930))
                                .font(code_font())
                                .text_size(px(9.))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(0xf28c69))
                                .child(self.color_format.badge()),
                        ),
                )
                .child(
                    div()
                        .w_full()
                        .flex()
                        .justify_center()
                        .px(px(2.))
                        .text_size(px(10.))
                        .text_color(rgb(0xc8c5bd))
                        .whitespace_nowrap()
                        .child(copy.color_picker_hint),
                )
        } else {
            div()
                .absolute()
                .left(px(mx))
                .top(px(my))
                .w(px(mag_w))
                .p(px(5.))
                .flex()
                .flex_col()
                .gap(px(4.))
                .rounded(px(8.))
                .bg(card_bg)
                .border_1()
                .border_color(card_border)
                .child(
                    div().w_full().flex().justify_center().child(
                        div()
                            .rounded(px(4.))
                            .overflow_hidden()
                            .border_1()
                            .border_color(rgba(0xf4f0ed28))
                            .child(grid_canvas),
                    ),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(4.))
                        .px(px(2.))
                        .font(code_font())
                        .text_size(px(10.))
                        .text_color(rgb(0xeeedea))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(4.))
                                .child(
                                    div()
                                        .size(px(10.))
                                        .rounded(px(3.))
                                        .bg(center_rgba)
                                        .border_1()
                                        .border_color(rgba(0xf4f0ed55)),
                                )
                                .child(formatted),
                        )
                        .child(div().text_color(rgb(0xc8c5bd)).child(format!("{sx},{sy}"))),
                )
                .child(
                    div()
                        .px(px(2.))
                        .text_size(px(9.5))
                        .text_color(rgb(0xc8c5bd))
                        .child(copy.magnifier_pick_hint),
                )
        }
    }

    fn render_chrome(
        &self,
        dock: DockPlacement,
        p: Palette,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let copy = ScreenshotCopy::for_lang(self.en);
        let en = self.en;
        let can_undo = !self.history.marks.is_empty();
        let can_redo = !self.history.undone.is_empty();
        let busy = self.busy;

        let tool_icon = |t: EditorTool| -> &'static [u8] {
            match t {
                EditorTool::Move => CURSOR01,
                EditorTool::Rect => RECTANGLE,
                EditorTool::Ellipse => CIRCLE,
                EditorTool::Arrow => ARROW_UP_RIGHT,
                EditorTool::Pen => PENCIL,
                EditorTool::Line => LINE_DIAG,
                EditorTool::Dash => DASHED_LINE,
                EditorTool::Mosaic => GRID_MOSAIC,
                EditorTool::Cover => VIEW_OFF,
                EditorTool::Text => TEXT,
                EditorTool::Step => STEP_BADGE,
            }
        };

        let icon_btn = |id: &'static str,
                        glyph: &'static [u8],
                        tip: SharedString,
                        selected: bool,
                        disabled: bool,
                        danger: bool| {
            let fg = if selected {
                p.brand
            } else if danger {
                p.muted
            } else {
                p.ink
            };
            div()
                .id(id)
                .flex_none()
                .flex()
                .items_center()
                .justify_center()
                .size(px(30.))
                .rounded(px(7.))
                .when(selected, |v| {
                    v.bg(p.nav_active).border_1().border_color(p.brand)
                })
                .when(disabled, |v| v.opacity(0.36))
                .when(!disabled, |v| {
                    v.cursor_pointer().hover(move |s| {
                        s.bg(p.hover)
                            .text_color(if danger { p.danger } else { p.brand })
                    })
                })
                .tooltip(move |w, cx| Tooltip::new(tip.clone()).build(w, cx))
                .child(svg().data(glyph).size(px(17.)).text_color(fg))
        };

        let divider = || div().w(px(1.)).h(px(16.)).mx(px(3.)).bg(p.line);

        let measured_slot = self.dock_measured_w.clone();
        let weak_editor = cx.weak_entity();
        let measure_canvas = canvas(
            move |bounds, _window, cx| {
                let measured = f32::from(bounds.size.width);
                if measured.is_finite() && measured > 100.0 {
                    let prev = measured_slot.get();
                    if prev.is_none_or(|old| (old - measured).abs() > 1.0) {
                        measured_slot.set(Some(measured));
                        let weak = weak_editor.clone();
                        cx.defer(move |cx| {
                            let _ = weak.update(cx, |_, cx| cx.notify());
                        });
                    }
                }
            },
            |_, _, _, _| {},
        )
        .absolute()
        .inset_0()
        .size_full();

        let mut main_strip = div()
            .relative()
            .flex()
            .items_center()
            .gap(px(2.))
            .p(px(4.))
            .rounded(px(12.))
            .bg(p.card)
            .border_1()
            .border_color(p.line)
            .shadow(vec![p.popover_shadow()])
            .child(measure_canvas)
            .child(
                icon_btn(
                    "cap-move",
                    CURSOR01,
                    format!(
                        "{} · {}",
                        EditorTool::Move.label(en),
                        EditorTool::Move.shortcut_key()
                    )
                    .into(),
                    self.tool == EditorTool::Move,
                    busy,
                    false,
                )
                .on_click(cx.listener(|this, _, _, cx| this.select_tool(EditorTool::Move, cx))),
            )
            .child(
                icon_btn("cap-reselect", CROP, copy.again.into(), false, busy, false)
                    .on_click(cx.listener(|this, _, _, cx| this.reselect(cx))),
            );

        for t in EditorTool::ANNOTATION_TOOLS {
            let id = match t {
                EditorTool::Rect => "cap-rect",
                EditorTool::Ellipse => "cap-ellipse",
                EditorTool::Arrow => "cap-arrow",
                EditorTool::Pen => "cap-pen",
                EditorTool::Line => "cap-line",
                EditorTool::Dash => "cap-dash",
                EditorTool::Mosaic => "cap-mosaic",
                EditorTool::Cover => "cap-cover",
                EditorTool::Text => "cap-text",
                EditorTool::Step => "cap-step",
                EditorTool::Move => "cap-move",
            };
            let active = self.tool == t;
            let tip: SharedString = if t == EditorTool::Cover {
                format!(
                    "{} ({}) · {}",
                    t.label(en),
                    t.shortcut_key(),
                    copy.cover_hint
                )
                .into()
            } else {
                format!("{} · {}", t.label(en), t.shortcut_key()).into()
            };
            main_strip = main_strip.child(
                icon_btn(id, tool_icon(t), tip, active, busy, false).on_click(cx.listener(
                    move |this, _, _, cx| {
                        let next = if this.tool == t { EditorTool::Move } else { t };
                        this.select_tool(next, cx);
                    },
                )),
            );
        }

        main_strip = main_strip
            .child(divider())
            .child(
                icon_btn(
                    "cap-undo",
                    UNDO02,
                    format!("{} · Ctrl+Z", copy.undo).into(),
                    false,
                    busy || !can_undo,
                    false,
                )
                .on_click(cx.listener(|this, _, _, cx| this.undo(cx))),
            )
            .child(
                icon_btn(
                    "cap-redo",
                    REDO02,
                    format!("{} · Ctrl+Y", copy.redo).into(),
                    false,
                    busy || !can_redo,
                    false,
                )
                .on_click(cx.listener(|this, _, _, cx| this.redo(cx))),
            )
            .child(divider())
            .child(
                div()
                    .id("cap-ocr")
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap(px(4.))
                    .h(px(30.))
                    .px(px(8.))
                    .rounded(px(7.))
                    .text_size(px(12.))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(p.ink)
                    .whitespace_nowrap()
                    .when(busy, |v| v.opacity(0.4))
                    .when(!busy, |v| {
                        v.cursor_pointer()
                            .hover(move |s| s.bg(p.hover).text_color(p.brand))
                    })
                    .tooltip(move |w, cx| Tooltip::new(copy.ocr_tip).build(w, cx))
                    .child(svg().data(OCR_SCAN).size(px(16.)).text_color(p.ink))
                    .child(copy.ocr_short)
                    .on_click(cx.listener(|this, _, w, cx| {
                        this.trigger_ocr(false, w, cx);
                    })),
            )
            .child(
                div()
                    .id("cap-color-picker")
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap(px(4.))
                    .h(px(30.))
                    .px(px(8.))
                    .rounded(px(7.))
                    .text_size(px(12.))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(p.ink)
                    .whitespace_nowrap()
                    .when(busy, |v| v.opacity(0.4))
                    .when(!busy, |v| {
                        v.cursor_pointer()
                            .hover(move |s| s.bg(p.hover).text_color(p.brand))
                    })
                    .tooltip(move |w, cx| Tooltip::new(copy.pick_color_tip).build(w, cx))
                    .child(svg().data(COLORPICKER).size(px(16.)).text_color(p.ink))
                    .child(copy.pick_color_short)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.enter_color_picker_mode(cx);
                    })),
            )
            .child({
                let rec_red = rgb(if self.dark {
                    RECORD_RED_DARK
                } else {
                    RECORD_RED_LIGHT
                });
                let rec_disabled = busy
                    || self.text_draft.is_some()
                    || recording_overlay::is_active()
                    || scroll_overlay::is_active();
                div()
                    .id("cap-record")
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap(px(4.))
                    .h(px(30.))
                    .px(px(8.))
                    .rounded(px(7.))
                    .text_size(px(12.))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(p.ink)
                    .whitespace_nowrap()
                    .when(rec_disabled, |v| v.opacity(0.4))
                    .when(!rec_disabled, |v| {
                        v.cursor_pointer()
                            .hover(move |s| s.bg(p.hover).text_color(rec_red))
                    })
                    .tooltip(move |w, cx| Tooltip::new(copy.record_tip).build(w, cx))
                    .child(svg().data(RECORD_CIRCLE).size(px(16.)).text_color(rec_red))
                    .child(copy.record_short)
                    .on_click(cx.listener(|this, _, w, cx| {
                        this.trigger_recording(w, cx);
                    }))
            })
            .child({
                let scroll_orange = rgb(READY_ORANGE_RGB);
                let scroll_disabled = busy
                    || self.text_draft.is_some()
                    || recording_overlay::is_active()
                    || scroll_overlay::is_active();
                div()
                    .id("cap-scroll")
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap(px(4.))
                    .h(px(30.))
                    .px(px(8.))
                    .rounded(px(7.))
                    .text_size(px(12.))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(p.ink)
                    .whitespace_nowrap()
                    .when(scroll_disabled, |v| v.opacity(0.4))
                    .when(!scroll_disabled, |v| {
                        v.cursor_pointer()
                            .hover(move |s| s.bg(p.hover).text_color(scroll_orange))
                    })
                    .tooltip(move |w, cx| Tooltip::new(copy.scroll_tip).build(w, cx))
                    .child(
                        svg()
                            .data(SCROLL_LONG)
                            .size(px(16.))
                            .text_color(scroll_orange),
                    )
                    .child(copy.scroll_short)
                    .on_click(cx.listener(|this, _, w, cx| {
                        this.trigger_scroll_capture(w, cx);
                    }))
            })
            .child(
                div()
                    .id("cap-pin")
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap(px(4.))
                    .h(px(30.))
                    .px(px(8.))
                    .rounded(px(7.))
                    .text_size(px(12.))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(p.ink)
                    .whitespace_nowrap()
                    .when(busy, |v| v.opacity(0.4))
                    .when(!busy, |v| {
                        v.cursor_pointer()
                            .hover(move |s| s.bg(p.hover).text_color(p.brand))
                    })
                    .child(svg().data(PIN).size(px(16.)).text_color(p.ink))
                    .child(copy.pin_short)
                    .on_click(cx.listener(|this, _, w, cx| {
                        this.trigger_export(ExportTarget::Pin, w, cx);
                    })),
            )
            .child(
                div()
                    .id("cap-save")
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap(px(4.))
                    .h(px(30.))
                    .px(px(8.))
                    .rounded(px(7.))
                    .text_size(px(12.))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(p.ink)
                    .whitespace_nowrap()
                    .when(busy, |v| v.opacity(0.4))
                    .when(!busy, |v| {
                        v.cursor_pointer()
                            .hover(move |s| s.bg(p.hover).text_color(p.brand))
                    })
                    .child(svg().data(DOWNLOAD01).size(px(16.)).text_color(p.ink))
                    .child(copy.save_short)
                    .on_click(cx.listener(|this, _, w, cx| {
                        this.trigger_export(ExportTarget::SavePng, w, cx);
                    })),
            )
            .child(divider())
            .child(
                icon_btn(
                    "cap-cancel",
                    CANCEL01,
                    format!("{} · Esc", copy.cancel).into(),
                    false,
                    busy,
                    true,
                )
                .on_click(cx.listener(|this, _, w, cx| this.close_editor(w, cx))),
            )
            .child(
                div()
                    .id("cap-copy")
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap(px(4.))
                    .h(px(30.))
                    .px(px(10.))
                    .rounded(px(7.))
                    .bg(p.brand)
                    .text_size(px(12.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(p.switch_fg)
                    .whitespace_nowrap()
                    .when(busy, |v| v.opacity(0.4))
                    .when(!busy, |v| v.cursor_pointer().hover(|s| s.opacity(0.92)))
                    .child(svg().data(TICK02).size(px(16.)).text_color(p.switch_fg))
                    .child(copy.copy_short)
                    .on_click(cx.listener(|this, _, w, cx| {
                        this.trigger_export(ExportTarget::Clipboard, w, cx);
                    })),
            );

        let options_strip = self.tool.has_options().then(|| {
            let (label, cur_val, min_v, max_v, step) = match self.tool {
                EditorTool::Mosaic => (copy.pixels, self.mosaic_size, MOSAIC_MIN, MOSAIC_MAX, 2u32),
                EditorTool::Text | EditorTool::Step => {
                    (copy.font_size, self.font_size, FONT_MIN, FONT_MAX, 2u32)
                }
                _ => (copy.stroke, self.line_width, STROKE_MIN, STROKE_MAX, 1u32),
            };
            let tool_now = self.tool;
            let mut strip = div()
                .flex()
                .items_center()
                .gap(px(6.))
                .px(px(8.))
                .py(px(4.))
                .rounded(px(10.))
                .bg(p.card)
                .border_1()
                .border_color(p.line)
                .shadow(vec![p.popover_shadow()])
                .child(
                    div()
                        .text_size(px(11.))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(p.muted)
                        .child(label),
                )
                .child(
                    div()
                        .id("cap-val-dec")
                        .size(px(22.))
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded(px(6.))
                        .bg(p.track)
                        .text_color(p.ink)
                        .cursor_pointer()
                        .hover(move |s| s.bg(p.hover))
                        .child("−")
                        .on_click(cx.listener(move |this, _, _, cx| {
                            match tool_now {
                                EditorTool::Mosaic => {
                                    this.mosaic_size =
                                        this.mosaic_size.saturating_sub(step).max(min_v);
                                }
                                EditorTool::Text | EditorTool::Step => {
                                    this.font_size = this.font_size.saturating_sub(step).max(min_v);
                                }
                                _ => {
                                    this.line_width =
                                        this.line_width.saturating_sub(step).max(min_v);
                                }
                            }
                            cx.notify();
                        })),
                )
                .child(
                    div()
                        .w(px(36.))
                        .text_center()
                        .font(code_font())
                        .text_size(px(11.))
                        .text_color(p.ink)
                        .child(format!("{cur_val}px")),
                )
                .child(
                    div()
                        .id("cap-val-inc")
                        .size(px(22.))
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded(px(6.))
                        .bg(p.track)
                        .text_color(p.ink)
                        .cursor_pointer()
                        .hover(move |s| s.bg(p.hover))
                        .child("+")
                        .on_click(cx.listener(move |this, _, _, cx| {
                            match tool_now {
                                EditorTool::Mosaic => {
                                    this.mosaic_size = (this.mosaic_size + step).min(max_v);
                                }
                                EditorTool::Text | EditorTool::Step => {
                                    this.font_size = (this.font_size + step).min(max_v);
                                }
                                _ => {
                                    this.line_width = (this.line_width + step).min(max_v);
                                }
                            }
                            cx.notify();
                        })),
                )
                .child(divider());

            if self.tool == EditorTool::Mosaic {
                strip = strip.child(
                    div()
                        .text_size(px(11.))
                        .text_color(p.muted)
                        .child(copy.mosaic_hint),
                );
            } else {
                for c in InkColor::ALL {
                    let chosen = self.color == c;
                    let swatch_id = match c {
                        InkColor::Red => "cap-c-red",
                        InkColor::Blue => "cap-c-blue",
                        InkColor::Gold => "cap-c-gold",
                        InkColor::White => "cap-c-white",
                        InkColor::Green => "cap-c-green",
                        InkColor::Cover => "cap-c-cover",
                    };
                    let swatch_tip = c.label(en);
                    strip = strip.child(
                        div()
                            .id(swatch_id)
                            .size(px(22.))
                            .flex()
                            .items_center()
                            .justify_center()
                            .rounded_full()
                            .cursor_pointer()
                            .when(chosen, |v| v.border_2().border_color(p.ink))
                            .tooltip(move |w, cx| Tooltip::new(swatch_tip).build(w, cx))
                            .child(
                                div()
                                    .size(px(14.))
                                    .rounded_full()
                                    .bg(rgb(c.hex()))
                                    .border_1()
                                    .border_color(p.line),
                            )
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.color = c;
                                cx.notify();
                            })),
                    );
                }
            }

            let _ = en;
            strip
        });

        let mut wrapper = div()
            .id("capture-chrome")
            .absolute()
            .left(px(dock.left))
            .top(px(dock.top))
            .flex()
            .flex_col()
            .items_end()
            .gap(px(6.))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_mouse_up(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation());

        if dock.reverse {
            if let Some(opt) = options_strip {
                wrapper = wrapper.child(opt);
            }
            wrapper = wrapper.child(main_strip);
        } else {
            wrapper = wrapper.child(main_strip);
            if let Some(opt) = options_strip {
                wrapper = wrapper.child(opt);
            }
        }
        wrapper
    }
}

impl Render for ScreenshotEditor {
    fn render(&mut self, w: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = Palette::new(self.dark);
        let copy = ScreenshotCopy::for_lang(self.en);
        let viewport = Self::viewport_size(w);
        let cursor_pos = self.current_cursor_logical(viewport);

        if self.mode == CaptureMode::ColorPicker {
            let mut stage =
                div()
                    .id("color-picker-stage")
                    .relative()
                    .size_full()
                    .overflow_hidden()
                    .font(ui_font())
                    .text_size(px(BASE))
                    .cursor(CursorStyle::Crosshair)
                    .track_focus(&self.focus)
                    .on_modifiers_changed(cx.listener(|this, e: &ModifiersChangedEvent, _, cx| {
                        this.on_stage_modifiers_changed(e, cx)
                    }))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, e: &MouseDownEvent, w, cx| {
                            this.on_stage_mouse_down(e, w, cx)
                        }),
                    )
                    .on_mouse_down(
                        MouseButton::Right,
                        cx.listener(|this, e: &MouseDownEvent, w, cx| {
                            this.on_stage_mouse_down(e, w, cx)
                        }),
                    )
                    .on_mouse_move(cx.listener(|this, e: &MouseMoveEvent, w, cx| {
                        this.on_stage_mouse_move(e, w, cx)
                    }))
                    .child(
                        img(self.base_render.clone())
                            .absolute()
                            .inset_0()
                            .size_full()
                            .object_fit(ObjectFit::Fill),
                    );

            if let Some(cursor) = cursor_pos {
                stage = stage.child(self.render_magnifier(cursor, viewport));
            }
            if let Some((is_err, ref msg)) = self.status_msg {
                stage = stage.child(
                    div()
                        .absolute()
                        .top(px(20.))
                        .left(px((viewport.width - 360.0).max(SAFE_MARGIN) * 0.5))
                        .w(px(360.0_f32.min(viewport.width - 2.0 * SAFE_MARGIN)))
                        .flex()
                        .justify_center()
                        .child(
                            div()
                                .px(px(14.))
                                .py(px(6.))
                                .rounded(px(10.))
                                .bg(p.card)
                                .border_1()
                                .border_color(if is_err { p.danger } else { p.line })
                                .shadow(vec![p.popover_shadow()])
                                .text_size(px(SMALL))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(if is_err { p.danger } else { p.ink })
                                .child(msg.clone()),
                        ),
                );
            }
            return stage;
        }

        let region = self.active_region();
        let highlight_rect = region.or(self.suggestion);
        let show_chrome =
            self.crop.is_some() && self.draft_crop.is_none() && !self.peek && !self.chrome_hidden;

        let bar_w = effective_dock_bar_width(self.en, self.dock_measured_w.get(), viewport.width);
        let bar_size = SizeF::new(bar_w, 38.0);
        let opt_size = SizeF::new(280.0, 34.0);
        let dock_place = if show_chrome && let Some(crop) = self.crop {
            let vis = scale_rect(crop, self.source_size, viewport);
            let mut place = place_dock(vis, viewport, bar_size, opt_size, PANEL_GAP, SAFE_MARGIN);
            // 当选项栏在上方时，整体向上预留选项栏高度以便 main_strip 保持对齐
            if place.reverse && self.tool.has_options() {
                place.top = (place.top - opt_size.height - 6.0).max(SAFE_MARGIN);
            }
            Some(place)
        } else {
            None
        };

        let size_badge = region
            .filter(|r| !self.peek && !self.chrome_hidden && r.width > 0 && r.height > 0)
            .map(|r| {
                let vis = scale_rect(r, self.source_size, viewport);
                let (bx, by) = place_size_badge(
                    vis,
                    viewport,
                    SizeF::new(104.0, 24.0),
                    dock_place,
                    bar_size,
                    PANEL_GAP,
                    SAFE_MARGIN,
                );
                div()
                    .absolute()
                    .left(px(bx))
                    .top(px(by))
                    .h(px(24.))
                    .px(px(8.))
                    .flex()
                    .items_center()
                    .rounded(px(6.))
                    .bg(rgba(CAPTURE_INFO_RGBA))
                    .font(code_font())
                    .text_size(px(12.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(rgb(0xffffff))
                    .child(format!("{} × {} px", r.width, r.height))
            });

        let show_magnifier = self.is_magnifier_visible(viewport);

        let stage_cursor = if self.crop.is_some() && self.tool == EditorTool::Move {
            CursorStyle::PointingHand
        } else {
            CursorStyle::Crosshair
        };

        let mut stage = div()
            .id("screenshot-stage")
            .relative()
            .size_full()
            .overflow_hidden()
            .font(ui_font())
            .text_size(px(BASE))
            .cursor(stage_cursor)
            .track_focus(&self.focus)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, e: &MouseDownEvent, w, cx| this.on_stage_mouse_down(e, w, cx)),
            )
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|this, e: &MouseDownEvent, w, cx| this.on_stage_mouse_down(e, w, cx)),
            )
            .on_mouse_move(
                cx.listener(|this, e: &MouseMoveEvent, w, cx| this.on_stage_mouse_move(e, w, cx)),
            )
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, e: &MouseUpEvent, w, cx| this.on_stage_mouse_up(e, w, cx)),
            )
            .on_scroll(cx.listener(|this, e: &ScrollEvent, _, cx| this.on_stage_scroll(e, cx)))
            // 冻结桌面底图
            .child(
                img(self.base_render.clone())
                    .absolute()
                    .inset_0()
                    .size_full()
                    .object_fit(ObjectFit::Fill),
            )
            // 暗遮罩 + 3px 实线高亮框
            .child(self.render_scrim_and_frame(highlight_rect, viewport));

        // 实时标注渲染层
        if let Some(r) = region {
            stage = stage.child(self.render_annotations_canvas(r, viewport));
            stage = stage
                .child(self.render_step_marks(r, viewport))
                .children(self.render_text_marks(viewport))
                .children(self.render_covers(r, viewport));
        }

        // 8 方向控制柄
        if show_chrome && let Some(crop) = self.crop {
            let vis = scale_rect(crop, self.source_size, viewport);
            stage = stage.children(self.render_handles(vis));
        }

        // 正在输入的文字标注框（完整支持中文 IME）
        if let Some(ref draft) = self.text_draft {
            let sx = viewport.width / self.source_size.width.max(1) as f32;
            let sy = viewport.height / self.source_size.height.max(1) as f32;
            let tx = (draft.anchor_source.x * sx)
                .clamp(SAFE_MARGIN, (viewport.width - 260.0).max(SAFE_MARGIN));
            let ty = (draft.anchor_source.y * sy)
                .clamp(SAFE_MARGIN, (viewport.height - 44.0).max(SAFE_MARGIN));
            stage = stage.child(
                div()
                    .id("cap-text-draft")
                    .absolute()
                    .left(px(tx))
                    .top(px(ty))
                    .min_w(px(220.))
                    .max_w(px(420.))
                    .px(px(8.))
                    .py(px(4.))
                    .rounded(px(CONTROL))
                    .bg(p.card)
                    .border_2()
                    .border_color(rgb(self.color.hex()))
                    .shadow(vec![p.popover_shadow()])
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_mouse_up(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(
                        Input::new(&draft.input)
                            .appearance(false)
                            .bordered(false)
                            .text_size(px(self.font_size as f32 * 0.75)),
                    ),
            );
        }

        // 尺寸角标
        if let Some(badge) = size_badge {
            stage = stage.child(badge);
        }

        // 像素放大镜 + 坐标 + RGB 色值 + C 取色提示
        if show_magnifier && let Some(cursor) = cursor_pos {
            stage = stage.child(self.render_magnifier(cursor, viewport));
        }

        // 顶部提示胶囊（未选区前）
        if region.is_none() {
            let hint_text = if self.suggestion.is_some() {
                copy.confirm_hint
            } else {
                copy.select_hint
            };
            stage = stage.child(
                div()
                    .absolute()
                    .top(px(16.))
                    .left(px((viewport.width - 440.0).max(SAFE_MARGIN) * 0.5))
                    .w(px(440.0_f32.min(viewport.width - 2.0 * SAFE_MARGIN)))
                    .flex()
                    .justify_center()
                    .child(
                        div()
                            .px(px(14.))
                            .py(px(6.))
                            .rounded_full()
                            .bg(rgba(CAPTURE_INFO_RGBA))
                            .text_size(px(12.))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(rgb(0xffffff))
                            .child(hint_text),
                    ),
            );
        }

        // 浮动毛玻璃标注工具条
        if let Some(dock) = dock_place {
            stage = stage.child(self.render_chrome(dock, p, cx));
        }

        // 收起工具栏后的恢复按钮
        if self.chrome_hidden && !self.peek {
            stage = stage.child(
                div()
                    .id("cap-restore-chrome")
                    .absolute()
                    .top(px(16.))
                    .left(px((viewport.width - 140.0).max(SAFE_MARGIN) * 0.5))
                    .px(px(12.))
                    .py(px(6.))
                    .rounded_full()
                    .bg(rgba(CAPTURE_INFO_RGBA))
                    .text_size(px(12.))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(rgb(0xffffff))
                    .cursor_pointer()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.chrome_hidden = false;
                        cx.notify();
                    }))
                    .child(copy.expand),
            );
        }

        // 状态或错误提示条
        if let Some((is_err, ref msg)) = self.status_msg {
            stage = stage.child(
                div()
                    .absolute()
                    .top(px(56.))
                    .left(px((viewport.width - 360.0).max(SAFE_MARGIN) * 0.5))
                    .w(px(360.0_f32.min(viewport.width - 2.0 * SAFE_MARGIN)))
                    .flex()
                    .justify_center()
                    .child(
                        div()
                            .px(px(14.))
                            .py(px(6.))
                            .rounded(px(10.))
                            .bg(p.card)
                            .border_1()
                            .border_color(if is_err { p.danger } else { p.line })
                            .shadow(vec![p.popover_shadow()])
                            .text_size(px(SMALL))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(if is_err { p.danger } else { p.ink })
                            .child(msg.clone()),
                    ),
            );
        }

        stage
    }
}

#[cfg(test)]
mod tests {
    use super::{effective_dock_bar_width, estimated_dock_bar_width};
    use crate::screenshot::geometry::{PANEL_GAP, RectF, SAFE_MARGIN, SizeF, place_dock};

    #[test]
    fn dock_bar_width_calibration_prefers_measured_and_clamps_to_viewport() {
        assert_eq!(estimated_dock_bar_width(false), 984.0);
        assert_eq!(estimated_dock_bar_width(true), 1050.0);

        // 无实测值时使用安全初始估算，有实测值时立即自校准到真实渲染宽
        assert_eq!(effective_dock_bar_width(false, None, 1920.0), 984.0);
        assert_eq!(effective_dock_bar_width(true, None, 1920.0), 1050.0);
        assert_eq!(
            effective_dock_bar_width(false, Some(1012.5), 1920.0),
            1012.5
        );
        // 忽略非法或过小实测值，并钳位到视口安全宽度内
        assert_eq!(
            effective_dock_bar_width(false, Some(f32::NAN), 1920.0),
            984.0
        );
        assert_eq!(effective_dock_bar_width(false, Some(40.0), 1920.0), 984.0);
        assert_eq!(
            effective_dock_bar_width(true, Some(1100.0), 1000.0),
            1000.0 - 2.0 * SAFE_MARGIN
        );

        // 贴屏幕最右侧选区：结合实测宽度定位后最右端严格不越界
        let viewport = SizeF::new(1920.0, 1080.0);
        let actual_w = 1018.4;
        let bar = SizeF::new(
            effective_dock_bar_width(false, Some(actual_w), viewport.width),
            38.0,
        );
        let right_edge_crop = RectF {
            x: 1560.0,
            y: 260.0,
            width: 360.0,
            height: 300.0,
        };
        let place = place_dock(
            right_edge_crop,
            viewport,
            bar,
            SizeF::new(280.0, 34.0),
            PANEL_GAP,
            SAFE_MARGIN,
        );
        assert!(place.left >= SAFE_MARGIN);
        assert!(place.left + actual_w <= viewport.width - SAFE_MARGIN);
    }
}
