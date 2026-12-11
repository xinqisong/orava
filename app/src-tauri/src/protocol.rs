//! `orava://` 自定义协议：从磁盘流式读取 Blob（如 `orava://blob/{hash}`），
//! 避免大图片与文件通过 base64 经 IPC 传输。
//!
//! 安全约束：严格校验 64 位十六进制哈希参数，拒绝路径穿越，并在响应头设置严格 CSP。

use std::fs;

use orava_core::ContentHash;
use tauri::http::{Request, Response, StatusCode, header};
use tauri::{Manager, UriSchemeContext};

use crate::state::AppState;

const BLOB_CSP: &str = "default-src 'none'; sandbox";

/// 处理 `orava://blob/<64-hex-hash>` 请求。
pub fn handle_request<R: tauri::Runtime>(
    ctx: UriSchemeContext<'_, R>,
    req: Request<Vec<u8>>,
) -> Response<Vec<u8>> {
    let uri = req.uri();
    let host = uri.host().unwrap_or("");
    let path = uri.path().trim_matches('/');

    // 兼容 Windows WebView2（`http://orava.localhost/blob/{hash}`）与标准自定义协议（`orava://blob/{hash}`）
    let hash_str = if host == "blob" {
        path
    } else if let Some(rest) = path.strip_prefix("blob/") {
        rest
    } else {
        return text_response(StatusCode::NOT_FOUND, "unknown resource");
    };

    let Some(hash) = ContentHash::from_hex(hash_str) else {
        return text_response(StatusCode::BAD_REQUEST, "invalid blob hash");
    };

    let state = ctx.app_handle().state::<AppState>();
    let Some(blob_path) = state.store.blob_path(&hash) else {
        return text_response(StatusCode::NOT_FOUND, "blob not found");
    };

    let Ok(bytes) = fs::read(&blob_path) else {
        return text_response(StatusCode::INTERNAL_SERVER_ERROR, "failed to read blob");
    };

    let mime = sniff_mime(&bytes);
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, mime)
        .header(header::CONTENT_SECURITY_POLICY, BLOB_CSP)
        .header(header::CACHE_CONTROL, "public, max-age=31536000, immutable")
        .body(bytes)
        .unwrap_or_else(|_| Response::new(Vec::new()))
}

fn text_response(status: StatusCode, msg: &str) -> Response<Vec<u8>> {
    Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, "text/plain; charset=utf-8")
        .header(header::CONTENT_SECURITY_POLICY, BLOB_CSP)
        .body(msg.as_bytes().to_vec())
        .unwrap_or_else(|_| Response::new(Vec::new()))
}

fn sniff_mime(bytes: &[u8]) -> &'static str {
    if bytes.starts_with(&[0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a]) {
        "image/png"
    } else if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        "image/jpeg"
    } else if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        "image/gif"
    } else if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        "image/webp"
    } else if bytes.starts_with(b"BM") {
        "image/bmp"
    } else {
        "application/octet-stream"
    }
}
