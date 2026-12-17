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

#[derive(serde::Serialize, Clone, Copy, Debug, PartialEq, Eq)]
struct DockDragPayload {
    dragging: bool,
    edge: EdgeDockEdge,
}

#[derive(Default)]
struct DockState {
    temporarily_hidden: AtomicBool,
    mode: AtomicU8,
    fullscreen: AtomicBool,
    dragging: AtomicBool,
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
        if let Err(error) = layout(&handle, None, None) {
            tracing::warn!(%error, "dock layout unavailable");
        }
    }) {
        tracing::warn!(%error, "dock UI thread unavailable");
    }
}

pub fn changed(app: &AppHandle, prev: &AppSettings, next: &AppSettings) {
    if prev.edge_dock_enabled != next.edge_dock_enabled {
        app.state::<DockState>()
            .temporarily_hidden
            .store(false, SeqCst);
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

fn screen(app: &AppHandle, left: bool) -> anyhow::Result<dock::Screen> {
    let list = screens(app)?;
    dock::outer(&list, left).ok_or_else(|| anyhow::anyhow!("no monitor"))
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

fn create(app: &AppHandle) -> anyhow::Result<tauri::WebviewWindow> {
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
    .inner_size(22.0, 52.0);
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

    let handle = app.clone();
    tauri::async_runtime::spawn(async move {
        while rx.recv().await.is_some() {
            refresh(&handle);
        }
    });
    Ok(win)
}

fn layout(
    app: &AppHandle,
    request: Option<DockMode>,
    override_pct: Option<u8>,
) -> anyhow::Result<Option<f64>> {
    if !dock::supported() {
        return Ok(None);
    }
    let settings_val = current(app);
    let dock_state = app.state::<DockState>();
    let full = dock::foreground_fullscreen();
    dock_state.fullscreen.store(full, SeqCst);

    // 即使启动时已有全屏应用，也必须创建隐藏窗口注册退出全屏通知。
    let existing = match app.get_webview_window(LABEL) {
        None if checked(app, &settings_val) => Some(create(app)?),
        other => other,
    };
    if !checked(app, &settings_val) || (settings_val.edge_dock_hide_fullscreen && full) {
        dock_state.set_mode(DockMode::Collapsed);
        if let Some(win) = existing {
            win.hide()?;
            win.emit("dock_layout", None::<f64>)?;
        }
        return Ok(None);
    }

    let left = settings_val.edge_dock_edge == EdgeDockEdge::Left;
    let monitor = screen(app, left)?;
    let Some(win) = existing else {
        return Ok(None);
    };
    win.set_ignore_cursor_events(false)?;

    let desired = request.unwrap_or_else(|| dock_state.mode());
    let mode =
        if desired == DockMode::Drawer && request == Some(DockMode::Drawer) && dock::dragging() {
            DockMode::Collapsed
        } else {
            desired
        };
    let vertical_pct = override_pct.unwrap_or(settings_val.edge_dock_vertical_pct);
    let placement = dock::place(
        monitor,
        left,
        vertical_pct,
        settings_val.edge_dock_style == EdgeDockStyle::Minimal,
        mode,
    );
    anyhow::ensure!(
        dock::show(window_hwnd(&win)?, placement),
        "dock placement failed"
    );
    dock_state.set_mode(mode);
    let anchor = (mode != DockMode::Collapsed).then_some(placement.anchor);
    win.emit("dock_layout", anchor)?;
    Ok(anchor)
}

#[tauri::command]
pub async fn edge_dock_expand(
    app: AppHandle,
    mode: DockSurfaceMode,
) -> Result<Option<f64>, IpcError> {
    let handle = app.clone();
    let (tx, rx) = tokio::sync::oneshot::channel();
    app.run_on_main_thread(move || {
        let _ = tx.send(layout(&handle, Some(mode.into()), None));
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

fn emit_drag_state(app: &AppHandle, dragging: bool, edge: EdgeDockEdge) {
    if let Some(win) = app.get_webview_window(LABEL)
        && let Err(error) = win.emit("dock_drag", DockDragPayload { dragging, edge })
    {
        tracing::warn!(%error, "failed emitting dock_drag event");
    }
}

/// 在原生层追踪鼠标左键二维自由拖动：无需 SetCapture、不激活窗口，拖动时实时跟随并翻转预览边，松手后贴边吸附并持久化。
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

    let initial_settings = current(&app);
    let initial_left = initial_settings.edge_dock_edge == EdgeDockEdge::Left;
    let minimal = initial_settings.edge_dock_style == EdgeDockStyle::Minimal;
    let all_screens = screens(&app).map_err(|error| {
        tracing::warn!(%error, "monitors unavailable while starting dock drag");
        IpcError::Platform("monitor unavailable".into())
    })?;
    let Some(initial_monitor) = dock::outer(&all_screens, initial_left) else {
        return Err(IpcError::Platform("monitor unavailable".into()));
    };
    let Some(start_pos) = dock::cursor_pos() else {
        tracing::warn!("cursor position unavailable while starting dock drag");
        return Ok(false);
    };

    let initial_pct = initial_settings.edge_dock_vertical_pct.clamp(15, 85);
    let min_delta_px = (DRAG_MIN_DELTA_LOGICAL_PX * initial_monitor.scale.max(1.0)).round() as i32;
    let mut moved = false;
    let mut latest_left = initial_left;
    let mut latest_pct = initial_pct;
    let mut last_placement: Option<dock::Placement> = None;

    while dock::dragging() {
        if let Some(current_pos) = dock::cursor_pos()
            && let Some(preview) = dock::drag_preview(
                &all_screens,
                initial_left,
                initial_pct,
                start_pos,
                current_pos,
                minimal,
                min_delta_px,
                moved,
            )
        {
            let first_move = !moved;
            moved = true;
            let edge_changed = first_move || preview.snap_left != latest_left;
            latest_left = preview.snap_left;
            latest_pct = preview.vertical_pct;

            if edge_changed {
                let preview_edge = if latest_left {
                    EdgeDockEdge::Left
                } else {
                    EdgeDockEdge::Right
                };
                emit_drag_state(&app, true, preview_edge);
            }

            if first_move || last_placement != Some(preview.placement) {
                last_placement = Some(preview.placement);
                let handle = app.clone();
                let placement = preview.placement;
                if let Err(error) = app.run_on_main_thread(move || {
                    let state_ref = handle.state::<DockState>();
                    if first_move && state_ref.mode() != DockMode::Collapsed {
                        state_ref.set_mode(DockMode::Collapsed);
                        if let Some(win) = handle.get_webview_window(LABEL) {
                            let _ = win.emit("dock_layout", None::<f64>);
                        }
                    }
                    if let Some(win) = handle.get_webview_window(LABEL) {
                        match window_hwnd(&win) {
                            Ok(raw) => {
                                if !dock::show(raw, placement) {
                                    tracing::warn!("dock live drag placement failed");
                                }
                            }
                            Err(error) => {
                                tracing::warn!(%error, "dock hwnd unavailable during drag");
                            }
                        }
                    }
                }) {
                    tracing::warn!(%error, "dock UI thread unavailable during drag");
                }
            }
        }
        tokio::time::sleep(std::time::Duration::from_millis(DRAG_POLL_INTERVAL_MS)).await;
    }

    let next_edge = if latest_left {
        EdgeDockEdge::Left
    } else {
        EdgeDockEdge::Right
    };
    if moved {
        emit_drag_state(&app, false, next_edge);
        if next_edge != initial_settings.edge_dock_edge || latest_pct != initial_pct {
            settings::update(&app, &state, |prev| AppSettings {
                edge_dock_edge: next_edge,
                edge_dock_vertical_pct: latest_pct,
                ..prev.clone()
            })
            .await?;
        } else {
            refresh(&app);
        }
    }
    Ok(moved)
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
            settings::update(&app, &state, |prev| {
                let mut next = prev.clone();
                if action == DockAction::Disable {
                    next.edge_dock_enabled = false;
                } else {
                    next.edge_dock_edge = if prev.edge_dock_edge == EdgeDockEdge::Left {
                        EdgeDockEdge::Right
                    } else {
                        EdgeDockEdge::Left
                    };
                }
                next
            })
            .await?;
            if action == DockAction::Disable && dock::supported() {
                show_hint(app);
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

/// 关闭后仅保留一个短暂、鼠标穿透的找回提示。
fn show_hint(app: AppHandle) {
    let handle = app.clone();
    if let Err(error) = app.run_on_main_thread(move || {
        let settings_val = current(&handle);
        if settings_val.edge_dock_enabled
            || (settings_val.edge_dock_hide_fullscreen && dock::foreground_fullscreen())
        {
            return;
        }
        let left = settings_val.edge_dock_edge == EdgeDockEdge::Left;
        let monitor = match screen(&handle, left) {
            Ok(monitor) => monitor,
            Err(error) => {
                tracing::warn!(%error, "monitor unavailable for dock restore hint");
                return;
            }
        };
        let Some(win) = handle.get_webview_window(LABEL) else {
            return;
        };
        let mut placement = dock::place(
            monitor,
            left,
            settings_val.edge_dock_vertical_pct,
            false,
            DockMode::Drawer,
        );
        placement.height = placement.height.min((72.0 * monitor.scale) as i32);
        placement.y = (placement.y + (placement.anchor * monitor.scale) as i32
            - placement.height / 2)
            .clamp(monitor.work.top, monitor.work.bottom - placement.height);
        if let Err(error) = win.set_ignore_cursor_events(true) {
            tracing::warn!(%error, "failed enabling click-through for dock restore hint");
            return;
        }
        if let Err(error) = win.emit("dock_hint", ()) {
            tracing::warn!(%error, "failed emitting dock_hint event");
            return;
        }
        match window_hwnd(&win) {
            Ok(raw) => {
                if !dock::show(raw, placement) {
                    tracing::warn!("failed showing dock restore hint window");
                }
            }
            Err(error) => {
                tracing::warn!(%error, "failed resolving dock hwnd for restore hint");
            }
        }
    }) {
        tracing::warn!(%error, "dock hint UI dispatch unavailable");
    }

    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_secs(2)).await;
        if !current(&app).edge_dock_enabled {
            refresh(&app);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dock_permissions() {
        assert!(!allows(LABEL, "settings_set"));
        assert!(!allows(LABEL, "clips_delete"));
        assert!(allows(LABEL, "app_info"));
        assert!(allows(LABEL, "edge_dock_expand"));
        assert!(allows(LABEL, "edge_dock_drag_start"));
        assert!(!allows("panel", "edge_dock_paste"));
    }
}
