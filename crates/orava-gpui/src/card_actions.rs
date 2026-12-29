//! v0.1.8 方案 C 智能卡片动作、上下文菜单生成与「自定义」分组筛选纯逻辑模型。
//! 不直接依赖 GPUI 渲染上下文，便于单元测试 100% 覆盖。

use crate::{icons::*, smart_actions};
use orava_core::{ClipSummary, Kind};

/// 悬停态按内容类型露出的 1 个高频智能动作。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QuickCardAction {
    OcrImage,
    OpenLink,
    CycleColorFormat,
    EditFullText,
}

impl QuickCardAction {
    /// 按剪贴板内容类型返回对应的悬停高频动作；普通多文件 `Kind::Files` 无专属高频动作。
    pub const fn for_kind(kind: Kind) -> Option<Self> {
        match kind {
            Kind::Image => Some(Self::OcrImage),
            Kind::Link => Some(Self::OpenLink),
            Kind::Color => Some(Self::CycleColorFormat),
            Kind::Text | Kind::Code | Kind::RichText => Some(Self::EditFullText),
            Kind::Files => None,
        }
    }

    /// 按完整摘要判定悬停高频动作（单张本地图片文件同样拥有 OCR 提字入口）。
    pub fn for_clip(clip: &ClipSummary) -> Option<Self> {
        if crate::image_files::is_image_like_clip(clip) {
            Some(Self::OcrImage)
        } else {
            Self::for_kind(clip.kind)
        }
    }

    pub const fn icon_data(self) -> &'static [u8] {
        match self {
            Self::OcrImage => OCR_SCAN,
            Self::OpenLink => LINK_SQUARE02,
            Self::CycleColorFormat => COLORPICKER,
            Self::EditFullText => PENCIL,
        }
    }

    pub const fn tooltip(self, en: bool) -> &'static str {
        match (self, en) {
            (Self::OcrImage, false) => "提取文字 (OCR)",
            (Self::OcrImage, true) => "Extract text (OCR)",
            (Self::OpenLink, false) => "在浏览器中打开",
            (Self::OpenLink, true) => "Open in browser",
            (Self::CycleColorFormat, false) => "切换色值格式并复制",
            (Self::CycleColorFormat, true) => "Cycle color format & copy",
            (Self::EditFullText, false) => "查看与编辑全文",
            (Self::EditFullText, true) => "View & edit full text",
        }
    }
}

/// 右键菜单 / `···` 更多菜单项语义动作。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CardMenuAction {
    PreviewImage,
    OcrClip,
    PinImageClip,
    SaveImageClip,
    OpenLink,
    CopyPlainLink,
    CopyColorHex,
    CopyColorRgb,
    CopyColorHsl,
    EditFullText,
    FormatJsonCopy,
    TrimAndPaste,
    TogglePin,
    EditMeta,
    Delete,
}

/// 菜单行（动作项或分割线）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CardMenuEntry {
    Action {
        action: CardMenuAction,
        label: &'static str,
        danger: bool,
    },
    Separator,
}

/// 按内容类型动态生成方案 C 右键 / `···` 菜单项（含 JSON 容器条件显示）。
#[cfg(test)]
pub fn build_card_menu(
    kind: Kind,
    preview_text: &str,
    pinned: bool,
    en: bool,
) -> Vec<CardMenuEntry> {
    build_card_menu_inner(kind, false, preview_text, pinned, en)
}

/// 按完整 `ClipSummary` 动态生成右键 / `···` 菜单项（单张本地图片文件同样具备查看大图 / OCR / 钉图 / 另存能力）。
pub fn build_card_menu_for_clip(clip: &ClipSummary, en: bool) -> Vec<CardMenuEntry> {
    let is_image_file = crate::image_files::is_single_image_file(clip);
    build_card_menu_inner(
        clip.kind,
        is_image_file,
        &clip.preview_text,
        clip.pinned,
        en,
    )
}

fn build_card_menu_inner(
    kind: Kind,
    is_single_image_file: bool,
    preview_text: &str,
    pinned: bool,
    en: bool,
) -> Vec<CardMenuEntry> {
    let mut items = Vec::with_capacity(8);
    let act = |action, zh, eng, danger| CardMenuEntry::Action {
        action,
        label: if en { eng } else { zh },
        danger,
    };

    let effective_kind = if is_single_image_file {
        Kind::Image
    } else {
        kind
    };

    match effective_kind {
        Kind::Image => {
            items.push(act(
                CardMenuAction::PreviewImage,
                "查看大图 (Space)",
                "View image (Space)",
                false,
            ));
            items.push(act(
                CardMenuAction::OcrClip,
                "提取文字 (OCR)",
                "Extract text (OCR)",
                false,
            ));
            items.push(act(
                CardMenuAction::PinImageClip,
                "钉到桌面",
                "Pin to desktop",
                false,
            ));
            items.push(act(
                CardMenuAction::SaveImageClip,
                "另存为 PNG",
                "Save as PNG",
                false,
            ));
            items.push(CardMenuEntry::Separator);
        }
        Kind::Link => {
            items.push(act(
                CardMenuAction::OpenLink,
                "在浏览器中打开",
                "Open in browser",
                false,
            ));
            items.push(act(
                CardMenuAction::CopyPlainLink,
                "复制纯链接",
                "Copy plain link",
                false,
            ));
            items.push(CardMenuEntry::Separator);
        }
        Kind::Color => {
            items.push(act(
                CardMenuAction::CopyColorHex,
                "复制 HEX",
                "Copy HEX",
                false,
            ));
            items.push(act(
                CardMenuAction::CopyColorRgb,
                "复制 RGB",
                "Copy RGB",
                false,
            ));
            items.push(act(
                CardMenuAction::CopyColorHsl,
                "复制 HSL",
                "Copy HSL",
                false,
            ));
            items.push(CardMenuEntry::Separator);
        }
        Kind::Text | Kind::Code | Kind::RichText => {
            items.push(act(
                CardMenuAction::EditFullText,
                "查看与编辑全文",
                "View & edit full text",
                false,
            ));
            if smart_actions::may_be_json_container_preview(preview_text) {
                items.push(act(
                    CardMenuAction::FormatJsonCopy,
                    "格式化 JSON 并复制",
                    "Format JSON & copy",
                    false,
                ));
            }
            items.push(act(
                CardMenuAction::TrimAndPaste,
                "去除首尾空白并粘贴",
                "Trim whitespace & paste",
                false,
            ));
            items.push(CardMenuEntry::Separator);
        }
        Kind::Files => {}
    }

    items.push(act(
        CardMenuAction::TogglePin,
        if pinned { "取消置顶" } else { "置顶" },
        if pinned { "Unpin" } else { "Pin" },
        false,
    ));
    items.push(act(
        CardMenuAction::EditMeta,
        "编辑备注与分组...",
        "Edit note & group...",
        false,
    ));
    items.push(act(CardMenuAction::Delete, "删除", "Delete", true));
    items
}

/// 估算上下文菜单总高度（用于壳体内边界防溢出夹紧）。
pub fn estimate_menu_height(entries: &[CardMenuEntry]) -> f32 {
    let mut h = 12.0; // 上下 padding 6+6
    for (idx, entry) in entries.iter().enumerate() {
        if idx > 0 {
            h += 2.0;
        }
        h += match entry {
            CardMenuEntry::Action { .. } => 28.0,
            CardMenuEntry::Separator => 7.0,
        };
    }
    h
}

/// 计算上下文菜单在面板壳体内的定位坐标，自动防止右侧与底部溢出。
pub fn clamp_menu_position(
    raw_x: f32,
    raw_y: f32,
    menu_w: f32,
    menu_h: f32,
    shell_w: f32,
    shell_h: f32,
    margin: f32,
) -> (f32, f32) {
    let max_x = (shell_w - margin - menu_w).max(margin);
    let max_y = (shell_h - margin - menu_h).max(margin);
    (raw_x.clamp(margin, max_x), raw_y.clamp(margin, max_y))
}

/// 「自定义」标签下的分组子筛选条件。
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub enum CustomGroupFilter {
    #[default]
    All,
    Ungrouped,
    Group(String),
}

/// 判定卡片是否满足「自定义」标签及当前分组胶囊筛选条件。
/// 老版本已置顶记录（`pinned == true && board == None`）自动归入 `All` 与 `Ungrouped`。
pub fn matches_custom_filter(clip: &ClipSummary, filter: &CustomGroupFilter) -> bool {
    match filter {
        CustomGroupFilter::All => clip.pinned || clip.board.is_some(),
        CustomGroupFilter::Ungrouped => clip.pinned && clip.board.is_none(),
        CustomGroupFilter::Group(name) => clip.board.as_deref() == Some(name.as_str()),
    }
}

/// 判定卡片是否命中顶部搜索词（同步匹配 `preview_text` / `source_app` / `title` / `board`）。
pub fn matches_search_query(clip: &ClipSummary, query_lower: &str) -> bool {
    if query_lower.is_empty() {
        return true;
    }
    clip.preview_text.to_lowercase().contains(query_lower)
        || clip
            .source_app
            .as_deref()
            .is_some_and(|a| a.to_lowercase().contains(query_lower))
        || clip
            .title
            .as_deref()
            .is_some_and(|t| t.to_lowercase().contains(query_lower))
        || clip
            .board
            .as_deref()
            .is_some_and(|b| b.to_lowercase().contains(query_lower))
}

#[cfg(test)]
mod tests {
    use super::{
        CardMenuAction, CardMenuEntry, CustomGroupFilter, QuickCardAction, build_card_menu,
        clamp_menu_position, matches_custom_filter, matches_search_query,
    };
    use crate::theme::{CARD_RADIUS, CONTROL, Palette, nested_corner_radius};
    use orava_core::{ClipId, ClipSummary, Hlc, Kind};

    fn make_clip(
        kind: Kind,
        preview: &str,
        pinned: bool,
        title: Option<&str>,
        board: Option<&str>,
    ) -> ClipSummary {
        let hlc = Hlc::new(1000, 0).expect("valid test Hlc");
        ClipSummary {
            id: ClipId::from_bytes([1; 16]),
            kind,
            preview_text: preview.to_owned(),
            source_app: Some("VS Code".to_owned()),
            created_hlc: hlc,
            sort_hlc: hlc,
            total_size: preview.len() as u64,
            pinned,
            sensitive: false,
            title: title.map(str::to_owned),
            board: board.map(str::to_owned),
        }
    }

    fn menu_actions(entries: &[CardMenuEntry]) -> Vec<CardMenuAction> {
        entries
            .iter()
            .filter_map(|e| match *e {
                CardMenuEntry::Action { action, .. } => Some(action),
                CardMenuEntry::Separator => None,
            })
            .collect()
    }

    #[test]
    fn plan_c_quick_action_and_menu_items_match_kind_and_json_guard() {
        assert_eq!(
            QuickCardAction::for_kind(Kind::Image),
            Some(QuickCardAction::OcrImage)
        );
        assert_eq!(
            QuickCardAction::for_kind(Kind::Link),
            Some(QuickCardAction::OpenLink)
        );
        assert_eq!(
            QuickCardAction::for_kind(Kind::Color),
            Some(QuickCardAction::CycleColorFormat)
        );
        assert_eq!(
            QuickCardAction::for_kind(Kind::Text),
            Some(QuickCardAction::EditFullText)
        );
        assert_eq!(
            QuickCardAction::for_kind(Kind::Code),
            Some(QuickCardAction::EditFullText)
        );
        assert_eq!(
            QuickCardAction::for_kind(Kind::RichText),
            Some(QuickCardAction::EditFullText)
        );
        assert_eq!(QuickCardAction::for_kind(Kind::Files), None);

        // 图片菜单
        let img_menu = menu_actions(&build_card_menu(Kind::Image, "", false, false));
        assert_eq!(
            img_menu,
            vec![
                CardMenuAction::PreviewImage,
                CardMenuAction::OcrClip,
                CardMenuAction::PinImageClip,
                CardMenuAction::SaveImageClip,
                CardMenuAction::TogglePin,
                CardMenuAction::EditMeta,
                CardMenuAction::Delete,
            ]
        );

        // 链接菜单
        let link_menu = menu_actions(&build_card_menu(Kind::Link, "https://a.com", true, true));
        assert_eq!(
            link_menu,
            vec![
                CardMenuAction::OpenLink,
                CardMenuAction::CopyPlainLink,
                CardMenuAction::TogglePin,
                CardMenuAction::EditMeta,
                CardMenuAction::Delete,
            ]
        );

        // 颜色菜单
        let color_menu = menu_actions(&build_card_menu(Kind::Color, "#B85224", false, false));
        assert_eq!(
            color_menu,
            vec![
                CardMenuAction::CopyColorHex,
                CardMenuAction::CopyColorRgb,
                CardMenuAction::CopyColorHsl,
                CardMenuAction::TogglePin,
                CardMenuAction::EditMeta,
                CardMenuAction::Delete,
            ]
        );

        // 合法 JSON 对象/数组显示「格式化 JSON 并复制」
        let json_menu = menu_actions(&build_card_menu(
            Kind::Code,
            r#"{"ok":true,"items":[1,2]}"#,
            false,
            false,
        ));
        assert!(json_menu.contains(&CardMenuAction::FormatJsonCopy));
        assert!(json_menu.contains(&CardMenuAction::EditFullText));
        assert!(json_menu.contains(&CardMenuAction::TrimAndPaste));

        // 普通文本或纯数字（非 JSON 容器）不显示「格式化 JSON 并复制」
        let plain_menu = menu_actions(&build_card_menu(Kind::Text, "hello world", false, false));
        assert!(!plain_menu.contains(&CardMenuAction::FormatJsonCopy));
        let num_menu = menu_actions(&build_card_menu(Kind::Text, "12345", false, false));
        assert!(!num_menu.contains(&CardMenuAction::FormatJsonCopy));

        // 超过 512 字符被截断的长 JSON 预览仍显示「格式化 JSON 并复制」（由 Runtime 读完整正文解析）
        let long_json_preview = format!("{{\"items\":[{{\"name\":\"{}\"…", "a".repeat(500));
        let long_json_menu = menu_actions(&build_card_menu(
            Kind::Code,
            &long_json_preview,
            false,
            false,
        ));
        assert!(long_json_menu.contains(&CardMenuAction::FormatJsonCopy));

        // 单张本地图片文件在方案 C 悬停图标与右键菜单中具备图片完整能力；多文件回退为普通文件
        let single_img_file = make_clip(
            Kind::Files,
            "file:///C:/Users/demo/%E5%8F%91%E7%A5%A8.jpg",
            false,
            None,
            None,
        );
        assert_eq!(
            QuickCardAction::for_clip(&single_img_file),
            Some(QuickCardAction::OcrImage)
        );
        let single_img_menu =
            menu_actions(&super::build_card_menu_for_clip(&single_img_file, false));
        assert!(single_img_menu.contains(&CardMenuAction::PreviewImage));
        assert!(single_img_menu.contains(&CardMenuAction::OcrClip));
        assert!(single_img_menu.contains(&CardMenuAction::PinImageClip));
        assert!(single_img_menu.contains(&CardMenuAction::SaveImageClip));

        let multi_files = make_clip(
            Kind::Files,
            "file:///C:/a.png\nfile:///C:/b.jpg",
            false,
            None,
            None,
        );
        assert_eq!(QuickCardAction::for_clip(&multi_files), None);
        let multi_menu = menu_actions(&super::build_card_menu_for_clip(&multi_files, false));
        assert!(!multi_menu.contains(&CardMenuAction::PreviewImage));
    }

    #[test]
    fn custom_group_filter_and_search_match_title_and_board() {
        let legacy_pinned = make_clip(Kind::Text, "old pinned", true, None, None);
        let grouped_only = make_clip(
            Kind::Code,
            "fn main() {}",
            false,
            Some("启动脚本"),
            Some("研发"),
        );
        let pinned_and_grouped = make_clip(
            Kind::Link,
            "https://rust-lang.org",
            true,
            Some("Rust 官网"),
            Some("常用"),
        );
        let normal = make_clip(Kind::Text, "plain clip", false, None, None);

        // 全部：pinned || board.is_some()
        assert!(matches_custom_filter(
            &legacy_pinned,
            &CustomGroupFilter::All
        ));
        assert!(matches_custom_filter(
            &grouped_only,
            &CustomGroupFilter::All
        ));
        assert!(matches_custom_filter(
            &pinned_and_grouped,
            &CustomGroupFilter::All
        ));
        assert!(!matches_custom_filter(&normal, &CustomGroupFilter::All));

        // 未分组：pinned && board.is_none()（老置顶兼容）
        assert!(matches_custom_filter(
            &legacy_pinned,
            &CustomGroupFilter::Ungrouped
        ));
        assert!(!matches_custom_filter(
            &grouped_only,
            &CustomGroupFilter::Ungrouped
        ));
        assert!(!matches_custom_filter(
            &pinned_and_grouped,
            &CustomGroupFilter::Ungrouped
        ));
        assert!(!matches_custom_filter(
            &normal,
            &CustomGroupFilter::Ungrouped
        ));

        // 指定分组
        let dev_filter = CustomGroupFilter::Group("研发".to_owned());
        assert!(matches_custom_filter(&grouped_only, &dev_filter));
        assert!(!matches_custom_filter(&legacy_pinned, &dev_filter));
        assert!(!matches_custom_filter(&pinned_and_grouped, &dev_filter));

        // 搜索同步命中 title / board / preview_text / source_app
        assert!(matches_search_query(&grouped_only, "启动脚本"));
        assert!(matches_search_query(&grouped_only, "研发"));
        assert!(matches_search_query(&grouped_only, "fn main"));
        assert!(matches_search_query(&grouped_only, "vs code"));
        assert!(!matches_search_query(&grouped_only, "不存在的词"));
    }

    #[test]
    fn menu_clamping_nested_radius_and_warm_gray_palette_hold() {
        let (x, y) = clamp_menu_position(620.0, 560.0, 180.0, 210.0, 640.0, 580.0, 10.0);
        assert!((x - 450.0).abs() < 0.01);
        assert!((y - 360.0).abs() < 0.01);

        // §5.2.1 嵌套圆角断言：父容器 R=14、s=1、p=6 => d=7 (0.5R)，同心与 0.5R 连续交汇为 7.0
        let end_r = nested_corner_radius(CARD_RADIUS, CONTROL, 7.0, 28.0);
        assert!((end_r - 7.0).abs() < 0.01);

        // §3.1 暗色暖灰中性面全部满足 R >= B（绝无偏蓝）
        let dark = Palette::new(true);
        for surface in [
            dark.solid,
            dark.card,
            dark.track,
            dark.hover,
            dark.pressed,
            dark.paper,
            dark.nav_active,
            dark.line,
        ] {
            assert!(
                surface.r >= surface.b,
                "dark neutral surface must be warm gray (R >= B), got {surface:?}"
            );
        }
    }
}
