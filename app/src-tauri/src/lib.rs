//! Orava Tauri 应用组装层：注册插件、自定义协议、Command、托盘、全局热键、后台捕获与 P2P 同步。

mod backup_crypto;
mod backup_format;
pub mod capture;
mod commands;
mod edge_dock;
pub mod error;
mod hotkey;
mod image_preview;
pub mod lifecycle;
mod logging;
pub mod mailbox_runtime;
mod panel;
mod paths;
mod protocol;
mod screenshot;
mod secrets;
pub mod state;
pub mod sync_runtime;
mod tray;
mod updater;

use std::sync::{Arc, Mutex, RwLock, mpsc};

use anyhow::{Context, Result};
use orava_core::{CaptureContext, ClipboardSource, HlcClock};
use orava_store::Store;
use tauri::{Manager, WindowEvent};
use tauri_specta::{Builder, collect_commands};

use crate::mailbox_runtime::MailboxRuntime;
use crate::state::{AppSettings, AppState, SETTINGS_KEY};
use crate::sync_runtime::SyncRuntime;

// 只有 Windows 私有预览工作流显式编译此能力，普通发行版不接受运行时开启。
const PACKAGED_GLASS_TUNING: bool = cfg!(all(windows, feature = "dev-preview-glass-tuning"));

/// 判断当前进程是否为开发构建（`tauri dev`、debug 编译或隔离预览版）。
pub fn is_dev_build() -> bool {
    tauri::is_dev() || cfg!(debug_assertions) || PACKAGED_GLASS_TUNING
}

/// 构建带全部 IPC Command 的 `tauri-specta` 构造器，供运行时和类型导出复用。
fn specta_builder() -> Builder<tauri::Wry> {
    Builder::<tauri::Wry>::new().commands(collect_commands![
        edge_dock::edge_dock_expand,
        edge_dock::edge_dock_action,
        edge_dock::edge_dock_paste,
        edge_dock::edge_dock_drag_start,
        commands::app::app_info,
        commands::autostart::autostart_status,
        commands::autostart::autostart_set_enabled,
        commands::updater::update_snapshot,
        commands::updater::update_check,
        commands::updater::update_download_and_install,
        commands::updater::update_open_release_page,
        commands::support::support_diagnostics,
        commands::support::support_open_issue,
        screenshot::screenshot_start,
        screenshot::screenshot_session,
        screenshot::screenshot_ready,
        screenshot::screenshot_cancel,
        screenshot::screenshot_finish,
        screenshot::screenshot_pin_session,
        screenshot::screenshot_pin_ready,
        screenshot::screenshot_pin_close,
        screenshot::screenshot_pin_transform,
        commands::clips::clips_page,
        commands::clips::clips_search,
        commands::clips::clips_get,
        commands::clips::clips_set_sensitive,
        commands::clips::clips_reveal_sensitive,
        commands::clips::clips_reveal_sensitive_image,
        commands::clips::clips_cancel_sensitive_image,
        commands::clips::clips_copy,
        commands::clips::clips_paste,
        commands::clips::clips_delete,
        commands::clips::clips_set_pinned,
        commands::clips::clips_clear_history,
        commands::panel::panel_hide,
        commands::panel::panel_show,
        commands::panel::panel_fit,
        commands::panel::settings_open,
        commands::backup::backup_export,
        commands::backup::backup_choose_restore,
        commands::backup::backup_preview,
        commands::backup::backup_restore,
        commands::backup::backup_cancel,
        commands::settings::settings_get,
        commands::settings::settings_patch,
        commands::settings::storage_stats,
        commands::sync::sync_status,
        commands::sync::sync_probe_device,
        commands::sync::sync_create_invite,
        commands::sync::sync_pair_with_token,
        commands::sync::sync_set_device_mode,
        commands::sync::sync_remove_device,
        commands::sync::sync_now,
        commands::sync::sync_set_device_manual_addrs,
        commands::sync::sync_reconnect_device,
        commands::sync::sync_test_relay,
        commands::mailbox::mailbox_test_connection,
        commands::mailbox::mailbox_save_config,
        commands::mailbox::mailbox_sync_now,
        commands::mailbox::mailbox_status,
    ])
}

/// 启动 Orava 桌面应用。
pub fn run() -> Result<()> {
    let specta = specta_builder();
    let is_dev = is_dev_build();
    let app_ipc = specta.invoke_handler();

    let mut builder = tauri::Builder::default().append_invoke_initialization_script(
        ";Object.defineProperty(window, '__ORAVA_COMPACT_PREVIEWS__', { value: true });",
    );
    // 仅当前进程启用，不改写已保存的外观偏好。
    if PACKAGED_GLASS_TUNING {
        builder = builder.append_invoke_initialization_script(
            ";Object.defineProperty(window, '__ORAVA_DEV_GLASS_TUNING__', { value: true });",
        );
    }
    builder
        .manage(commands::updater::Updates::default())
        .manage(panel::PanelWidth::default())
        .manage(screenshot::ScreenshotState::default())
        .manage(commands::backup::BackupBroker::default())
        .on_window_event(|window, event| {
            if matches!(event, tauri::WindowEvent::Destroyed)
                && window.label().starts_with("screenshot_")
            {
                window
                    .state::<screenshot::ScreenshotState>()
                    .on_destroy(window.label());
            }
            if window.label() == "settings" && matches!(event, tauri::WindowEvent::Destroyed) {
                window.state::<commands::backup::BackupBroker>().clear();
            }
        })
        .plugin(tauri_plugin_single_instance::init(|app, args, _cwd| {
            if !args
                .iter()
                .any(|arg| arg == orava_platform::autostart::AUTOSTART_ARG)
            {
                panel::show_panel(app);
            }
        }))
        .plugin(tauri_plugin_global_shortcut::Builder::new().build())
        .register_asynchronous_uri_scheme_protocol("orava", protocol::handle_request)
        .invoke_handler(move |invoke| {
            let label = invoke.message.webview();
            if !commands::updater::allows_ipc(label.label(), invoke.message.command())
                || !commands::autostart::allows_ipc(label.label(), invoke.message.command())
                || !edge_dock::allows(label.label(), invoke.message.command())
                || !screenshot::allows_app_ipc(label.label(), invoke.message.command())
            {
                invoke.resolver.reject("not permitted");
                return true;
            }
            app_ipc(invoke)
        })
        .setup(move |app| {
            specta
                .mount_events(app)
                .context("failed to mount tauri-specta events")?;

            let data_dir = paths::ensure_data_dir(app.handle(), is_dev)?;
            let logs_dir = paths::logs_dir(&data_dir);
            let log_guard = logging::init(&logs_dir, is_dev)?;
            app.manage(log_guard);

            if !is_dev {
                tauri::async_runtime::spawn_blocking(|| {
                    if let Err(error) = std::env::current_exe().and_then(|exe| {
                        orava_platform::autostart::sync_registered_path_if_enabled(&exe)
                    }) {
                        tracing::warn!(%error, "could not refresh autostart path");
                    }
                });
            }

            let store = Store::open(&data_dir).context("failed to open Orava SQLite store")?;

            let (initial_hlc, loaded_settings) = tauri::async_runtime::block_on(async {
                let hlc = store
                    .latest_hlc_within_drift(state::current_unix_ms())
                    .await
                    .unwrap_or_default();
                let settings = store
                    .get_setting(SETTINGS_KEY)
                    .await
                    .ok()
                    .flatten()
                    .and_then(|raw| AppSettings::from_disk(&raw))
                    .unwrap_or_default();
                (hlc, settings)
            });

            // 设备身份与组密钥均存放在系统钥匙串中，不落盘明文
            let identity = secrets::load_or_create_identity(is_dev);
            let group_key = secrets::load_or_create_group_key(is_dev);
            let local_device_id = identity.device_id();

            let shared_clock = Arc::new(Mutex::new(HlcClock::new(initial_hlc)));
            let capture_ctx = Arc::new(Mutex::new(
                CaptureContext::new(local_device_id)
                    .with_policy(loaded_settings.to_capture_policy())
                    .with_clock(Arc::clone(&shared_clock)),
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

            let clipboard_sink: Arc<dyn orava_core::ClipboardSink> = Arc::new(sys_clipboard);
            let paster = Arc::new(orava_platform::paster());
            let lifecycle = lifecycle::Lifecycle::new();

            let sync_runtime = SyncRuntime::start(
                app.handle().clone(),
                store.clone(),
                Arc::clone(&shared_clock),
                Arc::clone(&capture_ctx),
                Arc::clone(&clipboard_sink),
                identity,
                group_key,
                loaded_settings.to_sync_config(),
                Arc::clone(&settings_lock),
                is_dev,
                &lifecycle,
            );

            let mailbox_runtime = MailboxRuntime::start(
                app.handle().clone(),
                store.clone(),
                shared_clock,
                Arc::clone(&settings_lock),
                sync_runtime.clone(),
                is_dev,
                &lifecycle,
            );

            let sync_engine = sync_runtime.engine.clone();
            let mailbox_for_capture = mailbox_runtime.clone();
            let app_state = AppState::new(
                store.clone(),
                clipboard_sink,
                paster,
                Arc::clone(&capture_ctx),
                Arc::clone(&settings_lock),
                sync_runtime,
                mailbox_runtime,
                data_dir.clone(),
                watch_handle,
            );
            let watch_slot = app_state.watch_handle_slot();
            lifecycle.register_stop_hook("capture_watcher", move || {
                if let Some(handle) = watch_slot
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .take()
                {
                    handle.stop();
                }
            });
            app.manage(app_state);

            capture::spawn_capture_loop(
                app.handle().clone(),
                store,
                capture_ctx,
                settings_lock,
                sync_engine,
                mailbox_for_capture,
                raw_rx,
                &lifecycle,
            );
            app.manage(lifecycle);

            hotkey::install(
                app.handle(),
                &loaded_settings.shortcut,
                loaded_settings.screenshot_shortcut.as_deref(),
            );
            edge_dock::init(app.handle());
            if let Err(err) = tray::init_tray(app.handle()) {
                tracing::warn!(error = %err, "failed to initialize system tray");
            }

            if loaded_settings.auto_check_updates {
                commands::updater::schedule(app.handle().clone());
            }

            // 启动时先完成已保存布局的原生定位，再显示，不短暂暴露配置文件中的默认尺寸。
            if let Some(panel_win) = app.get_webview_window("panel") {
                let app_handle = app.handle().clone();
                panel_win.on_window_event(move |event| {
                    if let WindowEvent::Focused(false) = event {
                        panel::handle_panel_blur(&app_handle);
                    }
                });
                if !std::env::args_os().any(|arg| arg == orava_platform::autostart::AUTOSTART_ARG) {
                    panel::show_panel(app.handle());
                }
            }

            tracing::info!(
                app_name = app
                    .config()
                    .product_name
                    .as_deref()
                    .unwrap_or(env!("CARGO_PKG_NAME")),
                version = env!("CARGO_PKG_VERSION"),
                is_dev,
                "Orava initialized"
            );

            Ok(())
        })
        .build(tauri::generate_context!())
        .context("error while building Orava Tauri application")?
        .run(|app, event| match event {
            tauri::RunEvent::Resumed => {
                if let Some(state) = app.try_state::<AppState>() {
                    state.mailbox.network_restored();
                }
            }
            tauri::RunEvent::ExitRequested { api, code, .. } => {
                lifecycle::handle_exit_requested(app, &api, code);
            }
            tauri::RunEvent::Exit => {
                lifecycle::start_shutdown(app, None);
            }
            _ => {}
        });
    Ok(())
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
    fn packaged_glass_tuning_requires_the_explicit_windows_preview_feature() {
        assert_eq!(
            PACKAGED_GLASS_TUNING,
            cfg!(all(windows, feature = "dev-preview-glass-tuning"))
        );
        if PACKAGED_GLASS_TUNING {
            assert!(is_dev_build());
        }
    }

    #[test]
    fn specta_builder_initializes() {
        let _builder = specta_builder();
    }
}
