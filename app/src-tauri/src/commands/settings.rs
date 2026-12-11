//! 应用设置读写与存储统计相关的 IPC Command。

use tauri::{AppHandle, Emitter, State};

use crate::error::IpcError;
use crate::hotkey;
use crate::state::{AppSettings, AppState, SETTINGS_KEY, StorageStatsDto};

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
    if next.shortcut.trim().is_empty() || next.shortcut.len() > 64 {
        return Err(IpcError::InvalidArgument(
            "invalid shortcut string".to_owned(),
        ));
    }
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

    let prev_shortcut = {
        state
            .settings
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .shortcut
            .clone()
    };

    if next.shortcut != prev_shortcut {
        hotkey::register_toggle_shortcut(&app, &next.shortcut).map_err(IpcError::Platform)?;
    }

    let json = serde_json::to_string(&next).map_err(|e| IpcError::Internal(e.to_string()))?;
    state
        .store
        .set_setting(SETTINGS_KEY, json)
        .await
        .map_err(|e| IpcError::Storage(e.to_string()))?;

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
    state.sync.engine.set_config(next.to_sync_config());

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
