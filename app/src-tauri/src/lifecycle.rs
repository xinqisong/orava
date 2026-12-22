//! 统一后台任务注册与优雅退出协调器（P1-07B）。
//!
//! 职责：
//! - 向捕获桥接/消费、同步运行时、信箱轮询/防抖循环分发共享取消信号 [`ShutdownToken`]；
//! - 统一托盘退出、自动更新重启退出与 `RunEvent::ExitRequested` / `Exit` 的关闭顺序；
//! - 在有界总超时预算内等待在途本地捕获/入库与 SQLite 单写线程落盘，超时仅记脱敏告警并继续退出，绝不卡死。

use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use orava_store::Store;
use tauri::{AppHandle, Manager};
use tokio::sync::{mpsc, oneshot, watch};

/// 应用优雅退出的默认总超时预算。
pub const DEFAULT_SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(2);
/// 任务超时退出后，为最终 Store 刷盘保留的最小独立宽限时间。
const MIN_STORE_FLUSH_GRACE: Duration = Duration::from_millis(250);

const STATE_RUNNING: u8 = 0;
const STATE_SHUTTING_DOWN: u8 = 1;
const STATE_READY_TO_EXIT: u8 = 2;

/// 共享取消令牌：任一后台任务可通过 `cancelled()` 或 `is_cancelled()` 观测退出信号。
#[derive(Clone)]
pub struct ShutdownToken {
    rx: Option<watch::Receiver<bool>>,
}

impl ShutdownToken {
    /// 创建一个永不触发的独立令牌（供不涉及应用退出的单元测试复用）。
    pub fn never() -> Self {
        Self { rx: None }
    }

    pub fn is_cancelled(&self) -> bool {
        self.rx.as_ref().is_some_and(|rx| *rx.borrow())
    }

    /// 挂起直到收到退出取消信号（或协调器被释放）。
    pub async fn cancelled(&mut self) {
        let Some(rx) = self.rx.as_mut() else {
            std::future::pending::<()>().await;
            return;
        };
        if *rx.borrow_and_update() {
            return;
        }
        while rx.changed().await.is_ok() {
            if *rx.borrow_and_update() {
                return;
            }
        }
    }
}

/// 优雅退出结果摘要，供日志与单测断言。
#[derive(Debug, Default, Clone, Eq, PartialEq)]
pub struct ShutdownReport {
    pub completed_tasks: Vec<&'static str>,
    pub timed_out_tasks: Vec<&'static str>,
    pub store_flushed: bool,
    pub store_flush_timed_out: bool,
}

enum ManagedEntry {
    TokioTask {
        category: &'static str,
        handle: tokio::task::JoinHandle<()>,
    },
    TauriTask {
        category: &'static str,
        handle: tauri::async_runtime::JoinHandle<()>,
    },
    BlockingThread {
        category: &'static str,
        done_rx: oneshot::Receiver<()>,
        handle: std::thread::JoinHandle<()>,
    },
}

impl ManagedEntry {
    fn category(&self) -> &'static str {
        match self {
            Self::TokioTask { category, .. }
            | Self::TauriTask { category, .. }
            | Self::BlockingThread { category, .. } => category,
        }
    }
}

/// 窗口延迟动作共用代次。检查与消费在同一临界区，旧回调无法清除新请求。
#[derive(Default)]
pub(crate) struct DeferredAction(Mutex<(u64, bool)>);

impl DeferredAction {
    pub fn begin(&self) -> u64 {
        let mut state = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.0 = state.0.wrapping_add(1);
        state.1 = true;
        state.0
    }

    pub fn cancel(&self) {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .1 = false;
    }

    pub fn active(&self) -> bool {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .1
    }

    pub fn is_current(&self, generation: u64) -> bool {
        *self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            == (generation, true)
    }

    pub fn finish(&self, generation: u64) -> bool {
        let mut state = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if *state != (generation, true) {
            return false;
        }
        state.1 = false;
        true
    }
}

type StopHook = (&'static str, Box<dyn FnOnce() + Send>);

struct LifecycleInner {
    state: AtomicU8,
    cancel_tx: watch::Sender<bool>,
    stop_hooks: Mutex<Vec<StopHook>>,
    tasks: Mutex<Vec<ManagedEntry>>,
}

/// 应用级后台任务与退出协调器（内部使用 `Arc`，可廉价克隆并在运行时共享）。
#[derive(Clone)]
pub struct Lifecycle {
    inner: Arc<LifecycleInner>,
}

impl Default for Lifecycle {
    fn default() -> Self {
        Self::new()
    }
}

impl Lifecycle {
    pub fn new() -> Self {
        let (cancel_tx, _) = watch::channel(false);
        Self {
            inner: Arc::new(LifecycleInner {
                state: AtomicU8::new(STATE_RUNNING),
                cancel_tx,
                stop_hooks: Mutex::new(Vec::new()),
                tasks: Mutex::new(Vec::new()),
            }),
        }
    }

    pub fn token(&self) -> ShutdownToken {
        ShutdownToken {
            rx: Some(self.inner.cancel_tx.subscribe()),
        }
    }

    pub fn is_shutting_down(&self) -> bool {
        self.inner.state.load(Ordering::Acquire) >= STATE_SHUTTING_DOWN
    }

    pub fn is_ready_to_exit(&self) -> bool {
        self.inner.state.load(Ordering::Acquire) == STATE_READY_TO_EXIT
    }

    fn try_begin_shutdown(&self) -> bool {
        self.inner
            .state
            .compare_exchange(
                STATE_RUNNING,
                STATE_SHUTTING_DOWN,
                Ordering::AcqRel,
                Ordering::Acquire,
            )
            .is_ok()
    }

    fn mark_ready_to_exit(&self) {
        self.inner
            .state
            .store(STATE_READY_TO_EXIT, Ordering::Release);
    }

    /// 登记退出第 1 阶段执行的同步停止钩子（例如停止系统剪贴板监听、关闭捕获队列、退役引擎）。
    pub fn register_stop_hook(&self, category: &'static str, hook: impl FnOnce() + Send + 'static) {
        self.inner
            .stop_hooks
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push((category, Box::new(hook)));
    }

    /// 登记受管理的 Tokio 后台任务句柄。
    pub fn register_tokio_task(&self, category: &'static str, handle: tokio::task::JoinHandle<()>) {
        self.inner
            .tasks
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(ManagedEntry::TokioTask { category, handle });
    }

    /// 登记受管理的 Tauri 异步后台任务句柄。
    pub fn register_tauri_task(
        &self,
        category: &'static str,
        handle: tauri::async_runtime::JoinHandle<()>,
    ) {
        self.inner
            .tasks
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(ManagedEntry::TauriTask { category, handle });
    }

    /// 登记受管理的 OS 阻塞线程（例如捕获桥接线程）；通过 `done_rx` 避免退出时无限阻塞 `join()`。
    pub fn register_blocking_thread(
        &self,
        category: &'static str,
        done_rx: oneshot::Receiver<()>,
        handle: std::thread::JoinHandle<()>,
    ) {
        self.inner
            .tasks
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(ManagedEntry::BlockingThread {
                category,
                done_rx,
                handle,
            });
    }

    // WatchHandle::stop 内部会 join 系统线程。并行发起停止，短暂等待快速钩子，
    // 慢钩子与其余任务共享总截止时间，不能占住主线程或异步执行器。
    async fn stop_and_cancel(&self, deadline: tokio::time::Instant) {
        let hooks = std::mem::take(
            &mut *self
                .inner
                .stop_hooks
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        );
        let stops: Vec<_> = hooks
            .into_iter()
            .map(|(category, hook)| (category, tokio::task::spawn_blocking(hook)))
            .collect();
        for (category, mut handle) in stops {
            match tokio::time::timeout_at(deadline, &mut handle).await {
                Ok(Ok(())) => {}
                Ok(Err(_)) => tracing::warn!(category, "shutdown hook failed"),
                Err(_) => self.register_tokio_task(category, handle),
            }
        }
        self.inner.cancel_tx.send_replace(true);
    }

    /// 按既定顺序执行优雅退出：
    /// 1. 停止新捕获与新后台触发（运行全部停止钩子）；
    /// 2. 广播取消信号停止监听、轮询与网络任务；
    /// 3. 在有界总预算内并行等待在途后台任务与桥接线程结束，随后冲洗 Store 单写线程；
    /// 4. 对超时任务中止句柄并记录脱敏类别告警，绝不无限阻塞。
    pub async fn shutdown(&self, timeout: Duration, store: Option<&Store>) -> ShutdownReport {
        let started = tokio::time::Instant::now();
        let final_deadline = started + timeout;
        // 若需要冲洗 SQLite 写线程，从总预算中预留一小段窗口，防止慢网络任务吃光落盘时间。
        let flush_reserve = if store.is_some() {
            Duration::from_millis(300).min(timeout / 4)
        } else {
            Duration::ZERO
        };
        let tasks_deadline = final_deadline.checked_sub(flush_reserve).unwrap_or(started);

        self.stop_and_cancel(started + Duration::from_millis(50).min(timeout / 4))
            .await;

        let entries = {
            let mut guard = self
                .inner
                .tasks
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            std::mem::take(&mut *guard)
        };

        let mut report = ShutdownReport::default();

        if !entries.is_empty() {
            let total = entries.len();
            let mut categories = Vec::with_capacity(total);
            let mut finished = vec![false; total];
            let mut abort_handles: Vec<Option<tokio::task::AbortHandle>> =
                Vec::with_capacity(total);
            let (done_tx, mut done_rx) = mpsc::unbounded_channel::<usize>();

            for (idx, entry) in entries.into_iter().enumerate() {
                categories.push(entry.category());
                let tx = done_tx.clone();
                match entry {
                    ManagedEntry::TokioTask { handle, .. } => {
                        abort_handles.push(Some(handle.abort_handle()));
                        tokio::spawn(async move {
                            let _ = handle.await;
                            let _ = tx.send(idx);
                        });
                    }
                    ManagedEntry::TauriTask { handle, .. } => {
                        abort_handles.push(Some(handle.inner().abort_handle()));
                        tokio::spawn(async move {
                            let _ = handle.await;
                            let _ = tx.send(idx);
                        });
                    }
                    ManagedEntry::BlockingThread {
                        done_rx: thread_done,
                        handle,
                        ..
                    } => {
                        abort_handles.push(None);
                        tokio::spawn(async move {
                            let _ = thread_done.await;
                            let _ = tokio::task::spawn_blocking(move || {
                                let _ = handle.join();
                            })
                            .await;
                            let _ = tx.send(idx);
                        });
                    }
                }
            }
            drop(done_tx);

            let mut remaining = total;
            while remaining > 0 {
                match tokio::time::timeout_at(tasks_deadline, done_rx.recv()).await {
                    Ok(Some(idx)) => {
                        if !finished[idx] {
                            finished[idx] = true;
                            remaining -= 1;
                            report.completed_tasks.push(categories[idx]);
                        }
                    }
                    Ok(None) => break,
                    Err(_) => break,
                }
            }

            for (idx, done) in finished.into_iter().enumerate() {
                if !done {
                    let category = categories[idx];
                    if let Some(abort) = abort_handles[idx].take() {
                        abort.abort();
                    }
                    tracing::warn!(
                        category,
                        timeout_ms = timeout.as_millis() as u64,
                        "background task did not finish before shutdown deadline"
                    );
                    report.timed_out_tasks.push(category);
                }
            }
        }

        if let Some(store) = store {
            // 慢任务超时后可能已耗尽原定总预算，为最终落盘保留独立的最小宽限窗口。
            let flush_deadline =
                final_deadline.max(tokio::time::Instant::now() + MIN_STORE_FLUSH_GRACE);
            match tokio::time::timeout_at(flush_deadline, store.flush()).await {
                Ok(Ok(())) => {
                    report.store_flushed = true;
                }
                Ok(Err(err)) => {
                    tracing::warn!(
                        category = "store_writer",
                        error = %err,
                        "store flush failed during shutdown"
                    );
                }
                Err(_) => {
                    report.store_flush_timed_out = true;
                    tracing::warn!(
                        category = "store_writer",
                        timeout_ms = timeout.as_millis() as u64,
                        "store writer flush timed out during shutdown"
                    );
                }
            }
        }

        report
    }
}

/// 所有入口共享一次不可被 IPC 取消的退出任务。Exit 已不可拦截，仅异步兜底。
pub fn request_exit(app: &AppHandle, exit_code: i32) {
    start_shutdown(app, Some(exit_code));
}

pub fn start_shutdown(app: &AppHandle, exit_code: Option<i32>) {
    let Some(lifecycle) = app.try_state::<Lifecycle>() else {
        if let Some(code) = exit_code {
            app.exit(code);
        }
        return;
    };
    if !lifecycle.try_begin_shutdown() {
        return;
    }
    let lifecycle = lifecycle.inner().clone();
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        let store = app
            .try_state::<crate::state::AppState>()
            .map(|s| s.store.clone());
        let report = lifecycle
            .shutdown(DEFAULT_SHUTDOWN_TIMEOUT, store.as_ref())
            .await;
        tracing::info!(
            completed = report.completed_tasks.len(),
            timed_out = report.timed_out_tasks.len(),
            store_flushed = report.store_flushed,
            "Orava graceful shutdown complete"
        );
        lifecycle.mark_ready_to_exit();
        if let Some(code) = exit_code {
            app.exit(code);
        }
    });
}

/// 统一拦截 `RunEvent::ExitRequested`，确保系统退出与显式退出均先跑完优雅退出再终止进程。
pub fn handle_exit_requested(app: &AppHandle, api: &tauri::ExitRequestApi, code: Option<i32>) {
    let Some(lifecycle) = app.try_state::<Lifecycle>() else {
        return;
    };
    if lifecycle.is_ready_to_exit() {
        return;
    }
    api.prevent_exit();
    if !lifecycle.is_shutting_down() {
        request_exit(app, code.unwrap_or(0));
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicBool;
    use tempfile::tempdir;

    #[tokio::test]
    async fn graceful_shutdown_waits_for_in_flight_write_and_flushes_store() {
        let dir = tempdir().unwrap();
        let store = Store::open(dir.path()).unwrap();
        let lifecycle = Lifecycle::new();
        let stop_called = Arc::new(AtomicBool::new(false));
        let stop_flag = Arc::clone(&stop_called);
        lifecycle.register_stop_hook("capture_watcher", move || {
            stop_flag.store(true, Ordering::SeqCst);
        });

        let mut token = lifecycle.token();
        let write_store = store.clone();
        let write_started = Arc::new(tokio::sync::Notify::new());
        let started_tx = Arc::clone(&write_started);
        let task = tokio::spawn(async move {
            started_tx.notify_one();
            token.cancelled().await;
            // 模拟收到取消信号时正在收尾的一笔本地入库。
            tokio::time::sleep(Duration::from_millis(40)).await;
            write_store
                .set_setting("shutdown_drain_key", "committed")
                .await
                .unwrap();
        });
        lifecycle.register_tokio_task("capture_pipeline", task);

        write_started.notified().await;
        let report = lifecycle
            .shutdown(Duration::from_secs(2), Some(&store))
            .await;

        assert!(stop_called.load(Ordering::SeqCst));
        assert_eq!(report.completed_tasks, vec!["capture_pipeline"]);
        assert!(report.timed_out_tasks.is_empty());
        assert!(report.store_flushed);
        assert!(!report.store_flush_timed_out);
        assert_eq!(
            store
                .get_setting("shutdown_drain_key")
                .await
                .unwrap()
                .as_deref(),
            Some("committed")
        );
    }

    #[tokio::test]
    async fn shutdown_reports_timed_out_task_without_hanging() {
        let dir = tempdir().unwrap();
        let store = Store::open(dir.path()).unwrap();
        let lifecycle = Lifecycle::new();

        let mut fast_token = lifecycle.token();
        let fast = tokio::spawn(async move {
            fast_token.cancelled().await;
        });
        let stuck = tokio::spawn(async move {
            std::future::pending::<()>().await;
        });
        lifecycle.register_tokio_task("mailbox_poll", fast);
        lifecycle.register_tokio_task("stuck_network_task", stuck);

        let started = tokio::time::Instant::now();
        let report = lifecycle
            .shutdown(Duration::from_millis(160), Some(&store))
            .await;
        let elapsed = started.elapsed();

        assert!(elapsed < Duration::from_secs(1));
        assert_eq!(report.completed_tasks, vec!["mailbox_poll"]);
        assert_eq!(report.timed_out_tasks, vec!["stuck_network_task"]);
        assert!(report.store_flushed);
    }

    #[tokio::test]
    async fn shutdown_joins_blocking_thread_on_stop_hook() {
        let lifecycle = Lifecycle::new();
        let (tx, rx) = std::sync::mpsc::channel::<()>();
        let tx_slot = Arc::new(Mutex::new(Some(tx)));
        let stop_slot = Arc::clone(&tx_slot);
        lifecycle.register_stop_hook("capture_watcher", move || {
            stop_slot.lock().unwrap().take();
        });
        let (done_tx, done_rx) = oneshot::channel();
        let handle = std::thread::spawn(move || {
            while rx.recv().is_ok() {}
            let _ = done_tx.send(());
        });
        lifecycle.register_blocking_thread("capture_bridge", done_rx, handle);

        let report = lifecycle.shutdown(Duration::from_secs(1), None).await;
        assert_eq!(report.completed_tasks, vec!["capture_bridge"]);
        assert!(report.timed_out_tasks.is_empty());
    }

    #[tokio::test]
    async fn blocking_watcher_cannot_extend_the_deadline() {
        let lc = Lifecycle::new();
        lc.register_stop_hook("capture_watcher", || {
            std::thread::sleep(Duration::from_millis(500))
        });
        let start = std::time::Instant::now();
        let report = lc.shutdown(Duration::from_millis(80), None).await;
        assert!(start.elapsed() < Duration::from_millis(400));
        assert!(lc.token().is_cancelled());
        assert_eq!(report.timed_out_tasks, ["capture_watcher"]);
    }
}
