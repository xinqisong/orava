//! app/src/styles/tokens.css 与 panel.css / settings.css / timeline.css 的 frosted / lg-dom 取值。
use crate::{icons::*, settings_model::DensityMode};
use gpui::{BoxShadow, Font, FontFallbacks, Rgba, point, px, rgb, rgba};
use orava_core::Kind;

pub const RADIUS: f32 = 20.;
pub const SHELL_SHADOW_INSET: f32 = 16.;
pub const MENU_SHADOW_INSET: f32 = 12.;
pub const SETTINGS_SHADOW_INSET: f32 = 12.;
/// 设置窗复用 `--radius-panel`（20 px，对齐 `docs/ui-design.md` §5.2 与 `settings.css`）。
pub const SETTINGS_RADIUS: f32 = RADIUS;
pub const PIN_SHADOW_INSET: f32 = 8.;
pub const PIN_RADIUS: f32 = 12.;
pub const PAD: f32 = 14.;
pub const CARD_RADIUS: f32 = 14.;
pub const CONTROL: f32 = 8.;
pub const SEARCH: f32 = 48.;
pub const FIELD: f32 = 40.;
pub const TAB: f32 = 32.;
pub const HEAD: f32 = 40.;
pub const ACTION: f32 = 24.;
pub const SMALL: f32 = 11.;
pub const BASE: f32 = 13.;
pub const ROW_GAP: f32 = 6.;
pub const TIMELINE: f32 = 32.;
pub const TIMELINE_SIDE_W: f32 = 48.;
pub const LIST_WINDOW_WIDTH: f32 = 840.;
pub const LIST_SPLIT_MIN_WIDTH: f32 = 700.;
pub const LIST_LEFT_PANE_WIDTH: f32 = 340.;
pub const FILTER_H: f32 = 28.;
pub const TRACK_OFFSET_X: f32 = PAD + 1. + 8. + 12.;

// Settings 窗口布局常量（对齐 tokens.css & settings.css）
pub const SETTINGS_WIN_W: f32 = 880.;
pub const SETTINGS_WIN_H: f32 = 600.;
pub const SETTINGS_MIN_W: f32 = 720.;
pub const SETTINGS_MIN_H: f32 = 480.;
pub const SETTINGS_SIDEBAR_W: f32 = 186.;
pub const SETTINGS_TITLE_H: f32 = 44.;
pub const SETTINGS_CAPTION_W: f32 = 46.;
pub const SETTINGS_NAV_H: f32 = 36.;
pub const SETTINGS_MAX_W: f32 = 650.;

/// 严格按 `docs/ui-design.md` §5.2.1 四段公式计算嵌套圆角（输入输出均为逻辑 px）。
pub fn nested_corner_radius(parent_r: f32, child_b: f32, d: f32, short_side: f32) -> f32 {
    let cap = (short_side * 0.5).max(0.0);
    if parent_r <= 0.0 {
        return child_b.max(0.0).min(cap);
    }
    let d = d.max(0.0);
    let r0 = if d <= 0.5 * parent_r {
        (parent_r - d).max(0.0)
    } else if d <= 1.25 * parent_r {
        0.5 * parent_r
    } else if d < 2.0 * parent_r {
        let t = (d - 1.25 * parent_r) / (0.75 * parent_r);
        0.5 * parent_r + t * (child_b - 0.5 * parent_r)
    } else {
        child_b
    };
    r0.min(cap).max(0.0)
}

/// 切换 `gpui-component` 全局亮暗模式，并将组件库默认蓝色系色板统一覆写为 Orava 暖灰 + 栗红橙。
pub fn sync_component_theme(dark: bool, window: Option<&mut gpui::Window>, cx: &mut gpui::App) {
    gpui_component::Theme::change(
        if dark {
            gpui_component::ThemeMode::Dark
        } else {
            gpui_component::ThemeMode::Light
        },
        window,
        cx,
    );
    let p = Palette::new(dark);
    let colors = &mut gpui_component::Theme::global_mut(cx).colors;
    let selection = rgba(if dark { 0xf28c6940 } else { 0x8b302833 });
    let thumb = rgba(if dark { 0xc8c5bd40 } else { 0x60595340 });
    let thumb_hover = rgba(if dark { 0xc8c5bd70 } else { 0x60595370 });

    colors.background = p.solid.into();
    colors.foreground = p.ink.into();
    colors.muted = p.track.into();
    colors.muted_foreground = p.muted.into();
    colors.border = p.line.into();
    colors.input = p.line.into();
    colors.ring = p.brand.into();
    colors.caret = p.brand.into();
    colors.selection = selection.into();
    colors.accent = p.hover.into();
    colors.accent_foreground = p.ink.into();
    colors.primary = p.brand.into();
    colors.primary_hover = p.brand.into();
    colors.primary_active = p.brand.into();
    colors.primary_foreground = p.switch_fg.into();
    colors.secondary = p.card.into();
    colors.secondary_hover = p.hover.into();
    colors.secondary_active = p.pressed.into();
    colors.secondary_foreground = p.ink.into();
    colors.popover = p.card.into();
    colors.popover_foreground = p.ink.into();
    colors.list = p.solid.into();
    colors.list_hover = p.hover.into();
    colors.list_active = p.nav_active.into();
    colors.list_active_border = p.brand.into();
    colors.scrollbar = rgba(0x00000000).into();
    colors.scrollbar_thumb = thumb.into();
    colors.scrollbar_thumb_hover = thumb_hover.into();
    colors.drag_border = p.brand.into();
    colors.drop_target = selection.into();
    colors.link = p.brand.into();
    colors.link_hover = p.brand.into();
    colors.link_active = p.brand.into();
    colors.slider_bar = p.brand.into();
    colors.slider_thumb = p.card.into();
    colors.switch = p.brand.into();
    colors.switch_thumb = p.switch_fg.into();
    colors.window_border = p.line.into();
}

pub const fn height_for(density: DensityMode, auto_compact: bool) -> f32 {
    let card_h = match density {
        DensityMode::Compact => 160.,
        DensityMode::Default => {
            if auto_compact {
                160.
            } else {
                180.
            }
        }
        DensityMode::Comfortable => 198.,
    };
    2. + 24. + SEARCH + 8. + card_h + 16. + TIMELINE
}

pub fn ui_font() -> Font {
    Font {
        family: "Inter".into(),
        fallbacks: Some(FontFallbacks::from_fonts(vec![
            "Microsoft YaHei UI".to_owned(),
            "Segoe UI".to_owned(),
        ])),
        ..Default::default()
    }
}

pub fn code_font() -> Font {
    Font {
        family: "JetBrains Mono".into(),
        fallbacks: Some(FontFallbacks::from_fonts(vec![
            "Consolas".to_owned(),
            "Microsoft YaHei UI".to_owned(),
        ])),
        ..Default::default()
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Metrics {
    pub width: f32,
    pub height: f32,
    pub gap: f32,
    pub pad: f32,
    pub foot: f32,
    pub text: f32,
    pub line: f32,
    pub value: f32,
    pub title: f32,
    pub list_row: f32,
}

impl Metrics {
    pub fn for_density(density: DensityMode, auto_compact: bool) -> Self {
        let effective = match density {
            DensityMode::Default if auto_compact => DensityMode::Compact,
            other => other,
        };
        let [
            width,
            height,
            gap,
            pad,
            foot,
            text,
            line,
            value,
            title,
            list_row,
        ] = match effective {
            DensityMode::Compact => [166., 160., 11., 10., 30., 11., 17., 16., 13., 52.],
            DensityMode::Default => [210., 180., 11., 11., 31., 12., 19., 19., 15., 60.],
            DensityMode::Comfortable => [232., 198., 14., 14., 34., 13., 20., 20., 16., 68.],
        };
        Self {
            width,
            height,
            gap,
            pad,
            foot,
            text,
            line,
            value,
            title,
            list_row,
        }
    }

    pub fn panel(self, count: usize) -> f32 {
        2. * (PAD + 1.) + (self.width + self.gap) * count.max(3) as f32 - self.gap
    }
}

#[derive(Clone, Copy)]
pub struct Palette {
    pub dark: bool,
    pub ink: Rgba,
    pub muted: Rgba,
    pub line: Rgba,
    pub divider: Rgba,
    pub brand: Rgba,
    pub card: Rgba,
    pub solid: Rgba,
    pub track: Rgba,
    pub hover: Rgba,
    pub pressed: Rgba,
    pub edge: Rgba,
    pub focus: Rgba,
    pub success: Rgba,
    pub warning: Rgba,
    pub danger: Rgba,
    pub code: Rgba,
    pub inset: Rgba,
    pub paper: Rgba,
    pub border_strong: Rgba,
    pub frost: Rgba,
    pub sidebar_bg: Rgba,
    pub group_bg: Rgba,
    pub nav_track: Rgba,
    pub nav_active: Rgba,
    pub caption_hover: Rgba,
    pub switch_fg: Rgba,
}

impl Palette {
    pub fn new(dark: bool) -> Self {
        let [
            ink,
            muted,
            line,
            brand,
            card,
            solid,
            track,
            hover,
            pressed,
            edge,
            focus,
            success,
            warning,
            danger,
            code,
            inset,
            paper,
            border_strong,
            switch_fg,
        ] = if dark {
            // 严格对齐 docs/ui-design.md §3.1 暖灰 + 栗红橙（中性表面一律 R >= B，绝不偏蓝）
            [
                0xeeedea, 0xc8c5bd, 0x4b4644, 0xf28c69, 0x353432, 0x292827, 0x302e2c, 0x423a37,
                0x4c403b, 0x9e9890, 0xf28c69, 0x62c47d, 0xffcc82, 0xff8793, 0xc8c0b8, 0x3b3336,
                0x242221, 0x766668, 0x241b18,
            ]
        } else {
            // 亮色同步去除冷蓝灰，对齐 --glass-lab-light-base(#f5f4f2) / --glass-lab-light-card(#fffefa)
            [
                0x262521, 0x605953, 0xdbd6d0, 0x8b3028, 0xfffefa, 0xf5f4f2, 0xeae8e4, 0xf3efec,
                0xebe4df, 0x7c746c, 0x8b3028, 0x2c7a43, 0x865109, 0xad2e3e, 0x5b4d45, 0xf5f0ec,
                0xf2efeb, 0xac998c, 0xffffff,
            ]
        }
        .map(rgb);
        let frost = rgba(if dark { 0x292827eb } else { 0xf5f4f2f2 });
        let divider = rgba(if dark { 0x4b4644ad } else { 0xdbd6d0ad });
        let sidebar_bg = rgba(if dark { 0x35343288 } else { 0xfffefa99 });
        let group_bg = rgba(if dark { 0x353432eb } else { 0xfffefaf0 });
        let nav_track = rgba(if dark { 0xeeedea0d } else { 0x2625210a });
        let nav_active = rgba(if dark { 0x4b3b36ff } else { 0xf5e5e1ff });
        let caption_hover = rgba(if dark { 0xeeedea17 } else { 0x26252117 });
        Self {
            dark,
            ink,
            muted,
            line,
            divider,
            brand,
            card,
            solid,
            track,
            hover,
            pressed,
            edge,
            focus,
            success,
            warning,
            danger,
            code,
            inset,
            paper,
            border_strong,
            frost,
            sidebar_bg,
            group_bg,
            nav_track,
            nav_active,
            caption_hover,
            switch_fg,
        }
    }

    pub fn kind_localized(self, k: Kind, en: bool) -> (&'static [u8], Rgba, &'static str) {
        let (icon, light, dark, zh, eng) = match k {
            Kind::Text => (TEXT, 0x6a5699, 0xc1abff, "文本", "Text"),
            Kind::RichText => (TEXTFONT, 0x6a5699, 0xc1abff, "富文本", "Rich text"),
            Kind::Code => (SOURCECODE, 0x856ab2, 0xb49ce1, "代码", "Code"),
            Kind::Link => (LINK01, 0x24738a, 0x84d2de, "链接", "Link"),
            Kind::Color => (COLORPICKER, 0xa54623, 0xf09a66, "颜色", "Color"),
            Kind::Files => (FILE01, 0x54672d, 0xc6dc93, "文件", "Files"),
            Kind::Image => (IMAGE01, 0x23776d, 0x8edcc8, "图片", "Image"),
        };
        (
            icon,
            rgb(if self.dark { dark } else { light }),
            if en { eng } else { zh },
        )
    }

    pub fn shadow(self) -> BoxShadow {
        BoxShadow {
            color: rgba(if self.dark { 0x0000003d } else { 0x1e161224 }).into(),
            offset: point(px(0.), px(1.)),
            blur_radius: px(3.),
            spread_radius: px(0.),
            inset: false,
        }
    }

    pub fn settings_shadow(self) -> BoxShadow {
        BoxShadow {
            color: rgba(if self.dark { 0x00000028 } else { 0x1c120d0d }).into(),
            offset: point(px(0.), px(2.)),
            blur_radius: px(8.),
            spread_radius: px(0.),
            inset: false,
        }
    }

    pub fn hover_shadow(self) -> BoxShadow {
        BoxShadow {
            color: rgba(if self.dark { 0x00000044 } else { 0x41271720 }).into(),
            offset: point(px(0.), px(4.)),
            blur_radius: px(8.),
            spread_radius: px(0.),
            inset: false,
        }
    }

    pub fn popover_shadow(self) -> BoxShadow {
        BoxShadow {
            color: rgba(if self.dark { 0x00000066 } else { 0x1e161229 }).into(),
            offset: point(px(0.), px(6.)),
            blur_radius: px(16.),
            spread_radius: px(0.),
            inset: false,
        }
    }

    /// 透明壳体 1px 外描边（对齐 tokens.css `--glass-lab-*-line`）。
    pub fn shell_border(self) -> Rgba {
        rgba(if self.dark { 0xf4f0ed29 } else { 0x2d282424 })
    }

    /// 透明壳体柔和外阴影 + 顶部 1px 玻璃高光描边（在预留透明边距内平滑衰减，绝无直角截断）。
    pub fn shell_shadows(self) -> Vec<BoxShadow> {
        vec![
            BoxShadow {
                color: rgba(if self.dark { 0xffffff24 } else { 0xffffffc8 }).into(),
                offset: point(px(0.), px(1.)),
                blur_radius: px(0.),
                spread_radius: px(0.),
                inset: true,
            },
            BoxShadow {
                color: rgba(if self.dark { 0x00000048 } else { 0x1e16121a }).into(),
                offset: point(px(0.), px(2.)),
                blur_radius: px(5.),
                spread_radius: px(0.),
                inset: false,
            },
            BoxShadow {
                color: rgba(if self.dark { 0x0000005c } else { 0x1e161224 }).into(),
                offset: point(px(0.), px(6.)),
                blur_radius: px(12.),
                spread_radius: px(0.),
                inset: false,
            },
        ]
    }

    /// 轻量菜单/钉图壳体阴影（适配较小的透明边距）。
    pub fn compact_shell_shadows(self) -> Vec<BoxShadow> {
        vec![
            BoxShadow {
                color: rgba(if self.dark { 0xffffff24 } else { 0xffffffc8 }).into(),
                offset: point(px(0.), px(1.)),
                blur_radius: px(0.),
                spread_radius: px(0.),
                inset: true,
            },
            BoxShadow {
                color: rgba(if self.dark { 0x00000052 } else { 0x1e161222 }).into(),
                offset: point(px(0.), px(3.)),
                blur_radius: px(8.),
                spread_radius: px(0.),
                inset: false,
            },
        ]
    }
}

pub fn source_color(name: &str) -> Rgba {
    let app = name.to_lowercase();
    let has = |words: &[&str]| words.iter().any(|word| app.contains(word));
    rgb(
        if has(&["edge", "chrome", "firefox", "safari", "browser"]) {
            0x24778c
        } else if has(&["note", "记事", "备忘"]) {
            0x705db5
        } else if has(&["screenshot", "snip", "截图"]) {
            0xbd4059
        } else if has(&["figma", "sketch"]) {
            0x6c53ad
        } else if has(&["word", "office", "writer"]) {
            0x315ea4
        } else {
            0x706257
        },
    )
}

pub fn source_initial(name: &str) -> String {
    if name.eq_ignore_ascii_case("winword") {
        "W".to_owned()
    } else {
        name.chars()
            .next()
            .map(|c| c.to_uppercase().to_string())
            .unwrap_or_default()
    }
}

pub fn badge(dark: bool, hot: bool) -> ([u8; 4], [u8; 4], [u8; 4]) {
    let bg = match (dark, hot) {
        (true, true) => [255, 135, 147, 255],
        (true, false) => [58, 55, 52, 235],
        (false, true) => [173, 46, 62, 255],
        _ => [38, 37, 33, 219],
    };
    (
        bg,
        if dark && hot {
            [36, 27, 24, 255]
        } else {
            [255; 4]
        },
        [255, 255, 255, if dark { 71 } else { 89 }],
    )
}

#[test]
fn slots_include_shell_and_gaps() {
    let regular = Metrics::for_density(DensityMode::Default, false);
    let compact = Metrics::for_density(DensityMode::Compact, false);
    let comfortable = Metrics::for_density(DensityMode::Comfortable, false);
    assert_eq!(regular.panel(0), 682.);
    assert_eq!(regular.panel(4), 903.);
    assert_eq!(compact.panel(2), 550.);
    assert_eq!(height_for(DensityMode::Default, false), 310.);
    assert!(compact.width < regular.width && regular.width < comfortable.width);
    assert!(compact.list_row < regular.list_row && regular.list_row < comfortable.list_row);
    assert!(height_for(DensityMode::Compact, false) < height_for(DensityMode::Comfortable, false));
}

#[test]
fn dark_and_light_neutral_surfaces_are_warm_without_blue_cast() {
    let rgb_u8 = |c: Rgba| -> (u8, u8, u8) {
        (
            (c.r * 255.0).round() as u8,
            (c.g * 255.0).round() as u8,
            (c.b * 255.0).round() as u8,
        )
    };

    for dark in [true, false] {
        let p = Palette::new(dark);
        let surfaces = [
            ("frost", p.frost),
            ("solid", p.solid),
            ("card", p.card),
            ("track", p.track),
            ("hover", p.hover),
            ("pressed", p.pressed),
            ("line", p.line),
            ("divider", p.divider),
            ("paper", p.paper),
            ("edge", p.edge),
            ("inset", p.inset),
            ("sidebar_bg", p.sidebar_bg),
            ("group_bg", p.group_bg),
            ("nav_active", p.nav_active),
            ("code", p.code),
            ("ink", p.ink),
            ("muted", p.muted),
        ];
        for (name, color) in surfaces {
            let (r, g, b) = rgb_u8(color);
            assert!(
                r >= b,
                "theme dark={dark} token `{name}` has blue cast: rgb({r}, {g}, {b})"
            );
        }
        // 主面板卡片与设置页侧栏/分组卡片基底 RGB 完全一致
        assert_eq!(rgb_u8(p.card), rgb_u8(p.group_bg));
        assert_eq!(rgb_u8(p.card), rgb_u8(p.sidebar_bg));
        assert_eq!(rgb_u8(p.frost), rgb_u8(p.solid));
    }

    let dark = Palette::new(true);
    assert_eq!(rgb_u8(dark.frost), (0x29, 0x28, 0x27));
    assert_eq!(rgb_u8(dark.card), (0x35, 0x34, 0x32));
}

#[test]
fn nested_corner_radius_matches_ui_design_spec_section_5_2_1() {
    // §5.2.1 精确分段算例：R=8, B=6, d=3/4/10/13/16 => 5/4/4/5/6
    let expected = [
        (3.0, 5.0),
        (4.0, 4.0),
        (10.0, 4.0),
        (13.0, 5.0),
        (16.0, 6.0),
    ];
    for (d, want) in expected {
        let got = nested_corner_radius(8.0, 6.0, d, 28.0);
        assert!(
            (got - want).abs() < 1e-4,
            "d={d}: expected {want}, got {got}"
        );
    }

    // 短边封顶：R=8, B=6, d=3 -> r0=5，短边=8 -> 封顶为 4
    assert!((nested_corner_radius(8.0, 6.0, 3.0, 8.0) - 4.0).abs() < 1e-4);

    // 同步配对输入框左下 & 快捷键末行键帽右下：R=14, B=8, d=17 -> 7
    assert!((nested_corner_radius(CARD_RADIUS, CONTROL, 17.0, 35.0) - 7.0).abs() < 1e-4);

    // 设置窗右上角关闭按钮（同心弧）：R=20, B=0, d=1 -> 19
    assert_eq!(SETTINGS_RADIUS, 20.0);
    assert!((nested_corner_radius(SETTINGS_RADIUS, 0.0, 1.0, 44.0) - 19.0).abs() < 1e-4);

    // 钉图内图（同心弧）：R=12, B=0, d=1 -> 11
    assert!((nested_corner_radius(PIN_RADIUS, 0.0, 1.0, 100.0) - 11.0).abs() < 1e-4);

    // 父角为直角时保留子组件独立形状
    assert!((nested_corner_radius(0.0, 6.0, 3.0, 28.0) - 6.0).abs() < 1e-4);
}
