//! Orava 平台适配层：Windows、macOS、X11 与 Wayland 的剪贴板监听、读写、敏感标记识别与来源应用采集。
//!
//! 依赖规则：
//! - 仅依赖 workspace 内的 `orava-core`，并实现其定义的平台端口 trait。
//! - 所有 `#[cfg(target_os = ...)]` 平台差异和必要的 `unsafe` 代码均收口于本 crate；
//!   任何 `unsafe` 块都必须在所在模块显式放行并写明 `// SAFETY:` 注释。

pub mod autostart;
#[cfg(target_os = "windows")]
pub mod capture_placement;
mod codec;
pub mod dock;
#[cfg(not(target_os = "windows"))]
mod fallback;
pub mod parse;
pub mod raster_preview;
pub mod recording;
pub mod screenshot;
pub mod scroll_capture;
pub mod support;
pub mod tray;
pub mod updater;
pub mod window_selection;
#[cfg(target_os = "windows")]
mod windows;

use std::sync::mpsc::Sender;

use orava_core::{
    ClipboardSink, ClipboardSource, Format, Paster, PlatformError, RawClip, WatchHandle,
};

/// 系统剪贴板适配器，实现 [`ClipboardSource`] 与 [`ClipboardSink`]。
#[derive(Debug, Default, Clone)]
pub struct SystemClipboard;

/// 返回当前运行平台的规范名称（用于跨设备同步中展示来源设备平台）。
pub const fn platform_name() -> &'static str {
    #[cfg(target_os = "windows")]
    {
        "windows"
    }
    #[cfg(target_os = "macos")]
    {
        "macos"
    }
    #[cfg(target_os = "linux")]
    {
        "linux"
    }
    #[cfg(not(any(target_os = "windows", target_os = "macos", target_os = "linux")))]
    {
        "unknown"
    }
}

/// 返回当前平台的默认面板呼出全局热键（macOS 为 `CommandOrControl+Shift+V`，Windows / Linux 为 `Alt+V`）。
pub const fn default_toggle_shortcut() -> &'static str {
    #[cfg(target_os = "macos")]
    {
        "CommandOrControl+Shift+V"
    }
    #[cfg(not(target_os = "macos"))]
    {
        "Alt+V"
    }
}

/// 返回当前平台的系统剪贴板实例。
pub fn clipboard() -> Result<SystemClipboard, PlatformError> {
    Ok(SystemClipboard)
}

impl ClipboardSource for SystemClipboard {
    fn watch(&self, tx: Sender<RawClip>) -> Result<WatchHandle, PlatformError> {
        #[cfg(target_os = "windows")]
        {
            windows::start_watcher(tx)
        }
        #[cfg(not(target_os = "windows"))]
        {
            fallback::start_watcher(tx)
        }
    }
}

impl ClipboardSink for SystemClipboard {
    fn write(&self, formats: &[Format]) -> Result<(), PlatformError> {
        codec::write_formats(formats)
    }
}

/// 系统自动回贴适配器，实现 [`Paster`]。
#[derive(Default)]
pub struct SystemPaster {
    #[cfg(target_os = "windows")]
    inner: windows::WindowsPaster,
    #[cfg(not(target_os = "windows"))]
    inner: fallback::FallbackPaster,
}

/// 返回当前平台的自动回贴实例。
pub fn paster() -> SystemPaster {
    SystemPaster::default()
}

impl Paster for SystemPaster {
    fn remember_target(&self) {
        self.inner.remember_target();
    }

    fn paste_into_target(&self) -> Result<(), PlatformError> {
        self.inner.paste_into_target()
    }
}

#[derive(Debug)]
pub struct BackupPickerError;

#[cfg(target_os = "windows")]
mod backup_picker;

#[cfg(target_os = "windows")]
pub use backup_picker::pick_backup_path;

#[cfg(not(target_os = "windows"))]
pub fn pick_backup_path(
    _owner: isize,
    _save: bool,
) -> Result<Option<std::path::PathBuf>, BackupPickerError> {
    Err(BackupPickerError)
}

#[cfg(target_os = "windows")]
mod window_bounds;

#[cfg(target_os = "windows")]
pub use window_bounds::{
    disable_window_transitions, prepare_screenshot_overlay, reveal_screenshot_overlay,
    set_borderless_bounds,
};

pub use recording::set_window_exclude_from_capture;
