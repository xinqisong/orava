//! 非 Windows 平台（macOS / Linux）的 `clipboard-rs` 通用后备实现，
//! 确保跨平台编译与基本读写可用，后续再分别补齐各平台原生敏感标记与自动回贴优化。

use std::sync::mpsc::Sender;
use std::thread;

use clipboard_rs::{ClipboardHandler, ClipboardWatcher, ClipboardWatcherContext};
use orava_core::{PlatformError, RawClip, WatchHandle};

use crate::codec::{current_unix_ms, read_formats};

struct Handler {
    tx: Sender<RawClip>,
}

impl ClipboardHandler for Handler {
    fn on_clipboard_change(&mut self) {
        if let Ok(formats) = read_formats()
            && !formats.is_empty()
        {
            let _ = self.tx.send(RawClip {
                formats,
                source_app: None,
                is_sensitive: false,
                captured_at_ms: current_unix_ms(),
            });
        }
    }
}

pub fn start_watcher(tx: Sender<RawClip>) -> Result<WatchHandle, PlatformError> {
    let mut watcher =
        ClipboardWatcherContext::new().map_err(|e| PlatformError::WatchFailed(e.to_string()))?;
    let shutdown = watcher.add_handler(Handler { tx }).get_shutdown_channel();

    let join = thread::Builder::new()
        .name("orava-clipboard-watcher".to_owned())
        .spawn(move || {
            watcher.start_watch();
        })
        .map_err(|e| PlatformError::WatchFailed(e.to_string()))?;

    Ok(WatchHandle::new(move || {
        shutdown.stop();
        let _ = join.join();
    }))
}

#[derive(Default)]
pub struct FallbackPaster;

impl FallbackPaster {
    pub fn remember_target(&self) {}

    pub fn paste_into_target(&self) -> Result<(), PlatformError> {
        Err(PlatformError::Unavailable(
            "auto-paste is not yet implemented on this platform".to_owned(),
        ))
    }
}
