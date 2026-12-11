//! 内存模拟剪贴板（`FakeClipboard`），供单元测试与 app 层集成测试使用。
//!
//! 仅在测试或开启 `fake` feature 时编译。

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex, MutexGuard};

use crate::model::{Format, RawClip};
use crate::port::{ClipboardSink, ClipboardSource, Paster, PlatformError, WatchHandle};

#[derive(Default)]
struct State {
    watcher: Option<Sender<RawClip>>,
    written: Vec<Vec<Format>>,
    remember_count: usize,
    paste_count: usize,
    fail_write: Option<PlatformError>,
    fail_paste: Option<PlatformError>,
}

/// 可克隆的内存剪贴板替身，实现 [`ClipboardSource`]、[`ClipboardSink`] 与 [`Paster`]。
#[derive(Clone, Default)]
pub struct FakeClipboard {
    state: Arc<Mutex<State>>,
}

impl FakeClipboard {
    pub fn new() -> Self {
        Self::default()
    }

    /// 模拟用户复制事件并推送到当前活跃监听器；若尚未监听或通道已断开则返回 `false`。
    pub fn simulate_copy(&self, clip: RawClip) -> bool {
        let tx = {
            let guard = lock_state(&self.state);
            guard.watcher.clone()
        };
        tx.is_some_and(|sender| sender.send(clip).is_ok())
    }

    /// 返回当前是否有活跃的监听订阅者。
    pub fn has_watcher(&self) -> bool {
        lock_state(&self.state).watcher.is_some()
    }

    /// 返回历次通过 [`ClipboardSink::write`] 写入的格式记录。
    pub fn written_history(&self) -> Vec<Vec<Format>> {
        lock_state(&self.state).written.clone()
    }

    /// 返回 [`Paster::remember_target`] 被调用的次数。
    pub fn remember_count(&self) -> usize {
        lock_state(&self.state).remember_count
    }

    /// 返回 [`Paster::paste_into_target`] 成功执行的次数。
    pub fn paste_count(&self) -> usize {
        lock_state(&self.state).paste_count
    }

    /// 注入写入错误以测试失败分支。
    pub fn set_write_error(&self, err: Option<PlatformError>) {
        lock_state(&self.state).fail_write = err;
    }

    /// 注入回贴错误以测试权限缺失等失败分支。
    pub fn set_paste_error(&self, err: Option<PlatformError>) {
        lock_state(&self.state).fail_paste = err;
    }
}

impl ClipboardSource for FakeClipboard {
    fn watch(&self, tx: Sender<RawClip>) -> Result<WatchHandle, PlatformError> {
        {
            let mut guard = lock_state(&self.state);
            guard.watcher = Some(tx);
        }

        let state = Arc::clone(&self.state);
        let stopped = Arc::new(AtomicBool::new(false));
        Ok(WatchHandle::new(move || {
            if !stopped.swap(true, Ordering::SeqCst) {
                let mut guard = lock_state(&state);
                guard.watcher = None;
            }
        }))
    }
}

impl ClipboardSink for FakeClipboard {
    fn write(&self, formats: &[Format]) -> Result<(), PlatformError> {
        let mut guard = lock_state(&self.state);
        if let Some(err) = guard.fail_write.clone() {
            return Err(err);
        }
        guard.written.push(formats.to_vec());
        Ok(())
    }
}

impl Paster for FakeClipboard {
    fn remember_target(&self) {
        lock_state(&self.state).remember_count += 1;
    }

    fn paste_into_target(&self) -> Result<(), PlatformError> {
        let mut guard = lock_state(&self.state);
        if let Some(err) = guard.fail_paste.clone() {
            return Err(err);
        }
        guard.paste_count += 1;
        Ok(())
    }
}

fn lock_state(mutex: &Mutex<State>) -> MutexGuard<'_, State> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}
