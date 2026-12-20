//! 系统托盘菜单：打开 Orava、暂停/恢复记录、设置、退出。

mod brand;

const TRAY_ID: &str = "orava-tray";

use anyhow::Result;
use tauri::menu::{Menu, MenuItem, PredefinedMenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Manager};

use crate::panel;
use crate::state::{AppSettings, AppState};

const MENU_OPEN: &str = "tray_open";
const MENU_DOCK: &str = "tray_dock";
const MENU_TOGGLE_PAUSE: &str = "tray_toggle_pause";
const MENU_SETTINGS: &str = "tray_settings";
const MENU_SCREENSHOT: &str = "tray_screenshot";
const MENU_UPDATE: &str = "tray_update";
const MENU_QUIT: &str = "tray_quit";

struct TrayLabels {
    dock: Option<tauri::menu::CheckMenuItem<tauri::Wry>>,
    open: MenuItem<tauri::Wry>,
    update: MenuItem<tauri::Wry>,
    pause: MenuItem<tauri::Wry>,
}

const CHECK: &str = "检查更新… / Check for Updates…";

pub(crate) fn update_available(app: &AppHandle, available: bool) {
    if let Some(labels) = app.try_state::<TrayLabels>()
        && let Err(error) = labels.update.set_text(if available {
            "发现新版本… / Update Available…"
        } else {
            CHECK
        })
    {
        tracing::warn!(%error,"could not refresh update label");
    }
}

fn open_label(app: &AppHandle, shortcut: &str) -> String {
    if app
        .state::<AppState>()
        .shortcut_error
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .is_some()
    {
        "打开 Orava".to_owned()
    } else {
        format!("打开 Orava ({shortcut})")
    }
}

pub(crate) fn refresh_labels(app: &AppHandle, next: &AppSettings) {
    let Some(labels) = app.try_state::<TrayLabels>() else {
        return;
    };
    if let Some(item) = &labels.dock
        && let Err(error) = item.set_checked(crate::edge_dock::checked(app, next))
    {
        tracing::warn!(%error,"dock tray state unavailable");
    }
    if let Err(error) = labels.open.set_text(open_label(app, &next.shortcut)) {
        tracing::warn!(%error, "could not refresh tray shortcut");
    }
    if let Err(error) = labels.pause.set_text(if next.paused {
        "恢复记录"
    } else {
        "暂停记录"
    }) {
        tracing::warn!(%error, "could not refresh tray pause state");
    }
}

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

    let open_label = open_label(app, &shortcut);
    let pause_label = if paused {
        "恢复记录"
    } else {
        "暂停记录"
    };

    let open_item = MenuItem::with_id(app, MENU_OPEN, open_label, true, None::<&str>)?;
    let pause_item = MenuItem::with_id(app, MENU_TOGGLE_PAUSE, pause_label, true, None::<&str>)?;
    let sep1 = PredefinedMenuItem::separator(app)?;
    let settings_item = MenuItem::with_id(app, MENU_SETTINGS, "设置…", true, None::<&str>)?;
    let update_item = MenuItem::with_id(app, MENU_UPDATE, CHECK, true, None::<&str>)?;
    let sep2 = PredefinedMenuItem::separator(app)?;
    let quit_item = MenuItem::with_id(app, MENU_QUIT, "退出 Orava", true, None::<&str>)?;

    let screenshot_item = MenuItem::with_id(
        app,
        MENU_SCREENSHOT,
        "截图 / Screenshot",
        true,
        None::<&str>,
    )?;
    let menu = Menu::with_items(
        app,
        &[
            &open_item,
            &pause_item,
            &sep1,
            &settings_item,
            &update_item,
            &sep2,
            &quit_item,
        ],
    )?;

    if cfg!(windows) {
        menu.insert(&screenshot_item, 1)?;
    }

    let dock = if orava_platform::dock::supported() {
        let checked = state
            .settings
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .edge_dock_enabled;
        let item = tauri::menu::CheckMenuItem::with_id(
            app,
            MENU_DOCK,
            "显示桌面悬浮条 / Show Desktop Edge Dock",
            true,
            checked,
            None::<&str>,
        )?;
        menu.insert(&item, 2)?;
        Some(item)
    } else {
        None
    };
    app.manage(TrayLabels {
        dock,
        open: open_item,
        pause: pause_item,
        update: update_item,
    });
    let builder = TrayIconBuilder::with_id(TRAY_ID)
        .menu(&menu)
        .tooltip("Orava")
        .show_menu_on_left_click(false)
        .on_menu_event(move |app_handle, event| match event.id().as_ref() {
            MENU_DOCK => crate::edge_dock::toggle(app_handle.clone()),
            MENU_OPEN => panel::show_panel(app_handle),
            MENU_TOGGLE_PAUSE => {
                toggle_pause_from_tray(app_handle);
            }
            MENU_UPDATE => crate::commands::updater::from_tray(app_handle),
            MENU_SETTINGS => panel::open_settings_window(app_handle),
            MENU_SCREENSHOT if cfg!(windows) => crate::screenshot::launch_from_tray(app_handle),
            MENU_QUIT => crate::lifecycle::request_exit(app_handle, 0),
            _ => {}
        })
        .on_tray_icon_event(|tray, event| {
            if matches!(&event, TrayIconEvent::Enter { .. }) {
                crate::screenshot::remember_before_tray(tray.app_handle());
            }
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } = event
            {
                panel::toggle_panel(tray.app_handle());
            }
        });

    brand::install(app, builder)
}

fn toggle_pause_from_tray(app: &AppHandle) {
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        let state = app.state::<AppState>();
        if let Err(error) = crate::commands::settings::update(&app, &state, |prev| AppSettings {
            paused: !prev.paused,
            ..prev.clone()
        })
        .await
        {
            tracing::warn!(%error, "failed to persist paused state from tray");
        }
    });
}
