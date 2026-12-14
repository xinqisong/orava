//! A single ephemeral capture and explicitly pinned results, scoped to their own WebViews.
mod pin;

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use orava_core::{CaptureOutcome, ClipId, Format, RawClip, prepare};
use orava_platform::screenshot::{
    self as platform, PNG_MAX, ScreenFrame, ScreenRect, ScreenshotError,
};
#[cfg(target_os = "windows")]
type CapturePlacement = orava_platform::capture_placement::ParkedPanel;
#[cfg(not(target_os = "windows"))]
struct CapturePlacement;
use serde::Serialize;
use specta::Type;
use tauri::ipc::{InvokeBody, Request};
use tauri::{
    AppHandle, Emitter, Manager, PhysicalPosition, PhysicalSize, WebviewUrl, WebviewWindow,
    WebviewWindowBuilder,
};

use crate::error::IpcError;
use crate::state::{AppState, ClipsChangedEvent, current_unix_ms};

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
    opening: bool,
    editor: Option<Frame>,
    pins: HashMap<String, Frame>,
}

#[derive(Clone)]
struct Frame {
    id: String,
    rect: ScreenRect,
    image: Arc<[u8]>,
    expires: Option<Instant>,
    ready: bool,
    finishing: bool,
}

#[derive(Debug, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct ScreenshotSession {
    id: String,
    width: u32,
    height: u32,
    image_url: String,
}

impl Frame {
    fn session(&self) -> ScreenshotSession {
        ScreenshotSession {
            id: self.id.clone(),
            width: self.rect.width,
            height: self.rect.height,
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
    begin(window.app_handle()).await
}

pub(crate) fn launch(app: &AppHandle) {
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        if let Err(error) = begin(&app).await {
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

async fn begin(app: &AppHandle) -> Result<(), IpcError> {
    if !cfg!(windows) {
        return Err(issue("screenshot_unsupported"));
    }
    // Hold the opening lease throughout native hide, composition, and pixel transfer.
    let state = app.state::<ScreenshotState>();
    let opening = state.begin_capture()?;
    let parked = request_capture_panel_hide(app, Arc::clone(&opening.permit)).await?;
    let permit = Arc::clone(&opening.permit);
    let failed = || issue("screenshot_capture_failed");
    let frame = tokio::time::timeout(
        CAPTURE_TIMEOUT,
        tauri::async_runtime::spawn_blocking(move || read_parked_desktop(parked, &permit)),
    )
    .await
    .map_err(|_| failed())?
    .map_err(|_| failed())?
    .map_err(|_| failed())?;
    let (label, rect) = {
        let mut frames = state.frames();
        let rect = frame.rect;
        let id = ClipId::new_v7(current_unix_ms()).to_string();
        let label = label_for(&id, false);
        frames.editor = Some(Frame {
            id,
            rect,
            image: frame.bmp.into(),
            expires: Some(Instant::now() + DRAFT_TTL),
            ready: false,
            finishing: false,
        });
        (label, rect)
    };
    if let Err(err) = build_window(app, &label, rect, false) {
        close(app, &label, false);
        return Err(err);
    }
    arm_expiration(app, label, false);
    Ok(())
}

fn build_window(app: &AppHandle, label: &str, rect: ScreenRect, pin: bool) -> Result<(), IpcError> {
    let page = if pin {
        "windows/screenshot-pin/index.html"
    } else {
        "windows/screenshot/index.html"
    };
    let window = WebviewWindowBuilder::new(app, label, WebviewUrl::App(page.into()))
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
        .focused(false)
        .build()
        .map_err(|_| issue("screenshot_window_failed"))?;
    if pin {
        if let Err(error) = pin::initialize(&window, rect) {
            let _ = window.destroy();
            return Err(error);
        }
        return Ok(());
    }
    let sized = window
        .set_position(PhysicalPosition::new(rect.x, rect.y))
        .and_then(|_| window.set_size(PhysicalSize::new(rect.width, rect.height)))
        // Moving across DPI domains can cause Windows to adjust the first position.
        .and_then(|_| window.set_position(PhysicalPosition::new(rect.x, rect.y)));
    if sized.is_err() {
        let _ = window.destroy();
        return Err(issue("screenshot_window_failed"));
    }
    Ok(())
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
    if let Some(window) = app.get_webview_window(label) {
        let _ = window.destroy();
    }
}

fn ready(window: &WebviewWindow, id: &str, pin: bool) -> Result<(), IpcError> {
    let state = window.state::<ScreenshotState>();
    {
        let mut frames = state.frames();
        let (frame, is_pin) = frames.selected(window.label()).ok_or_else(not_ready)?;
        if frame.id != id || is_pin != pin || frame.ready {
            return Err(not_ready());
        }
        let frame = if pin {
            frames.pins.get_mut(window.label())
        } else {
            frames.editor.as_mut()
        }
        .ok_or_else(not_ready)?;
        frame.ready = true;
    }
    if window.show().and_then(|_| window.set_focus()).is_err() {
        close(window.app_handle(), window.label(), pin);
        return Err(issue("screenshot_window_failed"));
    }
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
    ready(&window, &id, false)
}

#[tauri::command]
pub async fn screenshot_pin_ready(window: WebviewWindow, id: String) -> Result<(), IpcError> {
    ready(&window, &id, true)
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
    History,
    Pin,
}

impl Action {
    fn parse(value: &str) -> Option<Self> {
        match value {
            "clipboard" => Some(Self::Clipboard),
            "history" => Some(Self::History),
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
        Action::History => save_history(app, bytes).await,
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

#[cfg(windows)]
async fn copy_clipboard(window: &WebviewWindow, bytes: Vec<u8>) -> Result<(), IpcError> {
    let hwnd = window
        .hwnd()
        .map_err(|_| issue("screenshot_clipboard_failed"))?
        .0 as isize;
    tauri::async_runtime::spawn_blocking(move || platform::copy_locally(hwnd, &bytes))
        .await
        .map_err(|_| issue("screenshot_clipboard_failed"))?
        .map_err(|_| issue("screenshot_clipboard_failed"))
}

#[cfg(not(windows))]
async fn copy_clipboard(_: &WebviewWindow, _: Vec<u8>) -> Result<(), IpcError> {
    Err(issue("screenshot_unsupported"))
}

async fn save_history(app: &AppHandle, bytes: Vec<u8>) -> Result<(), IpcError> {
    let state = app.state::<AppState>();
    let outcome = {
        let mut cx = state
            .capture_ctx
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        prepare(
            RawClip {
                formats: vec![Format::new("image/png", bytes)],
                source_app: Some("Orava Screenshot".to_owned()),
                is_sensitive: false,
                captured_at_ms: current_unix_ms(),
            },
            &mut cx,
        )
    };
    let CaptureOutcome::New(prepared) = outcome else {
        return Err(issue("screenshot_history_rejected"));
    };
    let sync_enabled = state
        .settings
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .sync_enabled;
    let for_sync = sync_enabled.then(|| prepared.clone());
    let inserted = state
        .store
        .insert(prepared)
        .await
        .map_err(|_| IpcError::Storage("screenshot_history_failed".to_owned()))?;
    let _ = app.emit(
        "clips_changed",
        ClipsChangedEvent {
            id: inserted.summary.id.to_string(),
            deduped: inserted.deduped,
        },
    );
    if let Some(prepared) = for_sync {
        let sync = &state.sync.engine;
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
    }
    Ok(())
}

fn pin_image(
    app: &AppHandle,
    id: String,
    rect: ScreenRect,
    bytes: Vec<u8>,
) -> Result<(), IpcError> {
    let state = app.state::<ScreenshotState>();
    let label = label_for(&id, true);
    state.frames().pins.insert(
        label.clone(),
        Frame {
            id,
            rect,
            image: bytes.into(),
            expires: None,
            ready: false,
            finishing: false,
        },
    );
    if let Err(error) = build_window(app, &label, rect, true) {
        close(app, &label, true);
        return Err(error);
    }
    arm_expiration(app, label, true);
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
            expires,
            ready: true,
            finishing: false,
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

    #[test]
    fn unknown_dispositions_cannot_default_to_history() {
        for value in ["", "local", "History", "clipboard,history"] {
            assert!(Action::parse(value).is_none());
        }
        assert!(matches!(
            Action::parse("clipboard"),
            Some(Action::Clipboard)
        ));
        assert!(matches!(Action::parse("history"), Some(Action::History)));
        assert!(matches!(Action::parse("pin"), Some(Action::Pin)));
    }
}
