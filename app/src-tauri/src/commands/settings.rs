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

    let color_changed = prev.tray_color != next.tray_color;
    if color_changed {
        crate::tray::set_color(app, next.tray_color)
            .await
            .map_err(|_| IpcError::Platform("tray color unavailable".into()))?;
    }
    if prev.show_sensitive_previews && !next.show_sensitive_previews {
        // Fail closed while a requested disable is being saved. A failed save
        // restores the previous opt-in in a fresh epoch, not the old permit.
        state.sensitive_previews.publish(false);
    }
    if let Err(error) = hotkey::save_settings(app, state, &prev, &next).await {
        state
            .sensitive_previews
            .publish(prev.show_sensitive_previews);
        if color_changed && crate::tray::set_color(app, prev.tray_color).await.is_err() {
            tracing::warn!("failed to restore tray color after settings write failed");
        }
        return Err(error);
    }

    {
        let mut guard = state
            .settings
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state
            .sensitive_previews
            .publish(next.show_sensitive_previews);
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
