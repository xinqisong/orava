//! 独立「Orava 设置」窗口的 5 个标签页模块与共享玻璃控件。
pub mod about;
pub mod general;
pub mod privacy;
pub mod shortcuts;
pub mod sync;

use crate::{
    icons::*,
    motion::lerp_rgba,
    theme::{BASE, CARD_RADIUS, CONTROL, Palette, SMALL},
};
use gpui::{prelude::*, *};
use std::{cell::Cell, rc::Rc};

#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub enum SettingsTab {
    General,
    Shortcuts,
    Privacy,
    Sync,
    About,
}

impl SettingsTab {
    pub const ALL: [Self; 5] = [
        Self::General,
        Self::Shortcuts,
        Self::Privacy,
        Self::Sync,
        Self::About,
    ];

    pub fn from_arg(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "general" => Some(Self::General),
            "shortcuts" => Some(Self::Shortcuts),
            "privacy" => Some(Self::Privacy),
            "sync" => Some(Self::Sync),
            "about" => Some(Self::About),
            _ => None,
        }
    }

    pub fn icon(self) -> &'static [u8] {
        match self {
            Self::General => SLIDERS_HORIZONTAL,
            Self::Shortcuts => KEYBOARD,
            Self::Privacy => SHIELD01,
            Self::Sync => LINK01,
            Self::About => INFO_CIRCLE,
        }
    }

    pub fn label(self, en: bool) -> &'static str {
        match self {
            Self::General => tr(en, "通用", "General"),
            Self::Shortcuts => tr(en, "快捷键", "Shortcuts"),
            Self::Privacy => tr(en, "隐私与存储", "Privacy & Storage"),
            Self::Sync => tr(en, "同步", "Sync"),
            Self::About => tr(en, "关于", "About"),
        }
    }
}

pub const fn tr(en: bool, zh: &'static str, eng: &'static str) -> &'static str {
    if en { eng } else { zh }
}

#[derive(Clone, Copy, Eq, PartialEq)]
pub enum ButtonVariant {
    Primary,
    Secondary,
    Ghost,
    Destructive,
}

#[derive(Clone, Copy, Eq, PartialEq)]
pub enum BadgeTone {
    Neutral,
    Active,
    Success,
    Warning,
    Danger,
}

pub fn row() -> Div {
    div().flex().items_center()
}

pub fn col() -> Div {
    div().flex().flex_col()
}

pub fn svg_icon(data: &'static [u8], size: f32) -> Svg {
    svg().data(data).size(px(size)).flex_none()
}

/// 对应 `.settings-surface.lg-card`
pub fn glass_card(p: Palette) -> Div {
    col()
        .w_full()
        .min_w_0()
        .rounded(px(CARD_RADIUS))
        .bg(p.group_bg)
        .border_1()
        .border_color(p.divider)
        .shadow(vec![p.settings_shadow()])
}

/// 对应 `.settings-row`（首行无上分隔线，后续行带 1px hairline）
pub fn setting_row(
    title: impl Into<SharedString>,
    desc: Option<SharedString>,
    control: impl IntoElement,
    first: bool,
    p: Palette,
) -> Div {
    row()
        .w_full()
        .p(px(16.))
        .gap(px(12.))
        .justify_between()
        .when(!first, |v| v.border_t_1().border_color(p.line))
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
                        .child(title.into()),
                )
                .when_some(desc, |v, d| {
                    v.child(
                        div()
                            .text_size(px(12.))
                            .line_height(px(16.))
                            .text_color(p.muted)
                            .child(d),
                    )
                }),
        )
        .child(div().flex_none().child(control))
}

/// 对应 `.settings-sync-section-title`
pub fn section_title(text: impl Into<SharedString>, p: Palette) -> Div {
    div()
        .px(px(4.))
        .text_size(px(SMALL))
        .font_weight(FontWeight::MEDIUM)
        .text_color(p.muted)
        .child(text.into())
}

/// 对应 `GlassSwitch`（50×22 px 胶囊 + 18 px 滑块，支持连续 `progress: 0.0..=1.0` 平滑插值）
pub fn glass_switch_animated(
    id: impl Into<ElementId>,
    progress: f32,
    disabled: bool,
    p: Palette,
) -> Stateful<Div> {
    let t = progress.clamp(0.0, 1.0);
    let track_bg = lerp_rgba(p.track, p.brand, t);
    let border_col = lerp_rgba(p.line, p.brand, t);
    let knob_x = 2.0 + 28.0 * t;
    let off_knob = if p.dark { rgb(0xb8b5ae) } else { p.card };
    let knob_bg = lerp_rgba(off_knob, p.switch_fg, t);
    div()
        .id(id)
        .relative()
        .flex_none()
        .w(px(50.))
        .h(px(22.))
        .rounded_full()
        .bg(track_bg)
        .border_1()
        .border_color(border_col)
        .when(disabled, |v| v.opacity(0.5))
        .when(!disabled, |v| {
            v.cursor_pointer().active(|s| s.opacity(0.88))
        })
        .child(
            div()
                .absolute()
                .top(px(1.))
                .left(px(knob_x))
                .size(px(18.))
                .rounded_full()
                .bg(knob_bg)
                .shadow(vec![p.shadow()]),
        )
}

/// 对应 `GlassButton`
pub fn glass_button(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    variant: ButtonVariant,
    disabled: bool,
    p: Palette,
) -> Stateful<Div> {
    let (bg, fg, border, hover_bg) = match variant {
        ButtonVariant::Primary => (p.brand, p.switch_fg, p.brand, p.brand),
        ButtonVariant::Secondary => (p.card, p.ink, p.line, p.hover),
        ButtonVariant::Ghost => (rgba(0x00000000), p.muted, rgba(0x00000000), p.track),
        ButtonVariant::Destructive => (p.danger, rgb(0xffffff), p.danger, p.danger),
    };
    row()
        .id(id)
        .flex_none()
        .h(px(30.))
        .px(px(12.))
        .gap(px(6.))
        .rounded_full()
        .bg(bg)
        .border_1()
        .border_color(border)
        .text_size(px(12.))
        .font_weight(FontWeight::MEDIUM)
        .text_color(fg)
        .whitespace_nowrap()
        .when(variant == ButtonVariant::Secondary, |v| {
            v.shadow(vec![p.shadow()])
        })
        .when(disabled, |v| v.opacity(0.5))
        .when(!disabled, |v| {
            v.cursor_pointer()
                .hover(move |s| {
                    let s = s.bg(hover_bg);
                    if variant == ButtonVariant::Primary || variant == ButtonVariant::Destructive {
                        s.opacity(0.9)
                    } else {
                        s
                    }
                })
                .active(move |s| {
                    if variant == ButtonVariant::Primary || variant == ButtonVariant::Destructive {
                        s.opacity(0.82).mt(px(0.5))
                    } else {
                        s.bg(p.pressed).mt(px(0.5))
                    }
                })
        })
        .child(label.into())
}

/// 带矢量图标的 `GlassButton`
pub fn glass_icon_button(
    id: impl Into<ElementId>,
    icon_data: &'static [u8],
    label: impl Into<SharedString>,
    variant: ButtonVariant,
    disabled: bool,
    p: Palette,
) -> Stateful<Div> {
    let fg = match variant {
        ButtonVariant::Primary => p.switch_fg,
        ButtonVariant::Secondary => p.ink,
        ButtonVariant::Ghost => p.muted,
        ButtonVariant::Destructive => rgb(0xffffff),
    };
    let (bg, border, hover_bg) = match variant {
        ButtonVariant::Primary => (p.brand, p.brand, p.brand),
        ButtonVariant::Secondary => (p.card, p.line, p.hover),
        ButtonVariant::Ghost => (rgba(0x00000000), rgba(0x00000000), p.track),
        ButtonVariant::Destructive => (p.danger, p.danger, p.danger),
    };
    row()
        .id(id)
        .flex_none()
        .h(px(30.))
        .px(px(12.))
        .gap(px(6.))
        .rounded_full()
        .bg(bg)
        .border_1()
        .border_color(border)
        .text_size(px(12.))
        .font_weight(FontWeight::MEDIUM)
        .text_color(fg)
        .whitespace_nowrap()
        .when(variant == ButtonVariant::Secondary, |v| {
            v.shadow(vec![p.shadow()])
        })
        .when(disabled, |v| v.opacity(0.5))
        .when(!disabled, |v| {
            v.cursor_pointer()
                .hover(move |s| s.bg(hover_bg))
                .active(move |s| {
                    if variant == ButtonVariant::Primary || variant == ButtonVariant::Destructive {
                        s.opacity(0.82).mt(px(0.5))
                    } else {
                        s.bg(p.pressed).mt(px(0.5))
                    }
                })
        })
        .child(svg_icon(icon_data, 14.).text_color(fg))
        .child(label.into())
}

/// 分段选择胶囊组容器
pub fn segmented_rail(p: Palette) -> Div {
    row()
        .flex_none()
        .p(px(3.))
        .gap(px(2.))
        .rounded_full()
        .bg(p.track)
}

/// 带连续滑行胶囊的分段选择轨道容器
pub fn animated_segmented_rail(
    track_slot: Rc<Cell<Option<Bounds<Pixels>>>>,
    lens: Option<(f32, f32)>,
    item_h: f32,
    p: Palette,
) -> Div {
    row()
        .relative()
        .flex_none()
        .p(px(3.))
        .gap(px(2.))
        .rounded_full()
        .bg(p.track)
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
                    .top(px(3.))
                    .left(px(lx))
                    .w(px(lw))
                    .h(px(item_h))
                    .rounded_full()
                    .bg(p.card)
                    .border_1()
                    .border_color(p.line)
                    .shadow(vec![p.shadow()]),
            )
        })
}

/// 带实测边界回调的分段选择单选项（配合 `animated_segmented_rail` 实现 180ms 滑行过渡）
pub fn animated_segmented_item(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    active: bool,
    has_lens: bool,
    disabled: bool,
    item_slot: Rc<Cell<Option<Bounds<Pixels>>>>,
    p: Palette,
) -> Stateful<Div> {
    row()
        .id(id)
        .relative()
        .h(px(26.))
        .px(px(12.))
        .gap(px(6.))
        .rounded_full()
        .justify_center()
        .whitespace_nowrap()
        .text_size(px(12.))
        .font_weight(if active {
            FontWeight::SEMIBOLD
        } else {
            FontWeight::NORMAL
        })
        .text_color(if active { p.brand } else { p.muted })
        .when(active && !has_lens, |v| {
            v.bg(p.card)
                .border_1()
                .border_color(p.line)
                .shadow(vec![p.shadow()])
        })
        .when(disabled, |v| v.opacity(0.5))
        .when(!disabled, |v| {
            v.cursor_pointer()
                .hover(move |s| s.text_color(p.brand))
                .active(move |s| s.opacity(0.86))
        })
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
        .child(label.into())
}

/// 分段选择单选项
pub fn segmented_item(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    active: bool,
    disabled: bool,
    p: Palette,
) -> Stateful<Div> {
    row()
        .id(id)
        .h(px(26.))
        .px(px(12.))
        .gap(px(6.))
        .rounded_full()
        .justify_center()
        .whitespace_nowrap()
        .text_size(px(12.))
        .font_weight(if active {
            FontWeight::SEMIBOLD
        } else {
            FontWeight::NORMAL
        })
        .text_color(if active { p.brand } else { p.muted })
        .when(active, |v| v.bg(p.card).shadow(vec![p.shadow()]))
        .when(disabled, |v| v.opacity(0.5))
        .when(!disabled, |v| {
            v.cursor_pointer()
                .hover(move |s| s.text_color(p.brand))
                .active(move |s| s.bg(p.pressed).opacity(0.92))
        })
        .child(label.into())
}

/// 对应 `.settings-badge`
pub fn badge(text: impl Into<SharedString>, tone: BadgeTone, p: Palette) -> Div {
    let fg = match tone {
        BadgeTone::Neutral => p.muted,
        BadgeTone::Active => p.brand,
        BadgeTone::Success => p.success,
        BadgeTone::Warning => p.warning,
        BadgeTone::Danger => p.danger,
    };
    div()
        .flex_none()
        .px(px(8.))
        .py(px(2.))
        .rounded_full()
        .bg(p.paper)
        .border_1()
        .border_color(p.line)
        .text_size(px(SMALL))
        .font_weight(FontWeight::MEDIUM)
        .text_color(fg)
        .whitespace_nowrap()
        .child(text.into())
}

/// 对应 `.settings-field` 文本输入外壳
pub fn field_box(p: Palette) -> Div {
    row()
        .min_h(px(32.))
        .px(px(10.))
        .rounded(px(CONTROL))
        .bg(p.paper)
        .border_1()
        .border_color(p.edge)
}

/// 对应 `.settings-mailbox-banner`
pub fn alert_banner(
    title: Option<SharedString>,
    desc: SharedString,
    danger: bool,
    p: Palette,
) -> Div {
    let accent = if danger { p.danger } else { p.warning };
    row()
        .w_full()
        .items_start()
        .p(px(12.))
        .gap(px(8.))
        .rounded(px(CONTROL))
        .bg(p.paper)
        .border_1()
        .border_color(accent)
        .child(
            svg_icon(if danger { ALERT_CIRCLE } else { SHIELD01 }, 16.)
                .mt(px(1.))
                .text_color(accent),
        )
        .child(
            col()
                .flex_1()
                .min_w_0()
                .gap(px(3.))
                .when_some(title, |v, t| {
                    v.child(
                        div()
                            .text_size(px(12.))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(p.ink)
                            .child(t),
                    )
                })
                .child(
                    div()
                        .text_size(px(12.))
                        .line_height(px(16.))
                        .text_color(if danger { p.danger } else { p.muted })
                        .child(desc),
                ),
        )
}

/// 对应 `.settings-details > div`
pub fn detail_row(
    label: impl Into<SharedString>,
    value: impl Into<SharedString>,
    p: Palette,
) -> Div {
    row()
        .w_full()
        .justify_between()
        .gap(px(12.))
        .child(
            div()
                .text_size(px(12.))
                .text_color(p.muted)
                .child(label.into()),
        )
        .child(
            div()
                .font(crate::theme::code_font())
                .text_size(px(12.))
                .text_color(p.ink)
                .truncate()
                .child(value.into()),
        )
}
