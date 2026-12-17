//! 面板与设置窗口管理：定位到唤起显示器工作区底部或中央、失焦自动隐藏、按需创建设置窗口。

#[cfg(target_os = "windows")]
use std::sync::Mutex;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::time::Duration;

use tauri::{
    AppHandle, Emitter, Manager, PhysicalPosition, PhysicalSize, WebviewUrl, WebviewWindow,
    WebviewWindowBuilder,
};

use crate::state::{AppState, PanelLayout, current_unix_ms};

const PANEL_MARGIN_X: f64 = 12.0;
const PANEL_MARGIN_BOTTOM: f64 = 12.0;
// 当前面板无论记录多少，都不影响下一次卡片模式的记忆宽度。
const PANEL_INITIAL_WIDTH: u32 = 706;
const LIST_WIDTH: f64 = 640.0;
const LIST_HEIGHT: f64 = 570.0;
const PANEL_STANDARD_HEIGHT: f64 = 356.0;
const PANEL_COMPACT_HEIGHT: f64 = 314.0;
const BLUR_GRACE_MS: u64 = 220;
const WIDTH_DURATION: Duration = Duration::from_millis(220);
const WIDTH_FRAME: Duration = Duration::from_millis(16);

#[cfg(target_os = "windows")]
#[derive(Clone, Copy)]
struct BeforeParking {
    position: PhysicalPosition<i32>,
    size: PhysicalSize<u32>,
}

pub struct PanelWidth {
    #[cfg(target_os = "windows")]
    before_parking: Mutex<Option<BeforeParking>>,
    preferred: AtomicU32,
    epoch: AtomicU64,
}

impl PanelWidth {
    fn cancel(&self) -> u64 {
        self.epoch.fetch_add(1, Ordering::SeqCst).wrapping_add(1)
    }
}

impl Default for PanelWidth {
    fn default() -> Self {
        Self {
            #[cfg(target_os = "windows")]
            before_parking: Mutex::new(None),
            preferred: AtomicU32::new(PANEL_INITIAL_WIDTH),
            epoch: AtomicU64::new(0),
        }
    }
}

// 在物理像素下以工作区为锚点；不同 DPI 的副屏原点可以为负，不能用旧窗口的比例换算。
fn panel_bounds(
    origin: PhysicalPosition<i32>,
    area: PhysicalSize<u32>,
    scale: f64,
    preferred: u32,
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
        window
            .state::<PanelWidth>()
            .preferred
            .load(Ordering::SeqCst),
        current_layout(window),
    );
    apply_bounds(window, position, size);
}

fn interpolate_width(from: u32, to: u32, elapsed: Duration) -> u32 {
    let t = (elapsed.as_secs_f64() / WIDTH_DURATION.as_secs_f64()).clamp(0.0, 1.0);
    // 平滑起止：大跨度第一帧也只先走一小步，而非突然到达近五分之一。
    let mix = t * t * (3.0 - 2.0 * t);
    (f64::from(from) + (f64::from(to) - f64::from(from)) * mix).round() as u32
}

fn animated_bounds(
    work: PhysicalPosition<i32>,
    work_width: u32,
    y: i32,
    height: u32,
    width: u32,
) -> (PhysicalPosition<i32>, PhysicalSize<u32>) {
    let x = work.x + (work_width.saturating_sub(width) / 2) as i32;
    (
        PhysicalPosition::new(x, y),
        PhysicalSize::new(width, height),
    )
}

#[derive(Clone, Copy)]
struct WidthTransition {
    epoch: u64,
    origin: PhysicalPosition<i32>,
    area: PhysicalSize<u32>,
    scale: f64,
    from: u32,
    target_position: PhysicalPosition<i32>,
    target_size: PhysicalSize<u32>,
}

impl WidthTransition {
    fn run(self, window: WebviewWindow) {
        tauri::async_runtime::spawn(async move {
            let began = tokio::time::Instant::now();
            let deadline = began + WIDTH_DURATION;
            let mut previous = self.from;
            loop {
                tokio::time::sleep_until((tokio::time::Instant::now() + WIDTH_FRAME).min(deadline))
                    .await;
                let (reply, done) = tokio::sync::oneshot::channel();
                let panel = window.clone();
                if window
                    .run_on_main_thread(move || {
                        // 主线程慢时宁可跳过中间帧，也不堆积多个过期的原生窗口请求。
                        let elapsed = began.elapsed();
                        let width = self.frame(&panel, previous, elapsed);
                        let _ = reply.send(width);
                    })
                    .is_err()
                {
                    break;
                }
                match done.await {
                    Ok(Some(width)) => previous = width,
                    _ => break,
                }
            }
        });
    }

    fn frame(self, window: &WebviewWindow, previous: u32, elapsed: Duration) -> Option<u32> {
        if window.state::<PanelWidth>().epoch.load(Ordering::SeqCst) != self.epoch
            || !window.is_visible().unwrap_or(false)
        {
            return None;
        }
        let monitor = window.current_monitor().ok().flatten()?;
        let work = monitor.work_area();
        if work.position != self.origin
            || work.size != self.area
            || (monitor.scale_factor() - self.scale).abs() > f64::EPSILON
            || current_layout(window) != PanelLayout::BottomCards
        {
            place_panel(window, monitor);
            return None;
        }
        let width = interpolate_width(self.from, self.target_size.width, elapsed);
        if width != previous {
            let (position, size) = animated_bounds(
                self.origin,
                self.area.width,
                self.target_position.y,
                self.target_size.height,
                width,
            );
            if cfg!(target_os = "windows") {
                if !use_borderless_bounds(window, position, size) {
                    // Atomic update failed; go straight to the target rather than queueing
                    // visible two-operation fallback geometry on every frame.
                    apply_bounds(window, self.target_position, self.target_size);
                    return None;
                }
            } else {
                apply_bounds(window, position, size);
            }
        }
        (elapsed < WIDTH_DURATION).then_some(width)
    }
}

/// 每次呼出时使用鼠标所在显示器的工作区，保留上次筛选后的目标宽度。
pub fn position_panel_at_cursor(window: &WebviewWindow) -> bool {
    window.state::<PanelWidth>().cancel();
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

/// 只接收目标宽度。每次变更都从当前实际尺寸开始，淘汰上一个过渡，不追随鼠标跨屏。
pub fn fit_panel(window: WebviewWindow, width: u32, animate: bool) -> tauri::Result<()> {
    let panel = window.clone();
    window.run_on_main_thread(move || {
        let state = panel.state::<PanelWidth>();
        state.preferred.store(width, Ordering::SeqCst);
        let epoch = state.cancel();
        if !panel.is_visible().unwrap_or(false) {
            return;
        }
        let Some(monitor) = panel.current_monitor().ok().flatten() else {
            return;
        };
        let work = monitor.work_area();
        let scale = monitor.scale_factor();
        let layout = current_layout(&panel);
        let (target_position, target_size) =
            panel_bounds(work.position, work.size, scale, width, layout);
        let current = panel.inner_size().ok().zip(panel.outer_position().ok());
        if let Some((from, pos)) = current
            && animate
            && layout == PanelLayout::BottomCards
            && from.height == target_size.height
            && from.width != target_size.width
            && from.width <= work.size.width
            && pos
                == animated_bounds(
                    work.position,
                    work.size.width,
                    target_position.y,
                    target_size.height,
                    from.width,
                )
                .0
        {
            WidthTransition {
                epoch,
                origin: work.position,
                area: work.size,
                scale,
                from: from.width,
                target_position,
                target_size,
            }
            .run(panel.clone());
        } else {
            apply_bounds(&panel, target_position, target_size);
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
    app.state::<PanelWidth>().cancel();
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
    open_settings(app, false);
}
pub fn open_dock_settings(app: &AppHandle) {
    open_settings(app, true);
}
fn open_settings(app: &AppHandle, dock: bool) {
    crate::screenshot::remember_foreground(app);
    if let Some(existing) = app.get_webview_window("settings") {
        if dock {
            let _ = existing.emit("dock_settings", ());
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
    .initialization_script(if dock {
        "location.hash='edge-dock'"
    } else {
        ""
    })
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
            let bounds =
                |preferred| panel_bounds(origin, area, scale, preferred, PanelLayout::CenteredList);
            let (pos, size) = bounds(574);
            assert_eq!(bounds(65535), (pos, size));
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
    fn panel_grows_symmetrically_then_caps_at_work_area() {
        let origin = PhysicalPosition::new(-2560, 60);
        let area = PhysicalSize::new(2560, 1380);
        let mut previous = 0;
        for preferred in [356, 485, 706, 927, 1148, 1369, 1590, 1811, 10_000] {
            let (pos, size) = panel_bounds(origin, area, 1.5, preferred, PanelLayout::BottomCards);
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
    fn animated_width_frames_keep_pixel_center_and_bottom() {
        for (x, y, width, height, scale, floor) in [
            (0, 0, 1920, 1040, 1.0, 706),
            (-1920, 40, 1799, 1120, 1.25, 574),
            (260, -950, 2461, 1440, 1.5, 706),
            (330, 120, 613, 544, 1.75, 574),
        ] {
            let origin = PhysicalPosition::new(x, y);
            let work = PhysicalSize::new(width, height);
            let layout = PanelLayout::BottomCards;
            let (_, from) = panel_bounds(origin, work, scale, floor, layout);
            let (target_pos, to) = panel_bounds(origin, work, scale, 65_535, layout);
            let mut previous = from.width;
            let mut distinct = std::collections::BTreeSet::new();
            for time in (0..220).step_by(16).chain([220, 235]) {
                let w = interpolate_width(from.width, to.width, Duration::from_millis(time));
                let (pos, size) = animated_bounds(origin, width, target_pos.y, to.height, w);

                assert!(w >= previous && w <= to.width);
                if time == 0 {
                    assert_eq!(w, from.width);
                }
                if time >= 220 {
                    assert_eq!(w, to.width);
                }
                assert!((2 * (pos.x - origin.x) + w as i32 - width as i32).abs() <= 1);
                assert_eq!(pos.y, target_pos.y);
                assert_eq!(size.height, from.height);
                assert_eq!(pos.y + size.height as i32, target_pos.y + to.height as i32);
                assert!(pos.x >= origin.x && pos.x + w as i32 <= origin.x + width as i32);
                distinct.insert(w);
                previous = w;
            }
            if from.width < to.width {
                assert!(distinct.len() >= 10);
                let first_step = interpolate_width(from.width, to.width, WIDTH_FRAME) - from.width;
                assert!((first_step as f64) < (to.width - from.width) as f64 * 0.03);
            }
            let current = interpolate_width(from.width, to.width, Duration::from_millis(112));
            let reversed = |ms| interpolate_width(current, from.width, Duration::from_millis(ms));
            assert_eq!(reversed(0), current);
            assert_eq!(reversed(220), from.width);
            assert!(reversed(16) <= current && reversed(219) >= from.width);
        }
    }

    #[test]
    fn interrupted_width_requests_do_not_discard_desired_geometry() {
        let state = PanelWidth::default();
        state.preferred.store(1590, Ordering::SeqCst);
        let first = state.cancel();
        state.preferred.store(706, Ordering::SeqCst);
        let second = state.cancel();
        assert_ne!(first, second);
        assert_eq!(state.epoch.load(Ordering::SeqCst), second);
        // 隐藏只取消动画，重新打开仍按最近一次请求定位。
        state.cancel();
        assert_eq!(state.preferred.load(Ordering::SeqCst), 706);
    }

    #[test]
    fn compact_panel_obeys_small_displays_and_taskbar_insets() {
        let (pos, size) = panel_bounds(
            PhysicalPosition::new(75, 40),
            PhysicalSize::new(900, 850),
            1.25,
            928,
            PanelLayout::BottomCards,
        );
        assert_eq!(size, PhysicalSize::new(870, 393));
        assert_eq!(pos, PhysicalPosition::new(90, 482));
        let (pos, size) = panel_bounds(
            PhysicalPosition::new(0, 0),
            PhysicalSize::new(320, 240),
            1.0,
            356,
            PanelLayout::BottomCards,
        );
        assert_eq!(size, PhysicalSize::new(296, 228));
        assert_eq!(pos, PhysicalPosition::new(12, 0));
    }
}
