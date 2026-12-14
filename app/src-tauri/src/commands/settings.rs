//! 应用设置读写与存储统计相关的 IPC Command。

use tauri::{AppHandle, Emitter, Manager, State};

use crate::error::IpcError;
use crate::hotkey;
use crate::state::{AppSettings, AppState, StorageStatsDto};

/// 读取当前应用设置。
#[tauri::command]
pub async fn settings_get(state: State<'_, AppState>) -> Result<AppSettings, IpcError> {
    let settings = state
        .settings
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    Ok(settings)
}

/// 更新并持久化应用设置，同时同步热键与捕获策略。
#[tauri::command]
pub async fn settings_set(
    app: AppHandle,
    state: State<'_, AppState>,
    next: AppSettings,
) -> Result<AppSettings, IpcError> {
    update(&app, &state, |_| next).await
}

pub(crate) async fn update(
    app: &AppHandle,
    state: &AppState,
    change: impl FnOnce(&AppSettings) -> AppSettings,
) -> Result<AppSettings, IpcError> {
    let runtime = app.state::<hotkey::Runtime>();
    let _writer = runtime.writer.lock().await;
    let _manual_policy = state.sync.private.lock_policy().await;
    let prev = state
        .settings
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    let next = change(&prev);
    if next.max_items > 100_000 {
        return Err(IpcError::InvalidArgument(
            "maxItems exceeds limit".to_owned(),
        ));
    }
    if next.max_age_days > 3_650 {
        return Err(IpcError::InvalidArgument(
            "maxAgeDays exceeds limit".to_owned(),
        ));
    }
    if next.ignored_apps.len() > 256 {
        return Err(IpcError::InvalidArgument(
            "too many ignored apps".to_owned(),
        ));
    }

    hotkey::save_settings(app, state, &prev, &next).await?;

    // Mark the draft revoked before publishing either the new settings or endpoint
    // generation. Otherwise a cancelled send can race its cleanup and release capture.
    if !next.sync_enabled || !next.manual_sensitive_enabled {
        state.sync.private.notify_revoked(app, None, true, true);
    } else if prev.allow_relay != next.allow_relay {
        state.sync.private.notify_revoked(app, None, true, false);
    }

    {
        let mut guard = state
            .settings
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *guard = next.clone();
    }
    {
        let mut ctx = state
            .capture_ctx
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        ctx.policy = next.to_capture_policy();
    }
    state
        .sync
        .engine
        .set_config_and_relay(next.to_sync_config(), Some(next.allow_relay));
    if prev.allow_relay != next.allow_relay {
        // Cancel use of the old endpoint but preserve the announced native capture hold.
        state.sync.private.notify_revoked(app, None, true, false);
    }
    if !next.sync_enabled || !next.manual_sensitive_enabled {
        state.sync.private.notify_revoked(app, None, true, true);
    }

    crate::tray::refresh_labels(app, &next);
    let _ = app.emit("settings_changed", &next);
    let _ = app.emit("sync_changed", ());
    Ok(next)
}

/// 查询当前本地存储条数、磁盘占用与数据目录位置。
#[tauri::command]
pub async fn storage_stats(state: State<'_, AppState>) -> Result<StorageStatsDto, IpcError> {
    let count = state
        .store
        .count()
        .await
        .map_err(|e| IpcError::Storage(e.to_string()))?;
    let total_bytes = state
        .store
        .storage_bytes()
        .await
        .map_err(|e| IpcError::Storage(e.to_string()))?;

    Ok(StorageStatsDto {
        count: u32::try_from(count).unwrap_or(u32::MAX),
        total_bytes: total_bytes as f64,
        data_dir: state.data_dir.display().to_string(),
    })
}
