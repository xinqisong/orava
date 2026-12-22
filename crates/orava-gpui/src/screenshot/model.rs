//! 截图编辑器数据模型、颜色预设、标注工具、撤销/重做栈与双语文案。
//! 严格对齐 `app/src/features/screenshot/captureModel.ts` 与 `screenshotCopy.ts`。

use crate::screenshot::geometry::{PixelPoint, PixelRect, SizePx};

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
            Self::Ellipse => "O",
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
            "O" => Some(Self::Ellipse),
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
            }
        } else {
            Self {
                select_hint: "拖动框选　·　Ctrl+A 全屏　·　Esc 取消",
                confirm_hint: "点击窗口或按 Enter 确认，也可直接拖动框选 · Esc 取消",
                again: "重选",
                undo: "撤销",
                redo: "重做",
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
}
