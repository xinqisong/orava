//! 智能卡片动作纯函数工具模块：
//! - 颜色解析与 `HEX` / `RGB` / `HSL` 双向无损换算与循环切换
//! - 链接安全白名单校验（严格仅放行 `http://` 与 `https://`）
//! - JSON 容器判定、格式化、压缩与文本去首尾空白

use url::Url;

/// 颜色卡片支持的三种标准输出格式。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ColorFormat {
    Hex,
    Rgb,
    Hsl,
}

impl ColorFormat {
    /// 顺次循环切换：`HEX -> RGB -> HSL -> HEX`。
    pub const fn next(self) -> Self {
        match self {
            Self::Hex => Self::Rgb,
            Self::Rgb => Self::Hsl,
            Self::Hsl => Self::Hex,
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Hex => "HEX",
            Self::Rgb => "RGB",
            Self::Hsl => "HSL",
        }
    }
}

/// 识别颜色字面量当前所属格式。
pub fn detect_color_format(text: &str) -> Option<ColorFormat> {
    let trimmed = text.trim();
    if trimmed.starts_with('#') {
        return parse_hex(trimmed).map(|_| ColorFormat::Hex);
    }
    let lower = trimmed.to_ascii_lowercase();
    if (lower.starts_with("rgb(") || lower.starts_with("rgba(")) && parse_rgb_fn(&lower).is_some() {
        return Some(ColorFormat::Rgb);
    }
    if (lower.starts_with("hsl(") || lower.starts_with("hsla(")) && parse_hsl_fn(&lower).is_some() {
        return Some(ColorFormat::Hsl);
    }
    None
}

/// 解析 `#RGB`、`#RRGGBB`、`rgb(...)`/`rgba(...)`、`hsl(...)`/`hsla(...)` 为 `(r, g, b)`。
pub fn parse_color_rgb(text: &str) -> Option<(u8, u8, u8)> {
    let trimmed = text.trim();
    if trimmed.starts_with('#') {
        return parse_hex(trimmed);
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower.starts_with("rgb(") || lower.starts_with("rgba(") {
        return parse_rgb_fn(&lower);
    }
    if lower.starts_with("hsl(") || lower.starts_with("hsla(") {
        return parse_hsl_fn(&lower);
    }
    None
}

/// 格式化为标准大写 `#RRGGBB`。
pub fn format_hex((r, g, b): (u8, u8, u8)) -> String {
    format!("#{r:02X}{g:02X}{b:02X}")
}

/// 格式化为标准 `rgb(r, g, b)`。
pub fn format_rgb((r, g, b): (u8, u8, u8)) -> String {
    format!("rgb({r}, {g}, {b})")
}

/// 格式化为标准 `hsl(h, s%, l%)`。
pub fn format_hsl((r, g, b): (u8, u8, u8)) -> String {
    let (h, s, l) = rgb_to_hsl(r, g, b);
    format!("hsl({h}, {s}%, {l}%)")
}

/// 按指定目标格式输出色值文本。
pub fn format_color(rgb: (u8, u8, u8), format: ColorFormat) -> String {
    match format {
        ColorFormat::Hex => format_hex(rgb),
        ColorFormat::Rgb => format_rgb(rgb),
        ColorFormat::Hsl => format_hsl(rgb),
    }
}

/// 根据当前文本自动推进到下一色值格式（`HEX -> RGB -> HSL -> HEX`）。
#[allow(dead_code)] // 保留公开单步换算契约并由单元测试覆盖
pub fn next_color_format(current_text: &str) -> Option<(ColorFormat, String)> {
    let rgb = parse_color_rgb(current_text)?;
    let current = detect_color_format(current_text)?;
    Some(cycle_color_format(rgb, current))
}

/// 给定 RGB 与上一次输出格式，推进到下一格式并生成文本（供同卡连续点击循环切换）。
pub fn cycle_color_format(rgb: (u8, u8, u8), current: ColorFormat) -> (ColorFormat, String) {
    let next = current.next();
    (next, format_color(rgb, next))
}

/// 严格链接白名单校验：仅允许 `http://` 与 `https://` 且 host 非空，拒绝控制字符与其他协议。
pub fn validate_openable_url(text: &str) -> Option<String> {
    let trimmed = text.trim();
    if trimmed.is_empty() || trimmed.chars().any(char::is_control) {
        return None;
    }
    let parsed = Url::parse(trimmed).ok()?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return None;
    }
    let host = parsed.host_str()?;
    if host.is_empty() {
        return None;
    }
    Some(parsed.as_str().to_owned())
}

/// 判定文本是否为合法 JSON 对象（`{...}`）或数组（`[...]`），避免纯数字/布尔文本误判。
pub fn is_valid_json_container(text: &str) -> bool {
    let trimmed = text.trim();
    if !trimmed.starts_with('{') && !trimmed.starts_with('[') {
        return false;
    }
    matches!(
        serde_json::from_str::<serde_json::Value>(trimmed),
        Ok(serde_json::Value::Object(_) | serde_json::Value::Array(_))
    )
}

/// 判定列表摘要 `preview_text` 是否应展示「格式化 JSON 并复制」菜单项：
/// - 未截断文本严格走 `is_valid_json_container`；
/// - 超过预览上限被 `orava-core` 截断（以 `…` 结尾）的长文本，若前缀符合 JSON 对象/数组语法结构，
///   也允许展示菜单项，点击后交由 Runtime 读取完整 `text/plain` 正文执行真正的严格解析与格式化。
pub fn may_be_json_container_preview(preview_text: &str) -> bool {
    if is_valid_json_container(preview_text) {
        return true;
    }
    let trimmed = preview_text.trim();
    let Some(prefix) = trimmed.strip_suffix('…') else {
        return false;
    };
    if prefix.chars().count() < 128 {
        return false;
    }
    let mut chars = prefix.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    let next_non_ws = chars.find(|c| !c.is_whitespace());
    matches!(
        (first, next_non_ws),
        ('{', Some('"' | '}'))
            | (
                '[',
                Some('{' | '[' | '"' | 't' | 'f' | 'n' | '-' | '0'..='9' | ']')
            )
    )
}

/// 将合法 JSON 对象或数组格式化为 2 空格缩进的多行 JSON。
pub fn format_json_pretty(text: &str) -> Result<String, String> {
    let value = parse_json_container(text)?;
    serde_json::to_string_pretty(&value).map_err(|e| e.to_string())
}

/// 将合法 JSON 对象或数组压缩为紧凑单行 JSON。
pub fn minify_json(text: &str) -> Result<String, String> {
    let value = parse_json_container(text)?;
    serde_json::to_string(&value).map_err(|e| e.to_string())
}

/// 去除文本首尾空白字符（保留中间内容与换行）。
pub fn trim_clip_text(text: &str) -> String {
    text.trim().to_owned()
}

fn parse_json_container(text: &str) -> Result<serde_json::Value, String> {
    let trimmed = text.trim();
    if !trimmed.starts_with('{') && !trimmed.starts_with('[') {
        return Err("not a JSON object or array".to_owned());
    }
    let value = serde_json::from_str::<serde_json::Value>(trimmed).map_err(|e| e.to_string())?;
    match value {
        serde_json::Value::Object(_) | serde_json::Value::Array(_) => Ok(value),
        _ => Err("not a JSON object or array".to_owned()),
    }
}

fn parse_hex(trimmed: &str) -> Option<(u8, u8, u8)> {
    let hex = trimmed.strip_prefix('#')?;
    if !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    match hex.len() {
        3 | 4 => {
            let r = u8::from_str_radix(&hex[0..1], 16).ok()? * 17;
            let g = u8::from_str_radix(&hex[1..2], 16).ok()? * 17;
            let b = u8::from_str_radix(&hex[2..3], 16).ok()? * 17;
            Some((r, g, b))
        }
        6 | 8 => {
            let r = u8::from_str_radix(&hex[0..2], 16).ok()?;
            let g = u8::from_str_radix(&hex[2..4], 16).ok()?;
            let b = u8::from_str_radix(&hex[4..6], 16).ok()?;
            Some((r, g, b))
        }
        _ => None,
    }
}

fn split_css_channels(inner: &str) -> Option<(Vec<&str>, Option<&str>)> {
    let trimmed = inner.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.contains(',') {
        let parts: Vec<&str> = trimmed.split(',').map(str::trim).collect();
        if parts.len() == 3 {
            return Some((parts, None));
        }
        if parts.len() == 4 {
            return Some((parts[..3].to_vec(), Some(parts[3])));
        }
        return None;
    }
    let (head, alpha) = match trimmed.split_once('/') {
        Some((h, a)) => (h.trim(), Some(a.trim())),
        None => (trimmed, None),
    };
    let parts: Vec<&str> = head.split_whitespace().collect();
    if parts.len() == 3 {
        Some((parts, alpha))
    } else {
        None
    }
}

fn parse_alpha(raw: &str) -> Option<f64> {
    if let Some(pct) = raw.strip_suffix('%') {
        let val = pct.trim().parse::<f64>().ok()?;
        (0.0..=100.0).contains(&val).then_some(val / 100.0)
    } else {
        let val = raw.parse::<f64>().ok()?;
        (0.0..=1.0).contains(&val).then_some(val)
    }
}

fn parse_rgb_fn(lower: &str) -> Option<(u8, u8, u8)> {
    let (inner, is_rgba) = if let Some(rest) = lower.strip_prefix("rgb(") {
        (rest.strip_suffix(')')?, false)
    } else {
        let rest = lower.strip_prefix("rgba(")?;
        (rest.strip_suffix(')')?, true)
    };
    let (parts, alpha) = split_css_channels(inner)?;
    if !is_rgba && alpha.is_some() && inner.contains(',') {
        // 逗号语法 `rgb(r, g, b, a)` 也常见于 CSS Color 4，只要 alpha 合法即放行
    }
    if let Some(a) = alpha {
        parse_alpha(a)?;
    }
    let parse_chan = |s: &str| -> Option<u8> {
        if let Some(pct) = s.strip_suffix('%') {
            let v = pct.trim().parse::<f64>().ok()?;
            if !(0.0..=100.0).contains(&v) {
                return None;
            }
            Some((v * 2.55).round().clamp(0.0, 255.0) as u8)
        } else {
            let v = s.parse::<f64>().ok()?;
            if !(0.0..=255.0).contains(&v) {
                return None;
            }
            Some(v.round() as u8)
        }
    };
    Some((
        parse_chan(parts[0])?,
        parse_chan(parts[1])?,
        parse_chan(parts[2])?,
    ))
}

fn parse_hsl_fn(lower: &str) -> Option<(u8, u8, u8)> {
    let inner = if let Some(rest) = lower.strip_prefix("hsl(") {
        rest.strip_suffix(')')?
    } else {
        let rest = lower.strip_prefix("hsla(")?;
        rest.strip_suffix(')')?
    };
    let (parts, alpha) = split_css_channels(inner)?;
    if let Some(a) = alpha {
        parse_alpha(a)?;
    }
    let hue_str = parts[0].strip_suffix("deg").unwrap_or(parts[0]).trim();
    let h_raw = hue_str.parse::<f64>().ok()?;
    if !h_raw.is_finite() {
        return None;
    }
    let h = h_raw.rem_euclid(360.0);
    let s_pct = parts[1].strip_suffix('%')?.trim().parse::<f64>().ok()?;
    let l_pct = parts[2].strip_suffix('%')?.trim().parse::<f64>().ok()?;
    if !(0.0..=100.0).contains(&s_pct) || !(0.0..=100.0).contains(&l_pct) {
        return None;
    }
    Some(hsl_to_rgb(h, s_pct / 100.0, l_pct / 100.0))
}

fn rgb_to_hsl(r: u8, g: u8, b: u8) -> (u16, u8, u8) {
    let rf = f64::from(r) / 255.0;
    let gf = f64::from(g) / 255.0;
    let bf = f64::from(b) / 255.0;

    let max = rf.max(gf).max(bf);
    let min = rf.min(gf).min(bf);
    let delta = max - min;
    let l = (max + min) / 2.0;

    let (h, s) = if delta == 0.0 {
        (0.0, 0.0)
    } else {
        let s = delta / (1.0 - (2.0 * l - 1.0).abs());
        let h_seg = if (max - rf).abs() < f64::EPSILON {
            ((gf - bf) / delta).rem_euclid(6.0)
        } else if (max - gf).abs() < f64::EPSILON {
            (bf - rf) / delta + 2.0
        } else {
            (rf - gf) / delta + 4.0
        };
        (h_seg * 60.0, s)
    };

    let h_deg = (h.round() as i32).rem_euclid(360) as u16;
    let s_pct = (s * 100.0).round().clamp(0.0, 100.0) as u8;
    let l_pct = (l * 100.0).round().clamp(0.0, 100.0) as u8;
    (h_deg, s_pct, l_pct)
}

fn hsl_to_rgb(h: f64, s: f64, l: f64) -> (u8, u8, u8) {
    let c = (1.0 - (2.0 * l - 1.0).abs()) * s;
    let x = c * (1.0 - ((h / 60.0).rem_euclid(2.0) - 1.0).abs());
    let m = l - c / 2.0;
    let (r1, g1, b1) = match h {
        h if h < 60.0 => (c, x, 0.0),
        h if h < 120.0 => (x, c, 0.0),
        h if h < 180.0 => (0.0, c, x),
        h if h < 240.0 => (0.0, x, c),
        h if h < 300.0 => (x, 0.0, c),
        _ => (c, 0.0, x),
    };
    let to_u8 = |v: f64| ((v + m) * 255.0).round().clamp(0.0, 255.0) as u8;
    (to_u8(r1), to_u8(g1), to_u8(b1))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn color_parsing_and_cycle_conversions_are_accurate() {
        assert_eq!(parse_color_rgb("#f0a"), Some((255, 0, 170)));
        assert_eq!(parse_color_rgb("  #B85224  "), Some((184, 82, 36)));
        assert_eq!(parse_color_rgb("rgb(184, 82, 36)"), Some((184, 82, 36)));
        assert_eq!(
            parse_color_rgb("rgba(184, 82, 36, 0.5)"),
            Some((184, 82, 36))
        );
        assert_eq!(parse_color_rgb("rgb(184 82 36 / 80%)"), Some((184, 82, 36)));
        assert_eq!(parse_color_rgb("hsl(0, 100%, 50%)"), Some((255, 0, 0)));
        assert_eq!(parse_color_rgb("hsl(120, 100%, 50%)"), Some((0, 255, 0)));
        assert_eq!(parse_color_rgb("hsl(240, 100%, 50%)"), Some((0, 0, 255)));
        assert_eq!(parse_color_rgb("hsl(0, 0%, 100%)"), Some((255, 255, 255)));
        assert_eq!(parse_color_rgb("hsl(0, 0%, 0%)"), Some((0, 0, 0)));
        assert_eq!(parse_color_rgb("#12345"), None);
        assert_eq!(parse_color_rgb("rgb(300, 0, 0)"), None);
        assert_eq!(parse_color_rgb("not-a-color"), None);

        assert_eq!(format_hex((184, 82, 36)), "#B85224");
        assert_eq!(format_rgb((184, 82, 36)), "rgb(184, 82, 36)");
        assert_eq!(format_hsl((255, 0, 0)), "hsl(0, 100%, 50%)");

        // HEX -> RGB -> HSL -> HEX 循环
        let (f1, s1) = next_color_format("#FF0000").unwrap_or((ColorFormat::Hex, String::new()));
        assert_eq!(f1, ColorFormat::Rgb);
        assert_eq!(s1, "rgb(255, 0, 0)");

        let (f2, s2) = next_color_format(&s1).unwrap_or((ColorFormat::Hex, String::new()));
        assert_eq!(f2, ColorFormat::Hsl);
        assert_eq!(s2, "hsl(0, 100%, 50%)");

        let (f3, s3) = next_color_format(&s2).unwrap_or((ColorFormat::Hex, String::new()));
        assert_eq!(f3, ColorFormat::Hex);
        assert_eq!(s3, "#FF0000");

        // 同卡连续点击循环辅助
        let (c1, cs1) = cycle_color_format((184, 82, 36), ColorFormat::Hex);
        assert_eq!(c1, ColorFormat::Rgb);
        assert_eq!(cs1, "rgb(184, 82, 36)");
        let (c2, cs2) = cycle_color_format((184, 82, 36), c1);
        assert_eq!(c2, ColorFormat::Hsl);
        assert!(cs2.starts_with("hsl("));
    }

    #[test]
    fn url_whitelist_allows_only_http_and_https() {
        assert_eq!(
            validate_openable_url("  https://example.com/path?q=1#frag  ").as_deref(),
            Some("https://example.com/path?q=1#frag")
        );
        assert_eq!(
            validate_openable_url("http://localhost:8080/test").as_deref(),
            Some("http://localhost:8080/test")
        );
        for bad in [
            "",
            "   ",
            "file:///C:/Windows/System32/calc.exe",
            "javascript:alert(1)",
            "data:text/html,<h1>x</h1>",
            "cmd://calc",
            "ftp://example.com/file",
            "http://",
            "https://example.com\ncalc.exe",
            "C:\\Windows\\notepad.exe",
        ] {
            assert_eq!(
                validate_openable_url(bad),
                None,
                "expected url to be rejected: {bad:?}"
            );
        }
    }

    #[test]
    fn json_container_detection_formatting_minifying_and_trimming() {
        assert!(is_valid_json_container(r#"{"a":1,"b":[2,3]}"#));
        assert!(is_valid_json_container("  [1, true, null]  "));
        // 非容器 JSON 原始值不应触发 JSON 快捷动作
        assert!(!is_valid_json_container("12345"));
        assert!(!is_valid_json_container("\"hello\""));
        assert!(!is_valid_json_container("true"));
        assert!(!is_valid_json_container("null"));
        assert!(!is_valid_json_container("{broken json"));

        let pretty = format_json_pretty(r#"{"b":2,"a":1}"#);
        assert!(pretty.is_ok());
        assert!(pretty.as_ref().is_ok_and(|s| s.contains('\n')));

        let mini = minify_json("{\n  \"a\": 1,\n  \"b\": [2, 3]\n}");
        assert_eq!(mini.as_deref(), Ok(r#"{"a":1,"b":[2,3]}"#));

        assert!(format_json_pretty("42").is_err());
        assert!(minify_json("not json").is_err());

        // 超长被截断的合法 JSON 预览也应放行菜单入口，非 JSON 前缀则拒绝
        let long_json_preview = format!("{{\"key\":\"{}\"…", "x".repeat(500));
        assert!(may_be_json_container_preview(&long_json_preview));
        let long_arr_preview = format!("[{{\"id\":1}},\"{}…", "y".repeat(500));
        assert!(may_be_json_container_preview(&long_arr_preview));
        let long_rust_block = format!("{{ let x = 1; {}…", "z".repeat(500));
        assert!(!may_be_json_container_preview(&long_rust_block));
        assert!(!may_be_json_container_preview("{broken…"));

        assert_eq!(
            trim_clip_text("  \n hello \n world \t\r\n "),
            "hello \n world"
        );
    }
}
