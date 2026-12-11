//! 基于 `clipboard-rs` 的剪贴板读写格式编解码。

use std::time::{SystemTime, UNIX_EPOCH};

use clipboard_rs::common::RustImage;
use clipboard_rs::{Clipboard, ClipboardContent, ClipboardContext, ContentFormat, RustImageData};
use orava_core::{Format, PlatformError};

use crate::parse::{files_to_uri_list, uri_list_to_files};

/// 获取当前 Unix 毫秒时间戳。
pub fn current_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|d| u64::try_from(d.as_millis()).ok())
        .unwrap_or(0)
}

/// 通过 `clipboard-rs` 读取当前系统剪贴板中的全部支持格式。
pub fn read_formats() -> Result<Vec<Format>, PlatformError> {
    let ctx = ClipboardContext::new().map_err(|e| PlatformError::ReadFailed(e.to_string()))?;
    let mut formats = Vec::new();

    if ctx.has(ContentFormat::Files)
        && let Ok(files) = ctx.get_files()
    {
        let encoded = files_to_uri_list(&files);
        if !encoded.is_empty() {
            formats.push(Format::new("text/uri-list", encoded.into_bytes()));
        }
    }

    if ctx.has(ContentFormat::Image)
        && let Ok(img) = ctx.get_image()
        && let Ok(png) = img.to_png()
    {
        let bytes = png.get_bytes().to_vec();
        if !bytes.is_empty() {
            formats.push(Format::new("image/png", bytes));
        }
    }

    if ctx.has(ContentFormat::Html)
        && let Ok(html) = ctx.get_html()
        && !html.is_empty()
    {
        formats.push(Format::html(html));
    }

    if ctx.has(ContentFormat::Rtf)
        && let Ok(rtf) = ctx.get_rich_text()
        && !rtf.is_empty()
    {
        formats.push(Format::new("text/rtf", rtf.into_bytes()));
    }

    if ctx.has(ContentFormat::Text)
        && let Ok(text) = ctx.get_text()
        && !text.is_empty()
    {
        formats.push(Format::text(text));
    }

    Ok(formats)
}

/// 通过 `clipboard-rs` 将多格式内容一次性写回系统剪贴板。
pub fn write_formats(formats: &[Format]) -> Result<(), PlatformError> {
    if formats.is_empty() {
        return Ok(());
    }
    let ctx = ClipboardContext::new().map_err(|e| PlatformError::WriteFailed(e.to_string()))?;

    let mut contents = Vec::new();
    for fmt in formats {
        let mime = fmt.normalized_mime();
        match mime.as_str() {
            "text/plain" => {
                contents.push(ClipboardContent::Text(
                    String::from_utf8_lossy(&fmt.bytes).into_owned(),
                ));
            }
            "text/html" => {
                contents.push(ClipboardContent::Html(
                    String::from_utf8_lossy(&fmt.bytes).into_owned(),
                ));
            }
            "text/rtf" | "application/rtf" => {
                contents.push(ClipboardContent::Rtf(
                    String::from_utf8_lossy(&fmt.bytes).into_owned(),
                ));
            }
            "text/uri-list" | "application/x-orava-files" => {
                let text = String::from_utf8_lossy(&fmt.bytes);
                let files = uri_list_to_files(&text);
                if !files.is_empty() {
                    contents.push(ClipboardContent::Files(files));
                }
            }
            m if m.starts_with("image/") => {
                if let Ok(img) = RustImageData::from_bytes(&fmt.bytes) {
                    contents.push(ClipboardContent::Image(img));
                }
            }
            _ => {}
        }
    }

    if contents.is_empty() {
        return Err(PlatformError::WriteFailed(
            "no supported clipboard formats to write".to_owned(),
        ));
    }

    ctx.set(contents)
        .map_err(|e| PlatformError::WriteFailed(e.to_string()))
}
