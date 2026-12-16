//! 应用层同步运行时：桥接 `orava-sync`、`orava-net`（iroh）、系统钥匙串与前端事件。

use std::sync::{Arc, Mutex, RwLock};

use orava_core::{CaptureContext, ClipboardSink, DeviceId, HlcClock, compute_primary_hash};
use orava_net::{
    BlobReaderFn, IrohTransport, OnPeerPathLearnedFn, ProbeAuthorizer, RelaySelection,
    TransportOptions,
};
use orava_store::{DeviceRecord, Store};
use orava_sync::{
    DeviceIdentity, GroupKey, MetaField, SyncConfig, SyncEngine, SyncEvent, SyncPermit, Transport,
};
use tauri::{AppHandle, Emitter};

use crate::secrets;
use crate::state::{
    ClipsChangedEvent, ClipsRemovedEvent, ClipsUpdatedEvent, RelayModeSetting, current_unix_ms,
};

type ActiveTransport = Option<(SyncPermit, Arc<IrohTransport>)>;

/// 托管同步引擎、iroh P2P 传输与组密钥的共享运行时。
#[derive(Clone)]
pub struct SyncRuntime {
    pub engine: SyncEngine,
    transport: Arc<RwLock<ActiveTransport>>,
    failed_start: Arc<RwLock<Option<SyncPermit>>>,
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
        settings: Arc<RwLock<crate::state::AppSettings>>,
        is_dev: bool,
    ) -> Self {
        let transport_config = settings
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .to_sync_transport_config();
        let device_name = detect_device_name(is_dev);
        let platform = orava_platform::platform_name();
        let secret_bytes = identity.secret_bytes();

        let engine = SyncEngine::new(
            identity,
            device_name,
            platform,
            store.clone(),
            clock,
            config.clone(),
        );
        engine.set_config_and_transport(config, transport_config);
        let transport_slot: Arc<RwLock<ActiveTransport>> = Arc::new(RwLock::new(None));
        let failed_start: Arc<RwLock<Option<SyncPermit>>> = Arc::new(RwLock::new(None));
        let net_failure = Arc::clone(&failed_start);
        let group_key_lock = Arc::new(RwLock::new(group_key));

        let mut activity = engine.subscribe_receive_activity();
        let status_app = app.clone();
        tauri::async_runtime::spawn(async move {
            while activity.changed().await.is_ok() {
                let _ = status_app.emit("sync_changed", ());
            }
        });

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
                                id: summary.id.to_string(),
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
                        permit,
                    }) => {
                        // 防回环登记和写回在同一许可内；已排队的旧事件不能跨过关停边界。
                        let ctx = Arc::clone(&ev_capture_ctx);
                        let cb = Arc::clone(&ev_clipboard);
                        let _ = tokio::task::spawn_blocking(move || {
                            let _ = permit.if_current(|| {
                                let now_ms = current_unix_ms();
                                {
                                    let mut ctx = ctx
                                        .lock()
                                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                                    ctx.echo_guard.remember(content_hash, now_ms);
                                    if let Some(write_hash) = compute_primary_hash(&formats) {
                                        ctx.echo_guard.remember(write_hash, now_ms);
                                    }
                                }
                                if let Err(err) = cb.write(&formats) {
                                    let _ = err;
                                    tracing::warn!("universal clipboard write-back failed");
                                }
                            });
                        })
                        .await;
                    }
                    Ok(SyncEvent::DeviceListChanged) => {
                        let _ = ev_app.emit("sync_changed", ());
                    }
                    Ok(
                        SyncEvent::ExchangeChanged
                        | SyncEvent::RegularPathChanged
                        | SyncEvent::PeerStateChanged { .. },
                    ) => {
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
        let blob_engine = engine.clone();
        let blob_reader: BlobReaderFn = Arc::new(move |peer, hash| {
            let engine = blob_engine.clone();
            Box::pin(async move { engine.read_shared_blob(peer, hash).await })
        });
        let probe_engine = engine.clone();
        let authorize_probe: ProbeAuthorizer = Arc::new(move |peer| {
            let engine = probe_engine.clone();
            Box::pin(async move {
                engine
                    .store()
                    .get_device(peer)
                    .await
                    .ok()
                    .flatten()
                    .is_some_and(|dev| dev.trusted && dev.sync_mode != orava_store::SyncMode::Off)
            })
        });
        let mut sync_switch = net_engine.subscribe_sync_switch();
        tauri::async_runtime::spawn(async move {
            let path_writer = Arc::new(tokio::sync::Mutex::new(()));
            loop {
                let enabled = sync_switch.borrow_and_update().enabled;
                if enabled && let Ok(permit) = net_engine.sync_permit() {
                    let config = permit.transport_config();
                    let relay = if !config.allow_relay {
                        RelaySelection::Disabled
                    } else if let Some(url) = &config.custom_relay_url {
                        RelaySelection::Custom(url.clone())
                    } else {
                        RelaySelection::Default
                    };
                    let peer_engine = net_engine.clone();
                    let network_engine = net_engine.clone();
                    let peer_permit = permit.clone();
                    let network_permit = permit.clone();
                    let learned =
                        path_listener(net_engine.store().clone(), Arc::clone(&path_writer));
                    let bind = IrohTransport::bind_probing(
                        secret_bytes,
                        relay,
                        Arc::clone(&blob_reader),
                        permit.clone(),
                        Arc::clone(&authorize_probe),
                        TransportOptions {
                            preferred_port: config.preferred_port,
                            lan_discovery: config.lan_discovery,
                            on_peer_path_learned: Some(learned),
                            on_peer_discovered: Some(Arc::new(move |peer| {
                                if peer_permit.is_current() {
                                    peer_engine.reconnect_peer(peer);
                                }
                            })),
                            on_network_changed: Some(Arc::new(move || {
                                if network_permit.is_current() {
                                    network_engine.reconnect_all();
                                }
                            })),
                        },
                    );
                    match permit.run(bind).await {
                        Ok(Ok(transport)) => {
                            match permit.run(net_engine.store().list_devices()).await {
                                Ok(Ok(devices)) => {
                                    for device in devices.iter().filter(|device| device.trusted) {
                                        set_known_addrs(&transport, device);
                                    }
                                }
                                Ok(Err(err)) => {
                                    tracing::warn!(error = %err, "failed to load saved peer addresses")
                                }
                                Err(_) => {
                                    transport.close().await;
                                    continue;
                                }
                            }
                            {
                                let mut slot = net_slot
                                    .write()
                                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                                *slot = Some((permit.clone(), Arc::clone(&transport)));
                            }
                            let dyn_transport: Arc<dyn Transport> = transport.clone();
                            let handles = net_engine
                                .clone()
                                .spawn_background(dyn_transport, permit.clone());
                            let _ = net_app.emit("sync_changed", ());
                            tracing::info!("iroh P2P sync transport started");

                            permit.cancelled().await;
                            {
                                let mut slot = net_slot
                                    .write()
                                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                                *slot = None;
                            }
                            for handle in handles {
                                handle.abort();
                            }
                            // 同一密钥重新绑定；关闭端点会释放旧邀请、连接和传输中的数据。
                            transport.close().await;
                            let _ = net_app.emit("sync_changed", ());
                        }
                        Ok(Err(_)) => {
                            *net_failure
                                .write()
                                .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(permit);
                            let _ = net_app.emit("sync_changed", ());
                            tracing::warn!("failed to bind iroh P2P transport");
                        }
                        Err(_) => {}
                    }
                }
                if sync_switch.changed().await.is_err() {
                    break;
                }
            }
        });

        Self {
            engine,
            transport: transport_slot,
            failed_start,
            group_key: group_key_lock,
            is_dev,
        }
    }

    pub fn transport_start_failed(&self) -> bool {
        self.failed_start
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_ref()
            .is_some_and(SyncPermit::is_current)
    }

    pub fn effective_allow_relay(&self) -> Option<bool> {
        self.effective_relay_mode()
            .map(|mode| mode != RelayModeSetting::Disabled)
    }

    pub fn effective_relay_mode(&self) -> Option<RelayModeSetting> {
        let slot = self.transport.read().ok()?;
        let (permit, _) = slot.as_ref().filter(|(permit, _)| permit.is_current())?;
        Some(if !permit.allow_relay() {
            RelayModeSetting::Disabled
        } else if permit.transport_config().custom_relay_url.is_some() {
            RelayModeSetting::Custom
        } else {
            RelayModeSetting::Default
        })
    }

    pub fn effective_custom_relay_url(&self) -> Option<String> {
        let slot = self.transport.read().ok()?;
        let (permit, _) = slot.as_ref().filter(|(permit, _)| permit.is_current())?;
        permit.transport_config().custom_relay_url.clone()
    }

    pub fn local_direct_addrs(&self) -> Vec<String> {
        self.current_transport()
            .map_or_else(Vec::new, |transport| transport.local_direct_addrs())
    }

    pub async fn refresh_peer_addrs(&self, peer: DeviceId) {
        match self.engine.store().get_device(peer).await {
            Ok(Some(device)) if device.trusted => {
                if let Some(transport) = self.current_transport() {
                    set_known_addrs(&transport, &device);
                    self.engine.reconnect_peer(peer);
                }
            }
            Ok(_) => {}
            Err(err) => tracing::warn!(error = %err, "failed to refresh saved peer addresses"),
        }
    }

    pub fn current_transport(&self) -> Option<Arc<IrohTransport>> {
        self.transport
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_ref()
            .filter(|(permit, _)| permit.is_current())
            .map(|(_, transport)| Arc::clone(transport))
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

fn set_known_addrs(transport: &IrohTransport, device: &DeviceRecord) {
    let mut seen = std::collections::BTreeSet::new();
    let addrs = device
        .manual_direct_addrs
        .iter()
        .chain(&device.last_direct_addrs)
        .filter(|addr| seen.insert(addr.as_str()))
        .cloned()
        .collect::<Vec<_>>();
    transport.set_peer_known_addrs(device.device_id, &addrs, device.last_relay_url.as_deref());
}

fn path_listener(store: Store, writer: Arc<tokio::sync::Mutex<()>>) -> OnPeerPathLearnedFn {
    Arc::new(move |peer, mut direct, relay| {
        let store = store.clone();
        let writer = writer.clone();
        Box::pin(async move {
            let _writer = writer.lock().await;
            let device = match store.get_device(peer).await {
                Ok(Some(device)) if device.trusted => device,
                Ok(_) => return,
                Err(err) => {
                    tracing::warn!(error = %err, "failed to read peer before saving path");
                    return;
                }
            };
            for addr in &device.last_direct_addrs {
                if !direct.contains(addr) {
                    direct.push(addr.clone());
                }
            }
            direct.truncate(8);
            if direct == device.last_direct_addrs
                && (relay.is_none() || relay == device.last_relay_url)
            {
                return;
            }
            if let Err(err) = store.update_device_known_addrs(peer, direct, relay).await {
                tracing::warn!(error = %err, "failed to persist learned peer path");
            }
        })
    })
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
