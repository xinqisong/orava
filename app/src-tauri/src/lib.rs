//! Orava Tauri 应用组装层：注册插件、自定义协议、Command、托盘、全局热键与后台剪贴板捕获。

pub mod capture;
mod commands;
pub mod error;
mod hotkey;
mod logging;
mod panel;
mod paths;
mod protocol;
pub mod state;
mod tray;

use std::sync::{Arc, Mutex, RwLock, mpsc};

use anyhow::{Context, Result};
use orava_core::{CaptureContext, ClipboardSource, DeviceId, HlcClock};
use orava_store::Store;
use tauri::{Manager, WindowEvent};
use tauri_specta::{Builder, collect_commands};

use crate::state::{AppSettings, AppState, SETTINGS_KEY};

/// 判断当前进程是否为开发构建（`tauri dev` 或 debug 编译）。
pub fn is_dev_build() -> bool {
    tauri::is_dev() || cfg!(debug_assertions)
}

/// 构建带全部 IPC Command 的 `tauri-specta` 构造器，供运行时和类型导出复用。
fn specta_builder() -> Builder<tauri::Wry> {
    Builder::<tauri::Wry>::new().commands(collect_commands![
        commands::app::app_info,
        commands::clips::clips_page,
        commands::clips::clips_search,
        commands::clips::clips_get,
        commands::clips::clips_copy,
        commands::clips::clips_paste,
        commands::clips::clips_delete,
        commands::clips::clips_set_pinned,
        commands::clips::clips_clear_history,
        commands::panel::panel_hide,
        commands::panel::panel_show,
        commands::panel::settings_open,
        commands::settings::settings_get,
        commands::settings::settings_set,
        commands::settings::storage_stats,
    ])
}

/// 启动 Orava 桌面应用。
pub fn run() -> Result<()> {
    let specta = specta_builder();
    let is_dev = is_dev_build();

    tauri::Builder::default()
        .plugin(tauri_plugin_single_instance::init(|app, _args, _cwd| {
            panel::show_panel(app);
        }))
        .plugin(tauri_plugin_global_shortcut::Builder::new().build())
        .register_uri_scheme_protocol("orava", protocol::handle_request)
        .invoke_handler(specta.invoke_handler())
        .setup(move |app| {
            specta
                .mount_events(app)
                .context("failed to mount tauri-specta events")?;

            let data_dir = paths::ensure_data_dir(app.handle(), is_dev)?;
            let logs_dir = paths::logs_dir(&data_dir);
            let log_guard = logging::init(&logs_dir, is_dev)?;
            app.manage(log_guard);

            let store = Store::open(&data_dir).context("failed to open Orava SQLite store")?;

            let (initial_hlc, loaded_settings) = tauri::async_runtime::block_on(async {
                let hlc = store.latest_hlc().await.unwrap_or_default();
                let settings = store
                    .get_setting(SETTINGS_KEY)
                    .await
                    .ok()
                    .flatten()
                    .and_then(|raw| serde_json::from_str::<AppSettings>(&raw).ok())
                    .unwrap_or_default();
                (hlc, settings)
            });

            let capture_ctx = Arc::new(Mutex::new(
                CaptureContext::new(DeviceId::LOCAL_PLACEHOLDER)
                    .with_policy(loaded_settings.to_capture_policy())
                    .with_clock(HlcClock::new(initial_hlc)),
            ));
            let settings_lock = Arc::new(RwLock::new(loaded_settings.clone()));

            let sys_clipboard =
                orava_platform::clipboard().context("failed to initialize system clipboard")?;
            let (raw_tx, raw_rx) = mpsc::channel();
            let watch_handle = match sys_clipboard.watch(raw_tx) {
                Ok(handle) => Some(handle),
                Err(err) => {
                    tracing::warn!(error = %err, "failed to start system clipboard watcher");
                    None
                }
            };

            let clipboard_sink = Arc::new(sys_clipboard);
            let paster = Arc::new(orava_platform::paster());

            let app_state = AppState::new(
                store.clone(),
                clipboard_sink,
                paster,
                Arc::clone(&capture_ctx),
                Arc::clone(&settings_lock),
                data_dir.clone(),
                watch_handle,
            );
            app.manage(app_state);

            capture::spawn_capture_loop(
                app.handle().clone(),
                store,
                capture_ctx,
                settings_lock,
                raw_rx,
            );

            if let Err(err) = tray::init_tray(app.handle()) {
                tracing::warn!(error = %err, "failed to initialize system tray");
            }

            if let Err(err) =
                hotkey::register_toggle_shortcut(app.handle(), &loaded_settings.shortcut)
            {
                tracing::warn!(error = %err, "failed to register initial global shortcut");
            }

            // 绑定失焦自动隐藏，并在启动时将面板定位到底部悬浮显示以便立即预览与使用
            if let Some(panel_win) = app.get_webview_window("panel") {
                let app_handle = app.handle().clone();
                panel_win.on_window_event(move |event| {
                    if let WindowEvent::Focused(false) = event {
                        panel::handle_panel_blur(&app_handle);
                    }
                });
                panel::position_panel_at_cursor(&panel_win);
            }

            tracing::info!(
                app_name = app
                    .config()
                    .product_name
                    .as_deref()
                    .unwrap_or(env!("CARGO_PKG_NAME")),
                version = env!("CARGO_PKG_VERSION"),
                is_dev,
                data_dir = %data_dir.display(),
                shortcut = %loaded_settings.shortcut,
                "Orava initialized"
            );

            Ok(())
        })
        .run(tauri::generate_context!())
        .context("error while running Orava Tauri application")
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use specta_typescript::Typescript;

    use super::*;

    /// 供 `pnpm gen:ipc` 调用，导出最新的前端 IPC 绑定文件 `app/src/lib/ipc.ts`。
    #[test]
    #[ignore = "invoked explicitly by `pnpm gen:ipc` to regenerate app/src/lib/ipc.ts"]
    fn export_ipc_bindings() {
        let out_path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../src/lib/ipc.ts");
        specta_builder()
            .export(Typescript::default(), &out_path)
            .expect("failed to export TypeScript IPC bindings");
    }

    #[test]
    fn specta_builder_initializes() {
        let _builder = specta_builder();
    }
}
