//! 登录自启只读写当前用户的系统设置，不进入 AppSettings。

use orava_platform::autostart::{self, AutostartState};
use serde::Serialize;
use specta::Type;

use crate::{error::IpcError, is_dev_build};

#[derive(Debug, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct AutostartStatusDto {
    supported: bool,
    enabled: bool,
    blocked_by_system: bool,
    dev_build: bool,
}

impl From<AutostartState> for AutostartStatusDto {
    fn from(state: AutostartState) -> Self {
        Self {
            supported: state.supported,
            enabled: state.enabled,
            blocked_by_system: state.blocked_by_system,
            dev_build: false,
        }
    }
}

pub fn allows_ipc(label: &str, command: &str) -> bool {
    !command.starts_with("autostart_") || label == "settings"
}

fn platform_error(error: std::io::Error) -> IpcError {
    IpcError::Platform(error.to_string())
}

fn task_error(error: tokio::task::JoinError) -> IpcError {
    IpcError::Internal(error.to_string())
}

#[tauri::command]
pub async fn autostart_status() -> Result<AutostartStatusDto, IpcError> {
    if is_dev_build() {
        return Ok(AutostartStatusDto {
            dev_build: true,
            ..AutostartState::default().into()
        });
    }
    tokio::task::spawn_blocking(autostart::status)
        .await
        .map_err(task_error)?
        .map(Into::into)
        .map_err(platform_error)
}

#[tauri::command]
pub async fn autostart_set_enabled(enabled: bool) -> Result<AutostartStatusDto, IpcError> {
    if is_dev_build() {
        return Err(IpcError::Platform(
            "Autostart is unavailable in development builds".into(),
        ));
    }
    tokio::task::spawn_blocking(move || {
        let exe = std::env::current_exe()?;
        autostart::set_enabled(&exe, enabled)?;
        autostart::status()
    })
    .await
    .map_err(task_error)?
    .map(Into::into)
    .map_err(platform_error)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(debug_assertions)]
    #[tokio::test]
    async fn development_build_never_accesses_system_registration() {
        assert!(is_dev_build());
        let dto = autostart_status().await.unwrap();
        assert!(dto.dev_build && !dto.supported && !dto.enabled && !dto.blocked_by_system);
        assert!(matches!(
            autostart_set_enabled(true).await,
            Err(IpcError::Platform(_))
        ));
    }

    #[test]
    fn only_settings_can_access_status_and_toggle() {
        for command in ["autostart_status", "autostart_set_enabled"] {
            assert!(allows_ipc("settings", command));
            assert!(!allows_ipc("panel", command));
        }
    }

    #[test]
    fn maps_blocked_status_without_exposing_command() {
        let dto = AutostartStatusDto::from(AutostartState {
            supported: true,
            enabled: false,
            blocked_by_system: true,
            registered_command: Some("private".into()),
        });
        assert_eq!(
            serde_json::to_value(dto).unwrap(),
            serde_json::json!({
                "supported": true, "enabled": false, "blockedBySystem": true, "devBuild": false
            })
        );
    }
}
