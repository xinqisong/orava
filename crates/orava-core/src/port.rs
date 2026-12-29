//! 平台端口 trait 定义：仅在真正存在多个实现（Win / macOS / X11 / Wayland + 测试替身）的边界抽象接口。
//!
//! 实现位于 `orava-platform`（真实系统实现）和 `orava-core::fake`（内存测试替身）。

use std::fmt;
use std::sync::mpsc::Sender;

use thiserror::Error;

use crate::model::{Format, RawClip};

/// 平台剪贴板与回贴操作错误（禁止包含任何剪贴板原文内容）。
#[derive(Debug, Error, Clone, Eq, PartialEq)]
pub enum PlatformError {
    #[error("operation unsupported on this platform")]
    Unsupported,
    #[error("clipboard backend unavailable: {0}")]
    Unavailable(String),
    #[error("missing required platform permission: {0}")]
    PermissionDenied(String),
    #[error("failed to start clipboard watcher: {0}")]
    WatchFailed(String),
    #[error("failed to read clipboard: {0}")]
    ReadFailed(String),
    #[error("failed to write clipboard: {0}")]
    WriteFailed(String),
    #[error("failed to paste into target window: {0}")]
    PasteFailed(String),
}

/// 剪贴板监听句柄；被 `drop` 时自动通知底层监听线程停止并释放资源。
pub struct WatchHandle {
    on_drop: Option<Box<dyn FnOnce() + Send>>,
}

impl WatchHandle {
    /// 创建一个带有停止回调的监听句柄。
    pub fn new(on_drop: impl FnOnce() + Send + 'static) -> Self {
        Self {
            on_drop: Some(Box::new(on_drop)),
        }
    }

    /// 显式停止监听（等价于 `drop(handle)`）。
    pub fn stop(mut self) {
        if let Some(f) = self.on_drop.take() {
            f();
        }
    }
}

impl Drop for WatchHandle {
    fn drop(&mut self) {
        if let Some(f) = self.on_drop.take() {
            f();
        }
    }
}

impl fmt::Debug for WatchHandle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WatchHandle")
            .field("active", &self.on_drop.is_some())
            .finish()
    }
}

/// 剪贴板监听端口：每次系统剪贴板变化时向通道送出一个 [`RawClip`]。
pub trait ClipboardSource: Send {
    /// 开始监听，返回的 [`WatchHandle`] 被 drop 时停止监听。
    fn watch(&self, tx: Sender<RawClip>) -> Result<WatchHandle, PlatformError>;
}

/// 剪贴板写入端口：将指定格式集合写回系统剪贴板。
pub trait ClipboardSink: Send + Sync {
    fn write(&self, formats: &[Format]) -> Result<(), PlatformError>;
}

/// 自动回贴端口（M1 接入实现）：呼出面板前记住前台窗口，选中后将焦点归还并模拟粘贴。
pub trait Paster: Send + Sync {
    fn remember_target(&self);
    fn paste_into_target(&self) -> Result<(), PlatformError>;
}
