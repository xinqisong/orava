//! A single ephemeral capture and explicitly pinned results, scoped to their own WebViews.
mod pin;

use std::collections::HashMap;
#[cfg(any(windows, test))]
use std::sync::RwLock;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use orava_core::ClipId;
#[cfg(any(windows, test))]
use orava_core::{
    CaptureContext, CaptureOutcome, ContentHash, Format, PreparedClip, RawClip, prepare,
    source_is_ignored,
};
use orava_platform::screenshot::{
    self as platform, PNG_MAX, ScreenFrame, ScreenRect, ScreenshotError,
};
use orava_platform::window_selection::{FocusHistory, WindowTarget};
#[cfg(target_os = "windows")]
type CapturePlacement = orava_platform::capture_placement::ParkedPanel;
#[cfg(not(target_os = "windows"))]
struct CapturePlacement;
use serde::Serialize;
use specta::Type;
use tauri::ipc::{InvokeBody, Request};
use tauri::{AppHandle, Emitter, Manager, WebviewUrl, WebviewWindow, WebviewWindowBuilder};

use crate::error::IpcError;
#[cfg(any(windows, test))]
use crate::state::AppSettings;
use crate::state::current_unix_ms;
#[cfg(windows)]
use crate::state::{AppState, ClipsChangedEvent};

const DRAFT_TTL: Duration = Duration::from_secs(5 * 60);
#[cfg(target_os = "windows")]
const HIDE_TIMEOUT: Duration = Duration::from_millis(350);
const CAPTURE_TIMEOUT: Duration = Duration::from_millis(1500);
const READY_TTL: Duration = Duration::from_secs(15);
const MAX_PINS: usize = 3;
const MAX_PIN_BYTES: usize = 64 * 1024 * 1024;
const ID_HEADER: &str = "x-orava-screenshot-id";
const ACTION_HEADER: &str = "x-orava-screenshot-action";

#[derive(Default)]
pub struct ScreenshotState(Mutex<Frames>);

#[derive(Default)]
struct Frames {
    focus: FocusHistory,
    opening: bool,
    editor: Option<Frame>,
    pins: HashMap<String, Frame>,
}

struct Frame {
    id: String,
    rect: ScreenRect,
    image: Arc<[u8]>,
    initial_selection: Option<ScreenshotSelection>,
    expires: Option<Instant>,
    ready: bool,
    finishing: bool,
    prepared: Option<tokio::sync::oneshot::Receiver<()>>,
}

#[derive(Debug, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct ScreenshotSession {
    id: String,
    width: u32,
    height: u32,
    image_url: String,
    initial_selection: Option<ScreenshotSelection>,
}

/// Only frame-local pixel coordinates cross IPC, never native handles or titles.
#[derive(Clone, Copy, Debug, Serialize, Type)]
pub struct ScreenshotSelection {
    x: i32,
    y: i32,
    width: u32,
    height: u32,
}

impl From<ScreenRect> for ScreenshotSelection {
    fn from(rect: ScreenRect) -> Self {
        let ScreenRect {
            x,
            y,
            width,
            height,
        } = rect;
        Self {
            x,
            y,
            width,
            height,
        }
    }
}

impl Frame {
    fn session(&self) -> ScreenshotSession {
        ScreenshotSession {
            id: self.id.clone(),
            width: self.rect.width,
            height: self.rect.height,
            initial_selection: self.initial_selection,
            image_url: if cfg!(windows) {
                format!("http://orava.localhost/screenshot/{}", self.id)
            } else {
                format!("orava://localhost/screenshot/{}", self.id)
            },
        }
    }
}

struct OpeningCapture<'a> {
    state: &'a ScreenshotState,
    permit: Arc<AtomicBool>,
}

impl Drop for OpeningCapture<'_> {
    fn drop(&mut self) {
        // A timed-out/cancelled async caller must not leave a late worker free to read pixels.
        self.permit.store(false, Ordering::Release);
        self.state.frames().opening = false;
    }
}

impl ScreenshotState {
    fn begin_capture(&self) -> Result<OpeningCapture<'_>, IpcError> {
        let mut frames = self.frames();
        if frames.opening || frames.editor.is_some() {
            return Err(issue("screenshot_busy"));
        }
        frames.opening = true;
        Ok(OpeningCapture {
            state: self,
            permit: Arc::new(AtomicBool::new(true)),
        })
    }

    pub(crate) fn panel_show_blocked(&self) -> bool {
        self.frames().opening
    }

    fn frames(&self) -> std::sync::MutexGuard<'_, Frames> {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    pub(crate) fn read_image(&self, label: &str, token: &str) -> Option<Arc<[u8]>> {
        let frames = self.frames();
        let (frame, _) = frames.selected(label)?;
        (frame.id == token).then(|| Arc::clone(&frame.image))
    }

    pub(crate) fn on_destroy(&self, label: &str) {
        let mut frames = self.frames();
        if label.starts_with("screenshot_pin_") {
            frames.pins.remove(label);
        } else if frames
            .editor
            .as_ref()
            .is_some_and(|f| label.strip_prefix("screenshot_") == Some(f.id.as_str()))
        {
            frames.editor = None;
        }
    }
}

impl Frames {
    fn matching_mut(&mut self, label: &str, id: &str, pin: bool) -> Result<&mut Frame, IpcError> {
        let (frame, is_pin) = self.selected(label).ok_or_else(not_ready)?;
        if frame.id != id || is_pin != pin || frame.ready {
            return Err(not_ready());
        }
        if pin {
            self.pins.get_mut(label)
        } else {
            self.editor.as_mut()
        }
        .ok_or_else(not_ready)
    }

    fn claim_ready(
        &mut self,
        label: &str,
        id: &str,
        pin: bool,
    ) -> Result<(ScreenRect, tokio::sync::oneshot::Receiver<()>), IpcError> {
        let frame = self.matching_mut(label, id, pin)?;
        Ok((frame.rect, frame.prepared.take().ok_or_else(not_ready)?))
    }

    fn selected(&self, label: &str) -> Option<(&Frame, bool)> {
        if let Some(pin) = self.pins.get(label) {
            return Some((pin, true));
        }
        let frame = self.editor.as_ref()?;
        let actual = label.strip_prefix("screenshot_")?;
        (actual == frame.id && frame.expires.is_some_and(|time| time > Instant::now()))
            .then_some((frame, false))
    }

    fn read(&self, label: &str, pin: bool) -> Option<ScreenshotSession> {
        let (frame, is_pin) = self.selected(label)?;
        (pin == is_pin).then(|| frame.session())
    }
}

/// Screenshot documents are separate WebViews and cannot call ordinary app IPC.
pub(crate) fn allows_app_ipc(label: &str, command: &str) -> bool {
    if command == "screenshot_pin_transform" && !label.starts_with("screenshot_pin_") {
        return false;
    }
    if label.starts_with("screenshot_pin_") {
        matches!(
            command,
            "screenshot_pin_session"
                | "screenshot_pin_ready"
                | "screenshot_pin_close"
                | "screenshot_pin_transform"
        )
    } else if label.starts_with("screenshot_") {
        matches!(
            command,
            "screenshot_session" | "screenshot_ready" | "screenshot_cancel" | "screenshot_finish"
        )
    } else {
        true
    }
}

fn not_ready() -> IpcError {
    IpcError::NotFound("screenshot_expired".to_owned())
}

fn issue(code: &str) -> IpcError {
    IpcError::Platform(code.to_owned())
}

fn label_for(id: &str, pin: bool) -> String {
    if pin {
        format!("screenshot_pin_{id}")
    } else {
        format!("screenshot_{id}")
    }
}

#[tauri::command]
pub async fn screenshot_start(window: WebviewWindow) -> Result<(), IpcError> {
    if !matches!(window.label(), "panel" | "settings") {
        return Err(not_ready());
    }
    let app = window.app_handle();
    let target = selected_target(app, false);
    begin(app, target).await
}

pub(crate) fn remember_foreground(app: &AppHandle) {
    app.state::<ScreenshotState>().frames().focus.remember();
}

pub(crate) fn remember_before_tray(app: &AppHandle) {
    app.state::<ScreenshotState>()
        .frames()
        .focus
        .entering_tray();
}

fn selected_target(app: &AppHandle, tray: bool) -> Option<WindowTarget> {
    app.state::<ScreenshotState>().frames().focus.target(tray)
}

pub(crate) fn launch(app: &AppHandle) {
    launch_for(app, selected_target(app, false));
}

pub(crate) fn launch_from_tray(app: &AppHandle) {
    launch_for(app, selected_target(app, true));
}

fn launch_for(app: &AppHandle, target: Option<WindowTarget>) {
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        if let Err(error) = begin(&app, target).await {
            let _ = app.emit("screenshot_error", &error);
        }
    });
}

#[cfg(target_os = "windows")]
async fn request_capture_panel_hide(
    app: &AppHandle,
    permit: Arc<AtomicBool>,
) -> Result<Option<CapturePlacement>, IpcError> {
    let app_for_ui = app.clone();
    let (reply, wait) = tokio::sync::oneshot::channel();
    let hidden_failed = || issue("screenshot_panel_hide_failed");
    app.run_on_main_thread(move || {
        if reply.is_closed() || !permit.load(Ordering::Acquire) {
            return;
        }
        let _ = reply.send(crate::panel::hide_panel_for_capture(&app_for_ui));
    })
    .map_err(|_| hidden_failed())?;
    tokio::time::timeout(HIDE_TIMEOUT, wait)
        .await
        .map_err(|_| hidden_failed())?
        .map_err(|_| hidden_failed())?
        .map_err(|_| hidden_failed())
}

#[cfg(not(target_os = "windows"))]
async fn request_capture_panel_hide(
    _: &AppHandle,
    _: Arc<AtomicBool>,
) -> Result<Option<CapturePlacement>, IpcError> {
    Err(issue("screenshot_unsupported"))
}

#[cfg(target_os = "windows")]
fn read_parked_desktop(
    parked: Option<CapturePlacement>,
    permit: &AtomicBool,
) -> Result<ScreenFrame, ScreenshotError> {
    let permitted = || permit.load(Ordering::Acquire);
    if let Some(panel) = parked.as_ref() {
        panel.wait_for_scanout(permitted)?;
    }
    let hwnd = parked.as_ref().map(CapturePlacement::owner);
    // Cursor monitor selection remains in the original native capture routine.
    platform::capture_cursor_monitor(hwnd, || {
        permitted() && parked.as_ref().is_none_or(CapturePlacement::still_excluded)
    })
}

#[cfg(not(target_os = "windows"))]
fn read_parked_desktop(
    _: Option<CapturePlacement>,
    _: &AtomicBool,
) -> Result<ScreenFrame, ScreenshotError> {
    Err(ScreenshotError)
}

async fn begin(app: &AppHandle, target: Option<WindowTarget>) -> Result<(), IpcError> {
    if !cfg!(windows) {
        return Err(issue("screenshot_unsupported"));
    }
    // Hold the opening lease throughout native hide, composition, and pixel transfer.
    let state = app.state::<ScreenshotState>();
    let opening = state.begin_capture()?;
    let parked = request_capture_panel_hide(app, Arc::clone(&opening.permit)).await?;
    let permit = Arc::clone(&opening.permit);
    let failed = || issue("screenshot_capture_failed");
    let (frame, initial_selection) = tokio::time::timeout(
        CAPTURE_TIMEOUT,
        tauri::async_runtime::spawn_blocking(move || {
            // One frozen frame. If its target disappeared or moved while the panel
            // was parked, never guess at a stale selection or take another snapshot.
            let before = target.and_then(WindowTarget::bounds);
            let frame = read_parked_desktop(parked, &permit)?;
            let selection = before
                .filter(|bounds| Some(*bounds) == target.and_then(WindowTarget::bounds))
                .and_then(|bounds| bounds.relative_to(frame.rect))
                .map(ScreenshotSelection::from);
            Ok::<_, ScreenshotError>((frame, selection))
        }),
    )
    .await
    .map_err(|_| failed())?
    .map_err(|_| failed())?
    .map_err(|_| failed())?;
    let (prepared, pending) = tokio::sync::oneshot::channel();
    let (label, rect) = {
        let mut frames = state.frames();
        let rect = frame.rect;
        let id = ClipId::new_v7(current_unix_ms()).to_string();
        let label = label_for(&id, false);
        frames.editor = Some(Frame {
            id,
            rect,
            image: frame.bmp.into(),
            initial_selection,
            expires: Some(Instant::now() + DRAFT_TTL),
            ready: false,
            finishing: false,
            prepared: Some(pending),
        });
        (label, rect)
    };
    if let Err(err) = build_window(app, &label, rect, false).await {
        close(app, &label, false);
        return Err(err);
    }
    let _ = prepared.send(());
    Ok(())
}

#[cfg(target_os = "windows")]
const UI_THREAD_TIMEOUT: Duration = Duration::from_millis(500);

#[cfg(target_os = "windows")]
async fn run_on_ui_thread<T, F>(window: &WebviewWindow, task: F) -> Option<T>
where
    T: Send + 'static,
    F: FnOnce(WebviewWindow) -> T + Send + 'static,
{
    let target = window.clone();
    let (reply, wait) = tokio::sync::oneshot::channel();
    if window
        .run_on_main_thread(move || {
            // A queued task can outlive its caller on a busy UI thread.
            if !reply.is_closed()
                && target
                    .state::<ScreenshotState>()
                    .frames()
                    .selected(target.label())
                    .is_some()
            {
                let _ = reply.send(task(target));
            }
        })
        .is_err()
    {
        return None;
    }
    tokio::time::timeout(UI_THREAD_TIMEOUT, wait)
        .await
        .ok()?
        .ok()
}

#[cfg(target_os = "windows")]
async fn prepare_overlay(window: &WebviewWindow, rect: ScreenRect) -> bool {
    let (Ok(width), Ok(height)) = (i32::try_from(rect.width), i32::try_from(rect.height)) else {
        return false;
    };
    run_on_ui_thread(window, move |w| {
        let Ok(hwnd) = w.hwnd() else {
            return false;
        };
        orava_platform::prepare_screenshot_overlay(hwnd.0 as isize, rect.x, rect.y, width, height)
    })
    .await
    .unwrap_or(false)
}

#[cfg(target_os = "windows")]
async fn reveal_overlay(window: &WebviewWindow, rect: ScreenRect) -> bool {
    let (Ok(width), Ok(height)) = (i32::try_from(rect.width), i32::try_from(rect.height)) else {
        return false;
    };
    run_on_ui_thread(window, move |w| {
        let Ok(hwnd) = w.hwnd() else {
            return false;
        };
        orava_platform::reveal_screenshot_overlay(hwnd.0 as isize, rect.x, rect.y, width, height)
    })
    .await
    .unwrap_or(false)
}

#[cfg(not(target_os = "windows"))]
async fn reveal_overlay(_: &WebviewWindow, _: ScreenRect) -> bool {
    false
}

#[cfg(target_os = "windows")]
async fn disable_transitions(window: &WebviewWindow) {
    let _ = run_on_ui_thread(window, |w| {
        if let Ok(hwnd) = w.hwnd() {
            let _ = orava_platform::disable_window_transitions(hwnd.0 as isize);
        }
    })
    .await;
}

#[cfg(not(target_os = "windows"))]
async fn disable_transitions(_: &WebviewWindow) {}

async fn build_window(
    app: &AppHandle,
    label: &str,
    rect: ScreenRect,
    pin: bool,
) -> Result<(), IpcError> {
    let page = if pin {
        "windows/screenshot-pin/index.html"
    } else {
        "windows/screenshot/index.html"
    };
    let builder = WebviewWindowBuilder::new(app, label, WebviewUrl::App(page.into()))
        .title(if pin {
            "Orava · Pinned screenshot"
        } else {
            "Orava · Screenshot"
        })
        .decorations(false)
        .resizable(false)
        .shadow(false)
        .always_on_top(true)
        .skip_taskbar(true)
        .visible(false)
        .focused(false);
    #[cfg(target_os = "windows")]
    let builder = if pin {
        builder
    } else {
        builder
            .transparent(true)
            // 避免 WebView2 首帧到达前露出宿主窗口的重定向位图。
            .no_redirection_bitmap(true)
            .background_color(tauri::window::Color(0, 0, 0, 0))
    };
    let window = builder
        .build()
        .map_err(|_| issue("screenshot_window_failed"))?;
    arm_expiration(app, label.to_owned(), pin);
    if pin {
        disable_transitions(&window).await;
        return pin::initialize(&window, rect);
    }
    // 准备失败时不能调用普通 show() 暴露未就绪的截图窗。
    if !prepare_overlay(&window, rect).await {
        return Err(issue("screenshot_window_failed"));
    }
    Ok(())
}

#[cfg(not(target_os = "windows"))]
async fn prepare_overlay(window: &WebviewWindow, rect: ScreenRect) -> bool {
    use tauri::{PhysicalPosition, PhysicalSize};
    let sized = window
        .set_position(PhysicalPosition::new(rect.x, rect.y))
        .and_then(|_| window.set_size(PhysicalSize::new(rect.width, rect.height)))
        // Moving across DPI domains can cause Windows to adjust the first position.
        .and_then(|_| window.set_position(PhysicalPosition::new(rect.x, rect.y)));
    sized.is_ok()
}

fn arm_expiration(app: &AppHandle, label: String, pin: bool) {
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(READY_TTL).await;
        let ready = {
            let state = app.state::<ScreenshotState>();
            state
                .frames()
                .selected(&label)
                .is_some_and(|(f, _)| f.ready)
        };
        if !ready {
            close(&app, &label, pin);
            return;
        }
        if !pin {
            tokio::time::sleep(DRAFT_TTL - READY_TTL).await;
            close(&app, &label, false);
        }
    });
}

fn close(app: &AppHandle, label: &str, pin: bool) {
    let state = app.state::<ScreenshotState>();
    {
        let mut frames = state.frames();
        if pin {
            frames.pins.remove(label);
        } else if frames
            .editor
            .as_ref()
            .is_some_and(|f| label.strip_prefix("screenshot_") == Some(f.id.as_str()))
        {
            frames.editor = None;
        }
    }
    if let Some(window) = app.get_webview_window(label)
        && window.destroy().is_err()
    {
        tracing::warn!("screenshot window destruction failed; retrying");
        if window.hide().is_err() && window.set_ignore_cursor_events(true).is_err() {
            tracing::warn!("failed to hide screenshot window or disable hit testing");
        }
        if window.destroy().is_err() {
            tracing::warn!("screenshot window destruction retry failed");
        }
    }
}

async fn ready(window: &WebviewWindow, id: &str, pin: bool) -> Result<(), IpcError> {
    let state = window.state::<ScreenshotState>();
    // The first IPC can arrive while build_window is still preparing the HWND.
    // Taking the receiver reserves exactly one reveal without disabling READY_TTL.
    let (rect, pending) = state.frames().claim_ready(window.label(), id, pin)?;
    pending.await.map_err(|_| not_ready())?;
    if state.frames().selected(window.label()).is_none() {
        return Err(not_ready());
    }
    let shown = if cfg!(windows) && !pin {
        reveal_overlay(window, rect).await && window.set_focus().is_ok()
    } else {
        window.show().and_then(|_| window.set_focus()).is_ok()
    };
    if !shown {
        close(window.app_handle(), window.label(), pin);
        return Err(issue("screenshot_window_failed"));
    }
    let mut frames = state.frames();
    frames.matching_mut(window.label(), id, pin)?.ready = true;
    Ok(())
}

#[tauri::command]
pub fn screenshot_session(window: WebviewWindow) -> Option<ScreenshotSession> {
    window
        .state::<ScreenshotState>()
        .frames()
        .read(window.label(), false)
}

#[tauri::command]
pub fn screenshot_pin_session(window: WebviewWindow) -> Option<ScreenshotSession> {
    window
        .state::<ScreenshotState>()
        .frames()
        .read(window.label(), true)
}

#[tauri::command]
pub async fn screenshot_ready(window: WebviewWindow, id: String) -> Result<(), IpcError> {
    ready(&window, &id, false).await
}

#[tauri::command]
pub async fn screenshot_pin_ready(window: WebviewWindow, id: String) -> Result<(), IpcError> {
    ready(&window, &id, true).await
}

#[tauri::command]
pub async fn screenshot_cancel(window: WebviewWindow) -> Result<(), IpcError> {
    if screenshot_session(window.clone()).is_none() {
        return Err(not_ready());
    }
    close(window.app_handle(), window.label(), false);
    Ok(())
}

#[tauri::command]
pub async fn screenshot_pin_transform(
    window: WebviewWindow,
    id: String,
    step: Option<i16>,
    anchor_x: f64,
    anchor_y: f64,
    dx: i16,
    dy: i16,
) -> Result<(), IpcError> {
    pin::transform(
        &window,
        &id,
        pin::Change {
            step,
            anchor: (anchor_x, anchor_y),
            shift: (dx, dy),
        },
    )
}

#[tauri::command]
pub async fn screenshot_pin_close(window: WebviewWindow) -> Result<(), IpcError> {
    if screenshot_pin_session(window.clone()).is_none() {
        return Err(not_ready());
    }
    close(window.app_handle(), window.label(), true);
    Ok(())
}

#[derive(Clone, Copy)]
enum Action {
    Clipboard,
    Pin,
}

impl Action {
    fn parse(value: &str) -> Option<Self> {
        match value {
            "clipboard" => Some(Self::Clipboard),
            "pin" => Some(Self::Pin),
            _ => None,
        }
    }
}

#[tauri::command]
pub async fn screenshot_finish(
    window: WebviewWindow,
    request: Request<'_>,
) -> Result<(), IpcError> {
    let invalid = || IpcError::InvalidArgument("screenshot_invalid_result".to_owned());
    let id = request
        .headers()
        .get(ID_HEADER)
        .and_then(|value| value.to_str().ok())
        .ok_or_else(invalid)?;
    let action = request
        .headers()
        .get(ACTION_HEADER)
        .and_then(|value| value.to_str().ok())
        .and_then(Action::parse)
        .ok_or_else(invalid)?;
    let InvokeBody::Raw(bytes) = request.body() else {
        return Err(invalid());
    };
    if bytes.is_empty() || bytes.len() > PNG_MAX {
        return Err(invalid());
    }

    let app = window.app_handle();
    let state = app.state::<ScreenshotState>();
    let rect = {
        let mut frames = state.frames();
        let (frame, pin) = frames.selected(window.label()).ok_or_else(not_ready)?;
        if pin || frame.id != id || !frame.ready || frame.finishing {
            return Err(not_ready());
        }
        let rect = frame.rect;
        frames.editor.as_mut().ok_or_else(not_ready)?.finishing = true;
        rect
    };
    let bytes = bytes.to_vec();
    let decoded = tauri::async_runtime::spawn_blocking(move || {
        platform::validate_png(&bytes, rect.width, rect.height).map(|(w, h)| (bytes, w, h))
    })
    .await;
    let Ok(Ok((bytes, width, height))) = decoded else {
        clear_finish(&state, id);
        return Err(invalid());
    };

    // Re-check that the exact editor still owns the grant after validation. Only this
    // one operation may dispose a result; failure leaves the editor available to retry.
    let pin_label = {
        let mut frames = state.frames();
        let (frame, pin) = frames.selected(window.label()).ok_or_else(not_ready)?;
        if pin || frame.id != id || !frame.ready {
            return Err(not_ready());
        }
        if matches!(action, Action::Pin) {
            let used: usize = frames.pins.values().map(|pin| pin.image.len()).sum();
            if frames.pins.len() >= MAX_PINS || used.saturating_add(bytes.len()) > MAX_PIN_BYTES {
                if let Some(frame) = frames.editor.as_mut() {
                    frame.finishing = false;
                }
                return Err(issue("screenshot_pin_limit"));
            }
            Some(ClipId::new_v7(current_unix_ms()).to_string())
        } else {
            None
        }
    };
    let result = match action {
        Action::Clipboard => copy_clipboard(&window, bytes).await,
        Action::Pin => {
            if let Some(id) = pin_label {
                pin_image(
                    app,
                    id,
                    ScreenRect {
                        width,
                        height,
                        ..rect
                    },
                    bytes,
                )
                .await
            } else {
                Err(not_ready())
            }
        }
    };
    if result.is_ok() {
        // Revoke bytes immediately; let the success reply reach the originating WebView
        // before destroying its HWND. After revocation no repeated finish can be accepted.
        state.on_destroy(window.label());
        let _ = window.hide();
        let app = app.clone();
        let label = window.label().to_owned();
        tauri::async_runtime::spawn(async move {
            tokio::time::sleep(Duration::from_millis(100)).await;
            close(&app, &label, false);
        });
    } else {
        clear_finish(&state, id);
    }
    result
}

fn clear_finish(state: &ScreenshotState, id: &str) {
    if let Some(frame) = state
        .frames()
        .editor
        .as_mut()
        .filter(|frame| frame.id == id)
    {
        frame.finishing = false;
    }
}

// The Windows writer suppresses OS history, cloud upload and recapture. Only the
// final edited PNG is handed to Orava explicitly, after publication succeeds.
#[cfg(any(windows, test))]
fn publish_edited_png(
    bytes: Vec<u8>,
    capture: &Mutex<CaptureContext>,
    settings: &RwLock<AppSettings>,
    publish: impl FnOnce(&[u8]) -> Result<(), IpcError>,
) -> Result<Option<(PreparedClip, bool)>, IpcError> {
    const SOURCE: &str = "Orava Screenshot";
    let permissions = || {
        let prefs = settings
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        (
            !prefs.paused && !source_is_ignored(SOURCE, &prefs.ignored_apps),
            prefs.sync_enabled,
        )
    };
    let (capture_allowed, sync_allowed) = permissions();
    let hash = ContentHash::compute(&bytes);
    let captured_at_ms = current_unix_ms();
    capture
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .echo_guard
        .remember(hash, captured_at_ms);
    // Never hold Orava locks while opening the system clipboard.
    publish(&bytes)?;
    let (still_allowed, still_syncing) = permissions();
    if !capture_allowed || !still_allowed {
        return Ok(None);
    }

    // This is the intentional write, not the listener echo. Reuse the device,
    // policy and clock, but keep the listener's guard armed, including on retries.
    let mut ctx = capture
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let mut intent = CaptureContext::new(ctx.device_id)
        .with_policy(ctx.policy.clone())
        .with_clock(ctx.clock.clone());
    let outcome = prepare(
        RawClip {
            formats: vec![Format::new("image/png", bytes)],
            source_app: Some(SOURCE.to_owned()),
            is_sensitive: false,
            captured_at_ms,
        },
        &mut intent,
    );
    ctx.clock = intent.clock;
    Ok(match outcome {
        CaptureOutcome::New(clip) => Some((clip, sync_allowed && still_syncing)),
        CaptureOutcome::Skip(_) => None,
    })
}

#[cfg(windows)]
async fn copy_clipboard(window: &WebviewWindow, bytes: Vec<u8>) -> Result<(), IpcError> {
    let hwnd = window
        .hwnd()
        .map_err(|_| issue("screenshot_clipboard_failed"))?
        .0 as isize;
    let state = window.state::<AppState>();
    let capture = state.capture_ctx.clone();
    let settings = state.settings.clone();
    let result = tauri::async_runtime::spawn_blocking(move || {
        publish_edited_png(bytes, &capture, &settings, |png| {
            platform::copy_locally(hwnd, png).map_err(|_| issue("screenshot_clipboard_failed"))
        })
    })
    .await
    .map_err(|_| issue("screenshot_clipboard_failed"))??;
    if let Some((prepared, sync_allowed)) = result {
        // Commit locally before closing the editor. A network exchange is never
        // part of the copy result; a storage failure cannot undo a completed paste.
        save_history(window.app_handle(), prepared, sync_allowed).await;
    }
    Ok(())
}

#[cfg(not(windows))]
async fn copy_clipboard(_: &WebviewWindow, _: Vec<u8>) -> Result<(), IpcError> {
    Err(issue("screenshot_unsupported"))
}

#[cfg(windows)]
async fn save_history(app: &AppHandle, prepared: PreparedClip, sync_allowed: bool) {
    let state = app.state::<AppState>();
    let for_sync = sync_allowed.then(|| prepared.clone());
    let Ok(inserted) = state.store.insert(prepared).await else {
        tracing::warn!("screenshot copied; local history unavailable");
        return;
    };
    let _ = app.emit(
        "clips_changed",
        ClipsChangedEvent {
            id: inserted.summary.id.to_string(),
            deduped: inserted.deduped,
        },
    );
    let Some(prepared) = for_sync else { return };
    let sync = state.sync.engine.clone();
    let settings = state.settings.clone();
    tauri::async_runtime::spawn(async move {
        let allowed = {
            let prefs = settings
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            prefs.sync_enabled && !prefs.paused
        };
        if !allowed {
            return;
        }
        let result = if inserted.deduped {
            sync.record_local_meta(
                inserted.summary.id,
                orava_sync::MetaField::Touched,
                prepared.created_hlc.to_i64().to_be_bytes().to_vec(),
                prepared.created_hlc,
            )
            .await
            .map(|_| ())
        } else {
            sync.record_local_clip(&prepared).await.map(|_| ())
        };
        if result.is_err() {
            tracing::warn!("screenshot saved locally; sync enqueue failed");
        }
    });
}

async fn pin_image(
    app: &AppHandle,
    id: String,
    rect: ScreenRect,
    bytes: Vec<u8>,
) -> Result<(), IpcError> {
    let state = app.state::<ScreenshotState>();
    let label = label_for(&id, true);
    let (prepared, pending) = tokio::sync::oneshot::channel();
    state.frames().pins.insert(
        label.clone(),
        Frame {
            id,
            rect,
            image: bytes.into(),
            initial_selection: None,
            expires: None,
            ready: false,
            finishing: false,
            prepared: Some(pending),
        },
    );
    if let Err(error) = build_window(app, &label, rect, true).await {
        close(app, &label, true);
        return Err(error);
    }
    let _ = prepared.send(());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(id: &str, expires: Option<Instant>, image: &[u8]) -> Frame {
        Frame {
            id: id.to_owned(),
            rect: ScreenRect {
                x: -32,
                y: -23,
                width: 6,
                height: 4,
            },
            image: Arc::from(image),
            initial_selection: None,
            expires,
            ready: true,
            finishing: false,
            prepared: None,
        }
    }

    #[test]
    fn opening_lease_blocks_second_capture_and_panel_show_until_release() {
        let broker = ScreenshotState::default();
        assert!(!broker.panel_show_blocked());
        let Ok(lease) = broker.begin_capture() else {
            panic!("initial lease unavailable");
        };
        let permit = Arc::clone(&lease.permit);
        assert!(broker.panel_show_blocked());
        assert!(broker.begin_capture().is_err());
        drop(lease);
        assert!(!permit.load(Ordering::Acquire));
        assert!(!broker.panel_show_blocked());
        assert!(broker.begin_capture().is_ok());
    }

    #[test]
    fn draft_and_pin_bytes_require_their_exact_owner_and_token() {
        let broker = ScreenshotState::default();
        broker.frames().editor = Some(fixture(
            "a",
            Some(Instant::now() + DRAFT_TTL),
            b"fake-draft",
        ));
        broker
            .frames()
            .pins
            .insert(label_for("p", true), fixture("p", None, b"fake-pin"));
        for label in [
            "panel",
            "settings",
            "screenshot_a-extra",
            "screenshot_other",
        ] {
            assert!(broker.read_image(label, "a").is_none());
        }
        assert!(broker.read_image("screenshot_a", "p").is_none());
        assert!(broker.read_image("screenshot_pin_p", "a").is_none());
        assert!(broker.frames().read("screenshot_pin_p", false).is_none());
        assert!(broker.frames().read("screenshot_a", true).is_none());
        assert_eq!(
            broker.read_image("screenshot_a", "a").as_deref(),
            Some(b"fake-draft".as_slice())
        );
        assert_eq!(
            broker.read_image("screenshot_pin_p", "p").as_deref(),
            Some(b"fake-pin".as_slice())
        );
    }

    #[test]
    fn early_ready_claim_is_exclusive_and_cancellation_revokes_reveal() {
        let broker = ScreenshotState::default();
        let (send, pending) = tokio::sync::oneshot::channel();
        let mut frame = fixture("a", Some(Instant::now() + DRAFT_TTL), b"draft");
        frame.ready = false;
        frame.prepared = Some(pending);
        let mut frames = broker.frames();
        frames.editor = Some(frame);
        let label = "screenshot_a";
        assert!(frames.claim_ready(label, "wrong", false).is_err());
        let Ok((_, mut pending)) = frames.claim_ready(label, "a", false) else {
            panic!("expected claim")
        };
        assert!(frames.claim_ready(label, "a", false).is_err());
        assert!(frames.selected(label).is_some_and(|(f, _)| !f.ready));
        assert!(pending.try_recv().is_err());
        drop(frames);
        broker.on_destroy(label);
        assert!(send.send(()).is_ok());
        assert!(pending.try_recv().is_ok());
        assert!(broker.frames().matching_mut(label, "a", false).is_err());
    }

    #[test]
    fn expired_or_destroyed_editor_cannot_keep_resource_or_remove_other_pins() {
        let broker = ScreenshotState::default();
        broker.frames().editor = Some(fixture("a", Some(Instant::now()), b"fake-draft"));
        broker
            .frames()
            .pins
            .insert(label_for("p", true), fixture("p", None, b"fake-pin"));
        assert!(broker.read_image("screenshot_a", "a").is_none());
        broker.on_destroy("screenshot_unrelated");
        assert!(broker.frames().editor.is_some());
        broker.on_destroy("screenshot_a");
        assert!(broker.frames().editor.is_none());
        assert!(broker.read_image("screenshot_pin_p", "p").is_some());
        broker.on_destroy("screenshot_pin_p");
        assert!(broker.frames().pins.is_empty());
    }

    #[test]
    fn webview_roles_cannot_invoke_ordinary_history_or_each_other() {
        for command in [
            "clips_get",
            "clips_copy",
            "settings_set",
            "screenshot_start",
            "screenshot_pin_session",
        ] {
            assert!(!allows_app_ipc("screenshot_a", command));
        }
        for command in [
            "clips_get",
            "settings_get",
            "screenshot_finish",
            "screenshot_session",
        ] {
            assert!(!allows_app_ipc("screenshot_pin_p", command));
        }
        assert!(allows_app_ipc("panel", "screenshot_start"));
        assert!(allows_app_ipc("screenshot_a", "screenshot_finish"));
        assert!(allows_app_ipc("screenshot_pin_p", "screenshot_pin_close"));
        for owner in ["settings", "panel", "screenshot_a"] {
            assert!(!allows_app_ipc(owner, "screenshot_pin_transform"));
        }
        assert!(allows_app_ipc(
            "screenshot_pin_p",
            "screenshot_pin_transform"
        ));
    }

    fn context() -> Mutex<CaptureContext> {
        Mutex::new(CaptureContext::new(orava_core::DeviceId::from_bytes(
            [22; 32],
        )))
    }

    #[test]
    fn copy_publishes_once_and_blocks_listener_echo() {
        let capture = context();
        let settings = RwLock::new(AppSettings {
            sync_enabled: false,
            ..AppSettings::default()
        });
        let data = b"synthetic edited PNG".to_vec();
        let mut writes = 0;
        let result = publish_edited_png(data.clone(), &capture, &settings, |png| {
            assert_eq!(png, data);
            writes += 1;
            let Ok(mut ctx) = capture.try_lock() else {
                panic!("writer cannot hold the capture lock")
            };
            let echo = RawClip {
                formats: vec![Format::new("image/png", png.to_vec())],
                source_app: None,
                is_sensitive: false,
                captured_at_ms: current_unix_ms(),
            };
            assert!(matches!(
                prepare(echo, &mut ctx),
                CaptureOutcome::Skip(orava_core::SkipReason::Echo)
            ));
            Ok(())
        });
        let Ok(Some((clip, sync))) = result else {
            panic!("expected one local history insert")
        };
        assert_eq!(writes, 1);
        assert_eq!(clip.formats[0].bytes, data);
        assert!(!sync);
    }

    #[test]
    fn failed_publish_never_saves_or_enqueues_but_retry_is_allowed() {
        let capture = context();
        let settings = RwLock::new(AppSettings {
            sync_enabled: true,
            ..AppSettings::default()
        });
        let data = b"retry".to_vec();
        assert!(
            publish_edited_png(data.clone(), &capture, &settings, |_| Err(issue("busy"))).is_err()
        );
        assert!(matches!(
            publish_edited_png(data, &capture, &settings, |_| Ok(())),
            Ok(Some((_, true)))
        ));
    }

    #[test]
    fn paused_ignored_or_disabled_while_copying_cannot_leak_history_or_sync() {
        let capture = context();
        for prefs in [
            AppSettings {
                paused: true,
                ..AppSettings::default()
            },
            AppSettings {
                ignored_apps: vec!["Orava Screenshot".into()],
                ..AppSettings::default()
            },
        ] {
            let mut written = false;
            let outcome = publish_edited_png(vec![1], &capture, &RwLock::new(prefs), |_| {
                written = true;
                Ok(())
            });
            assert!(written && matches!(outcome, Ok(None)));
        }
        let settings = RwLock::new(AppSettings {
            sync_enabled: true,
            ..AppSettings::default()
        });
        let outcome = publish_edited_png(vec![2], &capture, &settings, |_| {
            settings
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .sync_enabled = false;
            Ok(())
        });
        assert!(matches!(outcome, Ok(Some((_, false)))));
        let outcome = publish_edited_png(vec![3], &capture, &settings, |_| {
            settings
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .paused = true;
            Ok(())
        });
        assert!(matches!(outcome, Ok(None)));
    }

    #[test]
    fn unknown_dispositions_cannot_default_to_history() {
        for value in ["", "local", "history", "History", "clipboard,history"] {
            assert!(Action::parse(value).is_none());
        }
        assert!(matches!(
            Action::parse("clipboard"),
            Some(Action::Clipboard)
        ));
        assert!(matches!(Action::parse("pin"), Some(Action::Pin)));
    }
}
