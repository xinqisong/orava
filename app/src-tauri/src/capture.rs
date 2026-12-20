//! 剪贴板后台捕获管线：`RawClip`（平台监听通道）→ `core::prepare` → `Store::insert` → 推送前端事件。

use std::sync::mpsc::Receiver;
use std::sync::{Arc, Mutex, RwLock};
use std::thread;

use orava_core::{CaptureContext, CaptureOutcome, RawClip, prepare};
use orava_store::{Inserted, Store};
use orava_sync::{MetaField, SyncEngine};
use tauri::{AppHandle, Emitter};
use tokio::sync::mpsc;

use crate::mailbox_runtime::MailboxRuntime;
use crate::state::{AppSettings, ClipsChangedEvent, current_unix_ms};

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
    F: FnMut(Inserted),
{
    let mut writes_since_evict: u32 = 0;

    while let Some(raw) = rx.recv().await {
        let (paused, retention_policy) = {
            let guard = settings
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            (guard.paused, guard.to_retention_policy())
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
                let created_hlc = prepared.created_hlc;
                let prepared_for_sync = sync_engine.is_some().then(|| prepared.clone());

                match store.insert(prepared).await {
                    Ok(inserted) => {
                        tracing::debug!(
                            id = %inserted.summary.id,
                            ?kind,
                            total_size,
                            deduped = inserted.deduped,
                            "captured clipboard item"
                        );

                        if let Some(engine) = &sync_engine {
                            if inserted.deduped {
                                let touched = created_hlc.to_i64().to_be_bytes().to_vec();
                                if let Err(err) = engine
                                    .record_local_meta(
                                        inserted.summary.id,
                                        MetaField::Touched,
                                        touched,
                                        created_hlc,
                                    )
                                    .await
                                {
                                    tracing::warn!(error = %err, "failed to append touched sync op");
                                }
                            } else if let Some(clip) = prepared_for_sync
                                && let Err(err) = engine.record_local_clip(&clip).await
                            {
                                tracing::warn!(error = %err, "failed to append clip sync op");
                            }
                        }

                        on_inserted(inserted);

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
            move |inserted| {
                mailbox.notify_local_change();
                let payload = ClipsChangedEvent {
                    id: inserted.summary.id.to_string(),
                    deduped: inserted.deduped,
                };
                if let Err(err) = app.emit("clips_changed", payload) {
                    tracing::warn!(error = %err, "failed to emit clips_changed event");
                }
            },
        )
        .await;
    });
}
