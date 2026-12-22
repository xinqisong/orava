//! GPUI 完整后台运行时（Option 3A 严格隔离）：
//! - 独立持久化隔离数据目录（`%LOCALAPPDATA%\Orava GPUI Experiment`，不碰正式 `%APPDATA%\Orava`）
//! - 独立钥匙串服务名（`io.github.xinqisong.orava.gpui-exp`）
//! - 独立 P2P 同步端口（默认 `41843`，避开正式版 `41842`）
//! - 统一托管 Store、设置持久化、加密备份、P2P 同步（orava-sync + orava-net）、离线加密信箱（orava-mailbox）与更新检查。

use crate::{
    backup,
    cards::{self, Action, BackupFeedback, Card, Event, Events},
    secrets,
    settings_model::{
        BackupPreviewInfo, GpuiSettings, MailboxFormSubmission, MailboxRunPhase,
        MailboxStatusSnapshot, RelayModeSetting, SETTINGS_KEY, StorageStats, SyncDeviceSnapshot,
        SyncStatusSnapshot, UpdateCheckState,
    },
    updater,
};
use orava_core::{
    CaptureContext, CaptureOutcome, ClipId, ClipboardSink, ContentHash, DeviceId, Format, Kind,
    PreparedClip, compute_primary_hash, prepare, source_is_ignored,
};
use orava_mailbox::{
    MailboxConfig, MailboxCredentials, MailboxEngine, MailboxError, MailboxRunState, S3ObjectStore,
};
use orava_net::{
    BlobReaderFn, IrohTransport, OnPairedFn, ProbeAuthorizer, RelaySelection, TransportOptions,
};
use orava_store::{
    BackupEntry, BackupScope, DeviceRecord, PageQuery, Store, SyncMode, backup_hash,
};
use orava_sync::{
    GroupKey, PairingInvite, PeerConnectionState, RegularPath, SyncEngine, SyncPermit, Transport,
};
use std::{
    path::{Path, PathBuf},
    sync::{Arc, Mutex, RwLock, mpsc},
    time::Duration,
};
use tokio::sync::broadcast;
use zeroize::Zeroize;

mod mailbox;
const SEEDED_FLAG_KEY: &str = "gpui_seeded_v1";

fn check_entry(path: &Path) -> anyhow::Result<()> {
    use std::os::windows::fs::MetadataExt;
    match std::fs::symlink_metadata(path) {
        Ok(meta) => {
            anyhow::ensure!(
                meta.file_attributes() & 0x400 == 0,
                "reparse point in data path"
            );
            if meta.is_file() {
                anyhow::ensure!(
                    crate::native::single_link(path)?,
                    "shared file in data path"
                );
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e.into()),
    }
    Ok(())
}

fn isolated_dir(root: &Path, custom: Option<PathBuf>) -> anyhow::Result<PathBuf> {
    let dir = custom.unwrap_or_else(|| root.to_owned());
    let suffix = dir.strip_prefix(root)?;
    for part in suffix.components() {
        let std::path::Component::Normal(part) = part else {
            anyhow::bail!("invalid data path")
        };
        let text = part.to_string_lossy();
        anyhow::ensure!(
            !text.ends_with([' ', '.']) && !text.contains(':'),
            "invalid data path"
        );
    }
    for p in dir
        .ancestors()
        .take_while(|p| p.starts_with(root))
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
    {
        check_entry(p)?;
    }
    for entry in [
        "orava.db",
        "orava.db-wal",
        "orava.db-shm",
        "orava.db-journal",
        "blobs",
    ] {
        check_entry(&dir.join(entry))?;
    }
    if dir.join("blobs").try_exists()? {
        scan_blobs(&dir.join("blobs"), 0)?;
    }
    std::fs::create_dir_all(&dir)?;
    Ok(dir)
}

fn resolve_isolated_data_dir() -> anyhow::Result<PathBuf> {
    let root = crate::native::local_data_root()?.join("Orava GPUI Experiment");
    let custom =
        std::env::args().find_map(|arg| arg.strip_prefix("--data-dir=").map(PathBuf::from));
    isolated_dir(&root, custom)
}

// 对话框返回的路径也要检查，拒绝正式目录、设备路径、目录联接和硬链接。
pub fn safe_user_file(path: &Path) -> bool {
    use std::path::{Component, Prefix};
    if !path.is_absolute()
        || !matches!(path.components().next(),Some(Component::Prefix(p)) if matches!(p.kind(),Prefix::Disk(_)))
    {
        return false;
    }
    for c in path.components().skip(2) {
        let Component::Normal(part) = c else {
            return false;
        };
        let text = part.to_string_lossy();
        if text
            .trim_end_matches([' ', '.'])
            .eq_ignore_ascii_case("orava")
            || text.contains(':')
        {
            return false;
        }
    }
    path.ancestors()
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .all(|p| check_entry(p).is_ok())
}

struct PendingRestore {
    entries: Vec<BackupEntry>,
}

impl Drop for PendingRestore {
    fn drop(&mut self) {
        for entry in &mut self.entries {
            entry.data.zeroize();
        }
    }
}

type ActiveTransportSlot = Arc<RwLock<Option<(SyncPermit, Arc<IrohTransport>)>>>;

pub struct Runtime {
    data_dir: PathBuf,
    store: Store,
    capture: Arc<Mutex<CaptureContext>>,
    settings: Arc<RwLock<GpuiSettings>>,
    sync_engine: SyncEngine,
    group_key: Arc<RwLock<GroupKey>>,
    transport: ActiveTransportSlot,
    transport_failed: Arc<RwLock<bool>>,
    mailbox_engine: Arc<RwLock<Option<MailboxEngine>>>,
    mailbox_error: Arc<RwLock<Option<String>>>,
    pending_restore: Arc<Mutex<Option<PendingRestore>>>,
    preview_task: Mutex<Option<tokio::task::JoinHandle<()>>>,
    command: tokio::sync::mpsc::UnboundedSender<Action>,
    mailbox_jobs: Mutex<Vec<tokio::task::JoinHandle<()>>>,
    mailbox_epoch: std::sync::atomic::AtomicU64,
    cards_writer: tokio::sync::Mutex<()>,
    update_state: Mutex<UpdateCheckState>,
    events: Events,
    bus: broadcast::Sender<Event>,
}

impl Runtime {
    pub fn start(
        events: Events,
        rx: mpsc::Receiver<Action>,
    ) -> anyhow::Result<(
        std::thread::JoinHandle<()>,
        GpuiSettings,
        broadcast::Sender<Event>,
    )> {
        let data_dir = resolve_isolated_data_dir()?;
        let (bus, _) = broadcast::channel(256);
        let bus_ret = bus.clone();

        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()?;

        let (async_tx, mut async_rx) = tokio::sync::mpsc::unbounded_channel();
        let (runtime, initial_settings) = rt.block_on(Self::init(
            data_dir,
            events,
            bus,
            async_tx.clone(),
            secrets::load_or_create_identity(),
            secrets::load_or_create_group_key(),
        ))?;

        let handle = std::thread::spawn(move || {
            let runtime = Arc::new(runtime);
            rt.block_on(async {
                runtime.start_background_services().await;
                if runtime.publish_cards().await.is_err() {
                    runtime.emit(Event::Failed);
                }
                runtime.emit(Event::SettingsLoaded(runtime.settings_snapshot()));
                runtime.publish_storage_stats().await;
                runtime.publish_sync_status().await;
                runtime.publish_mailbox_status().await;

                if runtime.settings_snapshot().auto_check_updates {
                    runtime.check_updates();
                }

                // 在专用阻塞任务里接收命令，不阻塞 Tokio worker 线程

                std::thread::spawn(move || {
                    while let Ok(action) = rx.recv() {
                        let is_stop = matches!(action, Action::Stop);
                        if async_tx.send(action).is_err() || is_stop {
                            break;
                        }
                    }
                });

                while let Some(action) = async_rx.recv().await {
                    if matches!(action, Action::Stop) {
                        break;
                    }
                    runtime.handle_action(action).await;
                }

                runtime.shutdown().await;
            });
            drop(rt);
        });

        Ok((handle, initial_settings, bus_ret))
    }

    async fn init(
        data_dir: PathBuf,
        events: Events,
        bus: broadcast::Sender<Event>,
        command: tokio::sync::mpsc::UnboundedSender<Action>,
        identity: orava_sync::DeviceIdentity,
        group_key: GroupKey,
    ) -> anyhow::Result<(Self, GpuiSettings)> {
        let store = Store::open(&data_dir)?;
        let settings = match store.get_setting(SETTINGS_KEY).await? {
            Some(raw) => {
                // 损坏的隐私配置不能恢复成自动采集、自动联网。
                serde_json::from_str::<GpuiSettings>(&raw)
                    .map_err(|_| anyhow::anyhow!("invalid isolated settings"))?;
                GpuiSettings::from_disk(&raw)
            }
            None => GpuiSettings::default(),
        };

        let local_id = identity.device_id();

        let latest = store.latest_hlc_within_drift(cards::now()).await?;
        let mut capture = CaptureContext::new(local_id)
            .with_clock(Arc::new(Mutex::new(orava_core::HlcClock::new(latest))));
        capture.policy = settings.to_capture_policy();

        let seeded = store.get_setting(SEEDED_FLAG_KEY).await?.is_some();
        if !seeded && store.count().await? == 0 {
            cards::seed_demo_clips(&store, &mut capture).await?;
            let _ = store.set_setting(SEEDED_FLAG_KEY, "1").await;
        }

        let clock = Arc::clone(&capture.clock);
        let device_name = detect_device_name();
        let platform = orava_platform::platform_name();
        let sync_engine = SyncEngine::new(
            identity,
            device_name,
            platform,
            store.clone(),
            clock,
            settings.to_sync_config(),
        );
        sync_engine.set_config_and_transport(
            settings.to_sync_config(),
            settings.to_sync_transport_config(),
        );

        let rt = Self {
            data_dir,
            store,
            capture: Arc::new(Mutex::new(capture)),
            settings: Arc::new(RwLock::new(settings.clone())),
            sync_engine,
            group_key: Arc::new(RwLock::new(group_key)),
            transport: Arc::new(RwLock::new(None)),
            transport_failed: Arc::new(RwLock::new(false)),
            mailbox_engine: Arc::new(RwLock::new(None)),
            mailbox_error: Arc::new(RwLock::new(None)),
            pending_restore: Arc::new(Mutex::new(None)),
            preview_task: Default::default(),
            command,
            mailbox_jobs: Default::default(),
            mailbox_epoch: Default::default(),
            cards_writer: Default::default(),
            update_state: Mutex::new(UpdateCheckState::Idle),
            events,
            bus,
        };
        Ok((rt, settings))
    }

    fn emit(&self, event: Event) {
        let _ = self.bus.send(event.clone());
        let _ = self.events.send(event);
    }

    fn settings_snapshot(&self) -> GpuiSettings {
        self.settings
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    async fn start_background_services(self: &Arc<Self>) {
        // 监听同步事件刷新界面
        let mut rx = self.sync_engine.subscribe_events();
        let this = Arc::clone(self);
        tokio::spawn(async move {
            loop {
                let ev = match rx.recv().await {
                    Ok(ev) => ev,
                    Err(broadcast::error::RecvError::Closed) => break,
                    Err(broadcast::error::RecvError::Lagged(_)) => {
                        let _ = this.publish_cards().await;
                        this.publish_sync_status().await;
                        continue;
                    }
                };
                match ev {
                    orava_sync::SyncEvent::RemoteClipArrived { .. }
                    | orava_sync::SyncEvent::RemoteMetaApplied { .. }
                    | orava_sync::SyncEvent::BlobArrived { .. } => {
                        let _ = this.publish_cards().await;
                        this.publish_storage_stats().await;
                    }
                    orava_sync::SyncEvent::DeviceListChanged
                    | orava_sync::SyncEvent::PeerStateChanged { .. }
                    | orava_sync::SyncEvent::ExchangeChanged
                    | orava_sync::SyncEvent::RegularPathChanged => {
                        this.publish_sync_status().await;
                    }
                    orava_sync::SyncEvent::UniversalClipboardWrite {
                        content_hash,
                        formats,
                        permit,
                    } => {
                        let capture = Arc::clone(&this.capture);
                        let _ = tokio::task::spawn_blocking(move || {
                            let _ = permit.if_current(|| {
                                let now_ms = cards::now();
                                {
                                    let mut cap = capture
                                        .lock()
                                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                                    cap.echo_guard.remember(content_hash, now_ms);
                                    if let Some(h) = compute_primary_hash(&formats) {
                                        cap.echo_guard.remember(h, now_ms);
                                    }
                                }
                                if let Ok(cb) = orava_platform::clipboard() {
                                    let _ = cb.write(&formats);
                                }
                            });
                        })
                        .await;
                    }
                }
            }
        });

        self.rebuild_sync_transport().await;
        self.rebuild_mailbox_engine().await;
    }

    async fn rebuild_sync_transport(self: &Arc<Self>) {
        let s = self.settings_snapshot();
        self.sync_engine
            .set_config_and_transport(s.to_sync_config(), s.to_sync_transport_config());
        let old = self
            .transport
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        if let Some((_, t)) = old {
            t.close().await;
        }
        if !s.sync_enabled {
            *self
                .transport_failed
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = false;
            self.publish_sync_status().await;
            return;
        }

        let Ok(permit) = self.sync_engine.sync_permit() else {
            self.publish_sync_status().await;
            return;
        };
        let secret_bytes = self.sync_engine.identity().secret_bytes();
        let relay = match s.relay_mode {
            RelayModeSetting::Default => RelaySelection::Default,
            RelayModeSetting::Disabled => RelaySelection::Disabled,
            RelayModeSetting::Custom => s
                .custom_relay_url
                .clone()
                .map_or(RelaySelection::Default, RelaySelection::Custom),
        };
        let blob_engine = self.sync_engine.clone();
        let blob_reader: BlobReaderFn = Arc::new(move |peer, hash| {
            let engine = blob_engine.clone();
            Box::pin(async move { engine.read_shared_blob(peer, hash).await })
        });
        let probe_engine = self.sync_engine.clone();
        let authorize_probe: ProbeAuthorizer = Arc::new(move |peer| {
            let engine = probe_engine.clone();
            Box::pin(async move {
                engine
                    .store()
                    .get_device(peer)
                    .await
                    .ok()
                    .flatten()
                    .is_some_and(|d| d.trusted && d.sync_mode != SyncMode::Off)
            })
        });
        let command = self.command.clone();
        let options = TransportOptions {
            cfg_authorizer: Some(authorize_probe.clone()),
            on_config_envelope: Some(Arc::new(move |peer, bytes| {
                let command = command.clone();
                Box::pin(async move {
                    let _ = command.send(Action::MailboxIncoming(peer, bytes));
                })
            })),
            preferred_port: s.sync_port,
            lan_discovery: s.lan_discovery,
            ..Default::default()
        };

        let this = Arc::clone(self);
        tokio::spawn(async move {
            match IrohTransport::bind_probing(
                secret_bytes,
                relay,
                blob_reader,
                permit.clone(),
                authorize_probe,
                options,
            )
            .await
            {
                Ok(transport) => {
                    if !permit.is_current() {
                        transport.close().await;
                        return;
                    }
                    // 恢复已配对设备地址
                    if let Ok(devs) = this.store.list_devices().await {
                        for dev in devs {
                            if dev.trusted && dev.device_id != this.sync_engine.local_id() {
                                let addrs: Vec<String> = dev
                                    .manual_direct_addrs
                                    .into_iter()
                                    .chain(dev.last_direct_addrs)
                                    .collect();
                                transport.set_peer_known_addrs(
                                    dev.device_id,
                                    &addrs,
                                    dev.last_relay_url.as_deref(),
                                );
                            }
                        }
                    }
                    let published = permit.if_current(|| {
                        *this
                            .transport
                            .write()
                            .unwrap_or_else(std::sync::PoisonError::into_inner) =
                            Some((permit.clone(), transport.clone()));
                    });
                    if published.is_none() {
                        transport.close().await;
                        return;
                    }
                    *this
                        .transport_failed
                        .write()
                        .unwrap_or_else(std::sync::PoisonError::into_inner) = false;
                    let dyn_t: Arc<dyn Transport> = transport;
                    this.sync_engine.clone().spawn_background(dyn_t, permit);
                    this.publish_sync_status().await;
                }
                Err(_) => {
                    if !permit.is_current() {
                        return;
                    }
                    tracing::warn!("GPUI sync transport bind failed");
                    *this
                        .transport_failed
                        .write()
                        .unwrap_or_else(std::sync::PoisonError::into_inner) = true;
                    this.publish_sync_status().await;
                }
            }
        });
    }

    async fn rebuild_mailbox_engine(self: &Arc<Self>) {
        self.cancel_mailbox_jobs().await;
        *self
            .mailbox_engine
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
        let s = self.settings_snapshot();
        if !s.mailbox_enabled || !s.sync_enabled {
            *self
                .mailbox_error
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
            self.publish_mailbox_status().await;
            return;
        }
        let creds = match tokio::task::spawn_blocking(secrets::load_mailbox_credentials).await {
            Ok(Ok(Some(c))) => c,
            Ok(Ok(None)) => {
                *self
                    .mailbox_error
                    .write()
                    .unwrap_or_else(std::sync::PoisonError::into_inner) =
                    Some("mailbox_auth_failed".to_owned());
                self.publish_mailbox_status().await;
                return;
            }
            _ => {
                *self
                    .mailbox_error
                    .write()
                    .unwrap_or_else(std::sync::PoisonError::into_inner) =
                    Some("mailbox_storage_error".to_owned());
                self.publish_mailbox_status().await;
                return;
            }
        };
        let Some(cfg) = s.to_mailbox_config() else {
            *self
                .mailbox_error
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner) =
                Some("mailbox_invalid_config".to_owned());
            self.publish_mailbox_status().await;
            return;
        };
        match self.build_mailbox_engine(cfg, creds) {
            Ok(engine) => {
                self.start_polling(engine.clone(), s.mailbox_poll_interval_secs);
                *self
                    .mailbox_engine
                    .write()
                    .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(engine);
                *self
                    .mailbox_error
                    .write()
                    .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
            }
            Err(err) => {
                *self
                    .mailbox_error
                    .write()
                    .unwrap_or_else(std::sync::PoisonError::into_inner) =
                    Some(err.error_code().to_owned());
            }
        }
        self.publish_mailbox_status().await;
    }

    fn build_mailbox_engine(
        &self,
        cfg: MailboxConfig,
        creds: MailboxCredentials,
    ) -> Result<MailboxEngine, MailboxError> {
        let store_obj = Arc::new(S3ObjectStore::new(&cfg, creds)?);
        let group_key = self
            .group_key
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        let clock = Arc::clone(
            &self
                .capture
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clock,
        );
        MailboxEngine::new(
            self.sync_engine.local_id(),
            self.store.clone(),
            clock,
            cfg,
            &group_key,
            store_obj,
        )
    }

    async fn shutdown(&self) {
        self.sync_engine.stop_sync();
        self.cancel_mailbox_jobs().await;
        let old = self
            .transport
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        if let Some((_, t)) = old {
            t.close().await;
        }
        let _ = self.store.flush().await;
    }

    async fn handle_action(self: &Arc<Self>, action: Action) {
        match action {
            Action::Pause(paused) => {
                let mut next = self.settings_snapshot();
                next.paused = paused;
                self.save_settings(next).await;
            }
            Action::Capture(raw) => {
                let s = self.settings_snapshot();
                if s.paused
                    || raw
                        .source_app
                        .as_deref()
                        .is_some_and(|app| app.eq_ignore_ascii_case("orava-gpui.exe"))
                {
                    return;
                }
                let prepared = {
                    let mut cap = self
                        .capture
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    cap.policy = s.to_capture_policy();
                    prepare(raw, &mut cap)
                };
                let CaptureOutcome::New(clip) = prepared else {
                    return;
                };
                if self.sync_engine.insert_clip(clip).await.is_ok() {
                    let retention = s.to_retention_policy();
                    if retention.max_items.is_some() || retention.max_age_ms.is_some() {
                        let _ = self.store.evict(&retention, cards::now()).await;
                    }
                    let _ = self.publish_cards().await;
                    self.publish_storage_stats().await;
                }
            }
            Action::Pin(id, pinned) => {
                let _ = self
                    .sync_engine
                    .change_meta(id, orava_store::LocalMeta::Pinned(pinned), cards::now())
                    .await;
                let _ = self.publish_cards().await;
            }
            Action::Delete(id) => {
                let _ = self
                    .sync_engine
                    .change_meta(id, orava_store::LocalMeta::Deleted, cards::now())
                    .await;
                let _ = self.publish_cards().await;
                self.publish_storage_stats().await;
            }
            Action::Copy(id) => {
                if self.copy_clip(id).await.is_ok() {
                    self.emit(Event::Copied);
                } else {
                    self.emit(Event::Failed);
                }
            }
            Action::CopyPlainText(id) => {
                if self.copy_clip_plain_text(id).await.is_ok() {
                    self.emit(Event::Copied);
                } else {
                    self.emit(Event::Failed);
                }
            }
            Action::CopyOnly(id) => {
                if self.copy_clip(id).await.is_ok() {
                    self.emit(Event::CopiedOnly);
                } else {
                    self.emit(Event::Failed);
                }
            }
            Action::PublishScreenshot {
                png,
                owner_hwnd,
                done,
            } => {
                self.run_publish_screenshot(png, owner_hwnd, done).await;
            }
            Action::CopyRawPng {
                png,
                owner_hwnd,
                done,
            } => {
                let capture = Arc::clone(&self.capture);
                let result = tokio::task::spawn_blocking(move || {
                    let hash = ContentHash::compute(&png);
                    capture
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .echo_guard
                        .remember(hash, cards::now());
                    orava_platform::screenshot::copy_locally(owner_hwnd, &png)
                })
                .await;
                let _ = done.send(matches!(result, Ok(Ok(()))));
            }
            Action::StartScreenshot { from_tray } => {
                self.emit(Event::StartScreenshot { from_tray });
            }
            Action::Preview(id) => {
                let show_sensitive = self.settings_snapshot().show_sensitive_previews;
                let preview = self
                    .store
                    .get_for_preview_with_policy(id, show_sensitive)
                    .await
                    .ok()
                    .and_then(|detail| {
                        detail
                            .formats
                            .iter()
                            .find(|f| f.mime.starts_with("image/"))
                            .and_then(|f| cards::thumbnail(&f.bytes))
                    });
                self.emit(Event::Preview(id, preview));
            }
            Action::SaveSettings(boxed, seq) => {
                let mut next = self.settings_snapshot();
                next.apply_changes(&boxed.0, &boxed.1);
                self.save_settings(next).await;
                if seq != 0 {
                    self.emit(Event::SettingsAck(seq, self.settings_snapshot()));
                }
            }
            Action::CopySettingsText(text) => {
                let formats = [Format::text(text)];
                if let Some(hash) = compute_primary_hash(&formats) {
                    self.capture
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .echo_guard
                        .remember(hash, cards::now());
                }
                let result = tokio::task::spawn_blocking(move || {
                    orava_platform::clipboard()?.write(&formats)
                })
                .await;
                self.emit(Event::SettingsTextCopied(matches!(result, Ok(Ok(())))));
            }
            Action::RefreshStorageStats => {
                self.publish_storage_stats().await;
            }
            Action::ClearAllHistory => match self.store.clear_history(false).await {
                Ok(removed) => {
                    let count = u32::try_from(removed).unwrap_or(u32::MAX);
                    let _ = self.publish_cards().await;
                    self.publish_storage_stats().await;
                    self.emit(Event::HistoryCleared(Ok(count)));
                }
                Err(err) => {
                    self.emit(Event::HistoryCleared(Err(err.to_string())));
                }
            },
            Action::ExportBackup {
                scope,
                password,
                owner_hwnd,
            } => {
                let this = Arc::clone(self);
                tokio::spawn(async move {
                    this.run_export_backup(scope, password, owner_hwnd).await;
                });
            }
            Action::ChooseRestoreBackup { owner_hwnd } => {
                let this = Arc::clone(self);
                tokio::spawn(async move {
                    this.run_choose_restore(owner_hwnd).await;
                });
            }
            Action::PreviewRestoreBackup { path, password } => {
                let this = Arc::clone(self);
                self.cancel_preview().await;
                let task = tokio::spawn(async move {
                    this.run_preview_restore(path, password).await;
                });
                *self
                    .preview_task
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(task);
            }
            Action::CommitRestoreBackup => {
                self.run_commit_restore().await;
            }
            Action::CancelRestoreBackup => self.cancel_preview().await,
            Action::RefreshSyncStatus => {
                self.publish_sync_status().await;
            }
            Action::SyncCreateInvite => {
                self.run_create_invite().await;
            }
            Action::SyncPairWithToken(token) => {
                let this = Arc::clone(self);
                tokio::spawn(async move {
                    this.run_pair_with_token(token).await;
                });
            }
            Action::SyncPaired(pair) => {
                let (permit, invite, result) = *pair;
                self.accept_pair(permit, invite, result).await;
            }
            Action::SyncNow => {
                let this = Arc::clone(self);
                tokio::spawn(async move {
                    this.run_sync_now().await;
                });
            }
            Action::SyncSetDeviceMode { device_id, mode } => {
                if let Some(peer) = DeviceId::from_hex(&device_id) {
                    let _ = self.store.set_device_sync_mode(peer, mode).await;
                    if mode == SyncMode::Off {
                        self.sync_engine.disconnect_peer(peer);
                    } else {
                        self.sync_engine.reconnect_peer(peer);
                    }
                    self.publish_sync_status().await;
                }
            }
            Action::SyncRemoveDevice(device_id) => {
                self.run_remove_device(&device_id).await;
            }
            Action::SyncTestRelay(url) => {
                let this = Arc::clone(self);
                tokio::spawn(async move {
                    let res = orava_net::test_relay_url(&url)
                        .await
                        .map_err(|_| "无法连接到该中继服务器".to_owned());
                    this.emit(Event::SyncRelayTest(res));
                });
            }
            Action::RefreshMailboxStatus => {
                self.publish_mailbox_status().await;
            }
            Action::MailboxTestConnection(form) => {
                let this = Arc::clone(self);
                self.track_job(tokio::spawn(async move {
                    this.run_mailbox_test(*form).await;
                }));
            }
            Action::MailboxSaveAndEnable(form) => {
                let epoch = self.advance_mailbox_epoch();
                let this = self.clone();
                self.track_job(tokio::spawn(async move {
                    this.run_mailbox_save(*form, epoch).await;
                }));
            }
            Action::MailboxProbed(epoch, form, cfg, creds, supplied) => {
                if self.current_mailbox_epoch() == epoch {
                    let mut next = self.settings_snapshot();
                    next.set_mailbox_config(*cfg);
                    next.mailbox_enabled = true;
                    next.mailbox_poll_interval_secs = form.poll_interval_secs;
                    next.mailbox_sync_config = form.sync_config;
                    self.commit_mailbox(next, supplied.then_some(creds), false)
                        .await;
                }
            }
            Action::MailboxIncoming(peer, bytes) => self.receive_config(peer, &bytes).await,
            Action::MailboxDisable => {
                let mut next = self.settings_snapshot();
                next.mailbox_enabled = false;
                self.commit_mailbox(next, None, false).await;
            }
            Action::MailboxClearCredentials => {
                let mut next = self.settings_snapshot();
                next.mailbox_enabled = false;
                next.mailbox_sync_config = false;
                next.mailbox_account_id = None;
                next.mailbox_endpoint = None;
                next.mailbox_bucket = None;
                self.commit_mailbox(next, None, false).await;
            }
            Action::MailboxSyncNow => {
                let this = self.clone();
                self.track_job(tokio::spawn(async move {
                    this.run_mailbox_sync_now().await;
                }));
            }
            Action::CheckUpdates => self.check_updates(),
            Action::RefreshUpdateState => {
                let current = self
                    .update_state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .clone();
                self.emit(Event::UpdateState(current));
            }
            Action::Stop => {}
        }
    }

    fn check_updates(self: &Arc<Self>) {
        let mut state = self
            .update_state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if matches!(*state, UpdateCheckState::Checking) {
            return;
        }
        *state = UpdateCheckState::Checking;
        self.emit(Event::UpdateState(state.clone()));
        let this = self.clone();
        tokio::spawn(async move {
            let result = updater::check_for_updates().await;
            *this
                .update_state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = result.clone();
            this.emit(Event::UpdateState(result));
        });
    }

    async fn save_settings(self: &Arc<Self>, next: GpuiSettings) -> bool {
        let prev = self.settings_snapshot();
        if next
            .screenshot_shortcut
            .as_ref()
            .is_some_and(|shot| crate::settings_model::shortcuts_conflict(shot, &next.shortcut))
        {
            self.emit(Event::SettingsSaved(Err("快捷键冲突".into())));
            return false;
        }
        let Ok(json) = serde_json::to_string(&next) else {
            self.emit(Event::SettingsSaved(Err("设置序列化失败".to_owned())));
            self.emit(Event::SettingsLoaded(prev));
            return false;
        };
        if let Err(err) = self.store.set_setting(SETTINGS_KEY, &json).await {
            self.emit(Event::SettingsSaved(Err(format!("写入隔离库失败：{err}"))));
            self.emit(Event::SettingsLoaded(prev));
            return false;
        }
        *self
            .settings
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = next.clone();

        {
            let mut cap = self
                .capture
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            cap.policy = next.to_capture_policy();
        }

        let retention_changed =
            prev.max_items != next.max_items || prev.max_age_days != next.max_age_days;
        if retention_changed {
            let retention = next.to_retention_policy();
            if (retention.max_items.is_some() || retention.max_age_ms.is_some())
                && let Ok(evicted) = self.store.evict(&retention, cards::now()).await
                && evicted > 0
            {
                let _ = self.publish_cards().await;
                self.publish_storage_stats().await;
            }
        }

        let sync_transport_changed = prev.sync_enabled != next.sync_enabled
            || prev.relay_mode != next.relay_mode
            || prev.custom_relay_url != next.custom_relay_url
            || prev.lan_discovery != next.lan_discovery
            || prev.sync_port != next.sync_port;

        if sync_transport_changed {
            self.rebuild_sync_transport().await;
        } else if prev.universal_clipboard != next.universal_clipboard
            || prev.universal_clipboard_window_secs != next.universal_clipboard_window_secs
            || prev.auto_fetch_image_max_mb != next.auto_fetch_image_max_mb
        {
            self.sync_engine.set_config(next.to_sync_config());
        }

        if prev.sync_enabled != next.sync_enabled {
            self.rebuild_mailbox_engine().await;
        }
        if prev.auto_fetch_image_max_mb != next.auto_fetch_image_max_mb
            && let Some(engine) = self
                .mailbox_engine
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .as_ref()
        {
            engine.set_auto_fetch_blob_max_bytes(next.to_sync_config().auto_fetch_blob_max_bytes);
        }
        if prev.show_sensitive_previews != next.show_sensitive_previews {
            let _ = self.publish_cards().await;
        }

        self.emit(Event::SettingsSaved(Ok(next)));
        true
    }

    async fn copy_clip(&self, id: ClipId) -> anyhow::Result<()> {
        let detail = self.store.get(id).await?;
        let time = cards::now();
        {
            let mut cap = self
                .capture
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            cap.echo_guard.remember(detail.content_hash, time);
            if let Some(hash) = compute_primary_hash(&detail.formats) {
                cap.echo_guard.remember(hash, time);
            }
        }
        let formats = detail.formats;
        tokio::task::spawn_blocking(move || orava_platform::clipboard()?.write(&formats)).await??;
        Ok(())
    }

    async fn copy_clip_plain_text(&self, id: ClipId) -> anyhow::Result<()> {
        let detail = self.store.get(id).await?;
        let text = detail
            .formats
            .iter()
            .find(|f| f.mime == "text/plain")
            .cloned()
            .unwrap_or_else(|| Format::text(&detail.summary.preview_text));
        let formats = vec![text];
        let time = cards::now();
        {
            let mut cap = self
                .capture
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(hash) = compute_primary_hash(&formats) {
                cap.echo_guard.remember(hash, time);
            }
        }
        tokio::task::spawn_blocking(move || orava_platform::clipboard()?.write(&formats)).await??;
        Ok(())
    }

    async fn run_publish_screenshot(
        self: &Arc<Self>,
        png: Vec<u8>,
        owner_hwnd: isize,
        done: tokio::sync::oneshot::Sender<bool>,
    ) {
        let capture = Arc::clone(&self.capture);
        let settings = Arc::clone(&self.settings);
        let publish_res = tokio::task::spawn_blocking(move || {
            publish_edited_screenshot(png, &capture, &settings, |bytes| {
                orava_platform::screenshot::copy_locally(owner_hwnd, bytes)
                    .map_err(|_| anyhow::anyhow!("local screenshot copy failed"))
            })
        })
        .await;

        let Ok(Ok(prepared_opt)) = publish_res else {
            let _ = done.send(false);
            return;
        };
        let _ = done.send(true);

        if let Some((clip, sync_allowed)) = prepared_opt {
            let inserted = if sync_allowed {
                self.sync_engine.insert_clip(clip).await.is_ok()
            } else {
                self.store.insert(clip).await.is_ok()
            };
            if inserted {
                let retention = self.settings_snapshot().to_retention_policy();
                if retention.max_items.is_some() || retention.max_age_ms.is_some() {
                    let _ = self.store.evict(&retention, cards::now()).await;
                }
                let _ = self.publish_cards().await;
                self.publish_storage_stats().await;
                if sync_allowed
                    && let Some(mb) = self
                        .mailbox_engine
                        .read()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .clone()
                {
                    self.track_job(tokio::spawn(async move {
                        let _ = mb.push_auto(cards::now()).await;
                    }));
                }
            }
        }
        self.emit(Event::ScreenshotCopied);
    }

    async fn publish_cards(&self) -> anyhow::Result<()> {
        let _writer = self.cards_writer.lock().await;
        let show_sensitive = self.settings_snapshot().show_sensitive_previews;
        let mut cursor = None;
        let mut cards = Vec::new();
        loop {
            let page = self
                .store
                .page_for_preview(
                    PageQuery {
                        cursor,
                        limit: 200,
                        ..Default::default()
                    },
                    show_sensitive,
                )
                .await?;
            cards.extend(page.items.into_iter().map(|clip| Card {
                clip,
                preview: None,
            }));
            cursor = page.next_cursor;
            if cursor.is_none() {
                break;
            }
        }
        cards.sort_by_key(|card| !card.clip.pinned);
        self.emit(Event::Cards(cards));
        Ok(())
    }

    async fn publish_storage_stats(&self) {
        if self.bus.receiver_count() == 0 {
            return;
        }
        let count = self.store.count().await.unwrap_or(0);
        let total_bytes = self.store.storage_bytes().await.unwrap_or(0);
        let blobs_dir = self.data_dir.join("blobs");
        let blob_count = tokio::task::spawn_blocking(move || count_blob_files(&blobs_dir))
            .await
            .unwrap_or(0);
        self.emit(Event::StorageStats(StorageStats {
            count,
            blob_count,
            total_bytes,
            data_dir: self.data_dir.display().to_string(),
        }));
    }

    async fn publish_sync_status(&self) {
        let s = self.settings_snapshot();
        let local_info = self.sync_engine.local_device_info();
        let peer_states = self.sync_engine.peer_states();
        let records = self.store.list_devices().await.unwrap_or_default();

        let (transport_ready, local_direct_addrs) = {
            let guard = self
                .transport
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            match guard.as_ref() {
                Some((_, t)) => (true, t.local_direct_addrs()),
                None => (false, Vec::new()),
            }
        };
        let transport_start_failed = *self
            .transport_failed
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);

        let mut online_count = 0u32;
        let mut devices = Vec::new();
        for rec in records {
            if rec.device_id == local_info.device_id || !rec.trusted {
                continue;
            }
            let state = if s.sync_enabled {
                peer_states
                    .get(&rec.device_id)
                    .copied()
                    .unwrap_or(PeerConnectionState::Idle)
            } else {
                PeerConnectionState::Idle
            };
            if state == PeerConnectionState::Live {
                online_count += 1;
            }
            devices.push(SyncDeviceSnapshot {
                device_id: rec.device_id.to_hex(),
                name: rec.name,
                platform: rec.platform,
                sync_mode: rec.sync_mode,
                state,
                transport_path: if s.sync_enabled {
                    self.sync_engine.peer_regular_path(rec.device_id)
                } else {
                    RegularPath::Unknown
                },
                rtt_ms: self.sync_engine.peer_rtt_ms(rec.device_id),
            });
        }

        self.emit(Event::SyncStatus(SyncStatusSnapshot {
            transport_ready,
            transport_start_failed,
            local_device_id: local_info.device_id.to_hex(),
            device_name: local_info.name,
            local_direct_addrs,
            online_count,
            devices,
        }));
    }

    async fn publish_mailbox_status(&self) {
        let s = self.settings_snapshot();
        let has_creds = tokio::task::spawn_blocking(secrets::load_mailbox_credentials)
            .await
            .ok()
            .and_then(Result::ok)
            .flatten()
            .is_some();
        let engine = self
            .mailbox_engine
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        let init_err = self
            .mailbox_error
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();

        if let Some(eng) = engine
            && let Ok(st) = eng.status(cards::now()).await
        {
            let phase = match st.state {
                MailboxRunState::Idle => MailboxRunPhase::Idle,
                MailboxRunState::Syncing => MailboxRunPhase::Syncing,
                MailboxRunState::Backoff => MailboxRunPhase::Backoff,
                MailboxRunState::CircuitBroken => MailboxRunPhase::CircuitBroken,
            };
            self.emit(Event::MailboxStatus(MailboxStatusSnapshot {
                enabled: s.mailbox_enabled,
                configured: has_creds && s.mailbox_bucket.is_some(),
                phase,
                pending_ops: u32::try_from(st.pending_ops_count).unwrap_or(u32::MAX),
                last_error_code: st.last_error_code.or(init_err),
            }));
            return;
        }

        self.emit(Event::MailboxStatus(MailboxStatusSnapshot {
            enabled: s.mailbox_enabled,
            configured: has_creds && s.mailbox_bucket.is_some(),
            phase: if s.mailbox_enabled && s.sync_enabled {
                MailboxRunPhase::Idle
            } else {
                MailboxRunPhase::Disabled
            },
            pending_ops: 0,
            last_error_code: init_err,
        }));
    }

    async fn run_export_backup(&self, scope: BackupScope, password: String, owner_hwnd: isize) {
        let password = zeroize::Zeroizing::new(password);
        if let Err(msg) = backup::validate_export_password(&password) {
            self.emit(Event::Backup(BackupFeedback::Error(msg.to_owned())));
            return;
        }
        let picked =
            tokio::task::spawn_blocking(move || orava_platform::pick_backup_path(owner_hwnd, true))
                .await;
        let path = match picked {
            Ok(Ok(Some(p))) => p,
            Ok(Ok(None)) => {
                self.emit(Event::Backup(BackupFeedback::Cancelled));
                return;
            }
            _ => {
                self.emit(Event::Backup(BackupFeedback::Error(
                    "无法打开系统文件保存对话框".to_owned(),
                )));
                return;
            }
        };
        let ignored = self.settings_snapshot().ignored_apps;
        let snapshot = match self
            .store
            .backup_snapshot_excluding_apps(scope, ignored)
            .await
        {
            Ok(s) => s,
            Err(err) => {
                self.emit(Event::Backup(BackupFeedback::Error(format!(
                    "读取备份快照失败：{err}"
                ))));
                return;
            }
        };
        let count = u32::try_from(snapshot.entries.len()).unwrap_or(u32::MAX);
        let excluded = snapshot.excluded;
        let write_res = tokio::task::spawn_blocking(move || {
            backup::write_new_file(&path, scope, &snapshot.entries, password.as_bytes())
        })
        .await;
        match write_res {
            Ok(Ok(())) => self.emit(Event::Backup(BackupFeedback::Exported { count, excluded })),
            Ok(Err(msg)) => self.emit(Event::Backup(BackupFeedback::Error(msg.to_owned()))),
            Err(_) => self.emit(Event::Backup(BackupFeedback::Error(
                backup::ERR_IO.to_owned(),
            ))),
        }
    }

    async fn run_choose_restore(&self, owner_hwnd: isize) {
        let picked = tokio::task::spawn_blocking(move || {
            orava_platform::pick_backup_path(owner_hwnd, false)
        })
        .await;
        let path = match picked {
            Ok(Ok(Some(p))) => p,
            Ok(Ok(None)) => {
                self.emit(Event::Backup(BackupFeedback::Cancelled));
                return;
            }
            _ => {
                self.emit(Event::Backup(BackupFeedback::Error(
                    "无法打开系统文件选择对话框".to_owned(),
                )));
                return;
            }
        };
        let check_path = path.clone();
        match tokio::task::spawn_blocking(move || backup::read_file(&check_path)).await {
            Ok(Ok(_)) => self.emit(Event::Backup(BackupFeedback::RestoreFileSelected(path))),
            Ok(Err(msg)) => self.emit(Event::Backup(BackupFeedback::Error(msg.to_owned()))),
            Err(_) => self.emit(Event::Backup(BackupFeedback::Error(
                backup::ERR_IO.to_owned(),
            ))),
        }
    }

    async fn cancel_preview(&self) {
        let task = self
            .preview_task
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        if let Some(task) = task {
            task.abort();
            let _ = task.await;
        }
        self.pending_restore
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
    }

    async fn run_preview_restore(&self, path: PathBuf, password: String) {
        let password = zeroize::Zeroizing::new(password);
        let open_path = path.clone();
        let opened = tokio::task::spawn_blocking(move || {
            let bytes = backup::read_file(&open_path)?;
            backup::open_bytes(&bytes, password.as_bytes())
        })
        .await;
        let (scope, entries) = match opened {
            Ok(Ok(v)) => v,
            Ok(Err(msg)) => {
                self.emit(Event::Backup(BackupFeedback::Error(msg.to_owned())));
                return;
            }
            Err(_) => {
                self.emit(Event::Backup(BackupFeedback::Error(
                    backup::ERR_WRONG.to_owned(),
                )));
                return;
            }
        };
        let hashes: Vec<_> = entries.iter().filter_map(|e| backup_hash(e).ok()).collect();
        let counts = match self.store.backup_preview_counts(hashes).await {
            Ok(c) => c,
            Err(err) => {
                self.emit(Event::Backup(BackupFeedback::Error(format!(
                    "计算重复项失败：{err}"
                ))));
                return;
            }
        };
        let item_count = u32::try_from(entries.len()).unwrap_or(u32::MAX);
        let pinned_count =
            u32::try_from(entries.iter().filter(|e| e.pinned).count()).unwrap_or(u32::MAX);
        let duplicate_count = counts.duplicates;
        let would_import_count = counts.proposed.saturating_sub(counts.duplicates);

        *self
            .pending_restore
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(PendingRestore { entries });

        self.emit(Event::Backup(BackupFeedback::PreviewReady(
            BackupPreviewInfo {
                scope,
                item_count,
                pinned_count,
                duplicate_count,
                would_import_count,
            },
        )));
    }

    async fn run_commit_restore(&self) {
        let pending = self
            .pending_restore
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        let Some(mut pending) = pending else {
            self.emit(Event::Backup(BackupFeedback::Error(
                "恢复预览已失效，请重新选择备份文件".to_owned(),
            )));
            return;
        };
        let entries = std::mem::take(&mut pending.entries);
        match self
            .store
            .backup_restore(entries, self.sync_engine.local_id())
            .await
        {
            Ok(counts) => {
                let imported = counts.proposed.saturating_sub(counts.duplicates);
                let _ = self.publish_cards().await;
                self.publish_storage_stats().await;
                self.emit(Event::Backup(BackupFeedback::Restored {
                    imported,
                    duplicates: counts.duplicates,
                }));
            }
            Err(err) => {
                self.emit(Event::Backup(BackupFeedback::Error(format!(
                    "导入备份失败：{err}"
                ))));
            }
        }
    }

    async fn run_create_invite(self: &Arc<Self>) {
        let transport = self
            .transport
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_ref()
            .map(|(_, t)| Arc::clone(t));
        let Some(transport) = transport else {
            self.emit(Event::SyncInvite(Err(
                "P2P 传输尚未就绪，请先开启跨设备同步".to_owned(),
            )));
            return;
        };
        let local_info = self.sync_engine.local_device_info();
        let group_key = self
            .group_key
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        let this = Arc::clone(self);
        let on_paired: OnPairedFn = Arc::new(move |joiner| {
            let rt = Arc::clone(&this);
            Box::pin(async move {
                let now_ms = cards::now();
                let rec = DeviceRecord {
                    device_id: joiner.device_id,
                    name: joiner.name,
                    platform: joiner.platform,
                    trusted: true,
                    sync_mode: SyncMode::Both,
                    added_by: Some(rt.sync_engine.local_id()),
                    added_hlc: None,
                    last_seen_ms: Some(now_ms),
                    last_direct_addrs: Vec::new(),
                    last_relay_url: None,
                    manual_direct_addrs: Vec::new(),
                };
                rt.store.upsert_device(rec).await?;
                rt.publish_sync_status().await;
                Ok(())
            })
        });
        let invite =
            transport.create_pairing_invite(local_info, group_key, cards::now(), on_paired);
        let res = invite
            .encode_token()
            .map_err(|_| "生成邀请码失败".to_owned());
        self.emit(Event::SyncInvite(res));
    }

    async fn run_pair_with_token(&self, token: String) {
        let invite = match PairingInvite::decode_token(token.trim()) {
            Ok(i) => i,
            Err(_) => {
                self.emit(Event::SyncPaired(Err(
                    "邀请码格式有误，请复制完整的 orava-pair:v1:… 邀请码".to_owned(),
                )));
                return;
            }
        };
        if invite.node_id == self.sync_engine.local_id() {
            self.emit(Event::SyncPaired(Err(
                "不能与本机配对，请使用另一台设备生成的邀请码".to_owned(),
            )));
            return;
        }
        let transport = self
            .transport
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_ref()
            .map(|(_, t)| Arc::clone(t));
        let Some(transport) = transport else {
            self.emit(Event::SyncPaired(Err("P2P 传输尚未就绪".to_owned())));
            return;
        };
        let Ok(permit) = self.sync_engine.sync_permit() else {
            self.emit(Event::SyncPaired(Err("同步已关闭".into())));
            return;
        };
        let local_info = self.sync_engine.local_device_info();
        match transport.pair_with_invite(&invite, local_info).await {
            Ok(result) => {
                let _ = self
                    .command
                    .send(Action::SyncPaired(Box::new((permit, invite, result))));
            }
            Err(_) => self.emit(Event::SyncPaired(
                Err("配对失败，请检查网络与邀请码".into()),
            )),
        }
    }

    async fn persist_group(&self, key: GroupKey) -> bool {
        let stored = key.clone();
        if !matches!(
            tokio::task::spawn_blocking(move || secrets::store_group_key(&stored)).await,
            Ok(Ok(()))
        ) {
            return false;
        }
        *self
            .group_key
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = key;
        true
    }

    async fn accept_pair(
        self: &Arc<Self>,
        permit: SyncPermit,
        invite: PairingInvite,
        result: orava_net::PairingResult,
    ) {
        if !permit.is_current() {
            self.emit(Event::SyncPaired(Err("同步设置已更改，请重新配对".into())));
            return;
        }
        let previous = self
            .group_key
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        if !self.persist_group(result.group_key).await {
            self.emit(Event::SyncPaired(Err("无法保存设备组密钥".into())));
            return;
        }
        let now_ms = cards::now();
        let rec = DeviceRecord {
            device_id: result.inviter.device_id,
            name: result.inviter.name.clone(),
            platform: result.inviter.platform,
            trusted: true,
            sync_mode: SyncMode::Both,
            added_by: Some(result.inviter.device_id),
            added_hlc: None,
            last_seen_ms: Some(now_ms),
            last_direct_addrs: invite.direct_addrs,
            last_relay_url: invite.relay_url,
            manual_direct_addrs: Vec::new(),
        };
        if let Err(err) = self.store.upsert_device(rec).await {
            if !self.persist_group(previous).await {
                self.cancel_mailbox_jobs().await;
            }
            self.emit(Event::SyncPaired(Err(format!("写入设备记录失败：{err}"))));
            return;
        }
        self.rebuild_mailbox_engine().await;
        if let Some((_, t)) = self
            .transport
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_ref()
        {
            t.remember_peer_addr(result.inviter_addr);
        }
        self.sync_engine.reconnect_peer(result.inviter.device_id);
        self.publish_sync_status().await;
        self.emit(Event::SyncPaired(Ok(result.inviter.name)));
    }

    async fn run_sync_now(&self) {
        let transport = self
            .transport
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_ref()
            .map(|(_, t)| Arc::clone(t));
        let Some(transport) = transport else {
            self.emit(Event::SyncManualResult(Err("P2P 传输尚未就绪".to_owned())));
            return;
        };
        let dyn_t: Arc<dyn Transport> = transport;
        let devices = self.store.list_devices().await.unwrap_or_default();
        let mut attempted = 0u32;
        let mut exchanged = 0u32;
        for dev in devices {
            if !dev.trusted
                || dev.device_id == self.sync_engine.local_id()
                || dev.sync_mode == SyncMode::Off
            {
                continue;
            }
            attempted += 1;
            if self
                .sync_engine
                .sync_once_with_peer(Arc::clone(&dyn_t), dev.device_id)
                .await
                .is_ok()
            {
                exchanged += 1;
            }
        }
        self.publish_sync_status().await;
        self.emit(Event::SyncManualResult(Ok((attempted, exchanged))));
    }

    async fn run_remove_device(self: &Arc<Self>, device_id: &str) {
        let Some(peer) = DeviceId::from_hex(device_id) else {
            return;
        };
        let Ok(lease) = self.sync_engine.begin_device_removal(peer) else {
            self.emit(Event::SyncError("移除设备失败".to_owned()));
            return;
        };
        let previous = self
            .group_key
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        if !self.persist_group(GroupKey::generate()).await {
            self.emit(Event::SyncError("无法更新设备组密钥，未移除设备".into()));
            return;
        }
        self.cancel_mailbox_jobs().await;
        if self
            .sync_engine
            .finish_device_removal(lease, cards::now())
            .await
            .is_err()
        {
            self.emit(Event::SyncError("移除设备失败".into()));
            if !self.persist_group(previous).await {
                return;
            }
        }
        self.rebuild_mailbox_engine().await;
        self.publish_sync_status().await;
    }

    async fn build_mailbox_from_form(
        &self,
        form: &MailboxFormSubmission,
    ) -> Result<(MailboxConfig, MailboxCredentials, bool), String> {
        let bucket = form.bucket.trim().to_owned();
        if bucket.is_empty() {
            return Err("mailbox_invalid_config".to_owned());
        }
        let s = self.settings_snapshot();
        let cfg = MailboxConfig {
            provider: form.provider.into(),
            account_id: form
                .account_id
                .as_deref()
                .map(str::trim)
                .filter(|v| !v.is_empty())
                .map(str::to_owned),
            endpoint: form
                .endpoint
                .as_deref()
                .map(str::trim)
                .filter(|v| !v.is_empty())
                .map(str::to_owned),
            region: form.region.trim().to_owned(),
            bucket,
            prefix: form.prefix.clone(),
            path_style: form.path_style,
            retention_days: form.retention_days,
            auto_fetch_blob_max_bytes: u64::from(s.auto_fetch_image_max_mb) * 1024 * 1024,
        };
        cfg.validate().map_err(|e| e.error_code().to_owned())?;

        let ak = form
            .access_key_id
            .as_deref()
            .map(str::trim)
            .filter(|v| !v.is_empty());
        let sk = form
            .secret_access_key
            .as_deref()
            .map(str::trim)
            .filter(|v| !v.is_empty());

        match (ak, sk) {
            (Some(ak), Some(sk)) => {
                let creds = MailboxCredentials::new(ak, sk);
                creds.validate().map_err(|e| e.error_code().to_owned())?;
                Ok((cfg, creds, true))
            }
            (None, None) => {
                if s.to_mailbox_config()
                    .and_then(|old| old.resolved_endpoint().ok())
                    != cfg.resolved_endpoint().ok()
                {
                    return Err("mailbox_auth_failed".into());
                }
                let stored = tokio::task::spawn_blocking(secrets::load_mailbox_credentials)
                    .await
                    .map_err(|_| "mailbox_storage_error".to_owned())?
                    .map_err(|_| "mailbox_storage_error".to_owned())?;
                match stored {
                    Some(creds) => Ok((cfg, creds, false)),
                    None => Err("mailbox_invalid_config".to_owned()),
                }
            }
            _ => Err("mailbox_invalid_config".to_owned()),
        }
    }

    async fn run_mailbox_test(&self, form: MailboxFormSubmission) {
        let (cfg, creds, _) = match self.build_mailbox_from_form(&form).await {
            Ok(v) => v,
            Err(code) => {
                self.emit(Event::MailboxTest(Err(code)));
                return;
            }
        };
        let engine = match self.build_mailbox_engine(cfg, creds) {
            Ok(e) => e,
            Err(err) => {
                self.emit(Event::MailboxTest(Err(err.error_code().to_owned())));
                return;
            }
        };
        match tokio::time::timeout(Duration::from_secs(15), engine.test_connection()).await {
            Ok(Ok(ms)) => self.emit(Event::MailboxTest(Ok(ms))),
            Ok(Err(err)) => self.emit(Event::MailboxTest(Err(err.error_code().to_owned()))),
            Err(_) => self.emit(Event::MailboxTest(Err("mailbox_timeout".to_owned()))),
        }
    }

    async fn run_mailbox_save(self: &Arc<Self>, form: MailboxFormSubmission, epoch: u64) {
        let (cfg, creds, supplied_new) = match self.build_mailbox_from_form(&form).await {
            Ok(v) => v,
            Err(code) => {
                self.emit(Event::MailboxAction(Err(code)));
                return;
            }
        };
        let probe_engine = match self.build_mailbox_engine(cfg.clone(), creds.clone()) {
            Ok(e) => e,
            Err(err) => {
                self.emit(Event::MailboxAction(Err(err.error_code().to_owned())));
                return;
            }
        };
        match tokio::time::timeout(Duration::from_secs(15), probe_engine.test_connection()).await {
            Ok(Ok(_)) => {}
            Ok(Err(err)) => {
                self.emit(Event::MailboxAction(Err(err.error_code().to_owned())));
                return;
            }
            Err(_) => {
                self.emit(Event::MailboxAction(Err("mailbox_timeout".to_owned())));
                return;
            }
        }
        let _ = self.command.send(Action::MailboxProbed(
            epoch,
            Box::new(form),
            Box::new(cfg),
            creds,
            supplied_new,
        ));
    }

    async fn run_mailbox_sync_now(&self) {
        let engine = self
            .mailbox_engine
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        let Some(engine) = engine else {
            self.emit(Event::MailboxAction(Err(
                "mailbox_invalid_config".to_owned()
            )));
            return;
        };
        match engine.sync_now(cards::now()).await {
            Ok(sum) => {
                let _ = self.publish_cards().await;
                self.publish_storage_stats().await;
                self.publish_mailbox_status().await;
                let msg = if sum.pushed_ops > 0 || sum.pulled_ops > 0 {
                    format!(
                        "同步完成：上传 {} 条，拉取 {} 条。",
                        sum.pushed_ops, sum.pulled_ops
                    )
                } else {
                    "已是最新状态。".to_owned()
                };
                self.emit(Event::MailboxAction(Ok(msg)));
            }
            Err(err) => {
                self.publish_mailbox_status().await;
                self.emit(Event::MailboxAction(Err(err.error_code().to_owned())));
            }
        }
    }
}

fn detect_device_name() -> String {
    let host = std::env::var("COMPUTERNAME")
        .or_else(|_| std::env::var("HOSTNAME"))
        .unwrap_or_else(|_| "Orava".to_owned());
    format!("{} (GPUI)", host.trim())
}

// orava-store 采用 blobs/ab/cd/<hash>，不可计入临时文件或跟随目录联接。
fn scan_blobs(dir: &Path, depth: usize) -> anyhow::Result<u64> {
    use std::os::windows::fs::MetadataExt;
    let mut count = 0;
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        let meta = entry.metadata()?;
        anyhow::ensure!(
            meta.file_attributes() & 0x400 == 0,
            "reparse point in blob path"
        );
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if !name.bytes().all(|b| b.is_ascii_hexdigit()) {
            continue;
        }
        if depth < 2 && name.len() == 2 && meta.is_dir() {
            count += scan_blobs(&entry.path(), depth + 1)?;
        } else if depth == 2 && name.len() == 64 && meta.is_file() {
            count += 1;
        }
    }
    Ok(count)
}

fn count_blob_files(dir: &Path) -> u64 {
    scan_blobs(dir, 0).unwrap_or_default()
}

/// 严格对齐原版 `app/src-tauri/src/screenshot.rs` `publish_edited_png`：
/// 先登记 EchoGuard 防回采哈希，再写系统剪贴板；完成后按全局隐私/暂停规则决定是否写入隔离历史与同步。
pub fn publish_edited_screenshot(
    bytes: Vec<u8>,
    capture: &Mutex<CaptureContext>,
    settings: &RwLock<GpuiSettings>,
    publish: impl FnOnce(&[u8]) -> anyhow::Result<()>,
) -> anyhow::Result<Option<(PreparedClip, bool)>> {
    const SOURCE: &str = "Orava Screenshot";
    if bytes.is_empty() {
        anyhow::bail!("empty screenshot PNG");
    }
    let permissions = || {
        let prefs = settings
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        (
            !prefs.paused && !source_is_ignored(SOURCE, &prefs.ignored_apps),
            prefs.sync_enabled,
        )
    };
    let (capture_allowed, sync_allowed) = permissions();
    let hash = ContentHash::compute(&bytes);
    let captured_at_ms = cards::now();
    capture
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .echo_guard
        .remember(hash, captured_at_ms);

    // 写系统剪贴板期间绝不持有任何 Orava 锁
    publish(&bytes)?;

    let (still_allowed, still_syncing) = permissions();
    if !capture_allowed || !still_allowed {
        return Ok(None);
    }

    let total_size = bytes.len() as u64;
    let (origin_device, created_hlc) = {
        let ctx = capture
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if source_is_ignored(SOURCE, &ctx.policy.ignored_apps)
            || total_size > ctx.policy.max_clip_bytes
        {
            return Ok(None);
        }
        let Ok(hlc) = ctx
            .clock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .tick(captured_at_ms)
        else {
            return Ok(None);
        };
        (ctx.device_id, hlc)
    };

    let clip = PreparedClip {
        id: ClipId::new_v7(captured_at_ms),
        content_hash: hash,
        origin_device,
        created_hlc,
        kind: Kind::Image,
        formats: vec![Format::new("image/png", bytes)],
        preview_text: String::new(),
        source_app: Some(SOURCE.to_owned()),
        total_size,
    };
    Ok(Some((clip, sync_allowed && still_syncing)))
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use orava_core::{RawClip, SkipReason};

    #[tokio::test]
    async fn isolated_loopback_smoke_and_atomic_capture_pin_delete() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let (bus, _) = broadcast::channel(32);
        let (events, _) = tokio::sync::mpsc::unbounded_channel();
        let (commands, _) = tokio::sync::mpsc::unbounded_channel();
        let identity = orava_sync::DeviceIdentity::generate();
        let origin = identity.device_id();
        let (rt, _) = Runtime::init(
            dir.path().into(),
            events,
            bus,
            commands,
            identity,
            GroupKey::generate(),
        )
        .await?;
        let rt = Arc::new(rt);
        let engine = rt.sync_engine.clone();
        let reader: BlobReaderFn = Arc::new(move |peer, hash| {
            let engine = engine.clone();
            Box::pin(async move { engine.read_shared_blob(peer, hash).await })
        });
        let permit = rt.sync_engine.sync_permit()?;
        let transport = IrohTransport::bind_loopback_for_test(
            rt.sync_engine.identity().secret_bytes(),
            reader,
            Some(permit.clone()),
        )
        .await?;
        let addrs = transport.local_listen_addrs();
        assert!(!addrs.is_empty() && addrs.iter().all(|a| a.ip().is_loopback() && a.port() != 0));
        transport.close().await;
        let raw = |app: &str| RawClip {
            formats: vec![Format::text("isolated fixture")],
            source_app: Some(app.into()),
            is_sensitive: false,
            captured_at_ms: cards::now(),
        };
        rt.handle_action(Action::Capture(raw("Orava-GPUI.exe")))
            .await;
        assert_eq!(rt.store.count_ops_since_origin(origin, 0).await?, 0);
        rt.handle_action(Action::Capture(raw("fixture.exe"))).await;
        assert_eq!(rt.store.count_ops_since_origin(origin, 0).await?, 1);
        let png = crate::screenshot::render::encode_png(&image::RgbaImage::new(16, 16))?;
        let (clip, sync) =
            publish_edited_screenshot(png, &rt.capture, &rt.settings, |_| Ok(()))?.unwrap();
        assert!(sync);
        let id = clip.id;
        assert!(rt.sync_engine.insert_clip(clip).await?.synced);
        let created = rt.store.latest_hlc().await?;
        rt.handle_action(Action::Pin(id, true)).await;
        assert!(rt.store.get(id).await?.summary.pinned);
        let pinned = rt.store.latest_hlc().await?;
        rt.handle_action(Action::Delete(id)).await;
        assert!(created < pinned && pinned < rt.store.latest_hlc().await?);
        assert_eq!(rt.store.count_ops_since_origin(origin, 0).await?, 4);
        rt.shutdown().await;
        assert!(!permit.is_current());
        Ok(())
    }

    #[test]
    fn screenshot_rechecks_policy_after_clipboard_write() -> anyhow::Result<()> {
        let capture = Mutex::new(CaptureContext::new(DeviceId::LOCAL_PLACEHOLDER));
        let prefs = RwLock::new(GpuiSettings::default());
        for ignored in [false, true] {
            *prefs.write().unwrap() = GpuiSettings::default();
            let result = publish_edited_screenshot(vec![1], &capture, &prefs, |_| {
                let mut s = prefs.try_write().unwrap();
                if ignored {
                    s.ignored_apps.push("Orava Screenshot".into());
                } else {
                    s.paused = true;
                }
                Ok(())
            })?;
            assert!(result.is_none());
        }
        assert!(
            publish_edited_screenshot(vec![1], &capture, &prefs, |_| anyhow::bail!(
                "fixture failure"
            ))
            .is_err()
        );
        Ok(())
    }

    #[test]
    fn count_only_sharded_blobs() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let shard = dir.path().join("ab/cd");
        std::fs::create_dir_all(&shard)?;
        std::fs::write(shard.join(format!("abcd{}", "1".repeat(60))), [0])?;
        std::fs::write(shard.join(format!("abcd{}", "2".repeat(60))), [0])?;
        std::fs::write(shard.join("tmp"), [0])?;
        std::fs::write(dir.path().join("tmp"), [0])?;
        assert_eq!(count_blob_files(dir.path()), 2);
        Ok(())
    }

    #[test]
    fn isolate_even_when_overridden() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dir.path().join("Orava GPUI Experiment");
        for path in [
            dir.path().join("oRava"),
            root.join("..").join("Orava"),
            root.join(".. "),
            root.join("abc:def"),
            PathBuf::from("relative"),
        ] {
            assert!(isolated_dir(&root, Some(path)).is_err());
        }
        assert!(!safe_user_file(
            &dir.path().join("oRava").join("backup.oravabackup")
        ));
        assert!(!root.exists());
        assert_eq!(isolated_dir(&root, None)?, root);
        let override_dir = root.join("test");
        assert_eq!(
            isolated_dir(&root, Some(override_dir.clone()))?,
            override_dir
        );
        let original = dir.path().join("file");
        std::fs::write(&original, b"test")?;
        std::fs::hard_link(original, root.join("orava.db"))?;
        assert!(isolated_dir(&root, None).is_err());
        Ok(())
    }

    #[tokio::test]
    async fn isolated_store_settings_persistence_and_clear_all() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let store = Store::open(dir.path())?;
        let settings = GpuiSettings {
            edge_dock_size: 76,
            ignored_apps: vec!["1Password".into()],
            ..GpuiSettings::default()
        };
        let json = serde_json::to_string(&settings)?;
        store.set_setting(SETTINGS_KEY, &json).await?;
        store.flush().await?;
        drop(store);

        let reopened = Store::open(dir.path())?;
        let raw = reopened.get_setting(SETTINGS_KEY).await?.unwrap();
        let loaded = GpuiSettings::from_disk(&raw);
        assert_eq!(loaded.edge_dock_size, 76);
        assert_eq!(loaded.ignored_apps, vec!["1Password"]);

        let mut cap = CaptureContext::new(DeviceId::LOCAL_PLACEHOLDER);
        cards::seed_demo_clips(&reopened, &mut cap).await?;
        assert_eq!(reopened.count().await?, 16);
        let removed = reopened.clear_history(false).await?;
        assert_eq!(removed, 16);
        assert_eq!(reopened.count().await?, 0);
        Ok(())
    }

    #[tokio::test]
    async fn publish_screenshot_sets_echo_guard_respects_privacy_and_inserts_into_store()
    -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let store = Store::open(dir.path())?;
        let capture = Mutex::new(CaptureContext::new(DeviceId::from_bytes([7; 32])));
        let settings = RwLock::new(GpuiSettings {
            sync_enabled: true,
            ..GpuiSettings::default()
        });

        // 构造真实合法 PNG
        let img = image::RgbaImage::from_pixel(16, 16, image::Rgba([0xee, 0x55, 0x33, 255]));
        let png = crate::screenshot::render::encode_png(&img)?;

        let result = publish_edited_screenshot(png.clone(), &capture, &settings, |published| {
            assert_eq!(published, png.as_slice());
            // 写入剪贴板期间锁已释放，且 EchoGuard 已登记防回采哈希
            let mut ctx = capture.try_lock().unwrap();
            let echo = RawClip {
                formats: vec![Format::new("image/png", published.to_vec())],
                source_app: None,
                is_sensitive: false,
                captured_at_ms: cards::now(),
            };
            assert!(matches!(
                prepare(echo, &mut ctx),
                CaptureOutcome::Skip(SkipReason::Echo)
            ));
            Ok(())
        })?;

        let (clip, sync_allowed) = result.unwrap();
        assert!(sync_allowed);
        assert_eq!(clip.kind, Kind::Image);
        assert_eq!(clip.source_app.as_deref(), Some("Orava Screenshot"));
        let inserted = store.insert(clip).await?;
        assert!(!inserted.deduped);
        assert_eq!(store.count().await?, 1);

        // 暂停状态下仍写入剪贴板，但不入库
        settings.write().unwrap().paused = true;
        let paused_res = publish_edited_screenshot(png, &capture, &settings, |_| Ok(()))?;
        assert!(paused_res.is_none());
        assert_eq!(store.count().await?, 1);
        Ok(())
    }
}
