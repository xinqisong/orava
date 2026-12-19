//! 剪贴历史查询、复制、回贴、置顶与删除相关的 IPC Command。
//!
//! 所有参数均视为不可信输入并在 Rust 端严格校验，错误信息绝不泄露剪贴板内容。

use std::str::FromStr;
use std::time::Duration;

use orava_core::{ClipId, Format, Hlc, compute_primary_hash};
use orava_store::{ImagePreviewAccess, PageCursor, PageQuery, SearchQuery, StoreError};
use orava_sync::MetaField;
use tauri::{AppHandle, Emitter, State, WebviewWindow};

use crate::error::IpcError;
use crate::panel;
use crate::state::{
    AppState, ClipDetailDto, ClipKindDto, ClipSummaryDto, ClipsPageDto, ClipsRemovedEvent,
    ClipsUpdatedEvent, PageCursorDto, PasteResultDto, current_unix_ms,
};

fn parse_clip_id(id: &str) -> Result<ClipId, IpcError> {
    ClipId::from_str(id.trim()).map_err(|_| IpcError::InvalidArgument("invalid clip id".to_owned()))
}

fn parse_cursor(cursor: Option<PageCursorDto>) -> Result<Option<PageCursor>, IpcError> {
    let Some(c) = cursor else {
        return Ok(None);
    };
    let id = parse_clip_id(&c.id)?;
    let raw_hlc: i64 = c
        .sort_hlc
        .trim()
        .parse()
        .map_err(|_| IpcError::InvalidArgument("invalid cursor sortHlc".to_owned()))?;
    let sort_hlc = Hlc::from_i64(raw_hlc)
        .map_err(|_| IpcError::InvalidArgument("negative cursor sortHlc".to_owned()))?;
    Ok(Some(PageCursor { sort_hlc, id }))
}

fn map_store_err(err: StoreError) -> IpcError {
    match err {
        StoreError::NotFound => IpcError::NotFound("clip not found".to_owned()),
        StoreError::SensitiveUnavailable => {
            IpcError::InvalidArgument("sensitive preview unavailable".to_owned())
        }
        other => IpcError::Storage(other.to_string()),
    }
}

/// 分页读取剪贴历史摘要。
#[tauri::command]
pub async fn clips_page(
    state: State<'_, AppState>,
    cursor: Option<PageCursorDto>,
    limit: Option<u32>,
    kind: Option<ClipKindDto>,
    pinned_only: Option<bool>,
) -> Result<ClipsPageDto, IpcError> {
    let parsed_cursor = parse_cursor(cursor)?;
    let snapshot = state.sensitive_previews.snapshot();
    let page = state
        .store
        .page_for_preview(
            PageQuery {
                cursor: parsed_cursor,
                limit: usize::try_from(limit.unwrap_or(40).clamp(1, 200)).unwrap_or(40),
                kind: kind.map(Into::into),
                pinned_only: pinned_only.unwrap_or(false),
            },
            snapshot.allows_preview(),
        )
        .await
        .map_err(map_store_err)?;
    Ok(ClipsPageDto::for_preview(
        page,
        state.sensitive_previews.still_allows(snapshot),
    ))
}

/// 按关键词与可选筛选条件搜索剪贴历史摘要。
#[tauri::command]
pub async fn clips_search(
    state: State<'_, AppState>,
    query: String,
    kind: Option<ClipKindDto>,
    pinned_only: Option<bool>,
    limit: Option<u32>,
) -> Result<Vec<ClipSummaryDto>, IpcError> {
    if query.len() > 512 {
        return Err(IpcError::InvalidArgument(
            "search query too long".to_owned(),
        ));
    }
    let snapshot = state.sensitive_previews.snapshot();
    let items = state
        .store
        .search_for_preview(
            SearchQuery {
                query,
                kind: kind.map(Into::into),
                pinned_only: pinned_only.unwrap_or(false),
                limit: usize::try_from(limit.unwrap_or(60).clamp(1, 200)).unwrap_or(60),
            },
            snapshot.allows_preview(),
        )
        .await
        .map_err(map_store_err)?;
    let show = state.sensitive_previews.still_allows(snapshot);
    Ok(items
        .into_iter()
        .map(|s| ClipSummaryDto::for_preview(s, show))
        .collect())
}

/// 获取单条剪贴记录的详情（大对象返回 Blob 哈希，由 `orava://blob/{hash}` 读取）。
#[tauri::command]
pub async fn clips_get(state: State<'_, AppState>, id: String) -> Result<ClipDetailDto, IpcError> {
    let clip_id = parse_clip_id(&id)?;
    let snapshot = state.sensitive_previews.snapshot();
    let detail = state
        .store
        .get_for_preview_with_policy(clip_id, snapshot.allows_preview())
        .await
        .map_err(map_store_err)?;
    Ok(ClipDetailDto::for_preview(
        detail,
        state.sensitive_previews.still_allows(snapshot),
    ))
}

#[derive(Clone, serde::Serialize)]
struct ClipSensitiveChanged {
    id: String,
    sensitive: bool,
}

/// Set a device-local preview preference. Does not encrypt or change sync.
#[tauri::command]
pub async fn clips_set_sensitive(
    app: AppHandle,
    state: State<'_, AppState>,
    id: String,
    sensitive: bool,
) -> Result<(), IpcError> {
    let clip_id = parse_clip_id(&id)?;
    state
        .store
        .set_sensitive(clip_id, sensitive)
        .await
        .map_err(map_store_err)?;
    state.image_previews.invalidate();
    let _ = app.emit(
        "clips_sensitive_changed",
        ClipSensitiveChanged {
            id: clip_id.to_string(),
            sensitive,
        },
    );
    Ok(())
}

/// Read only the explicitly selected masked clip's text.
#[tauri::command]
pub async fn clips_reveal_sensitive(
    state: State<'_, AppState>,
    id: String,
) -> Result<String, IpcError> {
    let clip_id = parse_clip_id(&id)?;
    state
        .store
        .reveal_sensitive(clip_id)
        .await
        .map_err(|_| IpcError::InvalidArgument("sensitive preview unavailable".to_owned()))
}

/// Issue only a short, single-use panel capability. No bytes or filesystem path go through IPC.
#[tauri::command]
pub async fn clips_reveal_sensitive_image(
    window: WebviewWindow,
    state: State<'_, AppState>,
    id: String,
) -> Result<String, IpcError> {
    let unavailable = || IpcError::InvalidArgument("sensitive image unavailable".to_owned());
    let clip_id = parse_clip_id(&id)?;
    if window.label() != "panel" || !window.is_focused().unwrap_or(false) {
        return Err(unavailable());
    }
    let policy = state.sensitive_previews.snapshot();
    let revision = state.image_previews.revision();
    let possible = state
        .store
        .can_preview_image(clip_id, ImagePreviewAccess::Reveal)
        .await
        .map_err(|_| unavailable())?;
    let nonce = ClipId::new_v7(current_unix_ms());
    if !possible
        || !window.is_focused().unwrap_or(false)
        || policy != state.sensitive_previews.snapshot()
        || !state.image_previews.issue(clip_id, nonce, policy, revision)
    {
        return Err(unavailable());
    }
    Ok(nonce.to_string())
}

#[tauri::command]
pub fn clips_cancel_sensitive_image(
    window: WebviewWindow,
    state: State<'_, AppState>,
    token: String,
) -> Result<(), IpcError> {
    if window.label() == "panel"
        && let Ok(nonce) = parse_clip_id(&token)
    {
        state.image_previews.revoke(nonce);
    }
    Ok(())
}

/// 仅将选中条目写回系统剪贴板（先登记防回环守卫），并隐藏面板。
#[tauri::command]
pub async fn clips_copy(
    app: AppHandle,
    state: State<'_, AppState>,
    id: String,
    plain_text_only: Option<bool>,
) -> Result<(), IpcError> {
    write_clip_to_clipboard(&state, &id, plain_text_only.unwrap_or(false)).await?;
    panel::hide_panel(&app);
    Ok(())
}

/// 将选中条目写回系统剪贴板、隐藏面板并尝试自动粘贴到先前的前台窗口。
#[tauri::command]
pub async fn clips_paste(
    app: AppHandle,
    state: State<'_, AppState>,
    id: String,
    plain_text_only: Option<bool>,
) -> Result<PasteResultDto, IpcError> {
    write_clip_to_clipboard(&state, &id, plain_text_only.unwrap_or(false)).await?;
    panel::hide_panel(&app);

    let paster = state.paster.clone();
    let paste_res = tokio::task::spawn_blocking(move || paster.paste_into_target())
        .await
        .map_err(|e| IpcError::Internal(e.to_string()))?;

    match paste_res {
        Ok(()) => Ok(PasteResultDto {
            copied: true,
            pasted: true,
        }),
        Err(err) => {
            tracing::warn!(error = %err, "auto-paste unavailable, fell back to clipboard copy");
            Ok(PasteResultDto {
                copied: true,
                pasted: false,
            })
        }
    }
}

/// 删除一条剪贴记录（写墓碑并记录同步 Op，使其同步到组内其他设备）。
#[tauri::command]
pub async fn clips_delete(
    app: AppHandle,
    state: State<'_, AppState>,
    id: String,
) -> Result<(), IpcError> {
    let clip_id = parse_clip_id(&id)?;
    let (hlc, device) = {
        let mut ctx = state
            .capture_ctx
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let hlc = ctx
            .clock
            .tick(current_unix_ms())
            .map_err(|e| IpcError::Internal(e.to_string()))?;
        (hlc, ctx.device_id)
    };

    state
        .store
        .tombstone_delete(clip_id, hlc, device)
        .await
        .map_err(map_store_err)?;

    if let Err(err) = state
        .sync
        .engine
        .record_local_meta(clip_id, MetaField::Deleted, vec![1], hlc)
        .await
    {
        tracing::warn!(error = %err, "failed to append delete sync op");
    }
    state.mailbox.notify_local_change();

    let _ = app.emit(
        "clips_removed",
        ClipsRemovedEvent {
            id: clip_id.to_string(),
        },
    );
    Ok(())
}

/// 置顶或取消置顶一条剪贴记录（并写入同步 Op）。
#[tauri::command]
pub async fn clips_set_pinned(
    app: AppHandle,
    state: State<'_, AppState>,
    id: String,
    pinned: bool,
) -> Result<(), IpcError> {
    let clip_id = parse_clip_id(&id)?;
    let (hlc, device) = {
        let mut ctx = state
            .capture_ctx
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let hlc = ctx
            .clock
            .tick(current_unix_ms())
            .map_err(|e| IpcError::Internal(e.to_string()))?;
        (hlc, ctx.device_id)
    };

    state
        .store
        .set_pinned(clip_id, pinned, hlc, device)
        .await
        .map_err(map_store_err)?;

    if let Err(err) = state
        .sync
        .engine
        .record_local_meta(clip_id, MetaField::Pinned, vec![u8::from(pinned)], hlc)
        .await
    {
        tracing::warn!(error = %err, "failed to append pin sync op");
    }
    state.mailbox.notify_local_change();

    let _ = app.emit(
        "clips_updated",
        ClipsUpdatedEvent {
            id: clip_id.to_string(),
            pinned,
        },
    );
    Ok(())
}

/// 清空历史记录（`keep_pinned = true` 时保留已置顶条目）。
#[tauri::command]
pub async fn clips_clear_history(
    app: AppHandle,
    state: State<'_, AppState>,
    keep_pinned: bool,
) -> Result<u32, IpcError> {
    let removed = state
        .store
        .clear_history(keep_pinned)
        .await
        .map_err(map_store_err)?;
    let _ = app.emit("clips_cleared", ());
    Ok(u32::try_from(removed).unwrap_or(u32::MAX))
}

pub(crate) async fn write_clip_to_clipboard(
    state: &AppState,
    id: &str,
    plain_text_only: bool,
) -> Result<(), IpcError> {
    let clip_id = parse_clip_id(id)?;
    let missing = state
        .store
        .missing_blobs_for_clip(clip_id)
        .await
        .map_err(map_store_err)?;
    if !missing.is_empty() {
        let fetched = state
            .fetch_clip_missing_blobs_with_fallback(clip_id, Duration::from_secs(15))
            .await;
        if !fetched {
            return Err(IpcError::NotFound(
                "image attachment is still syncing or source device is offline".to_owned(),
            ));
        }
    }
    let detail = state.store.get(clip_id).await.map_err(map_store_err)?;

    let formats_to_write: Vec<Format> = if plain_text_only {
        if let Some(plain) = detail
            .formats
            .iter()
            .find(|f| f.normalized_mime() == "text/plain")
        {
            vec![plain.clone()]
        } else if !detail.summary.preview_text.is_empty() {
            vec![Format::text(detail.summary.preview_text.clone())]
        } else {
            detail.formats.clone()
        }
    } else {
        detail.formats.clone()
    };

    // 防回环：写入系统剪贴板前必须先登记原始哈希与实际写入格式哈希，避免监听器重复捕获
    let now_ms = current_unix_ms();
    {
        let mut ctx = state
            .capture_ctx
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        ctx.echo_guard.remember(detail.content_hash, now_ms);
        if let Some(write_hash) = compute_primary_hash(&formats_to_write) {
            ctx.echo_guard.remember(write_hash, now_ms);
        }
    }

    let clipboard = state.clipboard.clone();
    tokio::task::spawn_blocking(move || clipboard.write(&formats_to_write))
        .await
        .map_err(|e| IpcError::Internal(e.to_string()))?
        .map_err(|e| IpcError::Platform(e.to_string()))
}
