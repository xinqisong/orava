use serde::Serialize;
use specta::Type;
use std::sync::Mutex;
use std::time::Duration;
use tauri::{AppHandle, Emitter, Manager, State};

use crate::{
    state::AppState,
    updater::{self, Checked, UpdateCheckDto, UpdateError, UpdateProgress, UpdateStatus},
};

#[derive(Default)]
pub struct Updates {
    task: tokio::sync::Mutex<()>,
    cache: Mutex<Cache>,
}

#[derive(Default)]
struct Cache {
    checked: Option<Checked>,
    requested: bool,
    progress: Option<UpdateProgress>,
    error: Option<UpdateError>,
}

#[derive(Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct UpdateSnapshot {
    requested: bool,
    available: Option<UpdateCheckDto>,
    progress: Option<UpdateProgress>,
    error: Option<UpdateError>,
}

impl Updates {
    // 下载可能持续数分钟。短锁独立于任务互斥，重建设置窗口时能立即恢复进度。
    fn cache(&self) -> std::sync::MutexGuard<'_, Cache> {
        self.cache
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
    fn begin(&self) -> Result<tokio::sync::MutexGuard<'_, ()>, UpdateError> {
        self.task.try_lock().map_err(|_| UpdateError::Busy)
    }
}

pub fn allows_ipc(window_label: &str, command: &str) -> bool {
    !command.starts_with("update_") || window_label == "settings"
}

fn notify(app: &AppHandle) {
    if let Err(error) = app.emit_to("settings", "update_changed", ()) {
        tracing::warn!(%error, "could not notify settings");
    }
}

pub fn from_tray(app: &AppHandle) {
    app.state::<Updates>().cache().requested = true;
    crate::panel::open_settings_window(app);
    notify(app);
}

// 先监听再读取，覆盖托盘新建窗口时 WebView 尚未就绪的情况。
#[tauri::command]
pub async fn update_snapshot(app: AppHandle) -> UpdateSnapshot {
    let state = app.state::<Updates>();
    let mut cached = state.cache();
    UpdateSnapshot {
        requested: std::mem::take(&mut cached.requested),
        available: cached.checked.as_ref().map(|v| v.dto.clone()),
        progress: cached.progress,
        error: cached.error,
    }
}

pub fn schedule(app: AppHandle) {
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(Duration::from_secs(5)).await;
        if app
            .state::<AppState>()
            .settings
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .auto_check_updates
        {
            let dto = run_check(&app).await;
            // 若发现新版或设置窗已打开（可能因并发收到 update_busy），通知刷新快照。
            if dto.status == UpdateStatus::Available || app.get_webview_window("settings").is_some()
            {
                notify(&app);
            }
        }
    });
}

async fn run_check(app: &AppHandle) -> UpdateCheckDto {
    let state = app.state::<Updates>();
    let Ok(_active) = state.begin() else {
        return UpdateCheckDto::error(UpdateError::Busy);
    };
    let result = updater::check().await;
    let mut cached = state.cache();
    cached.error = None;
    let dto = match result {
        Ok(checked) => {
            let dto = checked.dto.clone();
            cached.checked = (dto.status == UpdateStatus::Available).then_some(checked);
            dto
        }
        Err(code) => {
            cached.checked = None;
            UpdateCheckDto::error(code)
        }
    };
    drop(cached);
    crate::tray::update_available(app, dto.status == UpdateStatus::Available);
    dto
}

#[tauri::command]
pub async fn update_check(app: AppHandle) -> UpdateCheckDto {
    run_check(&app).await
}

#[tauri::command]
pub async fn update_download_and_install(
    app: AppHandle,
    state: State<'_, Updates>,
    expected_version: String,
) -> Result<(), UpdateError> {
    if !updater::can_auto_install_runtime() {
        tracing::warn!("auto-install rejected on unsupported or dev build");
        return Err(UpdateError::InstallFailed);
    }
    let _active = state.begin()?;
    let checked = state
        .cache()
        .checked
        .clone()
        .ok_or(UpdateError::InvalidMetadata)?;
    let dir = app.state::<AppState>().data_dir.join("updates");
    state.cache().error = None;
    let result = updater::install(&checked, &expected_version, dir, |progress| {
        state.cache().progress = Some(progress);
        if let Err(error) = app.emit_to("settings", "update_progress", progress) {
            tracing::warn!(%error, "could not report update progress");
        }
    })
    .await;
    if let Err(code) = result {
        let mut cached = state.cache();
        cached.progress = None;
        cached.error = Some(code);
        drop(cached);
        notify(&app);
        return Err(code);
    }
    crate::lifecycle::shutdown_and_exit(&app, 0).await;
    Ok(())
}

#[tauri::command]
pub async fn update_open_release_page(url: String) -> Result<(), UpdateError> {
    let tag = updater::release_tag(&url)?.to_owned();
    tokio::task::spawn_blocking(move || orava_platform::updater::open_release(&tag))
        .await
        .map_err(|error| {
            tracing::warn!(%error, "release page opener task failed");
            UpdateError::InstallFailed
        })?
        .map_err(|error| {
            tracing::warn!(kind = ?error.kind(), "could not open release page");
            UpdateError::InstallFailed
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn single_flight_releases_after_completion() {
        let updates = Updates::default();
        let guard = updates.begin().unwrap();
        assert!(matches!(updates.begin(), Err(UpdateError::Busy)));
        drop(guard);
        assert!(updates.begin().is_ok());
    }

    #[test]
    fn updater_ipc_is_restricted_to_settings_window() {
        for command in [
            "update_snapshot",
            "update_check",
            "update_download_and_install",
            "update_open_release_page",
        ] {
            assert!(allows_ipc("settings", command));
            for label in ["", "panel", "edge-dock", "Settings", "screenshot_editor"] {
                assert!(!allows_ipc(label, command), "{label}:{command}");
            }
        }
        assert!(allows_ipc("panel", "clips_page"));
    }
}
