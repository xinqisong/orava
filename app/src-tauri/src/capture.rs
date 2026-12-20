//! 剪贴板后台捕获管线：`RawClip`（平台监听通道）→ `core::prepare` → `Store::insert` → 推送前端事件。

use std::sync::mpsc::Receiver;
use std::sync::{Arc, Mutex, RwLock};
use std::thread;

use orava_core::{CaptureContext, CaptureOutcome, RawClip, prepare};
use orava_store::Store;
use orava_sync::{LocalClipCommit, SyncEngine};
use tauri::{AppHandle, Emitter};
use tokio::sync::mpsc;

use crate::mailbox_runtime::MailboxRuntime;
use crate::state::{AppSettings, ClipsChangedEvent, current_unix_ms};

#[cfg(windows)]
pub use crate::screenshot::publish_edited_png;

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

/// 纯捕获管线核心：从通道接收 [`RawClip`]、过滤并入库，成功时触发回调。
///
/// 独立抽取便于集成测试（`FakeClipboard` → `Store`）直接驱动而无需启动 Tauri GUI。
pub async fn run_capture_pipeline<F>(
    store: Store,
    capture_ctx: Arc<Mutex<CaptureContext>>,
    settings: Arc<RwLock<AppSettings>>,
    sync_engine: Option<SyncEngine>,
    mut rx: mpsc::UnboundedReceiver<RawClip>,
    mut on_inserted: F,
) where
    F: FnMut(LocalClipCommit),
{
    let mut writes_since_evict: u32 = 0;

    while let Some(raw) = rx.recv().await {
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

        let outcome = {
            let mut ctx = capture_ctx
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            prepare(raw, &mut ctx)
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
                        if writes_since_evict >= 20 {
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

/// 将平台监听线程的阻塞 `std::sync::mpsc::Receiver` 桥接到异步捕获任务并向前端推送 `clips_changed` 事件。
pub fn spawn_capture_loop(
    app: AppHandle,
    store: Store,
    capture_ctx: Arc<Mutex<CaptureContext>>,
    settings: Arc<RwLock<AppSettings>>,
    sync_engine: SyncEngine,
    mailbox: MailboxRuntime,
    platform_rx: Receiver<RawClip>,
) {
    let (async_tx, async_rx) = mpsc::unbounded_channel();

    // 专用轻线程转发阻塞 recv，避免占用 tokio blocking 线程池
    let _ = thread::Builder::new()
        .name("orava-capture-bridge".to_owned())
        .spawn(move || {
            while let Ok(raw) = platform_rx.recv() {
                if async_tx.send(raw).is_err() {
                    break;
                }
            }
        });

    tauri::async_runtime::spawn(async move {
        run_capture_pipeline(
            store,
            capture_ctx,
            settings,
            Some(sync_engine),
            async_rx,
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
}
