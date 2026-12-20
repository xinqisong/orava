//! 全局呼出键。旧键保持有效直到新键已注册且设置已落盘。

use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use orava_store::Store;
use tauri::{AppHandle, Emitter, Listener, Manager};
use tauri_plugin_global_shortcut::{Code, GlobalShortcutExt, Modifiers, Shortcut, ShortcutState};

use crate::error::IpcError;
use crate::panel;
use crate::state::{AppSettings, AppState, SETTINGS_KEY};

#[derive(Default)]
pub(crate) struct Runtime {
    active: Mutex<Bindings>,
    recording_until: Mutex<Option<Instant>>,
    // 设置页和托盘都能写同一条 SQLite 记录，串行化整个读改写流程。
    pub(crate) writer: tokio::sync::Mutex<()>,
    // 统计在途的 settings_patch 请求，确保设置窗口关闭瞬间不丢弃刚提交的保存。
    in_flight_patches: AtomicUsize,
    patches_drained: tokio::sync::Notify,
}

pub(crate) struct SettingsPatchGuard<'a> {
    runtime: &'a Runtime,
}

impl Drop for SettingsPatchGuard<'_> {
    fn drop(&mut self) {
        if self
            .runtime
            .in_flight_patches
            .fetch_sub(1, Ordering::AcqRel)
            == 1
        {
            self.runtime.patches_drained.notify_waiters();
        }
    }
}

impl Runtime {
    pub(crate) fn begin_settings_patch(&self) -> SettingsPatchGuard<'_> {
        self.in_flight_patches.fetch_add(1, Ordering::AcqRel);
        SettingsPatchGuard { runtime: self }
    }

    pub(crate) fn has_in_flight_patches(&self) -> bool {
        self.in_flight_patches.load(Ordering::Acquire) > 0
    }

    pub(crate) async fn wait_patches_drained(&self) {
        loop {
            let notified = self.patches_drained.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if !self.has_in_flight_patches() {
                return;
            }
            notified.await;
        }
    }
}

#[derive(Default, Clone, Copy)]
struct Bindings {
    panel: Option<Shortcut>,
    screenshot: Option<Shortcut>,
}

impl Bindings {
    fn keys(self) -> impl Iterator<Item = Shortcut> {
        self.panel.into_iter().chain(self.screenshot)
    }

    fn target(self, chord: Shortcut) -> Option<&'static str> {
        if self.panel == Some(chord) {
            Some("panel")
        } else if self.screenshot == Some(chord) {
            Some("screenshot")
        } else {
            None
        }
    }
}

fn parse(raw: &str) -> Result<Shortcut, IpcError> {
    use Code::*;
    let invalid = || IpcError::InvalidArgument("invalid shortcut".into());
    if raw.is_empty() || raw.len() > 64 || !raw.is_ascii() {
        return Err(invalid());
    }
    let chord = raw.trim().parse::<Shortcut>().map_err(|_| invalid())?;
    let mods = chord.mods;
    let key = chord.key;
    let mac = orava_platform::platform_name() == "macos";
    let primary = mods.intersects(Modifiers::CONTROL | Modifiers::SUPER);
    let alt = mods.contains(Modifiers::ALT);
    let shift = mods.contains(Modifiers::SHIFT);
    // 插件解析时会折叠重复修饰键；拒绝不完整组合、Win 组合及单 Shift。
    if (!primary && !alt)
        || (!mac && mods.contains(Modifiers::SUPER))
        || raw.matches('+').count() != mods.bits().count_ones() as usize
    {
        return Err(invalid());
    }
    // 非打印键里只接受 F1..F11。排除输入法、窗口管理、调试器与面板内部快捷键。
    let supported = matches!(
        key,
        KeyA | KeyB
            | KeyC
            | KeyD
            | KeyE
            | KeyF
            | KeyG
            | KeyH
            | KeyI
            | KeyJ
            | KeyK
            | KeyL
            | KeyM
            | KeyN
            | KeyO
            | KeyP
            | KeyQ
            | KeyR
            | KeyS
            | KeyT
            | KeyU
            | KeyV
            | KeyW
            | KeyX
            | KeyY
            | KeyZ
            | Digit0
            | Digit1
            | Digit2
            | Digit3
            | Digit4
            | Digit5
            | Digit6
            | Digit7
            | Digit8
            | Digit9
            | Backquote
            | Backslash
            | BracketLeft
            | BracketRight
            | Comma
            | Equal
            | Minus
            | Period
            | Quote
            | Semicolon
            | Slash
            | F1
            | F2
            | F3
            | F4
            | F5
            | F6
            | F7
            | F8
            | F9
            | F10
            | F11
    );
    let panel_key = matches!(
        key,
        KeyC | KeyF
            | KeyP
            | Digit1
            | Digit2
            | Digit3
            | Digit4
            | Digit5
            | Digit6
            | Digit7
            | Digit8
            | Digit9
    );
    let reserved = (alt && key == F4)
        || (primary
            && !alt
            && (panel_key
                || matches!(key, KeyW | KeyQ | F4)
                || (!shift && matches!(key, KeyA | KeyV | KeyX | KeyY | KeyZ | KeyS))))
        || (mac && mods.contains(Modifiers::SUPER) && matches!(key, KeyQ | KeyH | KeyM | KeyW))
        || (orava_platform::platform_name() == "linux"
            && primary
            && alt
            && matches!(key, F1 | F2 | F3 | F4 | F5 | F6 | F7 | F8 | F9 | F10 | F11));
    if !supported || reserved {
        return Err(invalid());
    }
    Ok(chord)
}

trait Registry {
    fn register(&self, key: Shortcut) -> Result<(), IpcError>;
    fn release(&self, key: Shortcut) -> Result<(), IpcError>;
}

impl Registry for AppHandle {
    fn register(&self, key: Shortcut) -> Result<(), IpcError> {
        let manager = self.global_shortcut();
        if manager.is_registered(key) {
            return Err(IpcError::Platform("shortcut in use".into()));
        }
        manager
            .on_shortcut(key, |app, chord, event| {
                let runtime = app.state::<Runtime>();
                if event.state != ShortcutState::Pressed {
                    return;
                }
                let Some(target) = runtime.bindings().target(*chord) else {
                    return;
                };
                // 已绑定的组合键在 Windows 上可能不产生 WebView keydown；只向录制窗口回送“当前键”。
                if runtime.recording(Instant::now())
                    && let Some(window) = app.get_webview_window("settings")
                    && window.is_focused().unwrap_or(false)
                {
                    if let Err(error) = window.emit_to("settings", "shortcut_current", target) {
                        tracing::warn!(%error, "could not notify shortcut recorder");
                    }
                    return;
                }
                if target == "screenshot" {
                    crate::screenshot::launch(app);
                } else {
                    panel::toggle_panel(app);
                }
            })
            .map_err(|error| {
                tracing::warn!(%error, "global shortcut unavailable");
                IpcError::Platform("shortcut unavailable".into())
            })
    }

    fn release(&self, key: Shortcut) -> Result<(), IpcError> {
        self.global_shortcut().unregister(key).map_err(|error| {
            tracing::warn!(%error, "failed to release global shortcut");
            IpcError::Platform("shortcut release failed".into())
        })
    }
}

impl Runtime {
    fn bindings(&self) -> Bindings {
        *self
            .active
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn active(&self) -> Option<Shortcut> {
        self.bindings().panel
    }

    fn activate(&self, keys: Bindings) {
        *self
            .active
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = keys;
    }

    fn recording(&self, now: Instant) -> bool {
        self.recording_until
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .is_some_and(|until| until > now)
    }

    fn set_recording(&self, enabled: bool) {
        // 前端 30 秒后自动取消，额外上限用于窗口崩溃或热更新未送达取消事件时兜底。
        *self
            .recording_until
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) =
            enabled.then(|| Instant::now() + Duration::from_secs(32));
    }

    fn start(&self, registry: &impl Registry, raw: &str) -> Result<(), IpcError> {
        let key = parse(raw)?;
        registry.register(key)?;
        self.activate(Bindings {
            panel: Some(key),
            ..self.bindings()
        });
        Ok(())
    }

    async fn save<'a, F: Future<Output = Result<(), IpcError>>>(
        &self,
        registry: &impl Registry,
        prev: &'a AppSettings,
        next: &'a AppSettings,
        mut write: impl FnMut(&'a AppSettings) -> F,
    ) -> Result<(), IpcError> {
        let current = self.bindings();
        let retry = prev == next;
        let panel = if prev.shortcut != next.shortcut || (retry && current.panel.is_none()) {
            Some(parse(&next.shortcut)?)
        } else {
            current.panel
        };
        let screenshot = if cfg!(windows)
            && (prev.screenshot_shortcut != next.screenshot_shortcut
                || (retry && current.screenshot.is_none()))
        {
            next.screenshot_shortcut.as_deref().map(parse).transpose()?
        } else {
            current.screenshot
        };
        if let Some(raw) = next.screenshot_shortcut.as_deref()
            && cfg!(windows)
            && parse(raw)? == parse(&next.shortcut)?
        {
            return Err(IpcError::Platform("shortcut in use".into()));
        }
        let next_keys = Bindings { panel, screenshot };
        let mut acquired = Vec::with_capacity(2);
        for key in next_keys
            .keys()
            .filter(|key| current.target(*key).is_none())
        {
            if let Err(error) = registry.register(key) {
                release_candidates(registry, acquired);
                return Err(error);
            }
            acquired.push(key);
        }
        if let Err(error) = write(next).await {
            release_candidates(registry, acquired);
            return Err(error);
        }

        let mut released = Vec::with_capacity(2);
        for old in current
            .keys()
            .filter(|key| next_keys.target(*key).is_none())
        {
            if let Err(error) = registry.release(old) {
                if write(prev).await.is_ok() {
                    let mut restored = current;
                    for key in released {
                        if registry.register(key).is_err() {
                            tracing::error!("previous shortcut could not be restored");
                            if restored.panel == Some(key) {
                                restored.panel = None;
                            }
                            if restored.screenshot == Some(key) {
                                restored.screenshot = None;
                            }
                        }
                    }
                    self.activate(restored);
                    release_candidates(registry, acquired);
                    return Err(error);
                }
                // Disk still reflects the new settings. A stale system registration is
                // inert because dispatch checks the live destination table.
                tracing::error!("could not roll back saved shortcuts after release failure");
                break;
            }
            released.push(old);
        }
        self.activate(next_keys);
        Ok(())
    }
}

fn release_candidates(registry: &impl Registry, candidates: Vec<Shortcut>) {
    for key in candidates {
        if let Err(error) = registry.release(key) {
            tracing::warn!(%error, "candidate shortcut cleanup failed");
        }
    }
}

pub(crate) fn install(app: &AppHandle, raw: &str, screenshot: Option<&str>) {
    app.manage(Runtime::default());
    let handle = app.clone();
    app.listen("shortcut_recording", move |event| {
        handle
            .state::<Runtime>()
            .set_recording(event.payload() == "true");
    });
    if let Err(error) = app.state::<Runtime>().start(app, raw) {
        tracing::warn!(%error, "failed to register initial global shortcut");
        *app.state::<AppState>()
            .shortcut_error
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(error.to_string());
    }
    if cfg!(windows)
        && let Some(raw) = screenshot
        && let Err(error) = install_screenshot(app, raw)
    {
        *app.state::<AppState>()
            .screenshot_shortcut_error
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(error.to_string());
    }
}

fn install_screenshot(app: &AppHandle, raw: &str) -> Result<(), IpcError> {
    let runtime = app.state::<Runtime>();
    let mut bindings = runtime.bindings();
    let key = parse(raw)?;
    if bindings.panel == Some(key) {
        return Err(IpcError::Platform("shortcut in use".into()));
    }
    app.register(key)?;
    bindings.screenshot = Some(key);
    runtime.activate(bindings);
    Ok(())
}

async fn persist(store: &Store, settings: &AppSettings) -> Result<(), IpcError> {
    let json = serde_json::to_string(settings).map_err(|e| IpcError::Internal(e.to_string()))?;
    store
        .set_setting(SETTINGS_KEY, json)
        .await
        .map_err(|e| IpcError::Storage(e.to_string()))
}

pub(crate) async fn save_settings(
    app: &AppHandle,
    state: &AppState,
    prev: &AppSettings,
    next: &AppSettings,
) -> Result<(), IpcError> {
    let runtime = app.state::<Runtime>();
    runtime
        .save(app, prev, next, |s| persist(&state.store, s))
        .await?;
    if next.screenshot_shortcut.is_none() || runtime.bindings().screenshot.is_some() {
        *state
            .screenshot_shortcut_error
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
    }
    if runtime.active().is_some() {
        *state
            .shortcut_error
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
    }
    Ok(())
}

#[cfg(test)]
mod tests;
