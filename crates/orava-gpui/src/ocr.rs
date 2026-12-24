//! Windows 原生离线 OCR 识字模块（WinRT `Windows.Media.Ocr.OcrEngine`）。
//!
//! 约束：
//! - 100% 本地离线，复用工作区已有 `windows = "0.62"`，零新增外部 crate；
//! - 本模块零 `unsafe`（COM/WinRT MTA 初始化统一收敛在 `native::run_in_winrt_mta`）；
//! - 禁止在错误或日志中输出识别结果正文或图像内容。

use std::fmt;
use std::io::Cursor;

use image::{ImageReader, RgbaImage, imageops::FilterType};
use windows::Graphics::Imaging::{BitmapPixelFormat, SoftwareBitmap};
use windows::Media::Ocr::OcrEngine;
use windows::Storage::Streams::DataWriter;

/// 离线 OCR 失败分类（供运行时映射清晰的本地化轻提示）。
#[derive(Debug, Clone, Eq, PartialEq)]
pub enum OcrError {
    NoLanguagePack,
    EmptyImage,
    NoText,
    DecodeFailed(String),
    EngineFailed(String),
}

impl fmt::Display for OcrError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoLanguagePack => f.write_str("Windows OCR language pack not installed"),
            Self::EmptyImage => f.write_str("OCR input image is empty or invalid"),
            Self::NoText => f.write_str("No text recognized in image"),
            Self::DecodeFailed(msg) => write!(f, "Failed to decode image for OCR: {msg}"),
            Self::EngineFailed(msg) => write!(f, "Windows OCR engine error: {msg}"),
        }
    }
}

impl std::error::Error for OcrError {}

/// 识别 RGBA8 像素缓冲区中的文字（同步阻塞调用，请在后台线程运行）。
pub fn recognize_rgba(width: u32, height: u32, rgba: &[u8]) -> Result<String, OcrError> {
    let expected = (width as usize)
        .checked_mul(height as usize)
        .and_then(|px| px.checked_mul(4))
        .ok_or(OcrError::EmptyImage)?;
    if width == 0 || height == 0 || expected == 0 || rgba.len() != expected {
        return Err(OcrError::EmptyImage);
    }

    crate::native::run_in_winrt_mta(|| recognize_rgba_in_mta(width, height, rgba))
}

/// 识别 PNG（或常见图片格式）字节流中的文字（同步阻塞调用，请在后台线程运行）。
pub fn recognize_png(png_bytes: &[u8]) -> Result<String, OcrError> {
    if png_bytes.is_empty() {
        return Err(OcrError::EmptyImage);
    }
    let mut reader = ImageReader::new(Cursor::new(png_bytes))
        .with_guessed_format()
        .map_err(|e| OcrError::DecodeFailed(e.to_string()))?;
    let mut limits = image::Limits::default();
    limits.max_alloc = Some(128 * 1024 * 1024);
    reader.limits(limits);

    let img = reader
        .decode()
        .map_err(|e| OcrError::DecodeFailed(e.to_string()))?
        .into_rgba8();
    let (w, h) = (img.width(), img.height());
    let raw = img.into_raw();
    recognize_rgba(w, h, &raw)
}

fn recognize_rgba_in_mta(width: u32, height: u32, rgba: &[u8]) -> Result<String, OcrError> {
    let engine = create_ocr_engine()?;
    let max_dim = OcrEngine::MaxImageDimension().unwrap_or(4096).max(64);

    let (eff_w, eff_h, owned_rgba): (u32, u32, Option<Vec<u8>>) = if width > max_dim
        || height > max_dim
    {
        let src = RgbaImage::from_raw(width, height, rgba.to_vec()).ok_or(OcrError::EmptyImage)?;
        let scale =
            (f64::from(max_dim) / f64::from(width)).min(f64::from(max_dim) / f64::from(height));
        let dst_w = ((f64::from(width) * scale).floor() as u32).clamp(1, max_dim);
        let dst_h = ((f64::from(height) * scale).floor() as u32).clamp(1, max_dim);
        let resized = image::imageops::resize(&src, dst_w, dst_h, FilterType::Triangle);
        (dst_w, dst_h, Some(resized.into_raw()))
    } else {
        (width, height, None)
    };

    let pixel_slice = owned_rgba.as_deref().unwrap_or(rgba);
    let writer = DataWriter::new().map_err(|e| OcrError::EngineFailed(e.message()))?;
    writer
        .WriteBytes(pixel_slice)
        .map_err(|e| OcrError::EngineFailed(e.message()))?;
    let buffer = writer
        .DetachBuffer()
        .map_err(|e| OcrError::EngineFailed(e.message()))?;

    let w_i32 = i32::try_from(eff_w).map_err(|_| OcrError::EmptyImage)?;
    let h_i32 = i32::try_from(eff_h).map_err(|_| OcrError::EmptyImage)?;
    let bitmap =
        SoftwareBitmap::CreateCopyFromBuffer(&buffer, BitmapPixelFormat::Rgba8, w_i32, h_i32)
            .map_err(|e| OcrError::EngineFailed(e.message()))?;

    let recognize_res = engine
        .RecognizeAsync(&bitmap)
        .map_err(|e| OcrError::EngineFailed(e.message()))
        .and_then(|op| op.join().map_err(|e| OcrError::EngineFailed(e.message())));
    // 立即显式关闭 WinRT SoftwareBitmap，确定性释放大尺寸位图非托管内存。
    let _ = bitmap.Close();
    let result = recognize_res?;

    let ocr_lines = result
        .Lines()
        .map_err(|e| OcrError::EngineFailed(e.message()))?;
    let mut lines = Vec::new();
    for line in ocr_lines {
        if let Ok(text) = line.Text() {
            lines.push(text.to_string_lossy());
        }
    }

    let cleaned = clean_ocr_text(&lines);
    if cleaned.is_empty() {
        return Err(OcrError::NoText);
    }
    Ok(cleaned)
}

fn create_ocr_engine() -> Result<OcrEngine, OcrError> {
    if let Ok(engine) = OcrEngine::TryCreateFromUserProfileLanguages() {
        return Ok(engine);
    }

    let available =
        OcrEngine::AvailableRecognizerLanguages().map_err(|_| OcrError::NoLanguagePack)?;
    let mut fallback_langs = Vec::new();
    for lang in available {
        let tag = lang
            .LanguageTag()
            .map(|t| t.to_string_lossy().to_ascii_lowercase())
            .unwrap_or_default();
        fallback_langs.push((tag, lang));
    }
    if fallback_langs.is_empty() {
        return Err(OcrError::NoLanguagePack);
    }

    // 优先简体中文、其他中文、英文，再回退到首个可用语言包
    fallback_langs.sort_by_key(|(tag, _)| {
        if tag.starts_with("zh-hans") || tag == "zh-cn" {
            0
        } else if tag.starts_with("zh") {
            1
        } else if tag.starts_with("en") {
            2
        } else {
            3
        }
    });

    for (_, lang) in fallback_langs {
        if let Ok(engine) = OcrEngine::TryCreateFromLanguage(&lang) {
            return Ok(engine);
        }
    }
    Err(OcrError::NoLanguagePack)
}

/// 清理 Windows OCR 输出的多余空格：
/// - 去除中文汉字/假名之间及中文/全角标点相邻的多余水平空格；
/// - 保留英文/数字单词间空格与原有行结构，跳过纯空白行。
pub fn clean_ocr_text(lines: &[String]) -> String {
    let mut cleaned_lines = Vec::new();
    for raw_line in lines {
        let line = clean_ocr_line(raw_line);
        if !line.is_empty() {
            cleaned_lines.push(line);
        }
    }
    cleaned_lines.join("\n")
}

fn clean_ocr_line(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }

    let chars: Vec<char> = trimmed.chars().collect();
    let mut out = String::with_capacity(trimmed.len());
    let mut i = 0usize;
    let mut last_emitted: Option<char> = None;

    while i < chars.len() {
        let ch = chars[i];
        if ch.is_whitespace() {
            while i < chars.len() && chars[i].is_whitespace() {
                i += 1;
            }
            let next = chars.get(i).copied();
            if let (Some(prev), Some(next_ch)) = (last_emitted, next)
                && !should_strip_space_between(prev, next_ch)
            {
                out.push(' ');
            }
        } else {
            out.push(ch);
            last_emitted = Some(ch);
            i += 1;
        }
    }

    out
}

fn should_strip_space_between(prev: char, next: char) -> bool {
    if is_cjk_punct(prev) || is_cjk_punct(next) {
        return true;
    }
    is_cjk_ideograph_or_kana(prev) && is_cjk_ideograph_or_kana(next)
}

fn is_cjk_ideograph_or_kana(ch: char) -> bool {
    matches!(
        ch,
        '\u{3400}'..='\u{4DBF}'
            | '\u{4E00}'..='\u{9FFF}'
            | '\u{F900}'..='\u{FAFF}'
            | '\u{3040}'..='\u{309F}'
            | '\u{30A0}'..='\u{30FF}'
            | '\u{31F0}'..='\u{31FF}'
    )
}

fn is_cjk_punct(ch: char) -> bool {
    matches!(
        ch,
        '\u{3001}'..='\u{303F}'
            | '\u{FF01}'..='\u{FF0F}'
            | '\u{FF1A}'..='\u{FF20}'
            | '\u{FF3B}'..='\u{FF40}'
            | '\u{FF5B}'..='\u{FF65}'
            | '\u{FFE0}'..='\u{FFE6}'
            | '—'
            | '…'
            | '·'
    )
}

#[cfg(test)]
mod tests {
    use super::{OcrError, clean_ocr_text, recognize_png, recognize_rgba};

    #[test]
    fn clean_ocr_text_strips_cjk_spaces_and_preserves_english_and_newlines() {
        let lines = vec![
            "你 好 ， 世 界 ！".to_owned(),
            "   ".to_owned(),
            "今 天 写 了 Rust 代 码".to_owned(),
            "【 重要 】 通知 ： Hello   World".to_owned(),
            "fn main() { println!(\"hello world\"); }".to_owned(),
        ];
        let cleaned = clean_ocr_text(&lines);
        assert_eq!(
            cleaned,
            "你好，世界！\n今天写了 Rust 代码\n【重要】通知：Hello World\nfn main() { println!(\"hello world\"); }"
        );
    }

    #[test]
    fn clean_ocr_text_handles_empty_and_whitespace_only_lines() {
        assert_eq!(clean_ocr_text(&[]), "");
        assert_eq!(clean_ocr_text(&["  ".to_owned(), "\t".to_owned()]), "");
        assert_eq!(clean_ocr_text(&["纯 汉 字 测 试".to_owned()]), "纯汉字测试");
        assert_eq!(
            clean_ocr_text(&["version 0.1.8 release".to_owned()]),
            "version 0.1.8 release"
        );
    }

    #[test]
    fn recognize_rejects_empty_and_corrupt_inputs_cleanly() {
        assert_eq!(recognize_rgba(0, 10, &[]), Err(OcrError::EmptyImage));
        assert_eq!(recognize_rgba(4, 4, &[0u8; 10]), Err(OcrError::EmptyImage));
        assert_eq!(recognize_png(&[]), Err(OcrError::EmptyImage));
        assert!(matches!(
            recognize_png(b"not a png"),
            Err(OcrError::DecodeFailed(_))
        ));
    }

    #[test]
    fn recognize_blank_image_returns_no_text_or_no_language_pack() {
        let blank = vec![255u8; 64 * 32 * 4];
        let res = recognize_rgba(64, 32, &blank);
        assert!(
            matches!(res, Err(OcrError::NoText) | Err(OcrError::NoLanguagePack)),
            "unexpected result for blank image: {res:?}"
        );
    }
}
