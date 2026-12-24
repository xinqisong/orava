//! 快捷键标签页（对齐 Settings.tsx shortcuts + ShortcutRecorder + ScreenshotSettings）。
use crate::{
    icons::{COLORPICKER, CROP},
    settings::{ButtonVariant, col, glass_button, glass_card, glass_icon_button, row, tr},
    settings_model::{PanelLayout, current_default_shortcut},
    settings_window::{RecorderTarget, SettingsWindow},
    theme::{BASE, CARD_RADIUS, CONTROL, Palette, SMALL, code_font, nested_corner_radius},
};
use gpui::{prelude::*, *};

pub fn render(this: &SettingsWindow, p: Palette, cx: &mut Context<SettingsWindow>) -> Div {
    let en = this.settings.is_english();

    // 1. 主面板呼出 / 隐藏快捷键录入器
    let panel_recording = this.recording_target == Some(RecorderTarget::Panel);
    let panel_draft = this.panel_shortcut_draft.as_deref();
    let panel_changed = panel_draft.is_some_and(|d| d != this.settings.shortcut);
    let panel_display = if panel_recording {
        tr(en, "请按组合键…", "Press keys…").to_owned()
    } else {
        panel_draft.unwrap_or(&this.settings.shortcut).to_owned()
    };

    let panel_card = glass_card(p).child(
        col()
            .w_full()
            .p(px(16.))
            .gap(px(10.))
            .child(
                col()
                    .gap(px(3.))
                    .child(
                        div()
                            .text_size(px(BASE))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(p.ink)
                            .child(tr(en, "呼出 / 隐藏面板", "Toggle panel")),
                    )
                    .child(
                        div()
                            .text_size(px(12.))
                            .line_height(px(16.))
                            .text_color(p.muted)
                            .child(if panel_recording {
                                tr(
                                    en,
                                    "正在录制，请按下 Ctrl 或 Alt 加字母/数字/功能键（按 Esc 取消）。",
                                    "Recording… press Ctrl or Alt + key (Esc to cancel).",
                                )
                                .to_owned()
                            } else {
                                let default_chord = current_default_shortcut();
                                if en {
                                    format!(
                                        "Click Record, press Ctrl or Alt + key, then Apply (default {default_chord})."
                                    )
                                } else {
                                    format!(
                                        "点击「录制」录入新的组合键，再点击「应用」立即重新注册生效（默认 {default_chord}）。"
                                    )
                                }
                            }),
                    ),
            )
            .child(
                row()
                    .gap(px(8.))
                    .child(
                        row()
                            .id("sc-panel-record")
                            .h(px(32.))
                            .px(px(12.))
                            .gap(px(10.))
                            .rounded_full()
                            .bg(p.card)
                            .border_1()
                            .border_color(if panel_recording { p.focus } else { p.line })
                            .shadow(vec![p.shadow()])
                            .cursor_pointer()
                            .hover(move |s| s.bg(p.hover))
                            .active(move |s| s.bg(p.pressed).mt(px(0.5)).opacity(0.92))
                            .child(
                                div()
                                    .font(code_font())
                                    .text_size(px(12.))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(if panel_recording { p.brand } else { p.ink })
                                    .child(panel_display),
                            )
                            .child(
                                div()
                                    .text_size(px(12.))
                                    .text_color(p.muted)
                                    .child(if panel_recording {
                                        tr(en, "取消", "Cancel")
                                    } else {
                                        tr(en, "录制", "Record")
                                    }),
                            )
                            .on_click(cx.listener(|this, _, w, cx| {
                                this.toggle_recording(RecorderTarget::Panel, w, cx);
                            })),
                    )
                    .child(
                        glass_button(
                            "sc-panel-apply",
                            tr(en, "应用", "Apply"),
                            ButtonVariant::Primary,
                            panel_recording || !panel_changed,
                            p,
                        )
                        .on_click(cx.listener(|this, _, w, cx| {
                            this.apply_panel_shortcut(w, cx);
                        })),
                    )
                    .child(
                        glass_button(
                            "sc-panel-reset",
                            tr(en, "恢复默认", "Restore default"),
                            ButtonVariant::Ghost,
                            panel_recording
                                || (this.settings.shortcut == current_default_shortcut()
                                    && this.panel_shortcut_draft.is_none()),
                            p,
                        )
                        .on_click(cx.listener(|this, _, w, cx| {
                            this.reset_panel_shortcut(w, cx);
                        })),
                    ),
            )
            .when_some(this.panel_shortcut_error.clone(), |v, err| {
                v.child(
                    div()
                        .text_size(px(12.))
                        .text_color(p.danger)
                        .child(err),
                )
            }),
    );

    // 2. 截图快捷键卡片
    let shot_recording = this.recording_target == Some(RecorderTarget::Screenshot);
    let shot_current = this.settings.screenshot_shortcut.as_deref();
    let shot_draft = this.screenshot_shortcut_draft.as_deref();
    let shot_changed = shot_draft.is_some() && shot_draft != shot_current;
    let shot_display = if shot_recording {
        tr(en, "请按组合键…", "Press keys…").to_owned()
    } else if let Some(val) = shot_draft.or(shot_current) {
        val.to_owned()
    } else {
        tr(en, "未设置", "Not set").to_owned()
    };

    let screenshot_card = glass_card(p)
        .child(
            row()
                .w_full()
                .p(px(16.))
                .gap(px(12.))
                .justify_between()
                .child(
                    col()
                        .flex_1()
                        .min_w_0()
                        .gap(px(3.))
                        .child(
                            div()
                                .text_size(px(BASE))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(p.ink)
                                .child(tr(en, "截图", "Screenshot")),
                        )
                        .child(
                            div()
                                .text_size(px(12.))
                                .line_height(px(16.))
                                .text_color(p.muted)
                                .child(tr(
                                    en,
                                    "支持窗口识别、框选、标注、马赛克、复制保存与桌面钉图；可绑定独立全局热键。",
                                    "Window detection, crop, annotations, mosaic, copy/save & desktop pin; optional global shortcut.",
                                )),
                        ),
                )
                .child(
                    glass_icon_button(
                        "sc-screenshot-start",
                        CROP,
                        tr(en, "开始截图", "Start screenshot"),
                        ButtonVariant::Secondary,
                        false,
                        p,
                    )
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.launch_screenshot(cx);
                    })),
                ),
        )
        .child(
            col()
                .w_full()
                .p(px(16.))
                .gap(px(10.))
                .border_t_1()
                .border_color(p.line)
                .child(
                    col()
                        .gap(px(3.))
                        .child(
                            div()
                                .text_size(px(BASE))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(p.ink)
                                .child(tr(en, "截图快捷键", "Screenshot shortcut")),
                        )
                        .child(
                            div()
                                .text_size(px(12.))
                                .line_height(px(16.))
                                .text_color(p.muted)
                                .child(if shot_recording {
                                    tr(
                                        en,
                                        "正在录制截图组合键（按 Esc 取消）…",
                                        "Recording screenshot shortcut (Esc to cancel)…",
                                    )
                                } else {
                                    tr(
                                        en,
                                        "默认未设置，不占用剪贴板呼出键或 Windows 自带截图键。可录入含 Ctrl 或 Alt 的组合键。",
                                        "Unassigned by default. Record a combination using Ctrl or Alt.",
                                    )
                                }),
                        ),
                )
                .child(
                    row()
                        .gap(px(8.))
                        .child(
                            row()
                                .id("sc-shot-record")
                                .h(px(32.))
                                .px(px(12.))
                                .gap(px(10.))
                                .rounded_full()
                                .bg(p.card)
                                .border_1()
                                .border_color(if shot_recording { p.focus } else { p.line })
                                .shadow(vec![p.shadow()])
                                .cursor_pointer()
                                .hover(move |s| s.bg(p.hover))
                                .active(move |s| s.bg(p.pressed).mt(px(0.5)).opacity(0.92))
                                .child(
                                    div()
                                        .font(code_font())
                                        .text_size(px(12.))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(if shot_recording { p.brand } else { p.ink })
                                        .child(shot_display),
                                )
                                .child(
                                    div()
                                        .text_size(px(12.))
                                        .text_color(p.muted)
                                        .child(if shot_recording {
                                            tr(en, "取消", "Cancel")
                                        } else {
                                            tr(en, "录制", "Record")
                                        }),
                                )
                                .on_click(cx.listener(|this, _, w, cx| {
                                    this.toggle_recording(RecorderTarget::Screenshot, w, cx);
                                })),
                        )
                        .child(
                            glass_button(
                                "sc-shot-apply",
                                tr(en, "应用", "Apply"),
                                ButtonVariant::Primary,
                                shot_recording || !shot_changed,
                                p,
                            )
                            .on_click(cx.listener(|this, _, w, cx| {
                                this.apply_screenshot_shortcut(w, cx);
                            })),
                        )
                        .child(
                            glass_button(
                                "sc-shot-remove",
                                tr(en, "移除截图快捷键", "Remove"),
                                ButtonVariant::Ghost,
                                shot_recording
                                    || (this.settings.screenshot_shortcut.is_none()
                                        && this.screenshot_shortcut_draft.is_none()),
                                p,
                            )
                            .on_click(cx.listener(|this, _, w, cx| {
                                this.remove_screenshot_shortcut(w, cx);
                            })),
                        ),
                )
                .when_some(this.screenshot_shortcut_error.clone(), |v, err| {
                    v.child(
                        div()
                            .text_size(px(12.))
                            .text_color(p.danger)
                            .child(err),
                    )
                }),
        );

    // 3. 屏幕取色（吸管）与可选全局快捷键卡片
    let picker_recording = this.recording_target == Some(RecorderTarget::ColorPicker);
    let picker_current = this.settings.color_picker_shortcut.as_deref();
    let picker_draft = this.color_picker_shortcut_draft.as_deref();
    let picker_changed = picker_draft.is_some() && picker_draft != picker_current;
    let picker_display = if picker_recording {
        tr(en, "请按组合键…", "Press keys…").to_owned()
    } else if let Some(val) = picker_draft.or(picker_current) {
        val.to_owned()
    } else {
        tr(en, "未设置", "Not set").to_owned()
    };

    let color_picker_card = glass_card(p)
        .child(
            row()
                .w_full()
                .p(px(16.))
                .gap(px(12.))
                .justify_between()
                .child(
                    col()
                        .flex_1()
                        .min_w_0()
                        .gap(px(3.))
                        .child(
                            div()
                                .text_size(px(BASE))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(p.ink)
                                .child(tr(en, "屏幕取色", "Screen color picker")),
                        )
                        .child(
                            div()
                                .text_size(px(12.))
                                .line_height(px(16.))
                                .text_color(p.muted)
                                .child(tr(
                                    en,
                                    "11×11 像素放大镜实时吸色，支持 Shift 切换 HEX / RGB 并自动收录到颜色分类。",
                                    "11×11 pixel magnifier with live Shift HEX/RGB toggle; saves directly into Colors.",
                                )),
                        ),
                )
                .child(
                    glass_icon_button(
                        "sc-picker-start",
                        COLORPICKER,
                        tr(en, "开始取色", "Pick color"),
                        ButtonVariant::Secondary,
                        false,
                        p,
                    )
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.launch_color_picker(cx);
                    })),
                ),
        )
        .child(
            col()
                .w_full()
                .p(px(16.))
                .gap(px(10.))
                .border_t_1()
                .border_color(p.line)
                .child(
                    col()
                        .gap(px(3.))
                        .child(
                            div()
                                .text_size(px(BASE))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(p.ink)
                                .child(tr(en, "取色快捷键", "Color picker shortcut")),
                        )
                        .child(
                            div()
                                .text_size(px(12.))
                                .line_height(px(16.))
                                .text_color(p.muted)
                                .child(if picker_recording {
                                    tr(
                                        en,
                                        "正在录制取色组合键（按 Esc 取消）…",
                                        "Recording color picker shortcut (Esc to cancel)…",
                                    )
                                } else {
                                    tr(
                                        en,
                                        "默认未设置。绑定后可全局一键吸色（保留当前界面不隐藏），也可在截图放大镜中按 C 快速取色。",
                                        "Unassigned by default. Also press C inside the screenshot magnifier to pick colors.",
                                    )
                                }),
                        ),
                )
                .child(
                    row()
                        .gap(px(8.))
                        .child(
                            row()
                                .id("sc-picker-record")
                                .h(px(32.))
                                .px(px(12.))
                                .gap(px(10.))
                                .rounded_full()
                                .bg(p.card)
                                .border_1()
                                .border_color(if picker_recording { p.focus } else { p.line })
                                .shadow(vec![p.shadow()])
                                .cursor_pointer()
                                .hover(move |s| s.bg(p.hover))
                                .active(move |s| s.bg(p.pressed).mt(px(0.5)).opacity(0.92))
                                .child(
                                    div()
                                        .font(code_font())
                                        .text_size(px(12.))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(if picker_recording { p.brand } else { p.ink })
                                        .child(picker_display),
                                )
                                .child(
                                    div()
                                        .text_size(px(12.))
                                        .text_color(p.muted)
                                        .child(if picker_recording {
                                            tr(en, "取消", "Cancel")
                                        } else {
                                            tr(en, "录制", "Record")
                                        }),
                                )
                                .on_click(cx.listener(|this, _, w, cx| {
                                    this.toggle_recording(RecorderTarget::ColorPicker, w, cx);
                                })),
                        )
                        .child(
                            glass_button(
                                "sc-picker-apply",
                                tr(en, "应用", "Apply"),
                                ButtonVariant::Primary,
                                picker_recording || !picker_changed,
                                p,
                            )
                            .on_click(cx.listener(|this, _, w, cx| {
                                this.apply_color_picker_shortcut(w, cx);
                            })),
                        )
                        .child(
                            glass_button(
                                "sc-picker-remove",
                                tr(en, "移除取色快捷键", "Remove"),
                                ButtonVariant::Ghost,
                                picker_recording
                                    || (this.settings.color_picker_shortcut.is_none()
                                        && this.color_picker_shortcut_draft.is_none()),
                                p,
                            )
                            .on_click(cx.listener(|this, _, w, cx| {
                                this.remove_color_picker_shortcut(w, cx);
                            })),
                        ),
                )
                .when_some(this.color_picker_shortcut_error.clone(), |v, err| {
                    v.child(div().text_size(px(12.)).text_color(p.danger).child(err))
                }),
        );

    // 4. 面板内常用快捷键一览
    let nav_keys = if this.settings.panel_layout == PanelLayout::CenteredList {
        "↑ / ↓ / Home / End"
    } else {
        "← / → / Home / End"
    };
    let rows_data = [
        (tr(en, "切换卡片", "Select card"), nav_keys),
        (
            tr(en, "粘贴 / 纯文本粘贴", "Paste / Plain text"),
            "Enter / Shift+Enter",
        ),
        (
            tr(en, "快速粘贴前 9 项", "Quick-paste first 9"),
            "Ctrl+1 – Ctrl+9",
        ),
        (tr(en, "仅复制到剪贴板", "Copy only"), "Ctrl+C"),
        (tr(en, "置顶 / 取消置顶", "Pin / Unpin"), "P / Ctrl+P"),
        (
            tr(en, "删除选中项", "Delete clip"),
            "Delete / Ctrl+Backspace",
        ),
        (tr(en, "关闭面板", "Hide panel"), "Esc"),
    ];

    let last_row = rows_data.len().saturating_sub(1);
    // §5.2.1：父卡片 R=14、s=1、p=16 => d=17，末行右下键帽按公式匹配内角（7px）
    let last_keycap_br = nested_corner_radius(CARD_RADIUS, CONTROL, 17.0, 22.0);
    let panel_keys_card = glass_card(p).child(
        col()
            .w_full()
            .p(px(16.))
            .gap(px(10.))
            .child(
                div()
                    .text_size(px(BASE))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(p.ink)
                    .child(tr(en, "面板内常用快捷键", "Panel keyboard shortcuts")),
            )
            .children(
                rows_data
                    .into_iter()
                    .enumerate()
                    .map(|(idx, (label, keys))| {
                        row()
                            .w_full()
                            .justify_between()
                            .child(div().text_size(px(12.)).text_color(p.muted).child(label))
                            .child(
                                div()
                                    .px(px(8.))
                                    .py(px(3.))
                                    .rounded(px(CONTROL))
                                    .when(idx == last_row, |v| v.rounded_br(px(last_keycap_br)))
                                    .bg(p.paper)
                                    .border_1()
                                    .border_color(p.line)
                                    .font(code_font())
                                    .text_size(px(SMALL))
                                    .text_color(p.ink)
                                    .child(keys),
                            )
                    }),
            ),
    );

    col()
        .w_full()
        .gap(px(12.))
        .child(panel_card)
        .child(screenshot_card)
        .child(color_picker_card)
        .child(panel_keys_card)
}
