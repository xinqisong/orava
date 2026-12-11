//! 应用层同步运行时：桥接 `orava-sync`、`orava-net`（iroh）、系统钥匙串与前端事件。

use std::sync::{Arc, Mutex, RwLock};

use orava_core::{CaptureContext, ClipboardSink, HlcClock, compute_primary_hash};
use orava_net::{BlobReaderFn, IrohTransport};
use orava_store::Store;
use orava_sync::{
    DeviceIdentity, GroupKey, MetaField, SyncConfig, SyncEngine, SyncEvent, Transport,
};
use tauri::{AppHandle, Emitter};

use crate::secrets;
use crate::state::{ClipsChangedEvent, ClipsRemovedEvent, ClipsUpdatedEvent, current_unix_ms};

/// 托管同步引擎、iroh P2P 传输与组密钥的共享运行时。
#[derive(Clone)]
pub struct SyncRuntime {
    pub engine: SyncEngine,
    pub transport: Arc<RwLock<Option<Arc<IrohTransport>>>>,
    pub group_key: Arc<RwLock<GroupKey>>,
    pub is_dev: bool,
}

impl SyncRuntime {
    /// 初始化同步引擎并在后台异步启动 `iroh` P2P 端点与事件转发任务。
    #[allow(clippy::too_many_arguments)]
    pub fn start(
        app: AppHandle,
        store: Store,
        clock: Arc<Mutex<HlcClock>>,
        capture_ctx: Arc<Mutex<CaptureContext>>,
        clipboard: Arc<dyn ClipboardSink>,
        identity: DeviceIdentity,
        group_key: GroupKey,
        config: SyncConfig,
        is_dev: bool,
    ) -> Self {
        let device_name = detect_device_name(is_dev);
        let platform = orava_platform::platform_name();
        let secret_bytes = identity.secret_bytes();

        let engine = SyncEngine::new(
            identity,
            device_name,
            platform,
            store.clone(),
            clock,
            config,
        );
        let transport_slot: Arc<RwLock<Option<Arc<IrohTransport>>>> = Arc::new(RwLock::new(None));
        let group_key_lock = Arc::new(RwLock::new(group_key));

        // 1. 订阅同步事件：刷新前端列表、触发通用剪贴板防回环写回
        let mut events_rx = engine.subscribe_events();
        let ev_app = app.clone();
        let ev_capture_ctx = Arc::clone(&capture_ctx);
        let ev_clipboard = Arc::clone(&clipboard);
        tauri::async_runtime::spawn(async move {
            loop {
                match events_rx.recv().await {
                    Ok(SyncEvent::RemoteClipArrived { summary, merged }) => {
                        let _ = ev_app.emit(
                            "clips_changed",
                            ClipsChangedEvent {
                                summary: summary.into(),
                                deduped: merged,
                            },
                        );
                    }
                    Ok(SyncEvent::RemoteMetaApplied {
                        clip_id,
                        field,
                        value,
                    }) => match field {
                        MetaField::Pinned => {
                            let _ = ev_app.emit(
                                "clips_updated",
                                ClipsUpdatedEvent {
                                    id: clip_id.to_string(),
                                    pinned: value.as_slice() == [1u8],
                                },
                            );
                        }
                        MetaField::Deleted if value.as_slice() == [1u8] => {
                            let _ = ev_app.emit(
                                "clips_removed",
                                ClipsRemovedEvent {
                                    id: clip_id.to_string(),
                                },
                            );
                        }
                        _ => {}
                    },
                    Ok(SyncEvent::UniversalClipboardWrite {
                        content_hash,
                        formats,
                    }) => {
                        // 通用剪贴板防回环：写回系统剪贴板前必须先登记 EchoGuard
                        let now_ms = current_unix_ms();
                        {
                            let mut ctx = ev_capture_ctx
                                .lock()
                                .unwrap_or_else(std::sync::PoisonError::into_inner);
                            ctx.echo_guard.remember(content_hash, now_ms);
                            if let Some(write_hash) = compute_primary_hash(&formats) {
                                ctx.echo_guard.remember(write_hash, now_ms);
                            }
                        }
                        let cb = Arc::clone(&ev_clipboard);
                        let _ = tokio::task::spawn_blocking(move || {
                            if let Err(err) = cb.write(&formats) {
                                tracing::warn!(error = %err, "universal clipboard write-back failed");
                            }
                        })
                        .await;
                    }
                    Ok(SyncEvent::DeviceListChanged | SyncEvent::PeerStateChanged { .. }) => {
                        let _ = ev_app.emit("sync_changed", ());
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                        let _ = ev_app.emit("sync_changed", ());
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                }
            }
        });

        // 2. 异步绑定 iroh QUIC 端点（不阻塞应用启动与首屏面板可见）
        let net_slot = Arc::clone(&transport_slot);
        let net_engine = engine.clone();
        let net_app = app;
        let blob_reader: BlobReaderFn = Arc::new(move |hash| {
            let store = store.clone();
            Box::pin(async move { store.read_blob(hash).await.ok().flatten() })
        });
        tauri::async_runtime::spawn(async move {
            match IrohTransport::bind(secret_bytes, true, blob_reader).await {
                Ok(transport) => {
                    {
                        let mut guard = net_slot
                            .write()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        *guard = Some(Arc::clone(&transport));
                    }
                    let local_id = net_engine.local_id();
                    let dyn_transport: Arc<dyn Transport> = transport;
                    let _handles = net_engine.spawn_background(dyn_transport);
                    let _ = net_app.emit("sync_changed", ());
                    tracing::info!(
                        device_id = %local_id,
                        "iroh P2P sync transport started"
                    );
                }
                Err(err) => {
                    tracing::warn!(error = %err, "failed to bind iroh P2P transport");
                }
            }
        });

        Self {
            engine,
            transport: transport_slot,
            group_key: group_key_lock,
            is_dev,
        }
    }

    pub fn current_transport(&self) -> Option<Arc<IrohTransport>> {
        self.transport
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    pub fn current_group_key(&self) -> GroupKey {
        self.group_key
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    pub fn replace_group_key(&self, next: GroupKey) {
        {
            let mut guard = self
                .group_key
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            *guard = next.clone();
        }
        secrets::store_group_key(self.is_dev, &next);
    }
}

fn detect_device_name(is_dev: bool) -> String {
    let host = std::env::var("COMPUTERNAME")
        .or_else(|_| std::env::var("HOSTNAME"))
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "Orava Device".to_owned());
    if is_dev {
        format!("{host} (Dev)")
    } else {
        host
    }
}
