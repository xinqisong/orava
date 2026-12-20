//! 独立桌面边缘悬浮停靠窗：原生几何更新在窗口线程串行执行，不抢占前台焦点。

use crate::{
    commands::{clips, settings},
    error::IpcError,
    state::{AppSettings, AppState, EdgeDockEdge, EdgeDockStyle, PasteResultDto},
};
use orava_platform::dock::{self, DockMode, Rect};
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering::SeqCst};
use tauri::{AppHandle, Emitter, Manager, State};

const LABEL: &str = "edge-dock";
const DRAG_MIN_DELTA_LOGICAL_PX: f64 = 4.0;
const DRAG_POLL_INTERVAL_MS: u64 = 16;

#[derive(serde::Deserialize, specta::Type, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum DockSurfaceMode {
    Collapsed,
    Drawer,
    Menu,
}

impl From<DockSurfaceMode> for DockMode {
    fn from(value: DockSurfaceMode) -> Self {
        match value {
            DockSurfaceMode::Collapsed => Self::Collapsed,
            DockSurfaceMode::Drawer => Self::Drawer,
            DockSurfaceMode::Menu => Self::Menu,
        }
    }
}

#[derive(serde::Deserialize, specta::Type, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum DockAction {
    Hide,
    Disable,
    Switch,
}

#[derive(serde::Serialize, specta::Type, Clone, Copy, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct DockLayoutPayload {
    pub anchor: Option<f64>,
    pub floating: bool,
    pub edge: EdgeDockEdge,
}

#[derive(serde::Serialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
struct DockDragPayload {
    dragging: bool,
    floating: bool,
    edge: EdgeDockEdge,
}

#[derive(Default)]
struct DockState {
    temporarily_hidden: AtomicBool,
    mode: AtomicU8,
    fullscreen: AtomicBool,
    dragging: AtomicBool,
    drag_tracking: AtomicBool,
    hint: crate::lifecycle::DeferredAction,
}

impl DockState {
    fn mode(&self) -> DockMode {
        match self.mode.load(SeqCst) {
            1 => DockMode::Drawer,
            2 => DockMode::Menu,
            _ => DockMode::Collapsed,
        }
    }

    fn set_mode(&self, mode: DockMode) {
        let code = match mode {
            DockMode::Collapsed => 0,
            DockMode::Drawer => 1,
            DockMode::Menu => 2,
        };
        self.mode.store(code, SeqCst);
    }
}

struct DragGuard<'a>(&'a AtomicBool);

impl Drop for DragGuard<'_> {
    fn drop(&mut self) {
        self.0.store(false, SeqCst);
    }
}

pub fn allows(label: &str, command: &str) -> bool {
    if label == LABEL {
        matches!(
            command,
            "app_info"
                | "settings_get"
                | "settings_open"
                | "clips_page"
                | "clips_set_pinned"
                | "panel_show"
                | "edge_dock_expand"
                | "edge_dock_drag_start"
                | "edge_dock_action"
                | "edge_dock_paste"
        )
    } else {
        !command.starts_with("edge_dock_")
    }
}

fn current(app: &AppHandle) -> AppSettings {
    app.state::<AppState>()
        .settings
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone()
}

pub fn checked(app: &AppHandle, settings_val: &AppSettings) -> bool {
    settings_val.edge_dock_enabled && !app.state::<DockState>().temporarily_hidden.load(SeqCst)
}

pub fn init(app: &AppHandle) {
    app.manage(DockState::default());
    if dock::supported() && current(app).edge_dock_enabled {
        refresh(app);
    }
}

fn refresh(app: &AppHandle) {
    let handle = app.clone();
    if let Err(error) = app.run_on_main_thread(move || {
        if let Err(error) = layout(&handle, None) {
            tracing::warn!(%error, "dock layout unavailable");
        }
    }) {
        tracing::warn!(%error, "dock UI thread unavailable");
    }
}

pub fn changed(app: &AppHandle, prev: &AppSettings, next: &AppSettings) {
    let dock_state = app.state::<DockState>();
    if next.edge_dock_enabled {
        dock_state.hint.cancel();
    }
    if prev.edge_dock_enabled != next.edge_dock_enabled {
        dock_state.temporarily_hidden.store(false, SeqCst);
    }
    if dock::supported() {
        refresh(app);
    }
}

pub fn toggle(app: AppHandle) {
    tauri::async_runtime::spawn(async move {
        let dock_state = app.state::<DockState>();
        if dock_state.temporarily_hidden.swap(false, SeqCst) {
            refresh(&app);
        } else if let Err(error) = settings::update(&app, &app.state(), |prev| AppSettings {
            edge_dock_enabled: !prev.edge_dock_enabled,
            ..prev.clone()
        })
        .await
        {
            tracing::warn!(%error, "failed saving dock visibility");
        }
        crate::tray::refresh_labels(&app, &current(&app));
    });
}

fn screens(app: &AppHandle) -> anyhow::Result<Vec<dock::Screen>> {
    let list = app
        .available_monitors()?
        .into_iter()
        .map(|monitor| {
            let area = monitor.work_area();
            let x = area.position.x;
            let y = area.position.y;
            dock::Screen {
                left: monitor.position().x,
                right: monitor.position().x + monitor.size().width as i32,
                work: Rect::new(
                    x,
                    y,
                    x + area.size.width as i32,
                    y + area.size.height as i32,
                ),
                scale: monitor.scale_factor(),
            }
        })
        .collect::<Vec<_>>();
    anyhow::ensure!(!list.is_empty(), "no monitor");
    Ok(list)
}

// Tauri 仅在 Windows 暴露 WebviewWindow::hwnd() 与 no_redirection_bitmap()。
#[cfg(target_os = "windows")]
fn window_hwnd(win: &tauri::WebviewWindow) -> anyhow::Result<isize> {
    Ok(win.hwnd()?.0 as isize)
}

#[cfg(not(target_os = "windows"))]
fn window_hwnd(_win: &tauri::WebviewWindow) -> anyhow::Result<isize> {
    Ok(0)
}

fn configure_window_builder<'a, R: tauri::Runtime, M: Manager<R>>(
    builder: tauri::WebviewWindowBuilder<'a, R, M>,
) -> tauri::WebviewWindowBuilder<'a, R, M> {
    #[cfg(target_os = "windows")]
    {
        builder.no_redirection_bitmap(true)
    }
    #[cfg(not(target_os = "windows"))]
    {
        builder
    }
}

fn create(app: &AppHandle, settings: &AppSettings) -> anyhow::Result<tauri::WebviewWindow> {
    let (width, height) = dock::collapsed_logical_size(
        settings.edge_dock_style == EdgeDockStyle::Minimal,
        settings.edge_dock_float_pos().is_some(),
        settings.edge_dock_size,
    );
    let builder = tauri::WebviewWindowBuilder::new(
        app,
        LABEL,
        tauri::WebviewUrl::App("windows/edge-dock/index.html".into()),
    )
    .title("Orava")
    .visible(false)
    .focused(false)
    .focusable(false)
    .resizable(false)
    .skip_taskbar(true)
    .decorations(false)
    .shadow(false)
    .always_on_top(true)
    .transparent(true)
    .inner_size(width, height);
    let win = configure_window_builder(builder).build()?;

    let handle = app.clone();
    let (tx, mut rx) = tokio::sync::mpsc::channel::<()>(1);
    let raw = window_hwnd(&win)?;
    if !dock::install(raw, move |display| {
        let state = handle.state::<DockState>();
        if !current(&handle).edge_dock_enabled {
            return;
        }
        let full = dock::foreground_fullscreen();
        if display || state.fullscreen.swap(full, SeqCst) != full {
            let _ = tx.try_send(());
        }
    }) {
        win.destroy()?;
        anyhow::bail!("cannot install dock");
    }

    // 销毁消息排队期间可能再次启用。等旧标签释放后按最新设置重建。
    let destroyed_app = app.clone();
    win.on_window_event(move |event| {
        if matches!(event, tauri::WindowEvent::Destroyed)
            && current(&destroyed_app).edge_dock_enabled
            && !destroyed_app
                .state::<crate::lifecycle::Lifecycle>()
                .is_shutting_down()
        {
            let app = destroyed_app.clone();
            tauri::async_runtime::spawn(async move {
                refresh(&app);
            });
        }
    });
    let handle = app.clone();
    tauri::async_runtime::spawn(async move {
        while rx.recv().await.is_some() {
            refresh(&handle);
        }
    });
    Ok(win)
}

fn should_skip_layout_during_drag(request: Option<DockMode>, drag_tracking: bool) -> bool {
    request.is_none() && drag_tracking
}

fn visible(settings: &AppSettings, hidden: bool, fullscreen: bool) -> bool {
    settings.edge_dock_enabled && !hidden && !(settings.edge_dock_hide_fullscreen && fullscreen)
}

/// 仅当悬浮条被明确关闭且找回提示已结束时才销毁 WebView；
/// 启用期间的临时隐藏或全屏隐藏仍保持 hide()，以便继续监听退出全屏事件。
fn should_destroy_window(settings: &AppSettings, hint_active: bool) -> bool {
    !settings.edge_dock_enabled && !hint_active
}

fn resolve_layout(
    all_screens: &[dock::Screen],
    settings_val: &AppSettings,
    mode: DockMode,
) -> anyhow::Result<dock::Layout> {
    let minimal = settings_val.edge_dock_style == EdgeDockStyle::Minimal;
    if let Some((fx, fy)) = settings_val.edge_dock_float_pos() {
        dock::place_floating(
            all_screens,
            fx,
            fy,
            minimal,
            settings_val.edge_dock_size,
            mode,
        )
        .ok_or_else(|| anyhow::anyhow!("no monitor"))
    } else {
        let left = settings_val.edge_dock_edge == EdgeDockEdge::Left;
        let monitor =
            dock::outer(all_screens, left).ok_or_else(|| anyhow::anyhow!("no monitor"))?;
        let placement = dock::place(
            monitor,
            left,
            settings_val.edge_dock_vertical_pct,
            minimal,
            settings_val.edge_dock_size,
            mode,
        );
        Ok(dock::Layout {
            placement,
            floating: false,
            handle_left: left,
        })
    }
}

fn layout(app: &AppHandle, request: Option<DockMode>) -> anyhow::Result<DockLayoutPayload> {
    let settings_val = current(app);
    let default_payload = DockLayoutPayload {
        anchor: None,
        floating: settings_val.edge_dock_float_pos().is_some(),
        edge: settings_val.edge_dock_edge,
    };
    if !dock::supported() {
        return Ok(default_payload);
    }
    let dock_state = app.state::<DockState>();
    let full = dock::foreground_fullscreen();
    dock_state.fullscreen.store(full, SeqCst);

    // 即使启动时已有全屏应用，也必须创建隐藏窗口注册退出全屏通知。
    let existing = match app.get_webview_window(LABEL) {
        None if checked(app, &settings_val) => Some(create(app, &settings_val)?),
        other => other,
    };
    if !visible(
        &settings_val,
        dock_state.temporarily_hidden.load(SeqCst),
        full,
    ) {
        dock_state.set_mode(DockMode::Collapsed);
        if let Some(win) = existing {
            if should_destroy_window(&settings_val, dock_state.hint.active()) {
                if let Err(error) = win.destroy() {
                    tracing::warn!(%error, "failed destroying disabled edge-dock window");
                    let _ = win.hide();
                }
            } else if settings_val.edge_dock_enabled {
                win.hide()?;
                win.emit("dock_layout", default_payload)?;
            }
        }
        return Ok(default_payload);
    }

    // 跨不同 DPI 屏幕自由拖动时会触发 WM_DPICHANGED，此时跳过被动重排，避免把窗口拉回旧边。
    if should_skip_layout_during_drag(request, dock_state.drag_tracking.load(SeqCst)) {
        return Ok(default_payload);
    }

    let all_screens = screens(app)?;
    let Some(win) = existing else {
        return Ok(default_payload);
    };
    win.set_ignore_cursor_events(false)?;

    let desired = request.unwrap_or_else(|| dock_state.mode());
    let mode =
        if desired == DockMode::Drawer && request == Some(DockMode::Drawer) && dock::dragging() {
            DockMode::Collapsed
        } else {
            desired
        };
    let computed = resolve_layout(&all_screens, &settings_val, mode)?;
    anyhow::ensure!(
        dock::show(window_hwnd(&win)?, computed.placement),
        "dock placement failed"
    );
    dock_state.set_mode(mode);
    let payload = DockLayoutPayload {
        anchor: (mode != DockMode::Collapsed).then_some(computed.placement.anchor),
        floating: computed.floating,
        edge: drag_edge(computed.handle_left),
    };
    win.emit("dock_layout", payload)?;
    Ok(payload)
}

#[tauri::command]
pub async fn edge_dock_expand(
    app: AppHandle,
    mode: DockSurfaceMode,
) -> Result<DockLayoutPayload, IpcError> {
    let handle = app.clone();
    let (tx, rx) = tokio::sync::oneshot::channel();
    app.run_on_main_thread(move || {
        let _ = tx.send(layout(&handle, Some(mode.into())));
    })
    .map_err(|error| {
        tracing::warn!(%error, "failed dispatching dock expand to UI thread");
        IpcError::Platform("dock layout unavailable".into())
    })?;
    rx.await
        .map_err(|error| {
            tracing::warn!(%error, "dock expand channel closed unexpectedly");
            IpcError::Platform("dock layout unavailable".into())
        })?
        .map_err(|error| {
            tracing::warn!(%error, "dock layout update failed");
            IpcError::Platform("dock layout unavailable".into())
        })
}

fn emit_drag_state(app: &AppHandle, dragging: bool, floating: bool, edge: EdgeDockEdge) {
    if let Some(win) = app.get_webview_window(LABEL)
        && let Err(error) = win.emit(
            "dock_drag",
            DockDragPayload {
                dragging,
                floating,
                edge,
            },
        )
    {
        tracing::warn!(%error, "failed emitting dock_drag event");
    }
}

fn show_drag_placement(
    app: &AppHandle,
    placement: dock::Placement,
    preserve_drawer: bool,
) -> anyhow::Result<()> {
    let state = app.state::<DockState>();
    let settings = app.state::<AppState>();
    let (allowed, floating, edge) = {
        let prefs = settings
            .settings
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        (
            visible(
                &prefs,
                state.temporarily_hidden.load(SeqCst),
                state.fullscreen.load(SeqCst),
            ),
            prefs.edge_dock_float_pos().is_some(),
            prefs.edge_dock_edge,
        )
    };
    if !allowed {
        return Ok(());
    }
    if let Some(win) = app.get_webview_window(LABEL) {
        // 展开抽屉拖动期间保持 DockMode::Drawer 不变，绝不缩回松鼠也不清空 anchor。
        if !preserve_drawer && state.mode() != DockMode::Collapsed {
            state.set_mode(DockMode::Collapsed);
            win.emit(
                "dock_layout",
                DockLayoutPayload {
                    anchor: None,
                    floating,
                    edge,
                },
            )?;
        }
        anyhow::ensure!(
            dock::show(window_hwnd(&win)?, placement),
            "dock drag placement failed"
        );
    }
    Ok(())
}

fn dispatch_drag_placement(app: &AppHandle, placement: dock::Placement, preserve_drawer: bool) {
    let handle = app.clone();
    if let Err(error) = app.run_on_main_thread(move || {
        if let Err(error) = show_drag_placement(&handle, placement, preserve_drawer) {
            tracing::warn!(%error, preserve_drawer, "dock drag layout failed");
        }
    }) {
        tracing::warn!(%error, preserve_drawer, "dock UI thread unavailable during drag");
    }
}

async fn current_window_rect(app: &AppHandle) -> Option<Rect> {
    let handle = app.clone();
    let (tx, rx) = tokio::sync::oneshot::channel();
    if let Err(error) = app.run_on_main_thread(move || {
        let rect = handle
            .get_webview_window(LABEL)
            .and_then(|win| match window_hwnd(&win) {
                Ok(raw) => Some(raw),
                Err(error) => {
                    tracing::warn!(%error, "failed reading edge-dock hwnd for window rect");
                    None
                }
            })
            .and_then(dock::window_rect);
        let _ = tx.send(rect);
    }) {
        tracing::warn!(%error, "dock UI thread unavailable while reading window rect");
        return None;
    }
    match rx.await {
        Ok(rect) => rect,
        Err(error) => {
            tracing::warn!(%error, "dock window rect channel closed unexpectedly");
            None
        }
    }
}

fn drag_edge(left: bool) -> EdgeDockEdge {
    if left {
        EdgeDockEdge::Left
    } else {
        EdgeDockEdge::Right
    }
}

async fn finish_drag_drop(
    app: &AppHandle,
    state: &State<'_, AppState>,
    all_screens: &[dock::Screen],
    dropped: dock::DragDrop,
    minimal: bool,
    preserve_drawer: bool,
    tracking_guard: DragGuard<'_>,
) -> Result<bool, IpcError> {
    dispatch_drag_placement(app, dropped.placement, preserve_drawer);

    let prefs = current(app);
    let (changed_settings, next_floating, next_edge) = match dropped.anchor {
        dock::DockAnchor::Docked { left, vertical_pct } => {
            let edge = drag_edge(left);
            let changed = edge != prefs.edge_dock_edge
                || vertical_pct != prefs.edge_dock_vertical_pct
                || prefs.edge_dock_float_x.is_some()
                || prefs.edge_dock_float_y.is_some();
            (changed, false, edge)
        }
        dock::DockAnchor::Floating {
            x_permille,
            y_permille,
        } => {
            let changed = prefs.edge_dock_float_x != Some(x_permille)
                || prefs.edge_dock_float_y != Some(y_permille);
            let edge = if preserve_drawer {
                prefs.edge_dock_edge
            } else {
                dock::place_floating(
                    all_screens,
                    x_permille,
                    y_permille,
                    minimal,
                    prefs.edge_dock_size,
                    DockMode::Collapsed,
                )
                .map_or(prefs.edge_dock_edge, |l| drag_edge(l.handle_left))
            };
            (changed, true, edge)
        }
    };

    if changed_settings {
        let update_res = settings::update(app, state, |prev| match dropped.anchor {
            dock::DockAnchor::Docked { left, vertical_pct } => AppSettings {
                edge_dock_edge: drag_edge(left),
                edge_dock_vertical_pct: vertical_pct,
                edge_dock_float_x: None,
                edge_dock_float_y: None,
                ..prev.clone()
            },
            dock::DockAnchor::Floating {
                x_permille,
                y_permille,
            } => AppSettings {
                edge_dock_float_x: Some(x_permille),
                edge_dock_float_y: Some(y_permille),
                ..prev.clone()
            },
        })
        .await;
        // 直到设置持久化完成才释放 drag_tracking，防止跨屏 WM_DPICHANGED 在落库前把窗口拉回旧坐标。
        drop(tracking_guard);
        if let Err(error) = update_res {
            let fallback = current(app);
            refresh(app);
            emit_drag_state(
                app,
                false,
                fallback.edge_dock_float_pos().is_some(),
                fallback.edge_dock_edge,
            );
            return Err(error);
        }
    } else {
        drop(tracking_guard);
    }
    refresh(app);
    // 等 settings_changed 与最终重排提交后才撤销预览，避免短暂恢复到旧形态。
    emit_drag_state(app, false, next_floating, next_edge);
    Ok(true)
}

async fn run_drawer_drag(
    app: &AppHandle,
    state: State<'_, AppState>,
    all_screens: &[dock::Screen],
    initial_settings: &AppSettings,
    start_pos: (i32, i32),
    threshold_px: f64,
) -> Result<bool, IpcError> {
    let start_rect = match current_window_rect(app).await {
        Some(rect) => rect,
        None => {
            let fallback = resolve_layout(all_screens, initial_settings, DockMode::Drawer)
                .map_err(|error| {
                    tracing::warn!(%error, "fallback drawer layout unavailable for drag");
                    IpcError::Platform("dock layout unavailable".into())
                })?
                .placement;
            Rect::new(
                fallback.x,
                fallback.y,
                fallback.x.saturating_add(fallback.width),
                fallback.y.saturating_add(fallback.height),
            )
        }
    };
    let drawer_start = dock::DrawerDragStart {
        cursor: start_pos,
        window: start_rect,
        threshold_px,
    };
    let initial_floating = initial_settings.edge_dock_float_pos().is_some();
    let initial_edge = initial_settings.edge_dock_edge;

    let dock_state = app.state::<DockState>();
    let mut latest: Option<dock::Placement> = None;
    dock_state.drag_tracking.store(true, SeqCst);
    let tracking_guard = DragGuard(&dock_state.drag_tracking);
    loop {
        let pressed = dock::dragging();
        if let Some(pos) = dock::cursor_pos()
            && let Some(preview) =
                dock::drawer_drag_preview(all_screens, &drawer_start, pos, latest.is_some())
        {
            if latest.is_none() {
                emit_drag_state(app, true, initial_floating, initial_edge);
            }
            if pressed && latest != Some(preview) {
                dispatch_drag_placement(app, preview, true);
            }
            latest = Some(preview);
        }
        if !pressed {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(DRAG_POLL_INTERVAL_MS)).await;
    }

    let Some(final_placement) = latest else {
        return Ok(false);
    };
    let Some(dropped) = dock::drawer_drag_drop(
        all_screens,
        final_placement,
        initial_settings.edge_dock_vertical_pct,
    ) else {
        drop(tracking_guard);
        let prefs = current(app);
        refresh(app);
        emit_drag_state(
            app,
            false,
            prefs.edge_dock_float_pos().is_some(),
            prefs.edge_dock_edge,
        );
        return Ok(false);
    };
    finish_drag_drop(
        app,
        &state,
        all_screens,
        dropped,
        false,
        true,
        tracking_guard,
    )
    .await
}

/// 在原生层追踪鼠标左键二维自由拖动：展开抽屉时整窗平移并保持展开，收起态时实时跟随松鼠，松手按 48px 边缘磁吸或自由停靠持久化。
#[tauri::command]
pub async fn edge_dock_drag_start(
    app: AppHandle,
    state: State<'_, AppState>,
) -> Result<bool, IpcError> {
    if !dock::supported() || !dock::dragging() {
        return Ok(false);
    }
    let dock_state = app.state::<DockState>();
    if dock_state
        .dragging
        .compare_exchange(false, true, SeqCst, SeqCst)
        .is_err()
    {
        return Ok(false);
    }
    let _guard = DragGuard(&dock_state.dragging);

    let Some(start_pos) = dock::cursor_pos() else {
        tracing::warn!("cursor position unavailable while starting dock drag");
        return Ok(false);
    };

    let initial_settings = current(&app);
    let initial_left = initial_settings.edge_dock_edge == EdgeDockEdge::Left;
    let minimal = initial_settings.edge_dock_style == EdgeDockStyle::Minimal;
    let all_screens = screens(&app).map_err(|error| {
        tracing::warn!(%error, "monitors unavailable while starting dock drag");
        IpcError::Platform("monitor unavailable".into())
    })?;
    let Some(initial_monitor) = dock::nearest_screen(&all_screens, start_pos.0, start_pos.1)
        .or_else(|| dock::outer(&all_screens, initial_left))
    else {
        return Err(IpcError::Platform("monitor unavailable".into()));
    };
    let threshold_px = DRAG_MIN_DELTA_LOGICAL_PX * initial_monitor.scale.max(1.0);

    if dock_state.mode() == DockMode::Drawer {
        return run_drawer_drag(
            &app,
            state,
            &all_screens,
            &initial_settings,
            start_pos,
            threshold_px,
        )
        .await;
    }

    let start = dock::DragStart {
        position: start_pos,
        vertical_pct: initial_settings.edge_dock_vertical_pct,
        minimal,
        size: initial_settings.edge_dock_size,
        threshold_px,
    };
    let mut latest: Option<dock::DragPreview> = None;
    let mut final_cursor = start_pos;
    dock_state.drag_tracking.store(true, SeqCst);
    let tracking_guard = DragGuard(&dock_state.drag_tracking);
    loop {
        // 先读按键再取坐标，最后一次采样覆盖松手前不足一帧的移动。
        let pressed = dock::dragging();
        if let Some(pos) = dock::cursor_pos() {
            final_cursor = pos;
            if let Some(preview) = dock::drag_preview(&all_screens, &start, pos, latest.is_some()) {
                if latest.is_none_or(|prev| {
                    prev.floating != preview.floating || prev.handle_left != preview.handle_left
                }) {
                    emit_drag_state(&app, true, preview.floating, drag_edge(preview.handle_left));
                }
                if pressed && latest.is_none_or(|prev| prev.placement != preview.placement) {
                    dispatch_drag_placement(&app, preview.placement, false);
                }
                latest = Some(preview);
            }
        }
        if !pressed {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(DRAG_POLL_INTERVAL_MS)).await;
    }
    if latest.is_none() {
        return Ok(false);
    }
    let Some(dropped) = dock::drag_drop(
        &all_screens,
        final_cursor,
        initial_settings.edge_dock_vertical_pct,
        minimal,
        start.size,
    ) else {
        drop(tracking_guard);
        let prefs = current(&app);
        refresh(&app);
        emit_drag_state(
            &app,
            false,
            prefs.edge_dock_float_pos().is_some(),
            prefs.edge_dock_edge,
        );
        return Ok(false);
    };
    finish_drag_drop(
        &app,
        &state,
        &all_screens,
        dropped,
        minimal,
        false,
        tracking_guard,
    )
    .await
}

#[tauri::command]
pub async fn edge_dock_action(
    app: AppHandle,
    state: State<'_, AppState>,
    action: DockAction,
) -> Result<(), IpcError> {
    match action {
        DockAction::Hide => {
            app.state::<DockState>()
                .temporarily_hidden
                .store(true, SeqCst);
            refresh(&app);
            crate::tray::refresh_labels(&app, &current(&app));
        }
        DockAction::Disable | DockAction::Switch => {
            let mut hint_gen = None;
            if action == DockAction::Switch {
                app.state::<DockState>().set_mode(DockMode::Collapsed);
            }
            let save_res = settings::update(&app, &state, |prev| {
                let mut next = prev.clone();
                if action == DockAction::Disable {
                    // 在设置写锁内登记，避免排队中的启用操作取消尚未提交的提示。
                    if dock::supported() {
                        hint_gen = Some(app.state::<DockState>().hint.begin());
                    }
                    next.edge_dock_enabled = false;
                } else if prev.edge_dock_float_pos().is_some() {
                    next.edge_dock_float_x = None;
                    next.edge_dock_float_y = None;
                } else {
                    next.edge_dock_edge = if prev.edge_dock_edge == EdgeDockEdge::Left {
                        EdgeDockEdge::Right
                    } else {
                        EdgeDockEdge::Left
                    };
                    next.edge_dock_float_x = None;
                    next.edge_dock_float_y = None;
                }
                next
            })
            .await;
            if let Err(err) = save_res {
                if let Some(generation) = hint_gen {
                    app.state::<DockState>().hint.finish(generation);
                }
                return Err(err);
            }
            if let Some(generation) = hint_gen {
                show_hint(app, generation);
            }
        }
    }
    Ok(())
}

#[tauri::command]
pub async fn edge_dock_paste(
    app: AppHandle,
    state: State<'_, AppState>,
    id: String,
    plain_text: bool,
    copy_only: bool,
) -> Result<PasteResultDto, IpcError> {
    let dock_hwnd = app
        .get_webview_window(LABEL)
        .and_then(|win| match window_hwnd(&win) {
            Ok(raw) => Some(raw),
            Err(error) => {
                tracing::warn!(%error, "could not read edge-dock hwnd before paste");
                None
            }
        })
        .unwrap_or(0);

    clips::write_clip_to_clipboard(&state, &id, plain_text).await?;

    let pasted = if copy_only || !dock::supported() {
        false
    } else {
        tokio::task::spawn_blocking(move || dock::paste(dock_hwnd))
            .await
            .map_err(|error| {
                tracing::warn!(%error, "blocking paste task failed");
                IpcError::Platform("paste unavailable".into())
            })?
    };

    Ok(PasteResultDto {
        copied: true,
        pasted,
    })
}

/// 关闭后仅保留一个短暂、鼠标穿透的找回提示，提示结束后真正销毁窗口释放 WebView 内存。
fn show_hint(app: AppHandle, generation: u64) {
    let handle = app.clone();
    if let Err(error) = app.run_on_main_thread(move || {
        if !handle.state::<DockState>().hint.is_current(generation) {
            return;
        }
        let dismiss_now = |app: &AppHandle| {
            if app.state::<DockState>().hint.finish(generation) && !current(app).edge_dock_enabled {
                let _ = layout(app, None);
            }
        };
        let settings_val = current(&handle);
        if settings_val.edge_dock_enabled
            || (settings_val.edge_dock_hide_fullscreen && dock::foreground_fullscreen())
        {
            dismiss_now(&handle);
            return;
        }
        let all_screens = match screens(&handle) {
            Ok(list) => list,
            Err(error) => {
                tracing::warn!(%error, "monitors unavailable for dock restore hint");
                dismiss_now(&handle);
                return;
            }
        };
        let drawer_layout = match resolve_layout(&all_screens, &settings_val, DockMode::Drawer) {
            Ok(computed) => computed,
            Err(error) => {
                tracing::warn!(%error, "dock restore hint layout unavailable");
                dismiss_now(&handle);
                return;
            }
        };
        let Some(placement) = dock::place_hint(&all_screens, drawer_layout) else {
            tracing::warn!("dock restore hint placement unavailable");
            dismiss_now(&handle);
            return;
        };
        let Some(win) = handle.get_webview_window(LABEL) else {
            dismiss_now(&handle);
            return;
        };
        if let Err(error) = win.set_ignore_cursor_events(true) {
            tracing::warn!(%error, "failed enabling click-through for dock restore hint");
            dismiss_now(&handle);
            return;
        }
        if let Err(error) = win.emit("dock_hint", ()) {
            tracing::warn!(%error, "failed emitting dock_hint event");
            dismiss_now(&handle);
            return;
        }
        match window_hwnd(&win) {
            Ok(raw) => {
                if !dock::show(raw, placement) {
                    tracing::warn!("failed showing dock restore hint window");
                    dismiss_now(&handle);
                    return;
                }
            }
            Err(error) => {
                tracing::warn!(%error, "failed resolving dock hwnd for restore hint");
                dismiss_now(&handle);
                return;
            }
        }
        let app = handle;
        tauri::async_runtime::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_secs(2)).await;
            if app.state::<DockState>().hint.finish(generation) && !current(&app).edge_dock_enabled
            {
                refresh(&app);
            }
        });
    }) {
        tracing::warn!(%error, "dock hint UI dispatch unavailable");
        if app.state::<DockState>().hint.finish(generation) && !current(&app).edge_dock_enabled {
            refresh(&app);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hidden_dock_stays_hidden_during_drag() {
        let mut prefs = AppSettings {
            edge_dock_enabled: true,
            edge_dock_hide_fullscreen: true,
            ..AppSettings::default()
        };
        assert!(visible(&prefs, false, false));
        assert!(!visible(&prefs, true, false));
        assert!(!visible(&prefs, false, true));
        prefs.edge_dock_hide_fullscreen = false;
        assert!(visible(&prefs, false, true));
        prefs.edge_dock_enabled = false;
        assert!(!visible(&prefs, false, false));
    }

    #[test]
    fn passive_layout_skips_reposition_while_drag_tracking() {
        assert!(should_skip_layout_during_drag(None, true));
        assert!(!should_skip_layout_during_drag(None, false));
        assert!(!should_skip_layout_during_drag(
            Some(DockMode::Collapsed),
            true
        ));
    }

    #[test]
    fn dock_permissions() {
        assert!(!allows(LABEL, "settings_patch"));
        assert!(!allows(LABEL, "clips_delete"));
        assert!(allows(LABEL, "app_info"));
        assert!(allows(LABEL, "settings_open"));
        assert!(allows(LABEL, "edge_dock_expand"));
        assert!(allows(LABEL, "edge_dock_drag_start"));
        assert!(!allows("panel", "edge_dock_paste"));
    }

    #[test]
    fn disabled_dock_destroys_only_after_hint_ends_while_enabled_keeps_hidden() {
        let enabled = AppSettings {
            edge_dock_enabled: true,
            ..AppSettings::default()
        };
        let disabled = AppSettings {
            edge_dock_enabled: false,
            ..AppSettings::default()
        };
        assert!(!should_destroy_window(&enabled, false));
        assert!(!should_destroy_window(&enabled, true));
        assert!(!should_destroy_window(&disabled, true));
        assert!(should_destroy_window(&disabled, false));

        let state = DockState::default();
        let g1 = state.hint.begin();
        assert!(state.hint.active());
        // 重新启用后取消找回提示，旧代次计时器结束不得误触发销毁。
        state.hint.cancel();
        assert!(!state.hint.active());
        assert!(!state.hint.finish(g1));

        let g2 = state.hint.begin();
        assert!(!state.hint.finish(g1));
        assert!(state.hint.is_current(g2));
        assert!(state.hint.finish(g2));
        assert!(!state.hint.finish(g2));
        assert!(!state.hint.active());
    }
}
