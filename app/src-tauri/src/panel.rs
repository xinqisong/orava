//! 面板与设置窗口管理：定位到鼠标所在显示器工作区底部悬浮、失焦自动隐藏、按需创建设置窗口。

use std::sync::atomic::Ordering;

use tauri::{
    AppHandle, Emitter, LogicalPosition, LogicalSize, Manager, WebviewUrl, WebviewWindow,
    WebviewWindowBuilder,
};

use crate::state::{AppState, current_unix_ms};

const PANEL_MARGIN_X: f64 = 12.0;
const PANEL_MARGIN_BOTTOM: f64 = 12.0;
const PANEL_MAX_WIDTH: f64 = 2400.0;
const PANEL_STANDARD_HEIGHT: f64 = 356.0;
const PANEL_COMPACT_HEIGHT: f64 = 314.0;
const BLUR_GRACE_MS: u64 = 220;

/// 将面板定位到鼠标所在显示器工作区的底部（左右和底部留 12 px 间隙，超宽屏居中最大 2400 px）。
pub fn position_panel_at_cursor(window: &WebviewWindow) {
    let monitor = find_monitor_at_cursor(window)
        .or_else(|| window.current_monitor().ok().flatten())
        .or_else(|| window.primary_monitor().ok().flatten());

    let Some(monitor) = monitor else {
        return;
    };

    let scale = monitor.scale_factor();
    let work = monitor.work_area();
    let work_x = f64::from(work.position.x) / scale;
    let work_y = f64::from(work.position.y) / scale;
    let work_w = f64::from(work.size.width) / scale;
    let work_h = f64::from(work.size.height) / scale;

    let panel_h = if work_h < 800.0 {
        PANEL_COMPACT_HEIGHT
    } else {
        PANEL_STANDARD_HEIGHT
    };
    let panel_w = (work_w - PANEL_MARGIN_X * 2.0)
        .clamp(640.0, PANEL_MAX_WIDTH)
        .min(work_w);

    let x = work_x + (work_w - panel_w) / 2.0;
    let y = (work_y + work_h - panel_h - PANEL_MARGIN_BOTTOM).max(work_y);

    if let Err(err) = window.set_size(LogicalSize::new(panel_w, panel_h)) {
        tracing::warn!(error = %err, "failed to resize panel window");
    }
    if let Err(err) = window.set_position(LogicalPosition::new(x, y)) {
        tracing::warn!(error = %err, "failed to position panel window");
    }
}

fn find_monitor_at_cursor(window: &WebviewWindow) -> Option<tauri::Monitor> {
    let cursor = window.cursor_position().ok()?;
    let monitors = window.available_monitors().ok()?;
    monitors.into_iter().find(|m| {
        let pos = m.position();
        let size = m.size();
        let left = f64::from(pos.x);
        let top = f64::from(pos.y);
        let right = left + f64::from(size.width);
        let bottom = top + f64::from(size.height);
        cursor.x >= left && cursor.x < right && cursor.y >= top && cursor.y < bottom
    })
}

/// 记住当前前台窗口，将面板定位并呼出到屏幕底部。
pub fn show_panel(app: &AppHandle) {
    let state = app.state::<AppState>();
    state.paster.remember_target();

    let Some(window) = app.get_webview_window("panel") else {
        tracing::warn!("panel window not found");
        return;
    };

    position_panel_at_cursor(&window);
    state
        .last_panel_shown_ms
        .store(current_unix_ms(), Ordering::SeqCst);

    if let Err(err) = window.show() {
        tracing::warn!(error = %err, "failed to show panel window");
        return;
    }
    let _ = window.unminimize();
    if let Err(err) = window.set_focus() {
        tracing::warn!(error = %err, "failed to focus panel window");
    }
    let _ = app.emit("panel_shown", ());
}

/// 隐藏面板窗口。
pub fn hide_panel(app: &AppHandle) {
    if let Some(window) = app.get_webview_window("panel")
        && let Err(err) = window.hide()
    {
        tracing::warn!(error = %err, "failed to hide panel window");
    }
}

/// 若面板当前可见则隐藏，否则呼出。
pub fn toggle_panel(app: &AppHandle) {
    let visible = app
        .get_webview_window("panel")
        .and_then(|w| w.is_visible().ok())
        .unwrap_or(false);
    if visible {
        hide_panel(app);
    } else {
        show_panel(app);
    }
}

/// 面板失焦时调用：避开刚呼出时的短暂焦点切换抖动后自动隐藏。
pub fn handle_panel_blur(app: &AppHandle) {
    let state = app.state::<AppState>();
    let shown_at = state.last_panel_shown_ms.load(Ordering::SeqCst);
    if current_unix_ms().saturating_sub(shown_at) < BLUR_GRACE_MS {
        return;
    }
    hide_panel(app);
}

/// 按需打开（或聚焦）设置窗口；关闭即销毁，不常驻占用内存。
pub fn open_settings_window(app: &AppHandle) {
    if let Some(existing) = app.get_webview_window("settings") {
        let _ = existing.show();
        let _ = existing.unminimize();
        let _ = existing.set_focus();
        return;
    }

    match WebviewWindowBuilder::new(
        app,
        "settings",
        WebviewUrl::App("windows/settings/index.html".into()),
    )
    .title("Orava 设置")
    .inner_size(880.0, 600.0)
    .min_inner_size(720.0, 480.0)
    .resizable(true)
    .center()
    .build()
    {
        Ok(win) => {
            let _ = win.set_focus();
        }
        Err(err) => {
            tracing::warn!(error = %err, "failed to create settings window");
        }
    }
}
