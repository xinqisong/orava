//! 面板与设置窗口控制相关的 IPC Command。

use tauri::{AppHandle, WebviewWindow};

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

/// 按当前可见卡片的布局宽度调整主面板，不移动其他窗口。
#[tauri::command]
pub async fn panel_fit(
    window: WebviewWindow,
    width: u32,
    animate: Option<bool>,
) -> Result<(), IpcError> {
    if window.label() != "panel" || !(320..=65_535).contains(&width) {
        return Err(IpcError::InvalidArgument(
            "invalid panel geometry".to_owned(),
        ));
    }
    panel::fit_panel(window, width, animate.unwrap_or(false))
        .map_err(|err| IpcError::Platform(err.to_string()))
}

/// 按需打开或聚焦设置窗口。
#[tauri::command]
pub async fn settings_open(app: AppHandle) -> Result<(), IpcError> {
    panel::open_settings_window(&app);
    Ok(())
}
