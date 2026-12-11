//! 应用元信息相关的 IPC Command。

use serde::Serialize;
use specta::Type;
use tauri::AppHandle;

use crate::error::IpcError;

/// 返回给前端的应用基础信息。
#[derive(Debug, Clone, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct AppInfo {
    pub name: String,
    pub version: String,
    pub is_dev: bool,
}

/// 返回当前应用名称、版本号以及是否为开发构建。
// tauri-specta 2.0.0-rc.30 直接从 Tauri 2.13+ 的 #[tauri::command] 元数据提取签名，无需再加 #[specta::specta]
#[tauri::command]
pub async fn app_info(app: AppHandle) -> Result<AppInfo, IpcError> {
    let pkg = app.package_info();
    let name = app
        .config()
        .product_name
        .clone()
        .unwrap_or_else(|| pkg.name.clone());

    Ok(AppInfo {
        name,
        version: pkg.version.to_string(),
        is_dev: crate::is_dev_build(),
    })
}
