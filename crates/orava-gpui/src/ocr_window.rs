//! 极简独立 OCR「识别结果」选字浮窗：
//! - 单例窗口，再次触发时复用并更新内容置顶，关闭销毁释放资源且绝不退出主进程
//! - 绝不预先覆盖用户当前剪贴板；支持鼠标自由拖选局部文字按 Ctrl+C 直接复制、修改错字与中文 IME
//! - 底部仅保留 3 个极简控件：「合并换行」开关、「复制全部」主按钮、「关闭」按钮（绝无「入库」等概念）
//! - 外观严格对齐 `docs/ui-design.md` §3.1 暖灰磨砂圆角与 §5.2.1 嵌套圆角公式

use crate::{
    cards::{self, Action},
    icons::CANCEL01,
    native,
    theme::{
        BASE, CARD_RADIUS, CONTROL, Palette, RADIUS, SETTINGS_SHADOW_INSET, SMALL,
        nested_corner_radius, sync_component_theme, ui_font,
    },
};
use gpui::{prelude::*, *};
use gpui_component::{
    Root,
    input::{Textarea, TextareaState},
};
use orava_platform::screenshot::ScreenRect;
use std::{
    cell::{Cell, RefCell},
    sync::{Arc, mpsc::Sender},
};

pub const OCR_WIN_W: f32 = 520.0;
pub const OCR_WIN_H: f32 = 360.0;
pub const OCR_MIN_W: f32 = 400.0;
pub const OCR_MIN_H: f32 = 280.0;
const OCR_SHADOW_INSET: f32 = SETTINGS_SHADOW_INSET;

thread_local! {
    static OCR_HANDLE: RefCell<Option<WindowHandle<Root>>> = const { RefCell::new(None) };
    static OCR_VIEW: RefCell<Option<WeakEntity<OcrResultWindow>>> = const { RefCell::new(None) };
    static OCR_OPENING: Cell<bool> = const { Cell::new(false) };
    static PENDING_OCR: RefCell<Option<(String, bool, bool)>> = const { RefCell::new(None) };
}

pub fn clear_if_ocr_window(id: WindowId) -> bool {
    OCR_HANDLE.with(|cell| {
        let mut slot = cell.borrow_mut();
        if slot.as_ref().is_some_and(|h| h.window_id() == id) {
            *slot = None;
            OCR_VIEW.with(|v| *v.borrow_mut() = None);
            true
        } else {
            false
        }
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OcrWindowCopy {
    pub title: &'static str,
    pub merge_lines: &'static str,
    pub copy_all: &'static str,
    pub close: &'static str,
    pub copied_toast: &'static str,
    pub window_title: &'static str,
}

pub const fn ocr_window_copy(en: bool) -> OcrWindowCopy {
    if en {
        OcrWindowCopy {
            title: "Recognized text",
            merge_lines: "Merge lines",
            copy_all: "Copy all",
            close: "Close",
            copied_toast: "Copied recognized text",
            window_title: "Orava · Recognized text",
        }
    } else {
        OcrWindowCopy {
            title: "识别结果",
            merge_lines: "合并换行",
            copy_all: "复制全部",
            close: "关闭",
            copied_toast: "已复制识别文字",
            window_title: "Orava · 识别结果",
        }
    }
}

/// 纯函数：将多行 OCR 原始文本合并为以单个空格连接的段落文本（去除首尾空白并跳过纯空行）。
pub fn merge_ocr_newlines(raw: &str) -> String {
    raw.lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

/// 纯函数：安全切换「合并换行」状态。
/// - 开启时：先将用户当前编辑过的正文保存为未合并备份，再返回合并结果并记录快照；
/// - 关闭时：仅当正文与合并快照完全一致（未手工改字）才恢复原分行文本；若用户在合并态修改了错字，
///   保留其修改后的正文，绝不悄悄用旧 OCR 文本覆盖用户改动。
pub(crate) fn toggle_ocr_merge_text(
    current_text: &str,
    original_text: &mut String,
    merged_snapshot: &mut Option<String>,
    merge_newlines: &mut bool,
) -> Option<String> {
    if !*merge_newlines {
        *original_text = current_text.to_owned();
        let merged = merge_ocr_newlines(current_text);
        *merged_snapshot = Some(merged.clone());
        *merge_newlines = true;
        Some(merged)
    } else {
        *merge_newlines = false;
        let unmodified_since_merge = merged_snapshot.as_deref() == Some(current_text);
        *merged_snapshot = None;
        if unmodified_since_merge {
            Some(original_text.clone())
        } else {
            *original_text = current_text.to_owned();
            None
        }
    }
}

/// 纯函数：生成识别结果字数与行数摘要（不含换行符）。
pub fn ocr_text_stats(text: &str, en: bool) -> String {
    let chars = text.chars().filter(|c| !matches!(c, '\r' | '\n')).count();
    let lines = text.lines().filter(|l| !l.trim().is_empty()).count();
    if en {
        let c_unit = if chars == 1 { "char" } else { "chars" };
        let l_unit = if lines == 1 { "line" } else { "lines" };
        format!("{chars} {c_unit} · {lines} {l_unit}")
    } else {
        format!("{chars} 字 · {lines} 行")
    }
}

/// 纯函数：在目标显示器物理工作区内安全居中计算 OCR 浮窗物理像素矩形（支持多屏异 DPI 与负坐标副屏）。
pub(crate) fn compute_ocr_window_rect(work: ScreenRect, scale: f32) -> ScreenRect {
    let s = scale.clamp(1.0, 4.0);
    let pad = 2.0 * OCR_SHADOW_INSET;
    let phys_w = (((OCR_WIN_W + pad) * s).round() as u32).min(work.width.max(1));
    let phys_h = (((OCR_WIN_H + pad) * s).round() as u32).min(work.height.max(1));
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

/// 打开或复用单例 OCR「识别结果」选字浮窗。绝不预先覆盖系统剪贴板。
pub fn open_or_update(actions: Sender<Action>, text: String, dark: bool, en: bool, cx: &mut App) {
    let existing_handle = OCR_HANDLE.with(|cell| *cell.borrow());
    let existing_view = OCR_VIEW.with(|cell| cell.borrow().clone());
    if let (Some(handle), Some(weak)) = (existing_handle, existing_view) {
        let updated = cx
            .update_window(*handle, |_, window, cx| {
                if let Some(view) = weak.upgrade() {
                    view.update(cx, |this, cx| {
                        this.update_content(text.clone(), dark, en, window, cx);
                    });
                    native::bring_to_front(window);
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
        OCR_HANDLE.with(|cell| *cell.borrow_mut() = None);
        OCR_VIEW.with(|cell| *cell.borrow_mut() = None);
    }

    if OCR_OPENING.with(|f| f.replace(true)) {
        PENDING_OCR.with(|slot| {
            *slot.borrow_mut() = Some((text, dark, en));
        });
        return;
    }

    let (cx_pos, cy_pos) = native::cursor_physical_pos();
    let (work, dpi) = native::monitor_work_area_for_point(cx_pos, cy_pos);
    let phys_rect = compute_ocr_window_rect(work, dpi);
    let scale = dpi.clamp(1.0, 4.0);
    let pad = 2.0 * OCR_SHADOW_INSET;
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
    let copy = ocr_window_copy(en);

    let task = cx.open_window(
        WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            window_min_size: Some(size(px(OCR_MIN_W + pad), px(OCR_MIN_H + pad))),
            titlebar: None,
            kind: WindowKind::PopUp,
            is_resizable: true,
            is_minimizable: false,
            is_movable: true,
            show: false,
            focus: true,
            window_background: WindowBackgroundAppearance::Transparent,
            ..Default::default()
        },
        move |window, cx| {
            window.set_window_title(copy.window_title);
            native::configure_tool_window(
                window,
                phys_rect,
                true,
                true,
                OCR_MIN_W + pad,
                OCR_MIN_H + pad,
            );
            let view = cx.new(|cx| OcrResultWindow::new(actions, text, dark, en, window, cx));
            OCR_VIEW.with(|slot| *slot.borrow_mut() = Some(view.downgrade()));
            cx.new(|cx| Root::new(view, window, cx).bg(transparent_black()))
        },
    );

    cx.spawn(async move |cx| {
        let opened = task.await;
        OCR_OPENING.with(|f| f.set(false));
        if let Ok(handle) = opened {
            OCR_HANDLE.with(|cell| *cell.borrow_mut() = Some(handle));
            if let Some((latest_text, latest_dark, latest_en)) =
                PENDING_OCR.with(|slot| slot.borrow_mut().take())
            {
                let weak = OCR_VIEW.with(|cell| cell.borrow().clone());
                let _ = cx.update_window(handle.into(), |_, window, cx| {
                    if let Some(view) = weak.and_then(|w| w.upgrade()) {
                        view.update(cx, |this, cx| {
                            this.update_content(latest_text, latest_dark, latest_en, window, cx);
                        });
                    }
                    native::bring_to_front(window);
                    window.activate_window();
                });
            }
        } else {
            PENDING_OCR.with(|slot| *slot.borrow_mut() = None);
        }
    })
    .detach();
}

struct OcrResultWindow {
    _keys: Subscription,
    actions: Sender<Action>,
    original_text: String,
    merged_snapshot: Option<String>,
    merge_newlines: bool,
    textarea: Entity<TextareaState>,
    brand_icon: Arc<Image>,
    dark: bool,
    en: bool,
}

impl OcrResultWindow {
    fn new(
        actions: Sender<Action>,
        text: String,
        dark: bool,
        en: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        sync_component_theme(dark, Some(window), cx);
        let textarea = cx.new(|cx| TextareaState::new(window, cx));
        textarea.update(cx, |state, cx| {
            state.set_value(text.clone(), window, cx);
            state.focus(window, cx);
        });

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
            original_text: text,
            merged_snapshot: None,
            merge_newlines: false,
            textarea,
            brand_icon: cards::png(cards::ICON.to_vec()),
            dark,
            en,
        }
    }

    fn update_content(
        &mut self,
        text: String,
        dark: bool,
        en: bool,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.dark = dark;
        self.en = en;
        self.original_text = text.clone();
        self.merged_snapshot = None;
        self.merge_newlines = false;
        sync_component_theme(dark, Some(w), cx);
        w.set_window_title(ocr_window_copy(en).window_title);
        self.textarea.update(cx, |state, cx| {
            state.set_value(text, w, cx);
            state.focus(w, cx);
        });
        cx.notify();
    }

    fn toggle_merge_newlines(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let current = self.textarea.read(cx).value().to_string();
        if let Some(next_text) = toggle_ocr_merge_text(
            &current,
            &mut self.original_text,
            &mut self.merged_snapshot,
            &mut self.merge_newlines,
        ) {
            self.textarea.update(cx, |state, cx| {
                state.set_value(next_text, w, cx);
            });
        }
        cx.notify();
    }

    fn copy_all_and_close(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let text = self.textarea.read(cx).value().to_string();
        let is_empty = text.is_empty();
        let toast = ocr_window_copy(self.en).copied_toast.to_owned();
        let _ = self.actions.send(Action::CopyTextDirect {
            text,
            paste: false,
            toast: Some(toast),
            record_in_history: true,
        });
        if !is_empty {
            w.remove_window();
        }
    }

    fn on_key(&mut self, event: &KeystrokeEvent, w: &mut Window, cx: &mut Context<Self>) {
        if event.keystroke.key.eq_ignore_ascii_case("escape") {
            if self.textarea.read(cx).is_composing() {
                return;
            }
            cx.stop_propagation();
            w.remove_window();
        }
    }
}

impl Render for OcrResultWindow {
    fn render(&mut self, _w: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = Palette::new(self.dark);
        let copy = ocr_window_copy(self.en);
        let current_text = self.textarea.read(cx).value().to_string();
        let stats = ocr_text_stats(&current_text, self.en);
        let merged = self.merge_newlines;

        // §5.2.1 嵌套圆角：父壳 R=20，1px 描边 + 12px 内边距 => d=13，严格对齐公式
        let body_r = nested_corner_radius(RADIUS, CARD_RADIUS, 13.0, 160.0);
        let btn_r = nested_corner_radius(RADIUS, CONTROL, 13.0, 30.0);
        let close_r = nested_corner_radius(RADIUS, CONTROL, 9.0, 26.0);

        div()
            .size_full()
            .p(px(OCR_SHADOW_INSET))
            .font(ui_font())
            .text_size(px(BASE))
            .text_color(p.ink)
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
                    // 顶部自定义标题栏（可拖动）
                    .child(
                        div()
                            .id("ocr-titlebar")
                            .flex_none()
                            .h(px(42.))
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
                                    .child(
                                        img(self.brand_icon.clone()).size(px(18.)).rounded(px(4.)),
                                    )
                                    .child(
                                        div()
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_size(px(BASE))
                                            .text_color(p.ink)
                                            .child(copy.title),
                                    )
                                    .child(
                                        div()
                                            .px(px(6.))
                                            .py(px(1.))
                                            .rounded_full()
                                            .bg(p.track)
                                            .text_size(px(10.5))
                                            .text_color(p.muted)
                                            .child(stats),
                                    ),
                            )
                            .child(
                                div()
                                    .id("ocr-win-close-x")
                                    .flex_none()
                                    .size(px(26.))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .rounded(px(close_r))
                                    .cursor_pointer()
                                    .hover(move |s| s.bg(p.hover))
                                    .active(move |s| s.bg(p.pressed))
                                    .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                        cx.stop_propagation();
                                    })
                                    .on_click(|_, w, _| w.remove_window())
                                    .child(svg().data(CANCEL01).size(px(14.)).text_color(p.muted)),
                            ),
                    )
                    // 正文可划选/可编辑多行文本区（支持局部拖选 Ctrl+C 与中文 IME）
                    .child(
                        div().flex_1().min_h_0().w_full().p(px(12.)).child(
                            div()
                                .size_full()
                                .rounded(px(body_r))
                                .bg(p.card)
                                .border_1()
                                .border_color(p.line)
                                .overflow_hidden()
                                .child(
                                    Textarea::new(&self.textarea)
                                        .appearance(false)
                                        .bordered(false)
                                        .h_full()
                                        .text_size(px(BASE)),
                                ),
                        ),
                    )
                    // 底部 3 个极简控件：「合并换行」开关、「复制全部」主按钮、「关闭」按钮
                    .child(
                        div()
                            .flex_none()
                            .px(px(12.))
                            .pb(px(12.))
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(px(8.))
                            .child(
                                div()
                                    .id("ocr-merge-toggle")
                                    .flex()
                                    .items_center()
                                    .gap(px(8.))
                                    .h(px(30.))
                                    .px(px(8.))
                                    .rounded(px(btn_r))
                                    .cursor_pointer()
                                    .hover(move |s| s.bg(p.hover))
                                    .on_click(cx.listener(|this, _, w, cx| {
                                        this.toggle_merge_newlines(w, cx);
                                    }))
                                    .child(
                                        div()
                                            .relative()
                                            .w(px(32.))
                                            .h(px(18.))
                                            .rounded_full()
                                            .bg(if merged { p.brand } else { p.track })
                                            .border_1()
                                            .border_color(if merged { p.brand } else { p.line })
                                            .child(
                                                div()
                                                    .absolute()
                                                    .top(px(2.))
                                                    .left(px(if merged { 16. } else { 2. }))
                                                    .size(px(12.))
                                                    .rounded_full()
                                                    .bg(if merged { p.switch_fg } else { p.card }),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(SMALL + 1.0))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(if merged { p.ink } else { p.muted })
                                            .child(copy.merge_lines),
                                    ),
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(8.))
                                    .child(
                                        div()
                                            .id("ocr-close-btn")
                                            .h(px(30.))
                                            .px(px(14.))
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .rounded(px(btn_r))
                                            .bg(p.track)
                                            .border_1()
                                            .border_color(p.line)
                                            .text_size(px(12.))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(p.ink)
                                            .cursor_pointer()
                                            .hover(move |s| s.bg(p.hover))
                                            .active(move |s| s.bg(p.pressed))
                                            .on_click(|_, w, _| w.remove_window())
                                            .child(copy.close),
                                    )
                                    .child(
                                        div()
                                            .id("ocr-copy-all-btn")
                                            .h(px(30.))
                                            .px(px(16.))
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .rounded(px(btn_r))
                                            .bg(p.brand)
                                            .text_size(px(12.))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(p.switch_fg)
                                            .cursor_pointer()
                                            .hover(|s| s.opacity(0.92))
                                            .active(|s| s.opacity(0.84))
                                            .on_click(cx.listener(|this, _, w, cx| {
                                                this.copy_all_and_close(w, cx);
                                            }))
                                            .child(copy.copy_all),
                                    ),
                            ),
                    ),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::{
        OCR_SHADOW_INSET, OCR_WIN_H, OCR_WIN_W, compute_ocr_window_rect, merge_ocr_newlines,
        ocr_text_stats, ocr_window_copy, toggle_ocr_merge_text,
    };
    use crate::theme::{CARD_RADIUS, CONTROL, Palette, RADIUS, nested_corner_radius};
    use orava_platform::screenshot::ScreenRect;

    #[test]
    fn merge_ocr_newlines_joins_non_empty_lines_with_spaces_and_preserves_words() {
        assert_eq!(
            merge_ocr_newlines("第一行\n第二行\n\n  第三行  "),
            "第一行 第二行 第三行"
        );
        assert_eq!(
            merge_ocr_newlines("Hello world\r\nfrom Orava\r\n   \r\nOCR"),
            "Hello world from Orava OCR"
        );
        assert_eq!(merge_ocr_newlines("   \n\t\n  "), "");
        assert_eq!(merge_ocr_newlines("单行"), "单行");
    }

    #[test]
    fn toggle_ocr_merge_preserves_manual_edits_and_restores_unmodified_text() {
        let mut original = "原第一行\n原第二行".to_owned();
        let mut snapshot = None;
        let mut merged = false;

        // 1. 先手动修正错字再开「合并换行」，应以修正后文本为基准并支持无损还原
        let edited_before_merge = "修第一行\n原第二行";
        let on_text = toggle_ocr_merge_text(
            edited_before_merge,
            &mut original,
            &mut snapshot,
            &mut merged,
        );
        assert!(merged);
        assert_eq!(on_text.as_deref(), Some("修第一行 原第二行"));

        // 未改字直接关「合并换行」，无损恢复为修正后的分行文本
        let off_unmodified = toggle_ocr_merge_text(
            "修第一行 原第二行",
            &mut original,
            &mut snapshot,
            &mut merged,
        );
        assert!(!merged);
        assert_eq!(off_unmodified.as_deref(), Some("修第一行\n原第二行"));

        // 2. 开启合并后手动修改了错字，再关「合并换行」绝不覆盖用户的手工修改
        let _ = toggle_ocr_merge_text("甲行\n乙行", &mut original, &mut snapshot, &mut merged);
        assert!(merged);
        let off_after_edit =
            toggle_ocr_merge_text("甲行 已修正乙行", &mut original, &mut snapshot, &mut merged);
        assert!(!merged);
        assert_eq!(off_after_edit, None);
        assert_eq!(original, "甲行 已修正乙行");
    }

    #[test]
    fn ocr_window_copy_and_stats_contain_no_save_to_history_jargon() {
        let zh = ocr_window_copy(false);
        let en = ocr_window_copy(true);
        assert_eq!(zh.title, "识别结果");
        assert_eq!(zh.merge_lines, "合并换行");
        assert_eq!(zh.copy_all, "复制全部");
        assert_eq!(zh.close, "关闭");
        assert!(!zh.copy_all.contains("入库"));
        assert!(!zh.title.contains("入库"));
        assert_eq!(en.title, "Recognized text");
        assert_eq!(en.merge_lines, "Merge lines");
        assert_eq!(en.copy_all, "Copy all");
        assert_eq!(en.close, "Close");

        assert_eq!(ocr_text_stats("你好\n世界", false), "4 字 · 2 行");
        assert_eq!(ocr_text_stats("abc\ndef", true), "6 chars · 2 lines");
        assert_eq!(ocr_text_stats("a", true), "1 char · 1 line");
    }

    #[test]
    fn ocr_window_centers_safely_on_hidpi_and_negative_coordinate_monitors() {
        let primary = ScreenRect {
            x: 0,
            y: 0,
            width: 2560,
            height: 1400,
        };
        let pad = 2.0 * OCR_SHADOW_INSET;
        let r1 = compute_ocr_window_rect(primary, 1.5);
        assert_eq!(r1.width, ((OCR_WIN_W + pad) * 1.5).round() as u32);
        assert_eq!(r1.height, ((OCR_WIN_H + pad) * 1.5).round() as u32);
        assert_eq!(r1.x, (2560 - r1.width as i32) / 2);
        assert_eq!(r1.y, (1400 - r1.height as i32) / 2);

        // 左侧负坐标副屏
        let left = ScreenRect {
            x: -1920,
            y: -100,
            width: 1920,
            height: 1040,
        };
        let r2 = compute_ocr_window_rect(left, 1.0);
        assert!(r2.x >= left.x);
        assert!(r2.y >= left.y);
        assert!(r2.x + r2.width as i32 <= left.x + left.width as i32);
        assert!(r2.y + r2.height as i32 <= left.y + left.height as i32);

        // 暖灰与 §5.2.1 嵌套圆角守卫
        let dark = Palette::new(true);
        assert!(dark.frost.r >= dark.frost.b);
        assert!(dark.card.r >= dark.card.b);
        assert!((nested_corner_radius(RADIUS, CARD_RADIUS, 13.0, 160.0) - 10.0).abs() < 0.01);
        assert!((nested_corner_radius(RADIUS, CONTROL, 13.0, 30.0) - 10.0).abs() < 0.01);
    }
}
