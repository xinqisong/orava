//! app/src/styles/tokens.css 与 panel.css / settings.css / timeline.css 的 frosted / lg-dom 取值。
use crate::{icons::*, settings_model::DensityMode};
use gpui::{BoxShadow, Font, FontFallbacks, Rgba, point, px, rgb, rgba};
use orava_core::Kind;

pub const RADIUS: f32 = 20.;
pub const SHELL_SHADOW_INSET: f32 = 16.;
pub const MENU_SHADOW_INSET: f32 = 12.;
pub const SETTINGS_SHADOW_INSET: f32 = 12.;
pub const SETTINGS_RADIUS: f32 = 16.;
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
pub const LIST_WINDOW_WIDTH: f32 = 640.;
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
            [
                0xeeedea, 0xc8c5bd, 0x4a4f57, 0xf28c69, 0x292d34, 0x2b2d31, 0x292e35, 0x343c45,
                0x2e3b4b, 0xa1acbb, 0x9dc8ff, 0x62c47d, 0xffcc82, 0xff8793, 0xb1d0f2, 0x3b3336,
                0x1d2025, 0x766668, 0x1d2025,
            ]
        } else {
            [
                0x262521, 0x54575b, 0xd4d6d9, 0x8b3028, 0xffffff, 0xf2f1ef, 0xe6e6e7, 0xf6f8fa,
                0xedf0f4, 0x6a7582, 0x235aa3, 0x2c7a43, 0x865109, 0xad2e3e, 0x385576, 0xf5f0ec,
                0xf2f1ef, 0xac998c, 0xffffff,
            ]
        }
        .map(rgb);
        let frost = rgba(if dark { 0x2b2d31eb } else { 0xf2f1eff2 });
        let divider = rgba(if dark { 0x4a4f57ad } else { 0xd4d6d9ad });
        let sidebar_bg = rgba(if dark { 0x35343288 } else { 0xfffefa99 });
        let group_bg = rgba(if dark { 0x353432e8 } else { 0xfffefaf0 });
        let nav_track = rgba(if dark { 0xeeedea0d } else { 0x2625210a });
        let nav_active = rgba(if dark { 0x463a39ff } else { 0xf5e5e1ff });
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
            color: rgba(if self.dark { 0x0000003d } else { 0x191f2524 }).into(),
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
                color: rgba(if self.dark { 0x00000048 } else { 0x191f251a }).into(),
                offset: point(px(0.), px(2.)),
                blur_radius: px(5.),
                spread_radius: px(0.),
                inset: false,
            },
            BoxShadow {
                color: rgba(if self.dark { 0x0000005c } else { 0x191f2524 }).into(),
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
                color: rgba(if self.dark { 0x00000052 } else { 0x191f2522 }).into(),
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
