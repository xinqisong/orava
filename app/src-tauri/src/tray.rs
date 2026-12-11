//! 系统托盘菜单：打开 Orava、暂停/恢复记录、设置、退出。

use anyhow::{Context, Result};
use tauri::menu::{Menu, MenuItem, PredefinedMenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Emitter, Manager};

use crate::panel;
use crate::state::{AppState, SETTINGS_KEY};

const MENU_OPEN: &str = "tray_open";
const MENU_TOGGLE_PAUSE: &str = "tray_toggle_pause";
const MENU_SETTINGS: &str = "tray_settings";
const MENU_QUIT: &str = "tray_quit";

/// 初始化系统托盘图标与菜单。
pub fn init_tray(app: &AppHandle) -> Result<()> {
    let state = app.state::<AppState>();
    let (shortcut, paused) = {
        let s = state
            .settings
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        (s.shortcut.clone(), s.paused)
    };

    let open_label = format!("打开 Orava ({shortcut})");
    let pause_label = if paused {
        "恢复记录"
    } else {
        "暂停记录"
    };

    let open_item = MenuItem::with_id(app, MENU_OPEN, open_label, true, None::<&str>)?;
    let pause_item = MenuItem::with_id(app, MENU_TOGGLE_PAUSE, pause_label, true, None::<&str>)?;
    let sep1 = PredefinedMenuItem::separator(app)?;
    let settings_item = MenuItem::with_id(app, MENU_SETTINGS, "设置…", true, None::<&str>)?;
    let sep2 = PredefinedMenuItem::separator(app)?;
    let quit_item = MenuItem::with_id(app, MENU_QUIT, "退出 Orava", true, None::<&str>)?;

    let menu = Menu::with_items(
        app,
        &[
            &open_item,
            &pause_item,
            &sep1,
            &settings_item,
            &sep2,
            &quit_item,
        ],
    )?;

    let pause_item_clone = pause_item.clone();
    let mut builder = TrayIconBuilder::with_id("orava-tray")
        .menu(&menu)
        .tooltip("Orava")
        .show_menu_on_left_click(false)
        .on_menu_event(move |app_handle, event| match event.id().as_ref() {
            MENU_OPEN => panel::show_panel(app_handle),
            MENU_TOGGLE_PAUSE => {
                toggle_pause_from_tray(app_handle, &pause_item_clone);
            }
            MENU_SETTINGS => panel::open_settings_window(app_handle),
            MENU_QUIT => app_handle.exit(0),
            _ => {}
        })
        .on_tray_icon_event(|tray, event| {
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } = event
            {
                panel::toggle_panel(tray.app_handle());
            }
        });

    if let Some(icon) = app.default_window_icon().cloned() {
        builder = builder.icon(icon);
    }

    builder.build(app).context("failed to build system tray")?;
    Ok(())
}

fn toggle_pause_from_tray(app: &AppHandle, pause_item: &MenuItem<tauri::Wry>) {
    let state = app.state::<AppState>();
    let updated = {
        let mut guard = state
            .settings
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.paused = !guard.paused;
        guard.clone()
    };

    let label = if updated.paused {
        "恢复记录"
    } else {
        "暂停记录"
    };
    let _ = pause_item.set_text(label);
    let _ = app.emit("settings_changed", &updated);

    let store = state.store.clone();
    tauri::async_runtime::spawn(async move {
        if let Ok(json) = serde_json::to_string(&updated)
            && let Err(err) = store.set_setting(SETTINGS_KEY, json).await
        {
            tracing::warn!(error = %err, "failed to persist paused state from tray");
        }
    });
}
