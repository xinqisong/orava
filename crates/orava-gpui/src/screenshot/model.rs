//! 截图编辑器数据模型、颜色预设、标注工具、撤销/重做栈与双语文案。
//! 严格对齐 `app/src/features/screenshot/captureModel.ts` 与 `screenshotCopy.ts`。

use crate::screenshot::geometry::{PixelPoint, PixelRect, SizePx};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CaptureMode {
    Screenshot,
    ColorPicker,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ColorFormat {
    Hex,
    Rgb,
}

impl ColorFormat {
    pub const fn toggle(self) -> Self {
        match self {
            Self::Hex => Self::Rgb,
            Self::Rgb => Self::Hex,
        }
    }

    pub const fn badge(self) -> &'static str {
        match self {
            Self::Hex => "HEX",
            Self::Rgb => "RGB",
        }
    }

    pub fn format(self, rgb: [u8; 3]) -> String {
        match self {
            Self::Hex => format!("#{:02X}{:02X}{:02X}", rgb[0], rgb[1], rgb[2]),
            Self::Rgb => format!("rgb({}, {}, {})", rgb[0], rgb[1], rgb[2]),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ColorPickerKeyAction {
    Pick(ColorFormat),
    ToggleFormat,
    Cancel,
    Ignore,
}

/// 纯函数：独立屏幕取色模式单按 `Shift` 切换 `HEX/RGB` 的边沿判定状态机。
/// 当打开取色器时 `Shift` 已处于按下状态（例如全局热键 `Ctrl+Shift+C` 触发），
/// 先松开 `Ctrl` 时 `shift_was_down` 为 `true`，不会误触切换；直到松开 `Shift` 并再次单独按下才切换。
pub fn step_shift_format_toggle(shift_was_down: &mut bool, shift: bool, other_mods: bool) -> bool {
    let toggled = shift && !other_mods && !*shift_was_down;
    *shift_was_down = shift;
    toggled
}

/// 纯函数：独立屏幕取色模式按键映射（Esc 取消，Enter/C 复制，Shift+C 强制 RGB，Tab/Space 切换 HEX/RGB）。
pub fn resolve_color_picker_key(
    key: &str,
    shift: bool,
    ctrl: bool,
    current: ColorFormat,
) -> ColorPickerKeyAction {
    match key.to_ascii_lowercase().as_str() {
        "escape" => ColorPickerKeyAction::Cancel,
        "enter" if !ctrl => ColorPickerKeyAction::Pick(current),
        "c" if !ctrl => {
            if shift {
                ColorPickerKeyAction::Pick(ColorFormat::Rgb)
            } else {
                ColorPickerKeyAction::Pick(current)
            }
        }
        "tab" | "space" if !ctrl => ColorPickerKeyAction::ToggleFormat,
        _ => ColorPickerKeyAction::Ignore,
    }
}

/// 纯函数：截图模式放大镜可见时，按单键 `C` 取 `#RRGGBB`、按 `Shift+C` 取 `rgb(r, g, b)`。
pub fn resolve_screenshot_color_pick_key(
    key: &str,
    shift: bool,
    ctrl: bool,
    alt: bool,
    magnifier_visible: bool,
) -> Option<ColorFormat> {
    if !magnifier_visible || ctrl || alt {
        return None;
    }
    if key.eq_ignore_ascii_case("c") {
        Some(if shift {
            ColorFormat::Rgb
        } else {
            ColorFormat::Hex
        })
    } else {
        None
    }
}

/// 纯函数：截图模式选区已确定时，按单键 `O` 触发离线 OCR；文字标注输入态（`has_text_draft == true`）绝不触发。
pub fn should_trigger_ocr_shortcut(
    key: &str,
    ctrl: bool,
    alt: bool,
    has_crop: bool,
    has_text_draft: bool,
    busy: bool,
) -> bool {
    if busy || has_text_draft || !has_crop || ctrl || alt {
        return false;
    }
    key.eq_ignore_ascii_case("o")
}

pub const MAX_ANNOTATIONS: usize = 96;
pub const MAX_POINTS: usize = 2048;
pub const MIN_POINT_STEP: f32 = 0.75;

pub const STROKE_MIN: u32 = 1;
pub const STROKE_MAX: u32 = 10;
pub const STROKE_DEFAULT: u32 = 3;

pub const MOSAIC_MIN: u32 = 4;
pub const MOSAIC_MAX: u32 = 32;
pub const MOSAIC_DEFAULT: u32 = 12;

pub const FONT_MIN: u32 = 14;
pub const FONT_MAX: u32 = 48;
pub const FONT_DEFAULT: u32 = 20;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EditorTool {
    Move,
    Rect,
    Ellipse,
    Arrow,
    Pen,
    Line,
    Dash,
    Mosaic,
    Cover,
    Text,
}

impl EditorTool {
    pub const ANNOTATION_TOOLS: [Self; 9] = [
        Self::Rect,
        Self::Ellipse,
        Self::Arrow,
        Self::Pen,
        Self::Line,
        Self::Dash,
        Self::Mosaic,
        Self::Cover,
        Self::Text,
    ];

    pub const fn has_options(self) -> bool {
        !matches!(self, Self::Move | Self::Cover)
    }

    pub const fn shortcut_key(self) -> &'static str {
        match self {
            Self::Move => "V",
            Self::Rect => "B",
            Self::Ellipse => "E",
            Self::Arrow => "A",
            Self::Pen => "P",
            Self::Line => "L",
            Self::Dash => "D",
            Self::Mosaic => "M",
            Self::Cover => "R",
            Self::Text => "T",
        }
    }

    pub fn from_shortcut(key: &str) -> Option<Self> {
        match key.to_ascii_uppercase().as_str() {
            "V" => Some(Self::Move),
            "B" => Some(Self::Rect),
            "E" => Some(Self::Ellipse),
            "A" => Some(Self::Arrow),
            "P" => Some(Self::Pen),
            "L" => Some(Self::Line),
            "D" => Some(Self::Dash),
            "M" => Some(Self::Mosaic),
            "R" => Some(Self::Cover),
            "T" => Some(Self::Text),
            _ => None,
        }
    }

    pub const fn label(self, en: bool) -> &'static str {
        match (self, en) {
            (Self::Move, false) => "移动选区",
            (Self::Move, true) => "Move selection",
            (Self::Rect, false) => "矩形",
            (Self::Rect, true) => "Rectangle",
            (Self::Ellipse, false) => "椭圆",
            (Self::Ellipse, true) => "Ellipse",
            (Self::Arrow, false) => "箭头",
            (Self::Arrow, true) => "Arrow",
            (Self::Pen, false) => "画笔",
            (Self::Pen, true) => "Pencil",
            (Self::Line, false) => "实线",
            (Self::Line, true) => "Line",
            (Self::Dash, false) => "虚线",
            (Self::Dash, true) => "Dashed line",
            (Self::Mosaic, false) => "马赛克",
            (Self::Mosaic, true) => "Mosaic",
            (Self::Cover, false) => "实色遮盖",
            (Self::Cover, true) => "Solid cover",
            (Self::Text, false) => "文字标注",
            (Self::Text, true) => "Text",
        }
    }
}

/// 严格对齐 `tokens.css` 标注颜色预设（稳定且独立于明暗主题）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InkColor {
    Red,
    Blue,
    Gold,
    White,
    Green,
    Cover,
}

impl InkColor {
    pub const ALL: [Self; 6] = [
        Self::Red,
        Self::Blue,
        Self::Gold,
        Self::White,
        Self::Green,
        Self::Cover,
    ];

    pub const fn hex(self) -> u32 {
        match self {
            Self::Red => 0xed503b,
            Self::Blue => 0x287be2,
            Self::Gold => 0xf7ad14,
            Self::White => 0xffffff,
            Self::Green => 0x149c6d,
            Self::Cover => 0x101218,
        }
    }

    pub const fn rgba(self) -> [u8; 4] {
        let hex = self.hex();
        [
            ((hex >> 16) & 0xff) as u8,
            ((hex >> 8) & 0xff) as u8,
            (hex & 0xff) as u8,
            255,
        ]
    }

    pub const fn label(self, en: bool) -> &'static str {
        match (self, en) {
            (Self::Red, false) => "朱红",
            (Self::Red, true) => "Coral",
            (Self::Blue, false) => "湖蓝",
            (Self::Blue, true) => "Blue",
            (Self::Gold, false) => "金黄",
            (Self::Gold, true) => "Gold",
            (Self::White, false) => "浅白",
            (Self::White, true) => "White",
            (Self::Green, false) => "松绿",
            (Self::Green, true) => "Jade",
            (Self::Cover, false) => "炭黑",
            (Self::Cover, true) => "Charcoal",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Annotation {
    pub tool: EditorTool,
    pub color: [u8; 4],
    pub line_width: u32,
    pub mosaic_size: u32,
    pub font_size: u32,
    pub points: Vec<PixelPoint>,
    pub text: String,
}

impl Annotation {
    pub fn new_stroke(
        tool: EditorTool,
        color: InkColor,
        line_width: u32,
        mosaic_size: u32,
        start: PixelPoint,
    ) -> Self {
        Self {
            tool,
            color: if tool == EditorTool::Cover {
                InkColor::Cover.rgba()
            } else {
                color.rgba()
            },
            line_width: line_width.clamp(STROKE_MIN, STROKE_MAX),
            mosaic_size: mosaic_size.clamp(MOSAIC_MIN, MOSAIC_MAX),
            font_size: FONT_DEFAULT,
            points: vec![start],
            text: String::new(),
        }
    }

    pub fn new_text(color: InkColor, font_size: u32, anchor: PixelPoint, text: String) -> Self {
        Self {
            tool: EditorTool::Text,
            color: color.rgba(),
            line_width: STROKE_DEFAULT,
            mosaic_size: MOSAIC_DEFAULT,
            font_size: font_size.clamp(FONT_MIN, FONT_MAX),
            points: vec![anchor],
            text,
        }
    }

    pub fn add_point(&mut self, point: PixelPoint) {
        if self.tool != EditorTool::Pen {
            if self.points.len() < 2 {
                self.points.push(point);
            } else {
                self.points[1] = point;
            }
            return;
        }
        if let Some(&last) = self.points.last()
            && last.dist(point) < MIN_POINT_STEP
        {
            return;
        }
        if self.points.len() >= MAX_POINTS {
            let mut decimated = Vec::with_capacity(self.points.len() / 2 + 1);
            for (idx, pt) in self.points.iter().copied().enumerate() {
                if idx % 2 == 0 {
                    decimated.push(pt);
                }
            }
            self.points = decimated;
        }
        self.points.push(point);
    }

    pub fn is_usable(&self) -> bool {
        match self.tool {
            EditorTool::Move => false,
            EditorTool::Text => !self.text.trim().is_empty() && !self.points.is_empty(),
            EditorTool::Pen => !self.points.is_empty(),
            EditorTool::Rect | EditorTool::Ellipse | EditorTool::Mosaic | EditorTool::Cover => {
                let (Some(a), Some(b)) = (self.points.first(), self.points.get(1)) else {
                    return false;
                };
                (b.x - a.x).abs() >= 1.0 && (b.y - a.y).abs() >= 1.0
            }
            EditorTool::Line | EditorTool::Dash | EditorTool::Arrow => {
                let (Some(a), Some(b)) = (self.points.first(), self.points.get(1)) else {
                    return false;
                };
                a.dist(*b) >= MIN_POINT_STEP
            }
        }
    }

    pub fn rect_in(&self, bounds: SizePx) -> Option<PixelRect> {
        let (Some(&a), Some(&b)) = (self.points.first(), self.points.last()) else {
            return None;
        };
        if a == b {
            return None;
        }
        let r = PixelRect::from_points(a, b, bounds);
        (r.width > 0 && r.height > 0).then_some(r)
    }
}

/// 撤销 / 重做历史栈。
#[derive(Clone, Debug, Default)]
pub struct MarkHistory {
    pub marks: Vec<Annotation>,
    pub undone: Vec<Annotation>,
}

impl MarkHistory {
    pub fn can_add(&self) -> bool {
        self.marks.len() < MAX_ANNOTATIONS
    }

    pub fn push(&mut self, mark: Annotation) -> bool {
        if !self.can_add() || !mark.is_usable() {
            return false;
        }
        self.marks.push(mark);
        self.undone.clear();
        true
    }

    pub fn undo(&mut self) -> bool {
        if let Some(last) = self.marks.pop() {
            self.undone.push(last);
            true
        } else {
            false
        }
    }

    pub fn redo(&mut self) -> bool {
        if let Some(last) = self.undone.pop() {
            self.marks.push(last);
            true
        } else {
            false
        }
    }
}

#[derive(Clone, Copy)]
pub struct ScreenshotCopy {
    pub select_hint: &'static str,
    pub confirm_hint: &'static str,
    pub again: &'static str,
    pub undo: &'static str,
    pub redo: &'static str,
    pub ocr_short: &'static str,
    pub ocr_tip: &'static str,
    pub pin_short: &'static str,
    pub save_short: &'static str,
    pub copy_short: &'static str,
    pub cancel: &'static str,
    pub pixels: &'static str,
    pub stroke: &'static str,
    pub font_size: &'static str,
    pub mosaic_hint: &'static str,
    pub cover_hint: &'static str,
    pub text_placeholder: &'static str,
    pub expand: &'static str,
    pub limit_reached: &'static str,
    pub pin_limit_reached: &'static str,
    pub working: &'static str,
    pub finish_failed: &'static str,
    pub magnifier_pick_hint: &'static str,
    pub color_picker_hint: &'static str,
    pub color_pick_failed: &'static str,
}

impl ScreenshotCopy {
    pub const fn for_lang(en: bool) -> Self {
        if en {
            Self {
                select_hint: "Drag to select · Ctrl+A full screen · Esc cancel",
                confirm_hint: "Click window or press Enter to confirm · Drag to select · Esc cancel",
                again: "Reselect",
                undo: "Undo",
                redo: "Redo",
                ocr_short: "OCR",
                ocr_tip: "Extract text · O",
                pin_short: "Pin",
                save_short: "Save",
                copy_short: "Copy",
                cancel: "Cancel",
                pixels: "Mosaic",
                stroke: "Width",
                font_size: "Font",
                mosaic_hint: "Drag to mosaic. Use Solid cover for sensitive data.",
                cover_hint: "Opaque cover replaces pixels.",
                text_placeholder: "Type text (Enter to place, Esc to cancel)",
                expand: "Show toolbar · H",
                limit_reached: "Annotation limit reached. Undo one to continue.",
                pin_limit_reached: "Pin limit reached (max 3 pins / 64 MiB total).",
                working: "Exporting PNG…",
                finish_failed: "Could not complete screenshot. Try again.",
                magnifier_pick_hint: "C pick",
                color_picker_hint: "Click to copy · Shift HEX/RGB · Esc cancel",
                color_pick_failed: "Could not copy picked color. Try again.",
            }
        } else {
            Self {
                select_hint: "拖动框选　·　Ctrl+A 全屏　·　Esc 取消",
                confirm_hint: "点击窗口或按 Enter 确认，也可直接拖动框选 · Esc 取消",
                again: "重选",
                undo: "撤销",
                redo: "重做",
                ocr_short: "提字",
                ocr_tip: "提取文字 · O",
                pin_short: "钉图",
                save_short: "保存",
                copy_short: "复制",
                cancel: "取消",
                pixels: "像素块",
                stroke: "线宽",
                font_size: "字号",
                mosaic_hint: "拖动框选打码区域；敏感信息请用实色遮盖。",
                cover_hint: "实色遮盖会彻底覆盖导出像素。",
                text_placeholder: "输入文字标注（Enter 确认，Esc 取消）",
                expand: "展开工具栏 · H",
                limit_reached: "标注已达上限，请先撤销一笔。",
                pin_limit_reached: "钉图已达上限（最多 3 个窗口 / 64 MiB 总内存预算）。",
                working: "正在合成 PNG…",
                finish_failed: "未能完成截图，请重试。",
                magnifier_pick_hint: "C 取色",
                color_picker_hint: "左键取色 · Shift 切换 HEX/RGB · Esc 取消",
                color_pick_failed: "未能复制颜色值，请重试。",
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pen_decimation_and_undo_redo_lifecycle() {
        let mut pen = Annotation::new_stroke(
            EditorTool::Pen,
            InkColor::Red,
            3,
            12,
            PixelPoint::new(0.0, 0.0),
        );
        for i in 1..=(MAX_POINTS + 100) {
            pen.add_point(PixelPoint::new(i as f32 * 2.0, (i % 7) as f32 * 2.0));
        }
        assert!(pen.points.len() <= MAX_POINTS);
        assert!(pen.is_usable());

        let mut hist = MarkHistory::default();
        assert!(hist.push(pen));
        assert_eq!(hist.marks.len(), 1);
        assert!(hist.undo());
        assert_eq!(hist.marks.len(), 0);
        assert_eq!(hist.undone.len(), 1);
        assert!(hist.redo());
        assert_eq!(hist.marks.len(), 1);
    }

    #[test]
    fn text_and_shape_usability_checks() {
        let empty_text = Annotation::new_text(
            InkColor::Gold,
            20,
            PixelPoint::new(10.0, 10.0),
            "   ".to_owned(),
        );
        assert!(!empty_text.is_usable());

        let valid_text = Annotation::new_text(
            InkColor::Gold,
            20,
            PixelPoint::new(10.0, 10.0),
            "中文标注 OK".to_owned(),
        );
        assert!(valid_text.is_usable());

        let mut rect = Annotation::new_stroke(
            EditorTool::Rect,
            InkColor::Blue,
            3,
            12,
            PixelPoint::new(10.0, 10.0),
        );
        assert!(!rect.is_usable());
        rect.add_point(PixelPoint::new(40.0, 30.0));
        assert!(rect.is_usable());
    }

    #[test]
    fn color_format_and_picker_key_state_machine() {
        assert_eq!(ColorFormat::Hex.format([0xf2, 0x8c, 0x69]), "#F28C69");
        assert_eq!(ColorFormat::Hex.format([0, 5, 15]), "#00050F");
        assert_eq!(
            ColorFormat::Rgb.format([242, 140, 105]),
            "rgb(242, 140, 105)"
        );
        assert_eq!(ColorFormat::Hex.toggle(), ColorFormat::Rgb);
        assert_eq!(ColorFormat::Rgb.toggle(), ColorFormat::Hex);

        // 独立取色模式键盘交互
        assert_eq!(
            resolve_color_picker_key("escape", false, false, ColorFormat::Hex),
            ColorPickerKeyAction::Cancel
        );
        assert_eq!(
            resolve_color_picker_key("enter", false, false, ColorFormat::Hex),
            ColorPickerKeyAction::Pick(ColorFormat::Hex)
        );
        assert_eq!(
            resolve_color_picker_key("enter", false, false, ColorFormat::Rgb),
            ColorPickerKeyAction::Pick(ColorFormat::Rgb)
        );
        assert_eq!(
            resolve_color_picker_key("c", false, false, ColorFormat::Hex),
            ColorPickerKeyAction::Pick(ColorFormat::Hex)
        );
        assert_eq!(
            resolve_color_picker_key("c", true, false, ColorFormat::Hex),
            ColorPickerKeyAction::Pick(ColorFormat::Rgb)
        );
        assert_eq!(
            resolve_color_picker_key("tab", false, false, ColorFormat::Hex),
            ColorPickerKeyAction::ToggleFormat
        );
        assert_eq!(
            resolve_color_picker_key("space", false, false, ColorFormat::Rgb),
            ColorPickerKeyAction::ToggleFormat
        );
        assert_eq!(
            resolve_color_picker_key("c", false, true, ColorFormat::Hex),
            ColorPickerKeyAction::Ignore
        );

        // 截图模式放大镜内按 C / Shift+C
        assert_eq!(
            resolve_screenshot_color_pick_key("c", false, false, false, true),
            Some(ColorFormat::Hex)
        );
        assert_eq!(
            resolve_screenshot_color_pick_key("C", true, false, false, true),
            Some(ColorFormat::Rgb)
        );
        // Ctrl+C 仍走截图复制，不触发取色
        assert_eq!(
            resolve_screenshot_color_pick_key("c", false, true, false, true),
            None
        );
        // 放大镜不可见时不触发取色
        assert_eq!(
            resolve_screenshot_color_pick_key("c", false, false, false, false),
            None
        );

        // 全局热键 Ctrl+Shift+C 触发取色器时（打开瞬间 Shift 已按下），先松开 Ctrl 不得误触 HEX/RGB 切换
        let mut shift_down = true;
        assert!(!step_shift_format_toggle(&mut shift_down, true, false));
        assert!(shift_down);
        // 松开 Shift 后恢复未按下状态
        assert!(!step_shift_format_toggle(&mut shift_down, false, false));
        assert!(!shift_down);
        // 再次单独按下 Shift 正常切换格式，长按重复事件不二次切换
        assert!(step_shift_format_toggle(&mut shift_down, true, false));
        assert!(!step_shift_format_toggle(&mut shift_down, true, false));
        // 组合键 Ctrl+Shift 不切换格式，且后续先松开 Ctrl 也不误触
        assert!(!step_shift_format_toggle(&mut shift_down, false, false));
        assert!(!step_shift_format_toggle(&mut shift_down, true, true));
        assert!(!step_shift_format_toggle(&mut shift_down, true, false));
    }

    #[test]
    fn ocr_shortcut_triggers_only_with_crop_and_never_during_text_draft() {
        // 有选区且不在文字标注态：O / o 触发 OCR
        assert!(should_trigger_ocr_shortcut(
            "o", false, false, true, false, false
        ));
        assert!(should_trigger_ocr_shortcut(
            "O", false, false, true, false, false
        ));
        // 文字标注输入态（text_draft.is_some()）：绝不触发 OCR，保护输入字母 o/O
        assert!(!should_trigger_ocr_shortcut(
            "o", false, false, true, true, false
        ));
        assert!(!should_trigger_ocr_shortcut(
            "O", false, false, true, true, false
        ));
        // 无选区、带修饰键或忙碌态不触发
        assert!(!should_trigger_ocr_shortcut(
            "o", false, false, false, false, false
        ));
        assert!(!should_trigger_ocr_shortcut(
            "o", true, false, true, false, false
        ));
        assert!(!should_trigger_ocr_shortcut(
            "o", false, true, true, false, false
        ));
        assert!(!should_trigger_ocr_shortcut(
            "o", false, false, true, false, true
        ));
        // 椭圆快捷键已让位于 E，不再与 O 冲突
        assert_eq!(EditorTool::Ellipse.shortcut_key(), "E");
        assert_eq!(EditorTool::from_shortcut("E"), Some(EditorTool::Ellipse));
        assert_eq!(EditorTool::from_shortcut("O"), None);
    }
}
