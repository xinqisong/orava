//! Local-only image schemes. Clip previews are selected by record ID and never by arbitrary path.

use std::fs;
use std::str::FromStr;
use std::time::Duration;

use orava_core::{ClipId, ContentHash};
use orava_store::ImagePreviewAccess;
use tauri::http::{Method, Request, Response, StatusCode, Uri, header};
use tauri::{AppHandle, Manager, UriSchemeContext, UriSchemeResponder};

use crate::state::AppState;

const BLOB_CSP: &str = "default-src 'none'; sandbox";

enum Resource {
    Blob(ContentHash),
    ClipImage { id: ClipId, token: Option<ClipId> },
    ClipThumbnail(ClipId),
    Screenshot(ClipId),
}

fn parse_resource(uri: &Uri) -> Option<Resource> {
    if uri.query().is_some() {
        return None;
    }
    let path = uri.path().strip_prefix('/')?;
    let mut route = path.split('/');
    // Wry turns Windows WebView2’s http://orava.localhost/… back into orava://localhost/….
    let kind = match (uri.scheme_str()?, uri.authority()?.as_str()) {
        ("orava", "localhost") | ("http" | "https", "orava.localhost") => route.next()?,
        ("orava", host @ ("blob" | "clip-image")) => host,
        _ => return None,
    };
    let id = route.next()?;
    match kind {
        "blob" if route.next().is_none() => ContentHash::from_hex(id).map(Resource::Blob),
        "screenshot" if route.next().is_none() => {
            ClipId::from_str(id).ok().map(Resource::Screenshot)
        }
        "clip-image" => {
            let id = ClipId::from_str(id).ok()?;
            let token = match route.next() {
                Some("thumb") => {
                    return route
                        .next()
                        .is_none()
                        .then_some(Resource::ClipThumbnail(id));
                }
                Some(value) => Some(ClipId::from_str(value).ok()?),
                None => None,
            };
            if route.next().is_some() {
                return None;
            }
            Some(Resource::ClipImage { id, token })
        }
        _ => None,
    }
}

pub fn handle_request<R: tauri::Runtime>(
    ctx: UriSchemeContext<'_, R>,
    req: Request<Vec<u8>>,
    responder: UriSchemeResponder,
) {
    let app = ctx.app_handle().clone();
    let label = ctx.webview_label().to_owned();
    tauri::async_runtime::spawn(async move {
        let response = resolve_request(&app, &label, req).await;
        responder.respond(response);
    });
}

async fn resolve_request<R: tauri::Runtime>(
    app: &AppHandle<R>,
    label: &str,
    req: Request<Vec<u8>>,
) -> Response<Vec<u8>> {
    if req.method() != Method::GET {
        return text_response(StatusCode::METHOD_NOT_ALLOWED, "method not allowed");
    }
    let Some(resource) = parse_resource(req.uri()) else {
        return unavailable();
    };
    let Some(state) = app.try_state::<AppState>() else {
        return unavailable();
    };
    match resource {
        Resource::Screenshot(token) => {
            let origin = req
                .headers()
                .get(header::ORIGIN)
                .and_then(|o| o.to_str().ok());
            let dev_origin = app
                .config()
                .build
                .dev_url
                .as_ref()
                .map(|url| url.origin().ascii_serialization());
            let Some(origin) = origin.filter(|origin| {
                *origin == "http://tauri.localhost"
                    || *origin == "https://tauri.localhost"
                    || *origin == "tauri://localhost"
                    || (tauri::is_dev() && Some(*origin) == dev_origin.as_deref())
            }) else {
                return unavailable();
            };
            let preview = app.state::<crate::screenshot::ScreenshotState>();
            let Some(bytes) = preview.read_image(label, &token.to_string()) else {
                return unavailable();
            };
            let mut response = image_response(bytes.as_ref().to_vec());
            if let Ok(value) = header::HeaderValue::from_str(origin) {
                response
                    .headers_mut()
                    .insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, value);
                response
                    .headers_mut()
                    .insert(header::VARY, header::HeaderValue::from_static("Origin"));
                response.headers_mut().insert(
                    "cross-origin-resource-policy",
                    header::HeaderValue::from_static("cross-origin"),
                );
            }
            response
        }
        Resource::ClipImage { id, token } if label == "panel" => {
            clip_image(&state, id, token, false).await
        }
        Resource::ClipThumbnail(id) if matches!(label, "panel" | "edge-dock") => {
            clip_image(&state, id, None, true).await
        }
        Resource::ClipImage { .. } | Resource::ClipThumbnail(_) => unavailable(),
        Resource::Blob(_) if label == "edge-dock" || label.starts_with("screenshot_") => {
            unavailable()
        }
        Resource::Blob(hash) => {
            // Legacy browser-only paths keep their existing sensitive-image block; sync reads
            // use Store::read_blob independently, not this webview protocol.
            let store = state.store.clone();
            let got = tauri::async_runtime::spawn_blocking(move || {
                let path = store.blob_path_for_preview(&hash)?;
                let bytes = fs::read(path).ok()?;
                // A previously visible hash may have been marked sensitive during the read.
                store.blob_path_for_preview(&hash)?;
                Some(bytes)
            })
            .await
            .ok()
            .flatten();
            got.map_or_else(unavailable, image_response)
        }
    }
}

async fn clip_image(
    state: &AppState,
    id: ClipId,
    token: Option<ClipId>,
    compact: bool,
) -> Response<Vec<u8>> {
    let preview = state.sensitive_previews.snapshot();
    let revision = state.image_previews.revision();
    let access = if let Some(token) = token {
        if !state.image_previews.claim(id, token, preview) {
            return unavailable();
        }
        ImagePreviewAccess::Reveal
    } else {
        ImagePreviewAccess::Card {
            show_sensitive: preview.allows_preview(),
        }
    };

    let mut bytes = read_clip_image_bytes(state, id, access, compact, preview, revision).await;
    if bytes.is_none()
        && preview == state.sensitive_previews.snapshot()
        && revision == state.image_previews.revision()
        && state
            .store
            .can_preview_image(id, access)
            .await
            .unwrap_or(false)
        && state
            .store
            .missing_blobs_for_clip(id)
            .await
            .is_ok_and(|missing| !missing.is_empty())
    {
        // 附件尚未落盘时按需向在线对端补拉（带单飞去重），成功后再读盘返回
        let timeout = if token.is_some() {
            Duration::from_secs(8)
        } else {
            Duration::from_secs(10)
        };
        if state
            .sync
            .fetch_clip_missing_blobs(id, timeout)
            .await
            .unwrap_or(false)
            && preview == state.sensitive_previews.snapshot()
            && revision == state.image_previews.revision()
        {
            bytes = read_clip_image_bytes(state, id, access, compact, preview, revision).await;
        }
    }

    let grant_current = token.is_none_or(|t| state.image_previews.finish(t));
    if !grant_current
        || preview != state.sensitive_previews.snapshot()
        || revision != state.image_previews.revision()
    {
        return unavailable();
    }
    bytes.map_or_else(unavailable, image_response)
}

async fn read_clip_image_bytes(
    state: &AppState,
    id: ClipId,
    access: ImagePreviewAccess,
    compact: bool,
    preview: crate::state::SensitivePreviewSnapshot,
    revision: u64,
) -> Option<Vec<u8>> {
    if compact && !preview.allows_preview() {
        // Serialize cold raster decodes; queued requests do not hold source buffers or DB slots.
        let Ok(_worker) = state.image_previews.thumbnail_worker.acquire().await else {
            return None;
        };
        if preview != state.sensitive_previews.snapshot()
            || revision != state.image_previews.revision()
        {
            return None;
        }
        let cache = std::sync::Arc::clone(&state.image_previews.thumbnails);
        let epoch = cache.lock().map(|c| c.epoch()).unwrap_or(u64::MAX);
        state
            .store
            .read_preview_image_with_blob_transform(id, access, move |source| {
                crate::image_preview::compact_previews(&cache, epoch, source)
            })
            .await
    } else {
        // Explicit reveals, full cards, and globally permitted sensitive preview do not
        // populate the thumbnail cache or change original natural dimensions.
        state.store.read_preview_image(id, access).await
    }
    .ok()
    .flatten()
}

fn unavailable() -> Response<Vec<u8>> {
    text_response(StatusCode::NOT_FOUND, "image unavailable")
}

fn image_response(bytes: Vec<u8>) -> Response<Vec<u8>> {
    let Some(mime) = sniff_mime(&bytes) else {
        return unavailable();
    };
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, mime)
        .header(header::CONTENT_SECURITY_POLICY, BLOB_CSP)
        .header(header::CACHE_CONTROL, "no-store")
        .header(header::REFERRER_POLICY, "no-referrer")
        .header(header::X_CONTENT_TYPE_OPTIONS, "nosniff")
        .body(bytes)
        .unwrap_or_else(|_| Response::new(Vec::new()))
}

fn text_response(status: StatusCode, msg: &str) -> Response<Vec<u8>> {
    Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, "text/plain; charset=utf-8")
        .header(header::CONTENT_SECURITY_POLICY, BLOB_CSP)
        .header(header::CACHE_CONTROL, "no-store")
        .header(header::X_CONTENT_TYPE_OPTIONS, "nosniff")
        .body(msg.as_bytes().to_vec())
        .unwrap_or_else(|_| Response::new(Vec::new()))
}

fn sniff_mime(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(&[0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a]) {
        Some("image/png")
    } else if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        Some("image/jpeg")
    } else if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        Some("image/gif")
    } else if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        Some("image/webp")
    } else if bytes.starts_with(b"BM") {
        Some("image/bmp")
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_only_webview_record_paths_in_both_platform_forms() {
        let id = ClipId::new_v7(1);
        let ticket = ClipId::new_v7(2);
        let a: Uri = format!("http://orava.localhost/clip-image/{id}/{ticket}")
            .parse()
            .unwrap();
        assert!(
            matches!(parse_resource(&a), Some(Resource::ClipImage { id: found, token: Some(t) })
            if id == found && ticket == t)
        );
        let b: Uri = format!("orava://clip-image/{id}").parse().unwrap();
        assert!(
            matches!(parse_resource(&b), Some(Resource::ClipImage { id: found, token: None })
            if id == found)
        );
        for url in [
            format!("http://external.invalid/clip-image/{id}"),
            format!("http://orava.localhost/clip-image/{id}?token={ticket}"),
            format!("http://orava.localhost/clip-image/{id}/../{ticket}"),
            format!("orava://clip-image/{id}/invalid-token"),
            format!("orava://clip-image/{id}/{ticket}/extra"),
        ] {
            assert!(parse_resource(&url.parse().unwrap()).is_none());
        }
    }

    #[test]
    fn accepts_the_url_wry_passes_to_the_windows_handler() {
        let id = ClipId::new_v7(1);
        let permit = ClipId::new_v7(2);
        for token in [None, Some(permit)] {
            let mut path = format!("orava://localhost/clip-image/{id}");
            if let Some(nonce) = token {
                path.push('/');
                path.push_str(&nonce.to_string());
            }
            assert!(matches!(parse_resource(&path.parse().unwrap()),
                Some(Resource::ClipImage { id: found, token: found_token })
                if found == id && found_token == token));
        }
        let hash = ContentHash::from_hex(&"ab".repeat(32)).unwrap();
        let old: Uri = format!("orava://localhost/blob/{hash}").parse().unwrap();
        assert!(matches!(parse_resource(&old), Some(Resource::Blob(found)) if found == hash));
        for url in [
            format!("orava://localhost.example.invalid/clip-image/{id}"),
            format!("orava://localhost:5050/clip-image/{id}"),
            format!("http://localhost/clip-image/{id}"),
            format!("https://clip-image/{id}"),
        ] {
            assert!(parse_resource(&url.parse().unwrap()).is_none());
        }
    }

    #[test]
    fn compact_route_never_accepts_or_spends_an_image_permit() {
        let id = ClipId::new_v7(1);
        let nonce = ClipId::new_v7(2);
        for prefix in [
            "orava://clip-image/",
            "orava://localhost/clip-image/",
            "http://orava.localhost/clip-image/",
        ] {
            let url: Uri = format!("{prefix}{id}/thumb").parse().unwrap();
            assert!(
                matches!(parse_resource(&url), Some(Resource::ClipThumbnail(found)) if found == id)
            );
            for bad in [
                format!("{prefix}{id}/thumb/{nonce}"),
                format!("{prefix}{id}/{nonce}/thumb"),
                format!("{prefix}{id}/thumb?token={nonce}"),
            ] {
                assert!(parse_resource(&bad.parse().unwrap()).is_none());
            }
        }
    }

    #[test]
    fn successful_image_responses_are_noncacheable_raster_only() {
        let png = b"\x89PNG\r\n\x1a\n".to_vec();
        let response = image_response(png);
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response.headers()[header::CONTENT_TYPE], "image/png");
        assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
        assert_eq!(
            image_response(b"<svg>".to_vec()).status(),
            StatusCode::NOT_FOUND
        );
    }
}
