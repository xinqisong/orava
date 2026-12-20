//! 剪贴板后台捕获管线：`RawClip`（有界背压队列）→ 锁外 `core::analyze_raw` → 短锁 `finalize_analyzed` → `Store::insert` → 推送前端事件。

use std::collections::VecDeque;
use std::sync::mpsc::Receiver;
use std::sync::{Arc, Mutex, RwLock};
use std::thread;

use orava_core::{CaptureContext, CaptureOutcome, RawClip, analyze_raw, finalize_analyzed};
use orava_store::Store;
use orava_sync::{LocalClipCommit, SyncEngine};
use tauri::{AppHandle, Emitter};
use tokio::sync::{Notify, oneshot};

use crate::lifecycle::{Lifecycle, ShutdownToken};
use crate::mailbox_runtime::MailboxRuntime;
use crate::state::{AppSettings, ClipsChangedEvent, current_unix_ms};

#[cfg(windows)]
pub use crate::screenshot::publish_edited_png;

/// 捕获队列默认最大待处理条数。
pub const DEFAULT_MAX_QUEUE_ITEMS: usize = 32;
/// 捕获队列默认累计原始字节上限（128 MiB）。
pub const DEFAULT_MAX_QUEUE_BYTES: usize = 128 * 1024 * 1024;
/// 小文本优先保留阈值（256 KiB，且不含图片格式）。
pub const SMALL_TEXT_PRIORITY_BYTES: usize = 256 * 1024;
/// 超过该字节数的内容分析卸载到 `spawn_blocking`，避免阻塞异步工作线程。
const OFFLOAD_ANALYZE_BYTES: usize = 256 * 1024;

/// 有界捕获队列限额配置。
#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub struct CaptureQueueLimits {
    pub max_items: usize,
    pub max_bytes: usize,
    pub small_text_bytes: usize,
}

impl Default for CaptureQueueLimits {
    fn default() -> Self {
        Self {
            max_items: DEFAULT_MAX_QUEUE_ITEMS,
            max_bytes: DEFAULT_MAX_QUEUE_BYTES,
            small_text_bytes: SMALL_TEXT_PRIORITY_BYTES,
        }
    }
}

/// 单次非阻塞入队的结果。
#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub enum PushOutcome {
    Enqueued,
    EnqueuedAfterEviction { evicted: usize },
    RejectedOversized,
    RejectedBackpressure,
    Closed,
}

/// 队列脱敏观测指标（仅计数与字节统计，不包含任何剪贴板内容）。
#[derive(Debug, Default, Clone, Copy, Eq, PartialEq)]
pub struct CaptureQueueStats {
    pub queued_items: usize,
    pub queued_bytes: usize,
    pub dropped_oversized: u64,
    pub dropped_backpressure: u64,
    pub evicted_items: u64,
}

struct QueueEntry {
    raw: RawClip,
    bytes: usize,
    small_text: bool,
}

struct QueueInner {
    limits: CaptureQueueLimits,
    items: VecDeque<QueueEntry>,
    queued_bytes: usize,
    closed: bool,
    dropped_oversized: u64,
    dropped_backpressure: u64,
    evicted_items: u64,
}

struct QueueShared {
    inner: Mutex<QueueInner>,
    notify: Notify,
}

/// 有界捕获队列发送端（可克隆，入队严格非阻塞）。
#[derive(Clone)]
pub struct CaptureQueueTx {
    shared: Arc<QueueShared>,
}

/// 有界捕获队列异步消费端。
pub struct CaptureQueueRx {
    shared: Arc<QueueShared>,
}

/// 创建一对有界背压捕获队列端点。
pub fn bounded_capture_queue(limits: CaptureQueueLimits) -> (CaptureQueueTx, CaptureQueueRx) {
    let shared = Arc::new(QueueShared {
        inner: Mutex::new(QueueInner {
            limits,
            items: VecDeque::with_capacity(limits.max_items.min(64)),
            queued_bytes: 0,
            closed: false,
            dropped_oversized: 0,
            dropped_backpressure: 0,
            evicted_items: 0,
        }),
        notify: Notify::new(),
    });
    (
        CaptureQueueTx {
            shared: Arc::clone(&shared),
        },
        CaptureQueueRx { shared },
    )
}

fn raw_clip_bytes(raw: &RawClip) -> usize {
    raw.formats
        .iter()
        .fold(0usize, |acc, f| acc.saturating_add(f.bytes.len()))
}

fn raw_clip_has_image(raw: &RawClip) -> bool {
    raw.formats
        .iter()
        .any(|f| f.normalized_mime().starts_with("image/"))
}

impl CaptureQueueTx {
    /// 非阻塞入队：
    /// - 永不阻塞平台监听线程或桥接线程；
    /// - 单条超总字节预算时直接拒绝并记脱敏告警；
    /// - 满载时小文本（`<= small_text_bytes` 非图片）优先淘汰最旧大图片/非优先载荷入队；
    ///   大载荷/图片超限时直接拒绝，保护已在队中的小文本。
    pub fn try_push(&self, raw: RawClip) -> PushOutcome {
        let bytes = raw_clip_bytes(&raw);
        let has_image = raw_clip_has_image(&raw);

        let mut inner = self
            .shared
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);

        if inner.closed {
            return PushOutcome::Closed;
        }

        let max_items = inner.limits.max_items.max(1);
        let max_bytes = inner.limits.max_bytes;
        let small_text = !has_image && bytes <= inner.limits.small_text_bytes;

        if bytes > max_bytes {
            inner.dropped_oversized = inner.dropped_oversized.saturating_add(1);
            let dropped = inner.dropped_oversized;
            drop(inner);
            tracing::warn!(
                payload_bytes = bytes,
                max_queue_bytes = max_bytes,
                dropped_oversized = dropped,
                "capture queue rejected oversized clip"
            );
            return PushOutcome::RejectedOversized;
        }

        let needs_room =
            inner.items.len() >= max_items || inner.queued_bytes.saturating_add(bytes) > max_bytes;

        let mut victims = Vec::new();
        let mut evicted_bytes = 0usize;
        if needs_room {
            if !small_text {
                inner.dropped_backpressure = inner.dropped_backpressure.saturating_add(1);
                let dropped = inner.dropped_backpressure;
                let queued_items = inner.items.len();
                let queued_bytes = inner.queued_bytes;
                drop(inner);
                tracing::warn!(
                    payload_bytes = bytes,
                    has_image,
                    queued_items,
                    queued_bytes,
                    max_items,
                    max_queue_bytes = max_bytes,
                    dropped_backpressure = dropped,
                    "capture queue backpressure rejected large clip"
                );
                return PushOutcome::RejectedBackpressure;
            }

            while inner.items.len() >= max_items
                || inner.queued_bytes.saturating_add(bytes) > max_bytes
            {
                let idx = inner
                    .items
                    .iter()
                    .position(|entry| !entry.small_text)
                    .unwrap_or(0);
                // 单条已通过总量检查，只有非空队列才可能超限。
                let Some(removed) = inner.items.remove(idx) else {
                    break;
                };
                inner.queued_bytes -= removed.bytes;
                evicted_bytes += removed.bytes;
                victims.push(removed);
                inner.evicted_items = inner.evicted_items.saturating_add(1);
            }
        }
        let total = inner.evicted_items;
        inner.items.push_back(QueueEntry {
            raw,
            bytes,
            small_text,
        });
        inner.queued_bytes = inner.queued_bytes.saturating_add(bytes);
        drop(inner);
        self.shared.notify.notify_one();

        // 大缓冲区释放与日志都在锁外，消费端可以立即出队。
        let evicted = victims.len();
        drop(victims);
        if evicted > 0 {
            tracing::warn!(
                evicted,
                evicted_bytes,
                incoming_bytes = bytes,
                evicted_total = total,
                "capture queue evicted older payloads to preserve small text clip"
            );
            PushOutcome::EnqueuedAfterEviction { evicted }
        } else {
            PushOutcome::Enqueued
        }
    }

    /// 关闭队列，拒绝后续新入队并唤醒等待中的消费端。
    pub fn close(&self) {
        let mut inner = self
            .shared
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        inner.closed = true;
        drop(inner);
        self.shared.notify.notify_waiters();
    }

    pub fn stats(&self) -> CaptureQueueStats {
        let inner = self
            .shared
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        CaptureQueueStats {
            queued_items: inner.items.len(),
            queued_bytes: inner.queued_bytes,
            dropped_oversized: inner.dropped_oversized,
            dropped_backpressure: inner.dropped_backpressure,
            evicted_items: inner.evicted_items,
        }
    }
}

impl Drop for CaptureQueueRx {
    fn drop(&mut self) {
        let mut inner = self
            .shared
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        inner.closed = true;
        let pending = std::mem::take(&mut inner.items);
        let bytes = std::mem::take(&mut inner.queued_bytes);
        drop(inner);
        if !pending.is_empty() {
            tracing::warn!(
                queued_items = pending.len(),
                queued_bytes = bytes,
                "capture consumer stopped with pending items"
            );
        }
    }
}

impl CaptureQueueRx {
    pub async fn recv(&mut self) -> Option<RawClip> {
        loop {
            let notified = self.shared.notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();

            {
                let mut inner = self
                    .shared
                    .inner
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if let Some(entry) = inner.items.pop_front() {
                    inner.queued_bytes = inner.queued_bytes.saturating_sub(entry.bytes);
                    return Some(entry.raw);
                }
                if inner.closed {
                    return None;
                }
            }

            notified.await;
        }
    }
}

/// 普通捕获与截图共用提交路径。调用方必须等待历史和日志一起落库。
pub async fn commit_capture(
    store: &Store,
    engine: Option<&SyncEngine>,
    clip: orava_core::PreparedClip,
) -> Result<LocalClipCommit, orava_store::StoreError> {
    if let Some(engine) = engine {
        engine.insert_clip(clip).await
    } else {
        let inserted = store.insert(clip).await?;
        Ok(LocalClipCommit {
            inserted,
            synced: false,
        })
    }
}

/// 纯捕获管线核心：从有界队列接收 [`RawClip`]、锁外分析并入库，成功时触发回调。
///
/// 独立抽取便于集成测试（`FakeClipboard` → `Store`）直接驱动而无需启动 Tauri GUI。
pub async fn run_capture_pipeline<F>(
    store: Store,
    capture_ctx: Arc<Mutex<CaptureContext>>,
    settings: Arc<RwLock<AppSettings>>,
    sync_engine: Option<SyncEngine>,
    mut rx: CaptureQueueRx,
    mut shutdown: ShutdownToken,
    mut on_inserted: F,
) where
    F: FnMut(LocalClipCommit),
{
    let mut writes_since_evict: u32 = 0;

    loop {
        if shutdown.is_cancelled() {
            break;
        }
        let next_raw = tokio::select! {
            biased;
            _ = shutdown.cancelled() => None,
            raw = rx.recv() => raw,
        };
        let Some(raw) = next_raw else {
            break;
        };

        let (paused, syncing, retention_policy) = {
            let guard = settings
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            (
                guard.paused,
                guard.sync_enabled,
                guard.to_retention_policy(),
            )
        };
        if paused {
            continue;
        }

        // 仅短暂加锁读取捕获策略快照；耗时的规范化、分类与 blake3 哈希在锁外执行。
        let policy = {
            capture_ctx
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .policy
                .clone()
        };
        let payload_bytes = raw_clip_bytes(&raw);
        let analyzed = if payload_bytes >= OFFLOAD_ANALYZE_BYTES {
            match tokio::task::spawn_blocking(move || analyze_raw(raw, &policy)).await {
                Ok(result) => result,
                Err(err) => {
                    tracing::warn!(error = %err, "capture analysis task panicked");
                    continue;
                }
            }
        } else {
            analyze_raw(raw, &policy)
        };

        let outcome = match analyzed {
            Ok(draft) => {
                let mut ctx = capture_ctx
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                finalize_analyzed(draft, &mut ctx)
            }
            Err(reason) => CaptureOutcome::Skip(reason),
        };

        match outcome {
            CaptureOutcome::Skip(reason) => {
                tracing::debug!(?reason, "skipped clipboard capture");
            }
            CaptureOutcome::New(prepared) => {
                let kind = prepared.kind;
                let total_size = prepared.total_size;
                let result =
                    commit_capture(&store, sync_engine.as_ref().filter(|_| syncing), prepared)
                        .await;
                match result {
                    Ok(committed) => {
                        tracing::debug!(
                            id = %committed.inserted.summary.id,
                            ?kind,
                            total_size,
                            deduped = committed.inserted.deduped,
                            synced = committed.synced,
                            "captured clipboard item"
                        );

                        on_inserted(committed);

                        // 每 20 次写入检查一次保留策略，无限制时 Store 不投递写任务
                        writes_since_evict = writes_since_evict.saturating_add(1);
                        if writes_since_evict >= 20 && !shutdown.is_cancelled() {
                            writes_since_evict = 0;
                            if let Err(err) =
                                store.evict(&retention_policy, current_unix_ms()).await
                            {
                                tracing::warn!(error = %err, "retention eviction failed");
                            }
                        }
                    }
                    Err(err) => {
                        // 单条失败不中断监听循环，且绝不记录剪贴板原文
                        tracing::warn!(?kind, total_size, error = %err, "failed to store clip");
                    }
                }
            }
        }
    }
}

struct ThreadExitSignal(Option<oneshot::Sender<()>>);

impl Drop for ThreadExitSignal {
    fn drop(&mut self) {
        if let Some(tx) = self.0.take() {
            let _ = tx.send(());
        }
    }
}

/// 将平台监听线程的阻塞 `std::sync::mpsc::Receiver` 桥接到有界异步捕获队列，
/// 并在退出协调器中登记桥接线程与消费任务句柄。
#[allow(clippy::too_many_arguments)]
pub fn spawn_capture_loop(
    app: AppHandle,
    store: Store,
    capture_ctx: Arc<Mutex<CaptureContext>>,
    settings: Arc<RwLock<AppSettings>>,
    sync_engine: SyncEngine,
    mailbox: MailboxRuntime,
    platform_rx: Receiver<RawClip>,
    lifecycle: &Lifecycle,
) {
    let (queue_tx, queue_rx) = bounded_capture_queue(CaptureQueueLimits::default());

    let stop_tx = queue_tx.clone();
    lifecycle.register_stop_hook("capture_queue", move || {
        stop_tx.close();
    });

    let (bridge_done_tx, bridge_done_rx) = oneshot::channel();
    let bridge_tx = queue_tx.clone();
    match thread::Builder::new()
        .name("orava-capture-bridge".to_owned())
        .spawn(move || {
            let _done = ThreadExitSignal(Some(bridge_done_tx));
            while let Ok(raw) = platform_rx.recv() {
                if bridge_tx.try_push(raw) == PushOutcome::Closed {
                    break;
                }
            }
            bridge_tx.close();
        }) {
        Ok(handle) => {
            lifecycle.register_blocking_thread("capture_bridge", bridge_done_rx, handle);
        }
        Err(err) => {
            tracing::warn!(error = %err, "failed to spawn capture bridge thread");
            queue_tx.close();
        }
    }

    let shutdown = lifecycle.token();
    let consumer = tauri::async_runtime::spawn(async move {
        run_capture_pipeline(
            store,
            capture_ctx,
            settings,
            Some(sync_engine),
            queue_rx,
            shutdown,
            move |committed| {
                if committed.synced {
                    mailbox.notify_local_change();
                }
                let payload = ClipsChangedEvent {
                    id: committed.inserted.summary.id.to_string(),
                    deduped: committed.inserted.deduped,
                };
                if let Err(err) = app.emit("clips_changed", payload) {
                    tracing::warn!(error = %err, "failed to emit clips_changed event");
                }
            },
        )
        .await;
    });
    lifecycle.register_tauri_task("capture_pipeline", consumer);
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use orava_core::Format;

    fn make_text_clip(text: &str, ts: u64) -> RawClip {
        RawClip {
            formats: vec![Format::text(text)],
            source_app: None,
            is_sensitive: false,
            captured_at_ms: ts,
        }
    }

    fn make_image_clip(size: usize, ts: u64) -> RawClip {
        RawClip {
            formats: vec![Format::new("image/png", vec![0xAB; size])],
            source_app: None,
            is_sensitive: false,
            captured_at_ms: ts,
        }
    }

    #[tokio::test]
    async fn bounded_queue_rejects_oversized_and_preserves_small_text_under_backpressure() {
        let limits = CaptureQueueLimits {
            max_items: 4,
            max_bytes: 1_024,
            small_text_bytes: 128,
        };
        let (tx, mut rx) = bounded_capture_queue(limits);

        // 单条超总字节上限：直接拒绝，不阻塞发送端
        assert_eq!(
            tx.try_push(make_image_clip(2_048, 1)),
            PushOutcome::RejectedOversized
        );
        assert_eq!(tx.stats().dropped_oversized, 1);

        // 装入 2 张大图（共 800 B）与 1 条小文本（10 B）
        assert_eq!(tx.try_push(make_image_clip(400, 2)), PushOutcome::Enqueued);
        assert_eq!(tx.try_push(make_image_clip(400, 3)), PushOutcome::Enqueued);
        assert_eq!(
            tx.try_push(make_text_clip("important1", 4)),
            PushOutcome::Enqueued
        );

        // 再来一张 400 B 大图会超出 1024 B 预算：必须被拒，不得挤掉已有小文本
        assert_eq!(
            tx.try_push(make_image_clip(400, 5)),
            PushOutcome::RejectedBackpressure
        );
        assert_eq!(tx.stats().dropped_backpressure, 1);

        // 再来一条小文本触发满条数或字节预算时，应优先淘汰最旧大图并成功入队
        assert_eq!(
            tx.try_push(make_text_clip("important2", 6)),
            PushOutcome::Enqueued
        );
        // 此时队列已满 4 条（2 张大图 + 2 条小文本），再来小文本应淘汰最旧大图
        assert_eq!(
            tx.try_push(make_text_clip("important3", 7)),
            PushOutcome::EnqueuedAfterEviction { evicted: 1 }
        );
        assert_eq!(tx.stats().evicted_items, 1);

        tx.close();
        assert_eq!(
            tx.try_push(make_text_clip("after-close", 8)),
            PushOutcome::Closed
        );

        let mut received_ts = Vec::new();
        while let Some(item) = rx.recv().await {
            received_ts.push(item.captured_at_ms);
        }
        // 最旧大图 (ts=2) 被淘汰，保留其余大图 (ts=3) 与全部 3 条小文本 (4, 6, 7)
        assert_eq!(received_ts, vec![3, 4, 6, 7]);
    }

    #[tokio::test]
    async fn oldest_non_priority_payload_goes_first_and_ledger_drains() {
        let (tx, mut rx) = bounded_capture_queue(CaptureQueueLimits {
            max_items: 2,
            max_bytes: 12,
            small_text_bytes: 3,
        });
        tx.try_push(make_text_clip("1234567", 1));
        tx.try_push(make_image_clip(5, 2));
        assert_eq!(
            tx.try_push(make_text_clip("abc", 3)),
            PushOutcome::EnqueuedAfterEviction { evicted: 1 }
        );
        assert_eq!(tx.stats().queued_bytes, 8);
        tx.close();
        assert_eq!(rx.recv().await.unwrap().captured_at_ms, 2);
        assert_eq!(tx.stats().queued_bytes, 3);
        assert_eq!(rx.recv().await.unwrap().captured_at_ms, 3);
        assert!(rx.recv().await.is_none());
        assert_eq!(tx.stats().queued_bytes, 0);
    }

    #[test]
    fn abandoned_receiver_releases_payloads_and_closes_queue() {
        let (tx, rx) = bounded_capture_queue(Default::default());
        tx.try_push(make_image_clip(1024, 1));
        drop(rx);
        assert_eq!(tx.stats().queued_bytes, 0);
        assert_eq!(tx.try_push(make_text_clip("abc", 2)), PushOutcome::Closed);
    }
}
