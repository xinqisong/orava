//! 截图编辑器数据模型、颜色预设、标注工具、撤销/重做栈与双语文案。
//! 严格对齐 `app/src/features/screenshot/captureModel.ts` 与 `screenshotCopy.ts`。

use crate::{
    screenshot::geometry::{PixelPoint, PixelRect, SizePx},
    smart_actions::{format_hex, format_hsl, format_rgb},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CaptureMode {
    Screenshot,
    ColorPicker,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ColorFormat {
    Hex,
    Rgb,
    Hsl,
}

impl ColorFormat {
    /// 按 `HEX → RGB → HSL → HEX` 顺次循环切换。
    pub const fn toggle(self) -> Self {
        match self {
            Self::Hex => Self::Rgb,
            Self::Rgb => Self::Hsl,
            Self::Hsl => Self::Hex,
        }
    }

    pub const fn badge(self) -> &'static str {
        match self {
            Self::Hex => "HEX",
            Self::Rgb => "RGB",
            Self::Hsl => "HSL",
        }
    }

    pub fn format(self, rgb: [u8; 3]) -> String {
        let tuple = (rgb[0], rgb[1], rgb[2]);
        match self {
            Self::Hex => format_hex(tuple),
            Self::Rgb => format_rgb(tuple),
            Self::Hsl => format_hsl(tuple),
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

/// 纯函数：截图模式选区已确定时，按 `O` 弹独立选字浮窗（`Some(false)`），按 `Shift+O` 直接复制（`Some(true)`）；
/// 文字标注输入态（`has_text_draft == true`）绝不触发。
pub fn resolve_ocr_shortcut(
    key: &str,
    shift: bool,
    ctrl: bool,
    alt: bool,
    has_crop: bool,
    has_text_draft: bool,
    busy: bool,
) -> Option<bool> {
    if busy || has_text_draft || !has_crop || ctrl || alt {
        return None;
    }
    key.eq_ignore_ascii_case("o").then_some(shift)
}

/// 纯函数：兼容旧签名（判定是否触发 `O` 快捷键）。
#[cfg(test)]
pub fn should_trigger_ocr_shortcut(
    key: &str,
    ctrl: bool,
    alt: bool,
    has_crop: bool,
    has_text_draft: bool,
    busy: bool,
) -> bool {
    resolve_ocr_shortcut(key, false, ctrl, alt, has_crop, has_text_draft, busy).is_some()
}

/// 纯函数：截图编辑器内 `R` 快捷键进入录屏就绪态的严格守卫。
/// 在文字标注输入态、`ColorPicker` 模式、无有效选区、忙碌或已有录屏会话进行中时一律屏蔽。
#[allow(clippy::too_many_arguments)]
pub fn should_trigger_record_shortcut(
    key: &str,
    shift: bool,
    ctrl: bool,
    alt: bool,
    mode: CaptureMode,
    has_crop: bool,
    has_text_draft: bool,
    busy: bool,
    recording_active: bool,
) -> bool {
    if shift
        || ctrl
        || alt
        || mode != CaptureMode::Screenshot
        || !has_crop
        || has_text_draft
        || busy
        || recording_active
    {
        return false;
    }
    key.eq_ignore_ascii_case("r")
}

/// 纯函数：截图编辑器内 `S` 快捷键进入滚动长截图的严格守卫。
/// 在文字标注输入态、`ColorPicker` 模式、无有效选区、忙碌、录屏或长截屏进行中时一律屏蔽。
#[allow(clippy::too_many_arguments)]
pub fn should_trigger_scroll_shortcut(
    key: &str,
    shift: bool,
    ctrl: bool,
    alt: bool,
    mode: CaptureMode,
    has_crop: bool,
    has_text_draft: bool,
    busy: bool,
    recording_active: bool,
    scroll_active: bool,
) -> bool {
    if shift
        || ctrl
        || alt
        || mode != CaptureMode::Screenshot
        || !has_crop
        || has_text_draft
        || busy
        || recording_active
        || scroll_active
    {
        return false;
    }
    key.eq_ignore_ascii_case("s")
}

/// 纯函数：选区内部双击左键直接合成复制图片并关闭的条件守卫。
/// 仅当选区已完成、处于 `EditorTool::Move`、不在控制柄/序号气泡上且未在画标注或打字时返回 `true`。
#[allow(clippy::too_many_arguments)]
pub const fn should_copy_on_selection_double_click(
    tool: EditorTool,
    has_crop: bool,
    in_crop: bool,
    on_handle: bool,
    on_step: bool,
    has_text_draft: bool,
    is_drawing: bool,
    just_confirmed_click: bool,
    busy: bool,
) -> bool {
    matches!(tool, EditorTool::Move)
        && has_crop
        && in_crop
        && !on_handle
        && !on_step
        && !has_text_draft
        && !is_drawing
        && !just_confirmed_click
        && !busy
}

pub const STEP_RADIUS_MIN: f32 = 8.0;
pub const STEP_RADIUS_MAX: f32 = 144.0;

/// 按字号计算序号气泡的逻辑像素半径（接入现有字号调节，14–48px 映射 12–34 逻辑 px，保证两位数在最小字号下也留足边距）。
pub fn step_radius_for_font_size(font_size: u32) -> f32 {
    (font_size.clamp(FONT_MIN, FONT_MAX) as f32 * 0.72).clamp(12.0, 34.0)
}

/// 将序号气泡逻辑半径按显示器 DPI 比例换算到源图物理像素半径，保证 100%/150%/200% 预览与离屏导出 1:1 一致。
pub fn step_radius_in_source(font_size: u32, dpi_scale: f32) -> f32 {
    (step_radius_for_font_size(font_size) * dpi_scale.clamp(1.0, 4.0))
        .clamp(STEP_RADIUS_MIN, STEP_RADIUS_MAX)
}

/// 统一计算序号气泡柔白外环描边宽度（逻辑与源图空间同比例缩放，保持预览与导出视觉一致）。
pub fn step_halo_width(radius: f32) -> f32 {
    (radius * 0.10).clamp(1.5, 6.0)
}

/// 统一计算序号气泡内居中数字字号（同一比例驱动实时预览与离屏导出，防止两位数/三位数溢出圆边）。
pub fn step_digit_font_size(radius: f32, digit_count: usize) -> f32 {
    let scale = match digit_count {
        0 | 1 => 1.16,
        2 => 0.92,
        _ => 0.72,
    };
    (radius * scale).clamp(8.0, 140.0)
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
    Step,
}

impl EditorTool {
    pub const ANNOTATION_TOOLS: [Self; 10] = [
        Self::Rect,
        Self::Ellipse,
        Self::Arrow,
        Self::Pen,
        Self::Line,
        Self::Dash,
        Self::Mosaic,
        Self::Cover,
        Self::Text,
        Self::Step,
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
            Self::Cover => "X",
            Self::Text => "T",
            Self::Step => "N",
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
            "X" => Some(Self::Cover),
            "T" => Some(Self::Text),
            "N" => Some(Self::Step),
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
            (Self::Step, false) => "序号",
            (Self::Step, true) => "Step",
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
    pub step_number: u32,
    pub step_radius: f32,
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
            step_number: 0,
            step_radius: 0.0,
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
            step_number: 0,
            step_radius: 0.0,
            points: vec![anchor],
            text,
        }
    }

    pub fn new_step(center: PixelPoint, number: u32, color: InkColor, radius: f32) -> Self {
        Self {
            tool: EditorTool::Step,
            color: color.rgba(),
            line_width: STROKE_DEFAULT,
            mosaic_size: MOSAIC_DEFAULT,
            font_size: FONT_DEFAULT,
            step_number: number,
            step_radius: radius.clamp(STEP_RADIUS_MIN, STEP_RADIUS_MAX),
            points: vec![center],
            text: String::new(),
        }
    }

    pub fn step_center(&self) -> Option<PixelPoint> {
        (self.tool == EditorTool::Step)
            .then(|| self.points.first().copied())
            .flatten()
    }

    pub fn set_step_center(&mut self, center: PixelPoint) {
        if self.tool == EditorTool::Step {
            if self.points.is_empty() {
                self.points.push(center);
            } else {
                self.points[0] = center;
            }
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
            EditorTool::Step => {
                self.step_number > 0 && self.step_radius >= 6.0 && !self.points.is_empty()
            }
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

    /// 计算下一个序号标注的数字：当前画布中已有 `Step` 的最大序号 + 1（撤销最后一枚后自动回退不跳号）。
    pub fn next_step_number(&self) -> u32 {
        self.marks
            .iter()
            .filter(|m| m.tool == EditorTool::Step)
            .map(|m| m.step_number)
            .max()
            .unwrap_or(0)
            .saturating_add(1)
    }

    /// 命中测试：在 `Move` 工具下反向查找鼠标命中的最上层序号气泡索引（按半径比例自适应 HiDPI）。
    pub fn hit_test_step(&self, pt: PixelPoint) -> Option<usize> {
        self.marks.iter().enumerate().rev().find_map(|(idx, m)| {
            let center = m.step_center()?;
            let tol = (m.step_radius * 0.25).clamp(4.0, 12.0);
            (center.dist(pt) <= m.step_radius + tol).then_some(idx)
        })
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
    pub pick_color_short: &'static str,
    pub pick_color_tip: &'static str,
    pub record_short: &'static str,
    pub record_tip: &'static str,
    pub record_busy: &'static str,
    pub scroll_short: &'static str,
    pub scroll_tip: &'static str,
    pub scroll_busy: &'static str,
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
                ocr_tip: "Extract text · O (Shift+O copy)",
                pick_color_short: "Pick color",
                pick_color_tip: "Pick color",
                record_short: "Record",
                record_tip: "Record GIF · R",
                record_busy: "A recording session is already active.",
                scroll_short: "Scroll",
                scroll_tip: "Scroll capture · S",
                scroll_busy: "A recording or scroll capture session is already active.",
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
                color_picker_hint: "Click to copy · Shift HEX/RGB/HSL · Esc cancel",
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
                ocr_tip: "提取文字 · O（Shift+O 直接复制）",
                pick_color_short: "取色",
                pick_color_tip: "取色",
                record_short: "录屏",
                record_tip: "录屏 (GIF) · R",
                record_busy: "已有录屏会话正在进行中。",
                scroll_short: "长截屏",
                scroll_tip: "滚动长截图 · S",
                scroll_busy: "已有录屏或长截屏会话正在进行中。",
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
                color_picker_hint: "左键取色 · Shift 切换 HEX/RGB/HSL · Esc 取消",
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
        assert_eq!(ColorFormat::Hsl.format([255, 0, 0]), "hsl(0, 100%, 50%)");
        assert_eq!(ColorFormat::Hex.badge(), "HEX");
        assert_eq!(ColorFormat::Rgb.badge(), "RGB");
        assert_eq!(ColorFormat::Hsl.badge(), "HSL");
        // HEX -> RGB -> HSL -> HEX 三格式循环
        assert_eq!(ColorFormat::Hex.toggle(), ColorFormat::Rgb);
        assert_eq!(ColorFormat::Rgb.toggle(), ColorFormat::Hsl);
        assert_eq!(ColorFormat::Hsl.toggle(), ColorFormat::Hex);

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
        assert_eq!(
            resolve_ocr_shortcut("o", false, false, false, true, false, false),
            Some(false)
        );
        assert_eq!(
            resolve_ocr_shortcut("O", true, false, false, true, false, false),
            Some(true)
        );
        assert_eq!(
            resolve_ocr_shortcut("o", true, false, false, true, true, false),
            None
        );
        // 椭圆快捷键已让位于 E，不再与 O 冲突；序号快捷键为 N
        assert_eq!(EditorTool::Ellipse.shortcut_key(), "E");
        assert_eq!(EditorTool::from_shortcut("E"), Some(EditorTool::Ellipse));
        assert_eq!(EditorTool::from_shortcut("O"), None);
        assert_eq!(EditorTool::Step.shortcut_key(), "N");
        assert_eq!(EditorTool::from_shortcut("N"), Some(EditorTool::Step));
    }

    #[test]
    fn record_shortcut_guards_text_draft_color_picker_crop_and_active_recording() {
        // 正常截图模式 + 有选区 + 非打字 + 未录屏：R / r 触发录屏
        assert!(should_trigger_record_shortcut(
            "r",
            false,
            false,
            false,
            CaptureMode::Screenshot,
            true,
            false,
            false,
            false
        ));
        assert!(should_trigger_record_shortcut(
            "R",
            false,
            false,
            false,
            CaptureMode::Screenshot,
            true,
            false,
            false,
            false
        ));
        // 文字标注输入态（text_draft.is_some()）：严格屏蔽
        assert!(!should_trigger_record_shortcut(
            "r",
            false,
            false,
            false,
            CaptureMode::Screenshot,
            true,
            true,
            false,
            false
        ));
        // 取色器模式：严格屏蔽
        assert!(!should_trigger_record_shortcut(
            "r",
            false,
            false,
            false,
            CaptureMode::ColorPicker,
            true,
            false,
            false,
            false
        ));
        // 无有效选区：严格屏蔽
        assert!(!should_trigger_record_shortcut(
            "r",
            false,
            false,
            false,
            CaptureMode::Screenshot,
            false,
            false,
            false,
            false
        ));
        // 已在录制中：严格屏蔽
        assert!(!should_trigger_record_shortcut(
            "r",
            false,
            false,
            false,
            CaptureMode::Screenshot,
            true,
            false,
            false,
            true
        ));
        // 带修饰键 / 忙碌态：严格屏蔽
        assert!(!should_trigger_record_shortcut(
            "r",
            true,
            false,
            false,
            CaptureMode::Screenshot,
            true,
            false,
            false,
            false
        ));
        assert!(!should_trigger_record_shortcut(
            "r",
            false,
            true,
            false,
            CaptureMode::Screenshot,
            true,
            false,
            false,
            false
        ));
        assert!(!should_trigger_record_shortcut(
            "r",
            false,
            false,
            false,
            CaptureMode::Screenshot,
            true,
            false,
            true,
            false
        ));
        assert_eq!(EditorTool::Cover.shortcut_key(), "X");
        assert_eq!(EditorTool::from_shortcut("R"), None);
    }

    #[test]
    fn step_numbering_increments_and_undoes_without_gaps_and_double_click_guards_hold() {
        let mut hist = MarkHistory::default();
        assert_eq!(hist.next_step_number(), 1);

        let s1 = Annotation::new_step(
            PixelPoint::new(50.0, 50.0),
            hist.next_step_number(),
            InkColor::Red,
            14.0,
        );
        assert!(hist.push(s1));
        assert_eq!(hist.next_step_number(), 2);

        let s2 = Annotation::new_step(
            PixelPoint::new(120.0, 80.0),
            hist.next_step_number(),
            InkColor::Blue,
            14.0,
        );
        assert!(hist.push(s2));
        assert_eq!(hist.next_step_number(), 3);

        // 撤销第 2 枚后，下一枚自动回退为 2，绝不跳号；重做后完整恢复 2 且下一枚为 3
        assert!(hist.undo());
        assert_eq!(hist.next_step_number(), 2);
        assert!(hist.redo());
        assert_eq!(hist.next_step_number(), 3);

        // 命中测试可精准定位对应序号气泡，供 Move 模式拖动微调
        assert_eq!(hist.hit_test_step(PixelPoint::new(125.0, 82.0)), Some(1));
        assert_eq!(hist.hit_test_step(PixelPoint::new(50.0, 50.0)), Some(0));
        assert_eq!(hist.hit_test_step(PixelPoint::new(300.0, 300.0)), None);

        // 选区双击条件守卫：仅 Move + 有选区 + 在选区内 + 非控制柄/气泡 + 无文本草稿/绘制 + 非首击确认 + 非忙
        assert!(should_copy_on_selection_double_click(
            EditorTool::Move,
            true,
            true,
            false,
            false,
            false,
            false,
            false,
            false
        ));
        // 画标注、打字、点在控制柄/气泡或刚确认建议框时绝不误触双击复制
        assert!(!should_copy_on_selection_double_click(
            EditorTool::Step,
            true,
            true,
            false,
            false,
            false,
            false,
            false,
            false
        ));
        assert!(!should_copy_on_selection_double_click(
            EditorTool::Move,
            true,
            true,
            true,
            false,
            false,
            false,
            false,
            false
        ));
        assert!(!should_copy_on_selection_double_click(
            EditorTool::Move,
            true,
            true,
            false,
            true,
            false,
            false,
            false,
            false
        ));
        assert!(!should_copy_on_selection_double_click(
            EditorTool::Move,
            true,
            true,
            false,
            false,
            true,
            false,
            false,
            false
        ));
        assert!(!should_copy_on_selection_double_click(
            EditorTool::Move,
            true,
            true,
            false,
            false,
            false,
            true,
            false,
            false
        ));

        // 100% / 150% / 200% DPI 缩放下源图半径与逻辑半径严格保持 1:1 比例，不被 48px 旧上限截断
        use super::{
            FONT_DEFAULT, FONT_MAX, FONT_MIN, step_digit_font_size, step_halo_width,
            step_radius_for_font_size, step_radius_in_source,
        };
        let r_1x = step_radius_in_source(FONT_DEFAULT, 1.0);
        let r_15x = step_radius_in_source(FONT_DEFAULT, 1.5);
        let r_2x = step_radius_in_source(FONT_DEFAULT, 2.0);
        assert!((r_15x / 1.5 - r_1x).abs() < 1e-4);
        assert!((r_2x / 2.0 - r_1x).abs() < 1e-4);
        assert!(step_radius_in_source(FONT_MAX, 2.0) > 60.0);
        assert!(step_radius_for_font_size(FONT_MIN) >= 12.0);
        assert!(step_digit_font_size(r_1x, 2) < step_digit_font_size(r_1x, 1));
        assert!((step_halo_width(r_2x) / 2.0 - step_halo_width(r_1x)).abs() < 0.25);
    }

    #[test]
    fn scroll_shortcut_guard_blocks_text_picker_busy_and_active_sessions() {
        assert!(should_trigger_scroll_shortcut(
            "s",
            false,
            false,
            false,
            CaptureMode::Screenshot,
            true,
            false,
            false,
            false,
            false,
        ));
        assert!(should_trigger_scroll_shortcut(
            "S",
            false,
            false,
            false,
            CaptureMode::Screenshot,
            true,
            false,
            false,
            false,
            false,
        ));
        assert!(!should_trigger_scroll_shortcut(
            "s",
            true,
            false,
            false,
            CaptureMode::Screenshot,
            true,
            false,
            false,
            false,
            false,
        ));
        assert!(!should_trigger_scroll_shortcut(
            "s",
            false,
            true,
            false,
            CaptureMode::Screenshot,
            true,
            false,
            false,
            false,
            false,
        ));
        assert!(!should_trigger_scroll_shortcut(
            "s",
            false,
            false,
            false,
            CaptureMode::ColorPicker,
            true,
            false,
            false,
            false,
            false,
        ));
        assert!(!should_trigger_scroll_shortcut(
            "s",
            false,
            false,
            false,
            CaptureMode::Screenshot,
            false,
            false,
            false,
            false,
            false,
        ));
        assert!(!should_trigger_scroll_shortcut(
            "s",
            false,
            false,
            false,
            CaptureMode::Screenshot,
            true,
            true,
            false,
            false,
            false,
        ));
        assert!(!should_trigger_scroll_shortcut(
            "s",
            false,
            false,
            false,
            CaptureMode::Screenshot,
            true,
            false,
            true,
            false,
            false,
        ));
        assert!(!should_trigger_scroll_shortcut(
            "s",
            false,
            false,
            false,
            CaptureMode::Screenshot,
            true,
            false,
            false,
            true,
            false,
        ));
        assert!(!should_trigger_scroll_shortcut(
            "s",
            false,
            false,
            false,
            CaptureMode::Screenshot,
            true,
            false,
            false,
            false,
            true,
        ));
        assert!(!should_trigger_scroll_shortcut(
            "r",
            false,
            false,
            false,
            CaptureMode::Screenshot,
            true,
            false,
            false,
            false,
            false,
        ));
    }
}
