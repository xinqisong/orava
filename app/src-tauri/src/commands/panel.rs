//! 面板与设置窗口控制相关的 IPC Command。

use tauri::AppHandle;

use crate::error::IpcError;
use crate::panel;

/// 隐藏主面板窗口。
#[tauri::command]
pub async fn panel_hide(app: AppHandle) -> Result<(), IpcError> {
    panel::hide_panel(&app);
    Ok(())
}

/// 将主面板定位到鼠标所在屏幕底部并显示。
#[tauri::command]
pub async fn panel_show(app: AppHandle) -> Result<(), IpcError> {
    panel::show_panel(&app);
    Ok(())
}

/// 按需打开或聚焦设置窗口。
#[tauri::command]
pub async fn settings_open(app: AppHandle) -> Result<(), IpcError> {
    panel::open_settings_window(&app);
    Ok(())
}
