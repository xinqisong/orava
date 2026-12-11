//! 全局呼出快捷键注册与冲突提示（基于 `tauri-plugin-global-shortcut`）。

use std::str::FromStr;

use tauri::{AppHandle, Manager};
use tauri_plugin_global_shortcut::{GlobalShortcutExt, Shortcut, ShortcutState};

use crate::panel;
use crate::state::AppState;

/// 重新注册呼出面板的全局热键；注册失败时写入 `AppState.shortcut_error` 供界面引导修改，不静默失败。
pub fn register_toggle_shortcut(app: &AppHandle, shortcut_str: &str) -> Result<(), String> {
    let shortcut = Shortcut::from_str(shortcut_str.trim())
        .map_err(|e| format!("invalid shortcut '{shortcut_str}': {e}"))?;

    let manager = app.global_shortcut();
    if let Err(err) = manager.unregister_all() {
        tracing::warn!(error = %err, "failed to unregister previous shortcuts");
    }

    let result = manager
        .on_shortcut(shortcut, |app_handle, _shortcut, event| {
            if event.state == ShortcutState::Pressed {
                panel::toggle_panel(app_handle);
            }
        })
        .map_err(|e| format!("failed to register global shortcut '{shortcut_str}': {e}"));

    let state = app.state::<AppState>();
    let mut err_slot = state
        .shortcut_error
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner);

    match &result {
        Ok(()) => {
            *err_slot = None;
            tracing::info!(shortcut = shortcut_str, "registered global toggle shortcut");
        }
        Err(msg) => {
            *err_slot = Some(msg.clone());
            tracing::warn!(shortcut = shortcut_str, error = %msg, "global shortcut conflict");
        }
    }

    result
}
