//! 应用层同步运行时：桥接 `orava-sync`、`orava-net`（iroh）、系统钥匙串与前端事件。

use std::collections::HashMap;
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

use orava_core::{CaptureContext, ClipId, ClipboardSink, DeviceId, HlcClock, compute_primary_hash};
use orava_net::{
    BlobReaderFn, IrohTransport, OnConfigEnvelopeFn, OnPeerPathLearnedFn, ProbeAuthorizer,
    RelaySelection, TransportOptions,
};
use orava_store::{DeviceRecord, Store, SyncMode};
use orava_sync::{
    DeviceIdentity, GroupKey, MetaField, PeerConnectionState, SyncConfig, SyncEngine, SyncEvent,
    SyncPermit, Transport,
};
use tauri::{AppHandle, Emitter, Manager};

use crate::lifecycle::Lifecycle;
use crate::secrets;
use crate::state::{
    ClipBlobArrivedEvent, ClipsChangedEvent, ClipsRemovedEvent, ClipsUpdatedEvent,
    RelayModeSetting, current_unix_ms,
};

fn list_change(
    event: &Result<SyncEvent, tokio::sync::broadcast::error::RecvError>,
) -> Option<ClipsChangedEvent> {
    match event {
        Ok(SyncEvent::RemoteClipArrived { summary, merged }) => Some(ClipsChangedEvent {
            id: summary.id.to_string(),
            deduped: *merged,
        }),
        Ok(SyncEvent::RemoteMetaApplied {
            clip_id,
            field: MetaField::Touched,
            ..
        }) => Some(ClipsChangedEvent {
            id: clip_id.to_string(),
            deduped: true,
        }),
        // 与信箱批量刷新约定一致，空 ID 表示整页失效。
        Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => Some(ClipsChangedEvent {
            id: String::new(),
            deduped: false,
        }),
        _ => None,
    }
}

type ActiveTransport = Option<(SyncPermit, Arc<IrohTransport>)>;
const PATH_WRITE_INTERVAL: Duration = Duration::from_secs(5);

#[derive(Default)]
pub(crate) struct PeerAddressSlot {
    flushing: bool,
    pub(crate) pending: LearnedPath,
}

/// 按设备隔离的地址更新协调器：
/// - 不同设备的地址学习、手动直连地址设置与重连互不阻塞；
/// - 传输端点启动快照与发布期间持 `transport_publish.write()`，保证手动更新不会在快照与发布之间丢失。
#[derive(Default)]
pub(crate) struct PeerAddressUpdates {
    transport_publish: tokio::sync::RwLock<()>,
    peers: Mutex<HashMap<DeviceId, Arc<tokio::sync::Mutex<PeerAddressSlot>>>>,
}

pub(crate) struct PeerAddressGuard<'a> {
    _publish_read: tokio::sync::RwLockReadGuard<'a, ()>,
    slot: tokio::sync::OwnedMutexGuard<PeerAddressSlot>,
}

impl PeerAddressGuard<'_> {
    pub(crate) fn clear_pending(&mut self) {
        self.slot.pending = LearnedPath::default();
        self.slot.flushing = false;
    }
}

impl PeerAddressUpdates {
    fn slot_handle(&self, peer: DeviceId) -> Arc<tokio::sync::Mutex<PeerAddressSlot>> {
        let mut map = self
            .peers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        Arc::clone(map.entry(peer).or_default())
    }

    pub(crate) async fn lock_peer(&self, peer: DeviceId) -> PeerAddressGuard<'_> {
        let publish_read = self.transport_publish.read().await;
        let slot = self.slot_handle(peer).lock_owned().await;
        PeerAddressGuard {
            _publish_read: publish_read,
            slot,
        }
    }

    pub(crate) async fn lock_transport_publish(&self) -> tokio::sync::RwLockWriteGuard<'_, ()> {
        self.transport_publish.write().await
    }

    pub(crate) fn clear_all(&self) {
        self.peers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clear();
    }
}

/// 托管同步引擎、iroh P2P 传输与组密钥的共享运行时。
#[derive(Clone)]
pub struct SyncRuntime {
    pub engine: SyncEngine,
    transport: Arc<RwLock<ActiveTransport>>,
    pub(crate) address_updates: Arc<PeerAddressUpdates>,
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
        lifecycle: &Lifecycle,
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
        let mut activity_shutdown = lifecycle.token();
        let activity_task = tauri::async_runtime::spawn(async move {
            loop {
                tokio::select! {
                    biased;
                    _ = activity_shutdown.cancelled() => break,
                    res = activity.changed() => {
                        if res.is_err() {
                            break;
                        }
                        let _ = status_app.emit("sync_changed", ());
                    }
                }
            }
        });
        lifecycle.register_tauri_task("sync_activity", activity_task);

        // 1. 订阅同步事件：刷新前端列表、触发通用剪贴板防回环写回
        let mut events_rx = engine.subscribe_events();
        let ev_app = app.clone();
        let ev_store = store.clone();
        let ev_capture_ctx = Arc::clone(&capture_ctx);
        let ev_clipboard = Arc::clone(&clipboard);
        let mut events_shutdown = lifecycle.token();
        let events_task = tauri::async_runtime::spawn(async move {
            loop {
                let event = tokio::select! {
                    biased;
                    _ = events_shutdown.cancelled() => break,
                    event = events_rx.recv() => event,
                };
                if let Some(change) = list_change(&event)
                    && ev_app.emit("clips_changed", change).is_err()
                {
                    tracing::warn!("cannot notify sync clip changes");
                }
                match event {
                    Ok(SyncEvent::RemoteClipArrived { .. }) => {}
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
                    Ok(SyncEvent::BlobArrived { hash }) => {
                        match ev_store.clip_ids_by_blob_hash(hash).await {
                            Ok(clip_ids) if !clip_ids.is_empty() => {
                                if let Some(state) = ev_app.try_state::<crate::state::AppState>() {
                                    state.image_previews.clear_thumbnails();
                                }
                                let _ = ev_app.emit(
                                    "clip_blob_arrived",
                                    ClipBlobArrivedEvent {
                                        clip_ids: clip_ids
                                            .into_iter()
                                            .map(|id| id.to_string())
                                            .collect(),
                                    },
                                );
                            }
                            Ok(_) => {}
                            Err(_) => {
                                tracing::warn!("failed to resolve clip ids for arrived blob");
                            }
                        }
                    }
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
                    Ok(SyncEvent::PeerStateChanged { peer, state }) => {
                        let _ = ev_app.emit("sync_changed", ());
                        if state == PeerConnectionState::Live
                            && let Some(app_state) = ev_app.try_state::<crate::state::AppState>()
                        {
                            app_state.mailbox.push_config_to_peer_if_enabled(peer);
                        }
                    }
                    Ok(SyncEvent::ExchangeChanged | SyncEvent::RegularPathChanged) => {
                        let _ = ev_app.emit("sync_changed", ());
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                        let _ = ev_app.emit("sync_changed", ());
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                }
            }
        });
        lifecycle.register_tauri_task("sync_events", events_task);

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
        let cfg_auth_engine = engine.clone();
        let cfg_authorizer: ProbeAuthorizer = Arc::new(move |peer| {
            let engine = cfg_auth_engine.clone();
            Box::pin(async move {
                if engine.is_removing(peer) {
                    return false;
                }
                match engine.store().get_device(peer).await {
                    Ok(Some(device)) => active_peer(&device, engine.local_id()),
                    Ok(None) => false,
                    Err(_) => {
                        tracing::warn!("cannot verify mailbox configuration peer");
                        false
                    }
                }
            })
        });
        let cfg_app = net_app.clone();
        let cfg_slots = Arc::new(tokio::sync::Semaphore::new(4));
        let on_config_envelope: OnConfigEnvelopeFn = Arc::new(move |peer, payload| {
            let app = cfg_app.clone();
            let slot = Arc::clone(&cfg_slots).try_acquire_owned();
            Box::pin(async move {
                let Ok(_slot) = slot else {
                    tracing::warn!("too many concurrent mailbox configuration frames");
                    return;
                };
                if let Some(state) = app.try_state::<crate::state::AppState>() {
                    state
                        .mailbox
                        .handle_inbound_config_envelope(peer, payload)
                        .await;
                }
            })
        });
        let mut sync_switch = net_engine.subscribe_sync_switch();
        let address_updates = Arc::new(PeerAddressUpdates::default());
        let path_writer = Arc::clone(&address_updates);
        let mut net_shutdown = lifecycle.token();
        let net_task = tauri::async_runtime::spawn(async move {
            loop {
                if net_shutdown.is_cancelled() {
                    break;
                }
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
                    let network_app = net_app.clone();
                    let peer_permit = permit.clone();
                    let network_permit = permit.clone();
                    path_writer.clear_all();
                    let learned = path_listener(
                        net_engine.store().clone(),
                        Arc::clone(&path_writer),
                        permit.clone(),
                        net_engine.local_id(),
                        PATH_WRITE_INTERVAL,
                    );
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
                                    if let Some(state) =
                                        network_app.try_state::<crate::state::AppState>()
                                    {
                                        state.mailbox.network_restored();
                                    }
                                }
                            })),
                            cfg_authorizer: Some(Arc::clone(&cfg_authorizer)),
                            on_config_envelope: Some(Arc::clone(&on_config_envelope)),
                        },
                    );
                    let bind_outcome = tokio::select! {
                        biased;
                        _ = net_shutdown.cancelled() => break,
                        res = permit.run(bind) => res,
                    };
                    match bind_outcome {
                        Ok(Ok(transport)) => {
                            // 从读取快照到发布端点，手动更新须在发布写锁外串行落库与刷新。
                            let publish_guard = path_writer.lock_transport_publish().await;
                            match permit.run(net_engine.store().list_devices()).await {
                                Ok(Ok(devices)) => {
                                    for device in devices
                                        .iter()
                                        .filter(|d| active_peer(d, net_engine.local_id()))
                                    {
                                        set_known_addrs(&transport, device);
                                    }
                                }
                                Ok(Err(_)) => {
                                    tracing::warn!("failed to load saved peer addresses")
                                }
                                Err(_) => {
                                    drop(publish_guard);
                                    transport.close().await;
                                    continue;
                                }
                            }
                            let published = {
                                let mut slot = net_slot
                                    .write()
                                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                                permit.if_current(|| {
                                    *slot = Some((permit.clone(), Arc::clone(&transport)))
                                })
                            };
                            drop(publish_guard);
                            if published.is_none() || net_shutdown.is_cancelled() {
                                {
                                    let mut slot = net_slot
                                        .write()
                                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                                    *slot = None;
                                }
                                transport.close().await;
                                if net_shutdown.is_cancelled() {
                                    break;
                                }
                                continue;
                            }
                            let dyn_transport: Arc<dyn Transport> = transport.clone();
                            let handles = net_engine
                                .clone()
                                .spawn_background(dyn_transport, permit.clone());
                            let _ = net_app.emit("sync_changed", ());
                            tracing::info!("iroh P2P sync transport started");

                            let shutting_down = tokio::select! {
                                biased;
                                _ = net_shutdown.cancelled() => true,
                                _ = permit.cancelled() => false,
                            };
                            {
                                let mut slot = net_slot
                                    .write()
                                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                                *slot = None;
                            }
                            for handle in handles {
                                handle.abort();
                            }
                            // 同一密钥重新绑定或退出；关闭端点会释放旧邀请、连接和传输中的数据。
                            transport.close().await;
                            if shutting_down {
                                break;
                            }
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
                tokio::select! {
                    biased;
                    _ = net_shutdown.cancelled() => break,
                    res = sync_switch.changed() => {
                        if res.is_err() {
                            break;
                        }
                    }
                }
            }
        });
        lifecycle.register_tauri_task("sync_transport", net_task);

        Self {
            engine,
            transport: transport_slot,
            address_updates,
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

    pub fn refresh_peer_addrs(&self, device: &DeviceRecord) {
        if let Some(transport) = self.current_transport() {
            if active_peer(device, self.engine.local_id()) {
                transport.allow_peer_connections(device.device_id);
                set_known_addrs(&transport, device);
                self.engine.reconnect_peer(device.device_id);
            } else {
                transport.evict_peer_connections(device.device_id);
                transport.set_peer_known_addrs(device.device_id, &[], None);
            }
        }
    }

    /// 设备移除落库后仅锁定该单台设备的地址槽，清理待写缓存并踢出底层连接。
    pub(crate) async fn clear_peer_addrs_after_removal(&self, peer: DeviceId) {
        let mut guard = self.address_updates.lock_peer(peer).await;
        guard.clear_pending();
        if let Some(transport) = self.current_transport() {
            transport.evict_peer_connections(peer);
            transport.set_peer_known_addrs(peer, &[], None);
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

    /// 按需向当前在线对端补拉单条记录缺失的 Blob 附件。
    pub async fn fetch_clip_missing_blobs(
        &self,
        clip_id: ClipId,
        timeout: Duration,
    ) -> Result<bool, orava_sync::SyncError> {
        let Some(transport) = self.current_transport() else {
            return Ok(false);
        };
        let dyn_transport: Arc<dyn Transport> = transport;
        self.engine
            .fetch_clip_missing_blobs(dyn_transport, clip_id, timeout)
            .await
    }

    pub fn current_group_key(&self) -> GroupKey {
        self.group_key
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// 必须先落盘，防止撤销信任后重启又回到旧云端命名空间。
    pub(crate) fn replace_group_key(&self, next: GroupKey) -> Result<(), crate::error::IpcError> {
        replace_group_key_with(&self.group_key, next, |key| {
            secrets::store_group_key(self.is_dev, key)
        })
    }
}

fn replace_group_key_with(
    slot: &RwLock<GroupKey>,
    next: GroupKey,
    persist: impl FnOnce(&GroupKey) -> Result<(), ()>,
) -> Result<(), crate::error::IpcError> {
    persist(&next).map_err(|_| crate::error::IpcError::Storage("mailbox_storage_error".into()))?;
    *slot
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = next;
    Ok(())
}

fn active_peer(device: &DeviceRecord, local_id: DeviceId) -> bool {
    device.device_id != local_id && device.trusted && device.sync_mode != SyncMode::Off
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

#[derive(Default)]
pub(crate) struct LearnedPath {
    direct: Vec<String>,
    relay: Option<String>,
}

impl LearnedPath {
    fn merge(&mut self, direct: Vec<String>, relay: Option<String>) {
        let mut latest = Vec::new();
        for addr in direct.into_iter().chain(self.direct.drain(..)) {
            if !latest.contains(&addr) {
                latest.push(addr);
                if latest.len() == 8 {
                    break;
                }
            }
        }
        self.direct = latest;
        if relay.is_some() {
            self.relay = relay;
        }
    }

    async fn persist(self, store: &Store, peer: DeviceId, local_id: DeviceId) -> bool {
        let device = match store.get_device(peer).await {
            Ok(Some(device)) if active_peer(&device, local_id) => device,
            Ok(_) => return false,
            Err(_) => {
                tracing::warn!("failed to read peer before saving path");
                return false;
            }
        };
        let mut path = Self {
            direct: device.last_direct_addrs.clone(),
            relay: None,
        };
        path.merge(self.direct, self.relay);
        if path.direct == device.last_direct_addrs
            && (path.relay.is_none() || path.relay == device.last_relay_url)
        {
            return true;
        }
        if store
            .update_device_known_addrs(peer, path.direct, path.relay)
            .await
            .is_err()
        {
            tracing::warn!("failed to persist learned peer path");
            return false;
        }
        true
    }
}

fn path_listener(
    store: Store,
    writer: Arc<PeerAddressUpdates>,
    permit: SyncPermit,
    local_id: DeviceId,
    interval: Duration,
) -> OnPeerPathLearnedFn {
    Arc::new(move |peer, direct, relay| {
        let store = store.clone();
        let writer = writer.clone();
        let permit = permit.clone();
        Box::pin(async move {
            let mut guard = writer.lock_peer(peer).await;
            if !permit.is_current() || peer == local_id {
                return;
            }
            if guard.slot.flushing {
                guard.slot.pending.merge(direct, relay);
                return;
            }
            // 首条立即写，每台设备只保留一个定时任务，且仅持该设备的槽锁，不阻塞其他设备。
            if !(LearnedPath { direct, relay })
                .persist(&store, peer, local_id)
                .await
            {
                return;
            }
            guard.slot.flushing = true;
            guard.slot.pending = LearnedPath::default();
            drop(guard);
            tokio::spawn(async move {
                let _ = permit
                    .run(async {
                        loop {
                            tokio::time::sleep(interval).await;
                            let mut guard = writer.lock_peer(peer).await;
                            if !guard.slot.flushing {
                                break;
                            }
                            let pending = std::mem::take(&mut guard.slot.pending);
                            if pending.direct.is_empty() && pending.relay.is_none() {
                                guard.slot.flushing = false;
                                break;
                            }
                            if !pending.persist(&store, peer, local_id).await {
                                guard.slot.flushing = false;
                                break;
                            }
                        }
                    })
                    .await;
            });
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

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod path_tests {
    use super::*;

    async fn setup(
        mode: orava_store::SyncMode,
    ) -> (
        tempfile::TempDir,
        Store,
        DeviceId,
        OnPeerPathLearnedFn,
        SyncEngine,
    ) {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path()).unwrap();
        let peer = DeviceIdentity::generate().device_id();
        store
            .upsert_device(DeviceRecord {
                device_id: peer,
                name: "peer".into(),
                platform: "test".into(),
                trusted: true,
                sync_mode: mode,
                added_by: None,
                added_hlc: None,
                last_seen_ms: None,
                last_direct_addrs: vec![],
                last_relay_url: None,
                manual_direct_addrs: vec!["10.0.0.5:5000".into()],
            })
            .await
            .unwrap();
        let engine = SyncEngine::new(
            DeviceIdentity::generate(),
            "self",
            "test",
            store.clone(),
            Arc::default(),
            SyncConfig::default(),
        );
        let listener = path_listener(
            store.clone(),
            Arc::new(PeerAddressUpdates::default()),
            engine.sync_permit().unwrap(),
            engine.local_id(),
            Duration::from_millis(100),
        );
        (dir, store, peer, listener, engine)
    }

    #[tokio::test]
    async fn off_peer_does_not_learn_paths() {
        let (_dir, store, peer, learned, _engine) = setup(orava_store::SyncMode::Off).await;
        learned(
            peer,
            vec!["10.0.0.1:5000".into()],
            Some("https://relay.example.com".into()),
        )
        .await;
        let saved = store.get_device(peer).await.unwrap().unwrap();
        assert!(saved.last_direct_addrs.is_empty());
        assert_eq!(saved.last_relay_url, None);
    }

    #[tokio::test]
    async fn rapid_path_changes_are_coalesced_per_peer() {
        let (_dir, store, peer, learned, _engine) = setup(orava_store::SyncMode::Both).await;
        learned(peer, vec!["10.0.0.1:5000".into()], None).await;
        learned(peer, vec!["10.0.0.2:5000".into()], None).await;
        let saved = store.get_device(peer).await.unwrap().unwrap();
        assert_eq!(saved.last_direct_addrs, ["10.0.0.1:5000"]);
        assert_eq!(saved.manual_direct_addrs, ["10.0.0.5:5000"]);
        learned(peer, vec![], Some("https://relay.example.com".into())).await;
        learned(peer, vec!["10.0.0.3:5000".into()], None).await;
        tokio::time::timeout(Duration::from_secs(3), async {
            loop {
                let saved = store.get_device(peer).await.unwrap().unwrap();
                if saved
                    .last_direct_addrs
                    .first()
                    .is_some_and(|addr| addr == "10.0.0.3:5000")
                {
                    assert_eq!(
                        saved.last_relay_url.as_deref(),
                        Some("https://relay.example.com")
                    );
                    assert_eq!(saved.manual_direct_addrs, ["10.0.0.5:5000"]);
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
    }

    #[test]
    fn group_key_rotation_keeps_previous_key_when_keyring_persist_fails() {
        let old = GroupKey::generate();
        let next = GroupKey::generate();
        let slot = RwLock::new(old.clone());

        let err = replace_group_key_with(&slot, next.clone(), |_| Err(())).unwrap_err();
        assert!(matches!(
            err,
            crate::error::IpcError::Storage(code) if code == "mailbox_storage_error"
        ));
        assert!(*slot.read().unwrap() == old);

        replace_group_key_with(&slot, next.clone(), |_| Ok(())).unwrap();
        assert!(*slot.read().unwrap() == next);
    }

    #[tokio::test]
    async fn per_peer_address_locks_do_not_block_other_peers_or_deadlock() {
        let updates = Arc::new(PeerAddressUpdates::default());
        let peer_a = DeviceId::from_bytes([1; 32]);
        let peer_b = DeviceId::from_bytes([2; 32]);

        let guard_a = updates.lock_peer(peer_a).await;
        // 持有 peer_a 锁时，peer_b 必须可立即获取并完成操作，无跨设备阻塞与死锁。
        let guard_b = tokio::time::timeout(Duration::from_millis(200), updates.lock_peer(peer_b))
            .await
            .expect("locking peer_b must not block on peer_a");
        drop(guard_b);
        drop(guard_a);

        // 传输发布写锁可正常获取并在释放后重新允许单设备读取。
        let pub_guard =
            tokio::time::timeout(Duration::from_millis(200), updates.lock_transport_publish())
                .await
                .expect("transport publish lock must acquire after peer locks release");
        drop(pub_guard);
    }
}

#[cfg(test)]
#[allow(clippy::expect_used)]
mod notification_tests {
    use super::*;

    #[test]
    fn remote_touch_refreshes_existing_clip() {
        let clip_id = ClipId::new_v7(42);
        let event = Ok(SyncEvent::RemoteMetaApplied {
            clip_id,
            field: MetaField::Touched,
            value: vec![],
        });
        let change = list_change(&event).expect("touch must refresh the list");
        assert_eq!(change.id, clip_id.to_string());
        assert!(change.deduped);
    }

    #[tokio::test]
    async fn overflow_refreshes_the_whole_list() {
        let (tx, mut rx) = tokio::sync::broadcast::channel(256);
        for _ in 0..257 {
            assert!(tx.send(SyncEvent::DeviceListChanged).is_ok());
        }
        let change = list_change(&rx.recv().await).expect("lag must refresh the list");
        assert!(change.id.is_empty());
        assert!(!change.deduped);
        assert!(list_change(&rx.recv().await).is_none());
    }
}
