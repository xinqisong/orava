//! 面板与设置窗口管理：定位到唤起显示器工作区底部或中央、失焦自动隐藏、按需创建设置窗口。

#[cfg(target_os = "windows")]
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use tauri::{
    AppHandle, Emitter, Manager, PhysicalPosition, PhysicalSize, WebviewUrl, WebviewWindow,
    WebviewWindowBuilder, WindowEvent,
};

use crate::state::{AppState, PanelLayout, current_unix_ms};

const PANEL_MARGIN_X: f64 = 12.0;
const PANEL_MARGIN_BOTTOM: f64 = 12.0;
const LIST_WIDTH: f64 = 640.0;
const LIST_HEIGHT: f64 = 570.0;
const PANEL_STANDARD_HEIGHT: f64 = 356.0;
const PANEL_COMPACT_HEIGHT: f64 = 314.0;
const BLUR_GRACE_MS: u64 = 220;
const SETTINGS_CLOSE_DRAIN_TIMEOUT: Duration = Duration::from_secs(2);

#[cfg(target_os = "windows")]
#[derive(Clone, Copy)]
struct BeforeParking {
    position: PhysicalPosition<i32>,
    size: PhysicalSize<u32>,
}

#[derive(Default)]
pub struct PanelWidth {
    #[cfg(target_os = "windows")]
    before_parking: Mutex<Option<BeforeParking>>,
    settings_close: crate::lifecycle::DeferredAction,
    settings_destroying: AtomicBool,
    settings_reopen: AtomicBool,
}

fn panel_bounds(
    origin: PhysicalPosition<i32>,
    area: PhysicalSize<u32>,
    scale: f64,
    layout: PanelLayout,
) -> (PhysicalPosition<i32>, PhysicalSize<u32>) {
    let margin_x = (PANEL_MARGIN_X * scale).round() as u32;
    let margin_y = (PANEL_MARGIN_BOTTOM * scale).round() as u32;
    let available = area.width.saturating_sub(margin_x * 2).max(1);
    if layout == PanelLayout::CenteredList {
        // 按当前显示器的物理工作区居中，包含两侧任务栏、负坐标和非整数缩放。
        let width = ((LIST_WIDTH * scale).round() as u32).clamp(1, available);
        let height = ((LIST_HEIGHT * scale).round() as u32)
            .clamp(1, area.height.saturating_sub(2 * margin_y).max(1));
        return (
            PhysicalPosition::new(
                origin.x + (area.width.saturating_sub(width) / 2) as i32,
                origin.y + (area.height.saturating_sub(height) / 2) as i32,
            ),
            PhysicalSize::new(width, height),
        );
    }
    // 底部卡片面板固定贴合当前工作区可用宽度，不再随筛选结果条数缩窄，避免切标签时窗口跳动。
    let width = available;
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

fn current_layout(window: &WebviewWindow) -> PanelLayout {
    window
        .state::<AppState>()
        .settings
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .panel_layout
}

fn use_borderless_bounds(
    window: &WebviewWindow,
    position: PhysicalPosition<i32>,
    size: PhysicalSize<u32>,
) -> bool {
    // Tauri exposes this OS handle only on Windows, like the native backup picker.
    #[cfg(target_os = "windows")]
    {
        let Ok(owner) = window.hwnd() else {
            return false;
        };
        let (Ok(width), Ok(height)) = (i32::try_from(size.width), i32::try_from(size.height))
        else {
            return false;
        };
        orava_platform::set_borderless_bounds(
            owner.0 as isize,
            position.x,
            position.y,
            width,
            height,
        )
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = (window, position, size);
        false
    }
}

fn apply_bounds(window: &WebviewWindow, position: PhysicalPosition<i32>, size: PhysicalSize<u32>) {
    if window.inner_size().ok() == Some(size) && window.outer_position().ok() == Some(position) {
        return;
    }
    if use_borderless_bounds(window, position, size) {
        return;
    }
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

fn place_panel(window: &WebviewWindow, monitor: tauri::Monitor) {
    let work = monitor.work_area();
    let (position, size) = panel_bounds(
        work.position,
        work.size,
        monitor.scale_factor(),
        current_layout(window),
    );
    apply_bounds(window, position, size);
}

/// 每次呼出时使用鼠标所在显示器的工作区定位面板。
pub fn position_panel_at_cursor(window: &WebviewWindow) -> bool {
    if let Some(monitor) = find_monitor_at_cursor(window)
        .or_else(|| window.current_monitor().ok().flatten())
        .or_else(|| window.primary_monitor().ok().flatten())
    {
        place_panel(window, monitor);
    }
    #[cfg(target_os = "windows")]
    {
        let settings = window.state::<PanelWidth>();
        let saved = settings
            .before_parking
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        if let Some(saved) = saved {
            let visible_bounds = || {
                window.hwnd().is_ok_and(|h| {
                    orava_platform::capture_placement::panel_on_monitor(h.0 as isize)
                })
            };
            if !visible_bounds() {
                apply_bounds(window, saved.position, saved.size);
            }
            if !visible_bounds() {
                // Keep the window hidden, retaining the last on-screen placement for the next attempt.
                *settings
                    .before_parking
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(saved);
                return false;
            }
        }
    }
    true
}

/// 按当前布局模式直接定位面板（保留参数以兼容既有 IPC 签名），不启动逐帧缩窗动画。
pub fn fit_panel(window: WebviewWindow, _width: u32, _animate: bool) -> tauri::Result<()> {
    let panel = window.clone();
    window.run_on_main_thread(move || {
        if !panel.is_visible().unwrap_or(false) {
            return;
        }
        let Some(monitor) = panel.current_monitor().ok().flatten() else {
            return;
        };
        place_panel(&panel, monitor);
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

/// 记住当前前台窗口，先按本机布局定位，再显示面板。
pub fn show_panel(app: &AppHandle) {
    let owner = app.clone();
    if let Err(error) = app.run_on_main_thread(move || show_panel_on_main(&owner)) {
        tracing::warn!(%error, "failed to schedule panel show");
    }
}

fn show_panel_on_main(app: &AppHandle) {
    if app
        .try_state::<crate::screenshot::ScreenshotState>()
        .is_some_and(|screenshot| screenshot.panel_show_blocked())
    {
        return;
    }
    let state = app.state::<AppState>();
    crate::screenshot::remember_foreground(app);
    state.paster.remember_target();

    let Some(window) = app.get_webview_window("panel") else {
        tracing::warn!("panel window not found");
        return;
    };

    if !position_panel_at_cursor(&window) {
        tracing::warn!("parked panel could not be returned to a display");
        return;
    }
    state
        .last_panel_shown_ms
        .store(current_unix_ms(), Ordering::SeqCst);

    // WebviewWindow 只操作宿主 HWND；需先恢复 WebView2，再显示宿主并聚焦。
    if cfg!(target_os = "windows")
        && let Err(error) = window.as_ref().show()
    {
        tracing::warn!(%error, "failed to resume panel webview");
        return;
    }
    if let Err(err) = window.show() {
        if cfg!(target_os = "windows") {
            let _ = window.as_ref().hide();
        }
        tracing::warn!(error = %err, "failed to show panel window");
        return;
    }
    let _ = window.unminimize();
    if let Err(err) = window.set_focus() {
        tracing::warn!(error = %err, "failed to focus panel window");
    }
    let _ = app.emit("panel_shown", ());
}

fn invalidate_panel_on_hide(app: &AppHandle) {
    if let Some(state) = app.try_state::<AppState>() {
        state.image_previews.invalidate();
    }
    let _ = app.emit("panel_hidden", ());
}

// 主线程串行处理宿主与内嵌视图，避免紧接着的热键只打开一个空窗口。
// WebView2 只有在控制器也隐藏后才发 visibilitychange、停止离屏绘制。
fn hide_panel_window(window: &WebviewWindow) -> tauri::Result<()> {
    window.hide()?;
    if cfg!(target_os = "windows")
        && let Err(error) = window.as_ref().hide()
    {
        tracing::warn!(%error, "failed to pause panel webview");
    }
    Ok(())
}

/// 隐藏面板窗口。
pub fn hide_panel(app: &AppHandle) {
    invalidate_panel_on_hide(app);
    if let Some(window) = app.get_webview_window("panel")
        && let Err(error) = app.run_on_main_thread(move || {
            if let Err(error) = hide_panel_window(&window) {
                tracing::warn!(%error, "failed to hide panel window");
            }
        })
    {
        tracing::warn!(%error, "failed to schedule panel hide");
    }
}

/// On the owning UI thread: pair Tao's stateful hide with a verified Win32 hide.
#[cfg(target_os = "windows")]
pub(crate) fn hide_panel_for_capture(
    app: &AppHandle,
) -> Result<
    Option<orava_platform::capture_placement::ParkedPanel>,
    orava_platform::screenshot::ScreenshotError,
> {
    use orava_platform::{capture_placement::park_capture_panel, screenshot::ScreenshotError};
    let Some(window) = app.get_webview_window("panel") else {
        return Ok(None);
    };
    let hwnd = window.hwnd().map_err(|_| ScreenshotError)?;
    let was_visible = window.is_visible().map_err(|_| ScreenshotError)?;
    if was_visible {
        invalidate_panel_on_hide(app);
    }
    let width = window.state::<PanelWidth>();
    {
        let mut saved = width
            .before_parking
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if saved.is_none() {
            let position = window.outer_position().map_err(|_| ScreenshotError)?;
            let size = window.inner_size().map_err(|_| ScreenshotError)?;
            *saved = Some(BeforeParking { position, size });
        }
    }
    let parked = park_capture_panel(hwnd.0 as isize);
    // Mirror the Win32 hide into Tao's visibility state before a later panel show.
    hide_panel_window(&window).map_err(|_| ScreenshotError)?;
    parked.map(Some)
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
    let handle = app.clone();
    if let Err(error) = app.run_on_main_thread(move || open_settings_on_main(&handle)) {
        tracing::warn!(%error,"settings UI dispatch failed");
    }
}

fn open_settings_on_main(app: &AppHandle) {
    let state = app.state::<PanelWidth>();
    state.settings_close.cancel();
    // destroy() 只投递消息。此时旧窗口仍可能在 Tauri 注册表内。
    if state.settings_destroying.load(Ordering::SeqCst) {
        state.settings_reopen.store(true, Ordering::SeqCst);
        return;
    }
    crate::screenshot::remember_foreground(app);
    if let Some(existing) = app.get_webview_window("settings") {
        if let Err(error) = existing.emit_to("settings", "settings_reopened", ()) {
            tracing::warn!(%error,"settings reopen notification failed");
        }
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
    .initialization_script(
        "Object.defineProperty(window, '__ORAVA_SHORTCUT_RECORDER__', { value: true });",
    )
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
            let app_handle = app.clone();
            let win_handle = win.clone();
            win.on_window_event(move |event| match event {
                WindowEvent::CloseRequested { api, .. } => {
                    let has_pending = app_handle
                        .try_state::<crate::hotkey::Runtime>()
                        .is_some_and(|rt| rt.has_in_flight_patches());
                    let state=app_handle.state::<PanelWidth>();
                    if state.settings_destroying.load(Ordering::SeqCst) {
                        api.prevent_close();
                        return;
                    }
                    if !has_pending {
                        state.settings_close.cancel();
                        state.settings_destroying.store(true,Ordering::SeqCst);
                        // 无在途 settings_patch 时不拦截，立即销毁 WebView 释放常驻内存。
                        return;
                    }
                    api.prevent_close();
                    let generation=state.settings_close.begin();
                    let _ = win_handle.hide();
                    let drain_app = app_handle.clone();
                    let drain_win = win_handle.clone();
                    tauri::async_runtime::spawn(async move {
                        if let Some(rt) = drain_app.try_state::<crate::hotkey::Runtime>()
                            && tokio::time::timeout(
                                SETTINGS_CLOSE_DRAIN_TIMEOUT,
                                rt.wait_patches_drained(),
                            )
                            .await
                            .is_err()
                        {
                            tracing::warn!(
                                "timed out waiting for in-flight settings_patch before destroying settings window"
                            );
                        }
                        let ui=drain_app.clone();
                        if let Err(error)=drain_app.run_on_main_thread(move || {
                            let state=ui.state::<PanelWidth>();
                            if !state.settings_close.finish(generation) { return; }
                            state.settings_destroying.store(true,Ordering::SeqCst);
                            if let Err(error)=drain_win.destroy() {
                                state.settings_destroying.store(false,Ordering::SeqCst);
                                tracing::warn!(%error,"settings destroy failed");
                            }
                        }) {
                            tracing::warn!(%error,"settings close dispatch failed");
                        }
                    });
                }
                WindowEvent::Destroyed => {
                    let state=app_handle.state::<PanelWidth>();
                    state.settings_close.cancel();
                    state.settings_destroying.store(false,Ordering::SeqCst);
                    if state.settings_reopen.swap(false, Ordering::SeqCst) {
                        let app=app_handle.clone();
                        tauri::async_runtime::spawn(async move { open_settings_window(&app); });
                    }
                }
                _ => {}
            });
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
    fn list_is_centered_and_never_dependent_on_card_count() {
        for (x, y, width, height, scale) in [
            (-2560, 64, 2560, 1370, 1.5),
            (100, -1000, 1537, 961, 1.25),
            (80, 40, 530, 403, 1.0),
            (0, 0, 320, 240, 2.0),
        ] {
            let origin = PhysicalPosition::new(x, y);
            let area = PhysicalSize::new(width, height);
            let (pos, size) = panel_bounds(origin, area, scale, PanelLayout::CenteredList);
            let margin = (12.0 * scale).round() as u32;
            assert_eq!(
                size.width,
                ((640.0 * scale).round() as u32).min(width - 2 * margin)
            );
            assert_eq!(
                size.height,
                ((570.0 * scale).round() as u32).min(height - 2 * margin)
            );
            let left = pos.x - x;
            let top = pos.y - y;
            assert!((2 * left + size.width as i32 - width as i32).abs() <= 1);
            assert!((2 * top + size.height as i32 - height as i32).abs() <= 1);
        }
    }

    #[test]
    fn bottom_cards_always_fills_work_area_width() {
        let cases: [(i32, i32, u32, u32, f64); 4] = [
            (0, 0, 1920, 1040, 1.0),
            (-2560, 60, 2560, 1380, 1.5),
            (100, -1000, 1537, 961, 1.25),
            (0, 0, 3840, 2100, 2.0),
        ];
        for (x, y, width, height, scale) in cases {
            let origin = PhysicalPosition::new(x, y);
            let area = PhysicalSize::new(width, height);
            let margin_x = (PANEL_MARGIN_X * scale).round() as u32;
            let margin_y = (PANEL_MARGIN_BOTTOM * scale).round() as u32;
            let expected_width = area.width.saturating_sub(margin_x * 2).max(1);
            let (pos, size) = panel_bounds(origin, area, scale, PanelLayout::BottomCards);
            assert_eq!(size.width, expected_width);
            let left = pos.x - origin.x;
            let right = area.width as i32 - size.width as i32 - left;
            assert!((left - right).abs() <= 1);
            assert_eq!(left, margin_x as i32);
            assert_eq!(
                pos.y + size.height as i32,
                origin.y + area.height as i32 - margin_y as i32
            );
            // 无论记录为 0 条、2 条还是 40 条，底部卡片宽度均保持稳定工作区满宽。
            for _count in [0usize, 2, 40] {
                assert_eq!(
                    panel_bounds(origin, area, scale, PanelLayout::BottomCards),
                    (pos, size)
                );
            }
        }
    }

    #[test]
    fn compact_panel_obeys_small_displays_and_taskbar_insets() {
        let (pos, size) = panel_bounds(
            PhysicalPosition::new(75, 40),
            PhysicalSize::new(900, 850),
            1.25,
            PanelLayout::BottomCards,
        );
        assert_eq!(size, PhysicalSize::new(870, 393));
        assert_eq!(pos, PhysicalPosition::new(90, 482));
        let (pos, size) = panel_bounds(
            PhysicalPosition::new(0, 0),
            PhysicalSize::new(320, 240),
            1.0,
            PanelLayout::BottomCards,
        );
        assert_eq!(size, PhysicalSize::new(296, 228));
        assert_eq!(pos, PhysicalPosition::new(12, 0));
    }

    #[tokio::test]
    async fn settings_close_drain_waits_for_in_flight_patch_and_reopen_cancels_destroy() {
        let runtime = std::sync::Arc::new(crate::hotkey::Runtime::default());
        assert!(!runtime.has_in_flight_patches());
        let guard = runtime.begin_settings_patch();
        assert!(runtime.has_in_flight_patches());

        let rt = std::sync::Arc::clone(&runtime);
        let waiter = tokio::spawn(async move {
            rt.wait_patches_drained().await;
        });
        tokio::task::yield_now().await;
        assert!(!waiter.is_finished());
        drop(guard);
        tokio::time::timeout(Duration::from_millis(200), waiter)
            .await
            .unwrap()
            .unwrap();
        assert!(!runtime.has_in_flight_patches());

        let panel_state = PanelWidth::default();
        let close = &panel_state.settings_close;
        let old = close.begin();
        close.cancel();
        let next = close.begin();
        assert!(!close.finish(old));
        assert!(close.finish(next));
        assert!(!close.finish(next));
        let rt = runtime.clone();
        let (tx, rx) = tokio::sync::oneshot::channel();
        let task = tokio::spawn(async move {
            let _guard = rt.begin_settings_patch();
            tx.send(()).unwrap();
            std::future::pending::<()>().await;
        });
        rx.await.unwrap();
        task.abort();
        assert!(task.await.is_err());
        assert!(!runtime.has_in_flight_patches());
    }
}
