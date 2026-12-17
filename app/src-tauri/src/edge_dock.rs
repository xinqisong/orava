//! 独立停靠窗，原生几何更新在窗口线程串行执行。
use crate::{
    commands::{clips, settings},
    error::IpcError,
    state::{AppSettings, AppState, EdgeDockEdge, PasteResultDto},
};
use orava_platform::dock;
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
#[cfg(windows)]
use tauri::Emitter;
use tauri::{AppHandle, Manager, State};
const LABEL: &str = "edge-dock";

#[derive(Default)]
struct Dock {
    temporary: AtomicBool,
    #[cfg(windows)]
    expanded: AtomicBool,
    #[cfg(windows)]
    fullscreen: AtomicBool,
}

pub fn allows(label: &str, command: &str) -> bool {
    if label == LABEL {
        matches!(
            command,
            "settings_get"
                | "clips_page"
                | "clips_set_pinned"
                | "panel_show"
                | "edge_dock_expand"
                | "edge_dock_drag"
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
pub fn checked(app: &AppHandle, s: &AppSettings) -> bool {
    s.edge_dock_enabled && !app.state::<Dock>().temporary.load(SeqCst)
}

pub fn init(app: &AppHandle) {
    app.manage(Dock::default());
    if cfg!(windows) && current(app).edge_dock_enabled {
        refresh(app);
    }
}

fn refresh(app: &AppHandle) {
    let handle = app.clone();
    if let Err(error) = app.run_on_main_thread(move || {
        if let Err(error) = layout(&handle, None) {
            tracing::warn!(%error,"dock layout unavailable");
        }
    }) {
        tracing::warn!(%error,"dock UI thread unavailable");
    }
}

pub fn changed(app: &AppHandle, prev: &AppSettings, next: &AppSettings) {
    if prev.edge_dock_enabled != next.edge_dock_enabled {
        app.state::<Dock>().temporary.store(false, SeqCst);
    }
    if cfg!(windows) {
        refresh(app);
    }
}

pub fn toggle(app: AppHandle) {
    tauri::async_runtime::spawn(async move {
        let d = app.state::<Dock>();
        if d.temporary.swap(false, SeqCst) {
            refresh(&app);
        } else if let Err(error) = settings::update(&app, &app.state(), |s| AppSettings {
            edge_dock_enabled: !s.edge_dock_enabled,
            ..s.clone()
        })
        .await
        {
            tracing::warn!(%error,"failed saving dock visibility");
        }
        crate::tray::refresh_labels(&app, &current(&app));
    });
}

fn screen(app: &AppHandle, left: bool) -> anyhow::Result<dock::Screen> {
    let screens = app
        .available_monitors()?
        .into_iter()
        .map(|m| {
            let a = m.work_area();
            let x = a.position.x;
            let y = a.position.y;
            dock::Screen {
                left: m.position().x,
                right: m.position().x + m.size().width as i32,
                work: [x, y, x + a.size.width as i32, y + a.size.height as i32],
                scale: m.scale_factor(),
            }
        })
        .collect::<Vec<_>>();
    dock::outer(&screens, left).ok_or_else(|| anyhow::anyhow!("no monitor"))
}

#[cfg(windows)]
fn create(app: &AppHandle) -> anyhow::Result<tauri::WebviewWindow> {
    let win = tauri::WebviewWindowBuilder::new(
        app,
        LABEL,
        tauri::WebviewUrl::App("edge-dock.html".into()),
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
    .no_redirection_bitmap(true)
    .inner_size(22., 52.)
    .build()?;
    let handle = app.clone();
    let (tx, mut rx) = tokio::sync::mpsc::channel::<()>(1);
    let raw = win.hwnd()?.0 as isize;
    if !dock::install(raw, move |display| {
        let state = handle.state::<Dock>();
        if !handle
            .state::<AppState>()
            .settings
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .edge_dock_enabled
        {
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

#[cfg(windows)]
fn layout(app: &AppHandle, request: Option<bool>) -> anyhow::Result<Option<f64>> {
    let s = current(app);
    let d = app.state::<Dock>();
    let full = dock::foreground_fullscreen();
    d.fullscreen.store(full, SeqCst);
    // 即使启动时已有全屏应用，也必须创建隐藏窗口注册退出全屏通知。
    let existing = match app.get_webview_window(LABEL) {
        None if checked(app, &s) => Some(create(app)?),
        other => other,
    };
    if !checked(app, &s) || (s.edge_dock_hide_fullscreen && full) {
        d.expanded.store(false, SeqCst);
        if let Some(win) = existing {
            win.hide()?;
            win.emit("dock_layout", None::<f64>)?;
        }
        return Ok(None);
    }
    let left = s.edge_dock_edge == EdgeDockEdge::Left;
    let monitor = screen(app, left)?;
    let Some(win) = existing else {
        return Ok(None);
    };
    win.set_ignore_cursor_events(false)?;
    let expanded = request.unwrap_or_else(|| d.expanded.load(SeqCst))
        && !(request == Some(true) && dock::dragging());
    let p = dock::place(
        monitor,
        left,
        s.edge_dock_vertical_pct,
        s.edge_dock_style == crate::state::EdgeDockStyle::Minimal,
        expanded,
    );
    anyhow::ensure!(
        dock::show(win.hwnd()?.0 as isize, p),
        "dock placement failed"
    );
    d.expanded.store(expanded, SeqCst);
    let anchor = expanded.then_some(p.anchor);
    win.emit("dock_layout", anchor)?;
    Ok(anchor)
}
#[cfg(not(windows))]
fn layout(_: &AppHandle, _: Option<bool>) -> anyhow::Result<Option<f64>> {
    Ok(None)
}

#[tauri::command]
pub async fn edge_dock_expand(app: AppHandle, expanded: bool) -> Result<Option<f64>, IpcError> {
    let handle = app.clone();
    let (tx, rx) = tokio::sync::oneshot::channel();
    let unavailable = || IpcError::Platform("dock layout unavailable".into());
    app.run_on_main_thread(move || {
        let _ = tx.send(layout(&handle, Some(expanded)));
    })
    .map_err(|_| unavailable())?;
    rx.await
        .map_err(|_| unavailable())?
        .map_err(|_| unavailable())
}

#[tauri::command]
pub async fn edge_dock_drag(
    app: AppHandle,
    state: State<'_, AppState>,
    delta_y: f64,
) -> Result<(), IpcError> {
    if !delta_y.is_finite() || delta_y.abs() > 65535. {
        return Err(IpcError::InvalidArgument("invalid drag".into()));
    }
    let monitor = screen(&app, current(&app).edge_dock_edge == EdgeDockEdge::Left)
        .map_err(|_| IpcError::Platform("monitor unavailable".into()))?;
    let dy = 100. * delta_y * monitor.scale / f64::from(monitor.work[3] - monitor.work[1]);
    settings::update(&app, &state, |s| AppSettings {
        edge_dock_vertical_pct: (f64::from(s.edge_dock_vertical_pct) + dy)
            .round()
            .clamp(15., 85.) as u8,
        ..s.clone()
    })
    .await?;
    Ok(())
}

#[derive(serde::Deserialize, specta::Type, Clone, Copy)]
#[serde(rename_all = "lowercase")]
pub enum DockAction {
    Hide,
    Disable,
    Switch,
    Settings,
}

#[tauri::command]
pub async fn edge_dock_action(
    app: AppHandle,
    state: State<'_, AppState>,
    action: DockAction,
) -> Result<(), IpcError> {
    match action {
        DockAction::Hide => {
            app.state::<Dock>().temporary.store(true, SeqCst);
            refresh(&app);
            crate::tray::refresh_labels(&app, &current(&app));
        }
        DockAction::Settings => crate::panel::open_dock_settings(&app),
        DockAction::Disable | DockAction::Switch => {
            settings::update(&app, &state, |s| {
                let mut next = s.clone();
                if matches!(action, DockAction::Disable) {
                    next.edge_dock_enabled = false;
                } else {
                    next.edge_dock_edge = if s.edge_dock_edge == EdgeDockEdge::Left {
                        EdgeDockEdge::Right
                    } else {
                        EdgeDockEdge::Left
                    };
                }
                next
            })
            .await?;
            #[cfg(windows)]
            if matches!(action, DockAction::Disable) {
                show_hint(app);
            }
        }
    }
    Ok(())
}

#[tauri::command]
pub async fn edge_dock_paste(
    state: State<'_, AppState>,
    id: String,
    plain_text: bool,
    copy_only: bool,
) -> Result<PasteResultDto, IpcError> {
    #[cfg(windows)]
    let target = dock::target();
    clips::write_clip_to_clipboard(&state, &id, plain_text).await?;
    #[cfg(windows)]
    let pasted = !copy_only
        && tokio::task::spawn_blocking(move || dock::paste(target))
            .await
            .map_err(|_| IpcError::Platform("paste unavailable".into()))?;
    #[cfg(not(windows))]
    let pasted = {
        let _ = copy_only;
        false
    };
    Ok(PasteResultDto {
        copied: true,
        pasted,
    })
}

// 关闭后仅保留一个短暂、鼠标穿透的找回提示。
#[cfg(windows)]
fn show_hint(app: AppHandle) {
    let handle = app.clone();
    if app
        .run_on_main_thread(move || {
            let s = current(&handle);
            if s.edge_dock_enabled || s.edge_dock_hide_fullscreen && dock::foreground_fullscreen() {
                return;
            }
            let left = s.edge_dock_edge == EdgeDockEdge::Left;
            let (Ok(m), Some(win)) = (screen(&handle, left), handle.get_webview_window(LABEL))
            else {
                return;
            };
            let mut p = dock::place(m, left, s.edge_dock_vertical_pct, false, true);
            p.height = p.height.min((72. * m.scale) as i32);
            p.y = (p.y + (p.anchor * m.scale) as i32 - p.height / 2)
                .clamp(m.work[1], m.work[3] - p.height);
            if win.set_ignore_cursor_events(true).is_ok()
                && win.emit("dock_hint", ()).is_ok()
                && let Ok(h) = win.hwnd()
            {
                dock::show(h.0 as isize, p);
            }
        })
        .is_err()
    {
        tracing::warn!("dock hint unavailable");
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
        assert!(allows(LABEL, "edge_dock_expand"));
        assert!(!allows("panel", "edge_dock_paste"));
    }
}
