//! 应用元信息相关的 IPC Command。

use serde::Serialize;
use specta::Type;
use tauri::{AppHandle, State};

use crate::error::IpcError;
use crate::state::AppState;

/// 返回给前端的应用基础信息。
#[derive(Debug, Clone, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct AppInfo {
    pub name: String,
    pub version: String,
    pub is_dev: bool,
    pub data_dir: String,
    pub shortcut_error: Option<String>,
    pub screenshot_shortcut_error: Option<String>,
    pub edge_dock_supported: bool,
    pub screenshot_supported: bool,
    pub tray_color_supported: bool,
    pub tray_contrast_supported: bool,
    pub about_support_available: bool,
}

/// 返回当前应用名称、版本号、开发态标识、数据目录与热键冲突状态。
#[tauri::command]
pub async fn app_info(app: AppHandle, state: State<'_, AppState>) -> Result<AppInfo, IpcError> {
    let pkg = app.package_info();
    let name = app
        .config()
        .product_name
        .clone()
        .unwrap_or_else(|| pkg.name.clone());
    let shortcut_error = state
        .shortcut_error
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();

    Ok(AppInfo {
        name,
        version: pkg.version.to_string(),
        is_dev: crate::is_dev_build(),
        data_dir: state.data_dir.display().to_string(),
        shortcut_error,
        screenshot_shortcut_error: state
            .screenshot_shortcut_error
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone(),
        edge_dock_supported: orava_platform::dock::supported(),
        screenshot_supported: cfg!(windows),
        tray_color_supported: crate::tray::color_supported(&app),
        tray_contrast_supported: crate::tray::color_supported(&app),
        about_support_available: true,
    })
}
