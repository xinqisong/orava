//! 面板与设置窗口管理：定位到鼠标所在显示器工作区底部悬浮、失焦自动隐藏、按需创建设置窗口。

use std::sync::atomic::{AtomicU32, Ordering};

use tauri::{
    AppHandle, Emitter, Manager, PhysicalPosition, PhysicalSize, WebviewUrl, WebviewWindow,
    WebviewWindowBuilder,
};

use crate::state::{AppState, current_unix_ms};

const PANEL_MARGIN_X: f64 = 12.0;
const PANEL_MARGIN_BOTTOM: f64 = 12.0;
// 冷启动只留最小工具栏，首屏数据返回后由前端按卡片及间距上报目标宽度。
const PANEL_INITIAL_WIDTH: u32 = 356;
const PANEL_STANDARD_HEIGHT: f64 = 356.0;
const PANEL_COMPACT_HEIGHT: f64 = 314.0;
const BLUR_GRACE_MS: u64 = 220;

pub struct PanelWidth(AtomicU32);

impl Default for PanelWidth {
    fn default() -> Self {
        Self(AtomicU32::new(PANEL_INITIAL_WIDTH))
    }
}

// 在物理像素下以工作区为锚点；不同 DPI 的副屏原点可以为负，不能用旧窗口的比例换算。
fn panel_bounds(
    origin: PhysicalPosition<i32>,
    area: PhysicalSize<u32>,
    scale: f64,
    preferred: u32,
) -> (PhysicalPosition<i32>, PhysicalSize<u32>) {
    let margin_x = (PANEL_MARGIN_X * scale).round() as u32;
    let margin_y = (PANEL_MARGIN_BOTTOM * scale).round() as u32;
    let available = area.width.saturating_sub(margin_x * 2).max(1);
    let width = ((f64::from(preferred) * scale).round() as u32).clamp(1, available);
    let logical_height = if f64::from(area.height) / scale < 800.0 {
        PANEL_COMPACT_HEIGHT
    } else {
        PANEL_STANDARD_HEIGHT
    };
    let height = ((logical_height * scale).round() as u32)
        .min(area.height.saturating_sub(margin_y))
        .max(1);
    let x = origin.x + (area.width.saturating_sub(width) / 2) as i32;
    let y = origin.y + area.height.saturating_sub(height + margin_y) as i32;
    (
        PhysicalPosition::new(x, y),
        PhysicalSize::new(width, height),
    )
}

fn place_panel(window: &WebviewWindow, monitor: tauri::Monitor) {
    let work = monitor.work_area();
    let preferred = window.state::<PanelWidth>().0.load(Ordering::Relaxed);
    let (position, size) =
        panel_bounds(work.position, work.size, monitor.scale_factor(), preferred);
    if window.inner_size().ok() != Some(size)
        && let Err(err) = window.set_size(size)
    {
        tracing::warn!(error = %err, "failed to resize panel window");
    }
    if window.outer_position().ok() != Some(position)
        && let Err(err) = window.set_position(position)
    {
        tracing::warn!(error = %err, "failed to position panel window");
    }
}

/// 每次呼出时使用鼠标所在显示器的工作区，保留上次筛选后的目标宽度。
pub fn position_panel_at_cursor(window: &WebviewWindow) {
    if let Some(monitor) = find_monitor_at_cursor(window)
        .or_else(|| window.current_monitor().ok().flatten())
        .or_else(|| window.primary_monitor().ok().flatten())
    {
        place_panel(window, monitor);
    }
}

/// 记录变化只调整本屏宽度，鼠标移到副屏时不能把已打开的面板带走。
pub fn fit_panel(window: WebviewWindow, width: u32) -> tauri::Result<()> {
    window
        .state::<PanelWidth>()
        .0
        .store(width, Ordering::Relaxed);
    let panel = window.clone();
    window.run_on_main_thread(move || {
        if panel.is_visible().unwrap_or(false)
            && let Ok(Some(monitor)) = panel.current_monitor()
        {
            place_panel(&panel, monitor);
        }
    })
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

    let builder = WebviewWindowBuilder::new(
        app,
        "settings",
        WebviewUrl::App("windows/settings/index.html".into()),
    )
    .title("Orava 设置")
    .inner_size(880.0, 600.0)
    .min_inner_size(720.0, 480.0)
    .resizable(true)
    .center();

    // 只有新版 Windows 宿主启用一体标题栏，旧版 Dev 热更新时不会叠加两排窗口按钮。
    // 关闭额外的系统阴影描边；四边和四角缩放由 Tauri/Wry 的原生命中区域接管。
    #[cfg(target_os = "windows")]
    let builder = builder
        .decorations(false)
        .shadow(false)
        .transparent(true)
        .initialization_script(
            "Object.defineProperty(window, '__ORAVA_SETTINGS_FRAME__', { value: true });",
        );

    match builder.build() {
        Ok(win) => {
            let _ = win.set_focus();
        }
        Err(err) => {
            tracing::warn!(error = %err, "failed to create settings window");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn panel_grows_symmetrically_then_caps_at_work_area() {
        let origin = PhysicalPosition::new(-2560, 60);
        let area = PhysicalSize::new(2560, 1380);
        let mut previous = 0;
        for preferred in [356, 485, 706, 927, 1148, 1369, 1590, 1811, 10_000] {
            let (pos, size) = panel_bounds(origin, area, 1.5, preferred);
            let left = pos.x - origin.x;
            let right = area.width as i32 - size.width as i32 - left;
            assert!((left - right).abs() <= 1);
            assert!(left >= 18 && right >= 18);
            assert_eq!(pos.y + size.height as i32, 1422);
            assert!(size.width >= previous);
            previous = size.width;
        }
        assert_eq!(previous, 2524);
    }

    #[test]
    fn compact_panel_obeys_small_displays_and_taskbar_insets() {
        let (pos, size) = panel_bounds(
            PhysicalPosition::new(75, 40),
            PhysicalSize::new(900, 850),
            1.25,
            928,
        );
        assert_eq!(size, PhysicalSize::new(870, 393));
        assert_eq!(pos, PhysicalPosition::new(90, 482));
        let (pos, size) = panel_bounds(
            PhysicalPosition::new(0, 0),
            PhysicalSize::new(320, 240),
            1.0,
            356,
        );
        assert_eq!(size, PhysicalSize::new(296, 228));
        assert_eq!(pos, PhysicalPosition::new(12, 0));
    }
}
