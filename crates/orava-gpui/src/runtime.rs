//! Orava 完整后台运行时：
//! - 正式构建（`!is_dev_build()`）：使用 `%APPDATA%\Orava`、钥匙串 `io.github.xinqisong.orava`、默认同步端口 `41842`、开启自启与一键升级；
//! - 开发/测试构建（`is_dev_build()`）：严格隔离至 `%APPDATA%\Orava Dev`、钥匙串 `io.github.xinqisong.orava.dev`、默认端口 `41843`，禁止修改正式自启与覆盖安装；
//! - 统一托管 Store、设置持久化、加密备份、P2P 同步（orava-sync + orava-net）、离线加密信箱（orava-mailbox）、登录自启与更新检查/静默安装。

use crate::{
    backup,
    cards::{
        self, Action, BackupFeedback, Card, Event, Events, RenderPreviewTarget, ScrollFinishTarget,
    },
    image_files::{self, PreviewMedia},
    ocr::{self, OcrError},
    secrets,
    settings_model::{
        AutostartSnapshot, BackupPreviewInfo, GpuiSettings, MailboxFormSubmission, MailboxRunPhase,
        MailboxStatusSnapshot, RelayModeSetting, SETTINGS_KEY, StorageStats, SyncDeviceSnapshot,
        SyncStatusSnapshot, UpdateCheckState,
    },
    smart_actions, updater,
};
use orava_core::{
    CaptureContext, CaptureOutcome, ClipId, ClipboardSink, ContentHash, DeviceId, Format, Kind,
    PreparedClip, compute_primary_hash, normalize_clip_board, normalize_clip_title, prepare,
    source_is_ignored,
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
    sync::{
        Arc, Mutex, RwLock,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    time::Duration,
};
use tokio::sync::broadcast;
use zeroize::Zeroize;

mod mailbox;
const SEEDED_FLAG_KEY: &str = "gpui_seeded_v1";
pub const PROD_DATA_DIR_NAME: &str = "Orava";
pub const DEV_DATA_DIR_NAME: &str = "Orava Dev";

pub const fn data_dir_name_for(is_dev: bool) -> &'static str {
    if is_dev {
        DEV_DATA_DIR_NAME
    } else {
        PROD_DATA_DIR_NAME
    }
}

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

fn validate_data_dir(root: &Path, dir: &Path) -> anyhow::Result<()> {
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
        "updates",
    ] {
        check_entry(&dir.join(entry))?;
    }
    if dir.join("blobs").try_exists()? {
        scan_blobs(&dir.join("blobs"), 0)?;
    }
    std::fs::create_dir_all(dir)?;
    Ok(())
}

/// 按正式/开发模式解析数据目录：
/// - 正式构建（`!is_dev`）固定为 `<base_dir>\Orava`，忽略任何自定义逃逸参数；
/// - 开发构建（`is_dev`）默认为 `<base_dir>\Orava Dev`，仅允许位于 `<base_dir>\Orava Dev` 下的 `--data-dir=` 子目录。
pub fn resolve_data_dir_for(
    base_dir: &Path,
    is_dev: bool,
    custom: Option<PathBuf>,
) -> anyhow::Result<PathBuf> {
    let root = base_dir.join(data_dir_name_for(is_dev));
    let dir = if is_dev {
        custom.unwrap_or_else(|| root.clone())
    } else {
        root.clone()
    };
    validate_data_dir(&root, &dir)?;
    Ok(dir)
}

fn resolve_data_dir() -> anyhow::Result<PathBuf> {
    let base = crate::native::roaming_data_root()?;
    let is_dev = crate::is_dev_build();
    let custom = if is_dev {
        std::env::args().find_map(|arg| arg.strip_prefix("--data-dir=").map(PathBuf::from))
    } else {
        None
    };
    resolve_data_dir_for(&base, is_dev, custom)
}

fn path_starts_with_ignore_ascii_case(path: &Path, prefix: &Path) -> bool {
    let mut p_iter = path.components();
    for pre in prefix.components() {
        let Some(cur) = p_iter.next() else {
            return false;
        };
        if !cur
            .as_os_str()
            .to_string_lossy()
            .eq_ignore_ascii_case(&pre.as_os_str().to_string_lossy())
        {
            return false;
        }
    }
    true
}

pub(crate) fn safe_user_file_with_protected(path: &Path, protected_dirs: &[PathBuf]) -> bool {
    use std::path::{Component, Prefix};
    if !path.is_absolute()
        || !matches!(path.components().next(), Some(Component::Prefix(p)) if matches!(p.kind(), Prefix::Disk(_)))
    {
        return false;
    }
    for c in path.components().skip(2) {
        let Component::Normal(part) = c else {
            return false;
        };
        if part.to_string_lossy().contains(':') {
            return false;
        }
    }
    if protected_dirs
        .iter()
        .any(|dir| path_starts_with_ignore_ascii_case(path, dir))
    {
        return false;
    }
    path.ancestors()
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .all(|p| check_entry(p).is_ok())
}

// 对话框返回的路径也要检查，拒绝应用内部数据目录、设备路径、目录联接和硬链接；开发构建同时拒绝正式版目录。
pub fn safe_user_file(path: &Path) -> bool {
    let mut protected = Vec::new();
    if let Ok(roaming) = crate::native::roaming_data_root() {
        protected.push(roaming.join(PROD_DATA_DIR_NAME));
        protected.push(roaming.join(DEV_DATA_DIR_NAME));
    }
    if let Ok(local) = crate::native::local_data_root() {
        protected.push(local.join(PROD_DATA_DIR_NAME));
    }
    safe_user_file_with_protected(path, &protected)
}

pub(crate) fn is_own_process_name(source_app: &str) -> bool {
    let name = source_app.rsplit(['\\', '/']).next().unwrap_or(source_app);
    name.eq_ignore_ascii_case("Orava.exe") || name.eq_ignore_ascii_case("orava-gpui.exe")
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RecordingCommand {
    Pause,
    Resume,
    Stop,
    Cancel,
}

struct ActiveRecording {
    commands: tokio::sync::mpsc::UnboundedSender<RecordingCommand>,
    cancelled: Arc<AtomicBool>,
    task: tokio::task::JoinHandle<()>,
}

impl ActiveRecording {
    fn send(&self, command: RecordingCommand) {
        if command == RecordingCommand::Cancel {
            self.cancelled.store(true, Ordering::Release);
        }
        // 已停止时收件端会关闭，重复停止不再产生第二个终态。
        let _ = self.commands.send(command);
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ScrollCommand {
    SetAutoScroll(bool),
    SetAutoScrollDirection(orava_platform::scroll_capture::ScrollDirection),
    Undo,
    Finish(ScrollFinishTarget),
    WorkerFailed,
    Cancel,
}

struct ActiveScrollCapture {
    commands: tokio::sync::mpsc::UnboundedSender<ScrollCommand>,
    cancelled: Arc<AtomicBool>,
    task: tokio::task::JoinHandle<()>,
}

impl ActiveScrollCapture {
    fn send(&self, command: ScrollCommand) {
        if command == ScrollCommand::Cancel {
            self.cancelled.store(true, Ordering::Release);
        }
        let _ = self.commands.send(command);
    }
}

// 同一预览入口至多一个解码器工作。连续请求只保留最新的等待者，避免并发分配多套 64 MiB 帧。
#[derive(Default)]
struct PreviewQueue {
    latest: std::sync::atomic::AtomicU64,
    decoder: tokio::sync::Mutex<()>,
}

impl PreviewQueue {
    fn enqueue(&self) -> u64 {
        self.latest.fetch_add(1, Ordering::AcqRel).wrapping_add(1)
    }

    async fn acquire(&self, ticket: u64) -> Option<tokio::sync::MutexGuard<'_, ()>> {
        let guard = self.decoder.lock().await;
        (ticket == self.latest.load(Ordering::Acquire)).then_some(guard)
    }
}

pub struct Runtime {
    full_previews: PreviewQueue,
    hover_previews: PreviewQueue,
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
    own_capture_allowlist: Arc<Mutex<std::collections::HashMap<ContentHash, (u64, &'static str)>>>,
    active_recording: Mutex<Option<ActiveRecording>>,
    active_scroll_capture: Mutex<Option<ActiveScrollCapture>>,
    update_lock: Arc<tokio::sync::Mutex<()>>,
    update_state: Mutex<UpdateCheckState>,
    events: Events,
    bus: broadcast::Sender<Event>,
}

type ScrollSessionStarter = Box<
    dyn FnOnce(
            orava_platform::scroll_capture::ScrollCaptureConfig,
            orava_platform::scroll_capture::ScrollCaptureCallbacks,
        ) -> Result<
            orava_platform::scroll_capture::ScrollCaptureSession,
            orava_core::PlatformError,
        > + Send
        + 'static,
>;
type ScrollClipboardWriter = Box<dyn FnOnce(&[Format]) -> anyhow::Result<()> + Send + 'static>;
type ScrollSavePicker = Box<dyn FnOnce(Arc<AtomicBool>) -> Option<PathBuf> + Send + 'static>;

impl Runtime {
    pub fn start(
        events: Events,
        rx: mpsc::Receiver<Action>,
    ) -> anyhow::Result<(
        std::thread::JoinHandle<()>,
        GpuiSettings,
        broadcast::Sender<Event>,
    )> {
        let data_dir = resolve_data_dir()?;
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
            // 限定后台阻塞任务回收上限，避免 DNS/IO 阻塞拖垮静默升级的 15 秒退出窗口。
            rt.shutdown_timeout(Duration::from_secs(1));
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
        let is_dev = crate::is_dev_build();
        let store = Store::open(&data_dir)?;
        let settings = match store.get_setting(SETTINGS_KEY).await? {
            Some(raw) => {
                // 损坏的隐私配置不能恢复成自动采集、自动联网。
                serde_json::from_str::<GpuiSettings>(&raw)
                    .map_err(|_| anyhow::anyhow!("invalid persisted settings"))?;
                GpuiSettings::from_disk_for(&raw, is_dev)
            }
            None => GpuiSettings::default_for(is_dev),
        };

        let local_id = identity.device_id();

        let latest = store.latest_hlc_within_drift(cards::now()).await?;
        let mut capture = CaptureContext::new(local_id)
            .with_clock(Arc::new(Mutex::new(orava_core::HlcClock::new(latest))));
        capture.policy = settings.to_capture_policy();

        // 仅在开发/测试构建下写入演示条目，正式版空库保持纯净空态。
        if is_dev {
            let seeded = store.get_setting(SEEDED_FLAG_KEY).await?.is_some();
            if !seeded && store.count().await? == 0 {
                cards::seed_demo_clips(&store, &mut capture).await?;
                let _ = store.set_setting(SEEDED_FLAG_KEY, "1").await;
            }
        }

        let clock = Arc::clone(&capture.clock);
        let device_name = detect_device_name_for(is_dev);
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
            own_capture_allowlist: Default::default(),
            active_recording: Default::default(),
            active_scroll_capture: Default::default(),
            full_previews: Default::default(),
            hover_previews: Default::default(),
            update_lock: Arc::new(tokio::sync::Mutex::new(())),
            update_state: Mutex::new(UpdateCheckState::Idle),
            events,
            bus,
        };
        Ok((rt, settings))
    }

    fn emit(&self, event: Event) {
        // 设置窗不消费图片。避免把整套 GIF 帧深拷贝进广播队列。
        if !matches!(
            event,
            Event::ClipImageLoaded { .. }
                | Event::ClipRenderImageLoaded { .. }
                | Event::PinImageReady { .. }
                | Event::ScrollCaptureProgress { .. }
        ) {
            let _ = self.bus.send(event.clone());
        }
        let _ = self.events.send(event);
    }

    fn settings_snapshot(&self) -> GpuiSettings {
        self.settings
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    fn emit_toast(&self, zh: &str, en: &str, is_error: bool) {
        let message = if self.settings_snapshot().is_english() {
            en.to_owned()
        } else {
            zh.to_owned()
        };
        self.emit(Event::Toast { message, is_error });
    }

    fn register_own_capture(&self, hash: ContentHash, source_label: &'static str) {
        const OWN_CAPTURE_TTL_MS: u64 = 5_000;
        const OWN_CAPTURE_MAX_ENTRIES: usize = 32;
        let now_ms = cards::now();
        let mut map = self
            .own_capture_allowlist
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        map.retain(|_, (expires_at, _)| *expires_at >= now_ms);
        if map.len() >= OWN_CAPTURE_MAX_ENTRIES {
            map.clear();
        }
        map.insert(
            hash,
            (now_ms.saturating_add(OWN_CAPTURE_TTL_MS), source_label),
        );
    }

    fn consume_own_capture(&self, raw: &orava_core::RawClip) -> Option<&'static str> {
        let hash = compute_primary_hash(&raw.formats)?;
        let now_ms = cards::now();
        let mut map = self
            .own_capture_allowlist
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        map.retain(|_, (expires_at, _)| *expires_at >= now_ms);
        map.remove(&hash).map(|(_, label)| label)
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

        // 正式构建后台静默修正登录自启注册表中的可执行文件路径（不阻塞 UI，开发构建跳过）
        if !crate::is_dev_build() {
            tokio::task::spawn_blocking(|| {
                if let Ok(exe) = std::env::current_exe()
                    && let Err(err) =
                        orava_platform::autostart::sync_registered_path_if_enabled(&exe)
                {
                    tracing::warn!(kind = ?err.kind(), "failed to sync autostart executable path");
                }
            });
        }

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
        let active_recording = self
            .active_recording
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        if let Some(active) = active_recording {
            active.send(RecordingCommand::Cancel);
            if let Err(err) = active.task.await {
                tracing::warn!(%err,"recording task failed during shutdown");
            }
        }
        let active_scroll = self
            .active_scroll_capture
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        if let Some(active) = active_scroll {
            active.send(ScrollCommand::Cancel);
            if let Err(err) = active.task.await {
                tracing::warn!(%err, "scroll capture task failed during shutdown");
            }
        }
        self.sync_engine.stop_sync();
        if tokio::time::timeout(Duration::from_secs(2), self.cancel_mailbox_jobs())
            .await
            .is_err()
        {
            tracing::warn!("timed out cancelling mailbox jobs during shutdown");
        }
        if tokio::time::timeout(Duration::from_secs(2), self.cancel_preview())
            .await
            .is_err()
        {
            tracing::warn!("timed out cancelling backup preview during shutdown");
        }
        let old = self
            .transport
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        if let Some((_, t)) = old
            && tokio::time::timeout(Duration::from_secs(2), t.close())
                .await
                .is_err()
        {
            tracing::warn!("timed out closing sync transport during shutdown");
        }
        match tokio::time::timeout(Duration::from_secs(2), self.store.flush()).await {
            Ok(Ok(())) => {}
            Ok(Err(err)) => tracing::warn!(%err, "failed to flush store during shutdown"),
            Err(_) => tracing::warn!("timed out flushing store during shutdown"),
        }
    }

    async fn handle_action(self: &Arc<Self>, action: Action) {
        match action {
            Action::Pause(paused) => {
                let mut next = self.settings_snapshot();
                next.paused = paused;
                self.save_settings(next).await;
            }
            Action::Capture(mut raw) => {
                let s = self.settings_snapshot();
                if s.paused {
                    return;
                }
                if let Some(label) = self.consume_own_capture(&raw) {
                    raw.source_app = Some(label.to_owned());
                } else if raw.source_app.as_deref().is_some_and(is_own_process_name) {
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
                    self.spawn_touch_and_publish(id);
                } else {
                    self.emit(Event::Failed);
                }
            }
            Action::CopyPlainText(id) => {
                if self.copy_clip_plain_text(id).await.is_ok() {
                    self.emit(Event::Copied);
                    self.spawn_touch_and_publish(id);
                } else {
                    self.emit(Event::Failed);
                }
            }
            Action::CopyOnly(id) => {
                if self.copy_clip(id).await.is_ok() {
                    self.emit(Event::CopiedOnly);
                    self.spawn_touch_and_publish(id);
                } else {
                    self.emit(Event::Failed);
                }
            }
            Action::OcrClip { id, silent_copy } => {
                let this = Arc::clone(self);
                tokio::spawn(async move {
                    this.run_ocr_clip(id, silent_copy).await;
                });
            }
            Action::OcrRgba {
                width,
                height,
                rgba,
                silent_copy,
            } => {
                let this = Arc::clone(self);
                tokio::spawn(async move {
                    this.run_ocr_rgba(width, height, rgba, silent_copy).await;
                });
            }
            Action::PinImageClip(id) => {
                let this = Arc::clone(self);
                tokio::spawn(async move {
                    this.run_pin_image_clip(id).await;
                });
            }
            Action::SaveImageClip(id) => {
                let this = Arc::clone(self);
                tokio::spawn(async move {
                    this.run_save_image_clip(id).await;
                });
            }
            Action::OpenLink(id) => {
                let this = Arc::clone(self);
                tokio::spawn(async move {
                    this.run_open_link(id).await;
                });
            }
            Action::CopyPlainLink(id) => {
                let this = Arc::clone(self);
                tokio::spawn(async move {
                    this.run_copy_plain_link(id).await;
                });
            }
            Action::FormatJsonCopy(id) => {
                let this = Arc::clone(self);
                tokio::spawn(async move {
                    this.run_format_json_copy(id).await;
                });
            }
            Action::TrimAndPaste(id) => {
                let this = Arc::clone(self);
                tokio::spawn(async move {
                    this.run_trim_and_paste(id).await;
                });
            }
            Action::CopyTextDirect {
                text,
                paste,
                toast,
                record_in_history,
            } => {
                self.run_copy_text_direct(text, paste, toast, record_in_history)
                    .await;
            }
            Action::LoadClipText(id) => {
                self.run_load_clip_text(id).await;
            }
            Action::LoadClipImage { id, req_gen } => {
                let this = Arc::clone(self);
                let ticket = self.full_previews.enqueue();
                tokio::spawn(async move {
                    let Some(_guard) = this.full_previews.acquire(ticket).await else {
                        return;
                    };
                    this.run_load_clip_image(id, req_gen).await;
                });
            }
            Action::LoadClipRenderImage {
                id,
                target,
                max_w,
                max_h,
            } => {
                let this = Arc::clone(self);
                let ticket = self.hover_previews.enqueue();
                tokio::spawn(async move {
                    let Some(_guard) = this.hover_previews.acquire(ticket).await else {
                        return;
                    };
                    this.run_load_clip_render_image(id, target, max_w, max_h)
                        .await;
                });
            }
            Action::UpdateClipMeta {
                id,
                title,
                board,
                pin,
            } => {
                self.run_update_clip_meta(id, title, board, pin).await;
            }
            Action::AddGroup(name) => {
                let mut next = self.settings_snapshot();
                if next.add_custom_group(&name).is_some() {
                    self.save_settings(next).await;
                }
            }
            Action::RenameGroup { from, to } => {
                self.run_rename_group(&from, &to).await;
            }
            Action::DeleteGroup(name) => {
                self.run_delete_group(&name).await;
            }
            Action::PublishScreenshot {
                png,
                owner_hwnd,
                done,
            } => {
                self.run_publish_screenshot(png, owner_hwnd, done).await;
            }
            Action::PublishPickedColor { text, done } => {
                self.run_publish_picked_color(text, done).await;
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
            Action::StartScreenshot { trigger } => {
                self.emit(Event::StartScreenshot { trigger });
            }
            Action::StartColorPicker { trigger } => {
                self.emit(Event::StartColorPicker { trigger });
            }
            Action::StartGifRecording {
                region,
                fps,
                scale_pct,
                capture_cursor,
            } => {
                self.start_gif_recording(region, fps, scale_pct, capture_cursor);
            }
            Action::PauseGifRecording => self.recording_command(RecordingCommand::Pause),
            Action::ResumeGifRecording => self.recording_command(RecordingCommand::Resume),
            Action::StopGifRecording => self.recording_command(RecordingCommand::Stop),
            Action::CancelGifRecording => self.recording_command(RecordingCommand::Cancel),
            Action::SaveRecordedFileAs {
                source_path,
                owner_hwnd,
            } => {
                let this = Arc::clone(self);
                tokio::spawn(async move {
                    this.run_save_recorded_file_as(source_path, owner_hwnd)
                        .await;
                });
            }
            Action::RevealRecordedFile(path) => {
                let this = Arc::clone(self);
                tokio::spawn(async move {
                    this.run_reveal_recorded_file(path).await;
                });
            }
            Action::StartScrollCapture { region } => {
                self.start_scroll_capture(region);
            }
            Action::SetScrollAutoScroll(enabled) => {
                self.scroll_command(ScrollCommand::SetAutoScroll(enabled));
            }
            Action::SetScrollAutoScrollDirection(direction) => {
                self.scroll_command(ScrollCommand::SetAutoScrollDirection(direction));
            }
            Action::UndoScrollCapture => {
                self.scroll_command(ScrollCommand::Undo);
            }
            Action::FinishScrollCapture(target) => {
                self.scroll_command(ScrollCommand::Finish(target));
            }
            Action::CancelScrollCapture => {
                self.scroll_command(ScrollCommand::Cancel);
            }
            Action::Preview(id) => {
                let this = Arc::clone(self);
                tokio::spawn(async move {
                    this.run_load_thumbnail(id).await;
                });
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
            Action::RefreshAutostart => {
                self.publish_autostart(None).await;
            }
            Action::SetAutostart(enabled) => {
                self.run_set_autostart(enabled).await;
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
            Action::InstallUpdate { expected_version } => {
                self.install_update(expected_version);
            }
            Action::Stop => {}
        }
    }

    async fn publish_autostart(&self, error: Option<String>) {
        let status = tokio::task::spawn_blocking(orava_platform::autostart::status).await;
        let snapshot = match status {
            Ok(Ok(st)) => AutostartSnapshot {
                supported: st.supported,
                enabled: st.enabled,
                blocked_by_system: st.blocked_by_system,
                read_error: false,
            },
            _ => AutostartSnapshot {
                read_error: true,
                ..Default::default()
            },
        };
        self.emit(Event::Autostart(snapshot, error));
    }

    async fn run_set_autostart(&self, enabled: bool) {
        if crate::is_dev_build() {
            self.publish_autostart(Some("开发构建禁止写入正式版开机自启注册表".to_owned()))
                .await;
            return;
        }
        let result = tokio::task::spawn_blocking(move || -> anyhow::Result<()> {
            let exe = std::env::current_exe()?;
            orava_platform::autostart::set_enabled(&exe, enabled)?;
            Ok(())
        })
        .await;
        let err_msg = match result {
            Ok(Ok(())) => None,
            Ok(Err(err)) => {
                tracing::warn!(%err, "failed to update autostart setting");
                Some("更新开机自动启动设置失败".to_owned())
            }
            Err(_) => Some("更新开机自动启动任务异常中止".to_owned()),
        };
        self.publish_autostart(err_msg).await;
    }

    fn check_updates(self: &Arc<Self>) {
        let Ok(guard) = Arc::clone(&self.update_lock).try_lock_owned() else {
            return;
        };
        {
            let mut state = self
                .update_state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            *state = UpdateCheckState::Checking;
            self.emit(Event::UpdateState(state.clone()));
        }
        let this = self.clone();
        tokio::spawn(async move {
            let _guard = guard;
            let result = updater::check_for_updates().await;
            *this
                .update_state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = result.clone();
            this.emit(Event::UpdateState(result));
        });
    }

    fn install_update(self: &Arc<Self>, expected_version: String) {
        if !updater::can_auto_install_runtime() {
            return;
        }
        let Ok(guard) = Arc::clone(&self.update_lock).try_lock_owned() else {
            return;
        };
        let available = {
            let state = self
                .update_state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            state.clone()
        };
        let UpdateCheckState::Available {
            ref latest_version,
            ref tag_name,
            ref asset_name,
            asset_size_bytes,
            can_auto_install,
            ..
        } = available
        else {
            return;
        };
        if !can_auto_install || latest_version != &expected_version {
            return;
        }
        let Some(asset_name) = asset_name.clone() else {
            return;
        };
        let tag_name = tag_name.clone();
        let target_version = latest_version.clone();
        let updates_dir = self.data_dir.join("updates");

        let this = self.clone();
        tokio::spawn(async move {
            let _guard = guard;
            let progress_rt = Arc::clone(&this);
            let progress_ver = target_version.clone();
            let result = updater::download_and_install(
                &tag_name,
                &target_version,
                &asset_name,
                asset_size_bytes,
                updates_dir,
                move |p| {
                    let st = UpdateCheckState::Installing {
                        latest_version: progress_ver.clone(),
                        phase: p.phase,
                        downloaded_bytes: p.downloaded_bytes,
                        total_bytes: p.total_bytes,
                    };
                    *progress_rt
                        .update_state
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner) = st.clone();
                    progress_rt.emit(Event::UpdateState(st));
                },
            )
            .await;

            match result {
                Ok(()) => {
                    // 辅助安装进程已就绪并等待本进程退出，发出优雅退出事件释放 SQLite 与 EXE 句柄。
                    this.emit(Event::QuitForUpdate);
                }
                Err(err) => {
                    let restored = match available {
                        UpdateCheckState::Available {
                            latest_version,
                            tag_name,
                            release_url,
                            release_notes,
                            asset_name,
                            asset_size_bytes,
                            checksum_status,
                            checksum_sha256,
                            can_auto_install,
                            ..
                        } => UpdateCheckState::Available {
                            latest_version,
                            tag_name,
                            release_url,
                            release_notes,
                            asset_name,
                            asset_size_bytes,
                            checksum_status,
                            checksum_sha256,
                            can_auto_install,
                            install_error: Some(err),
                        },
                        _ => UpdateCheckState::Error(err),
                    };
                    *this
                        .update_state
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner) = restored.clone();
                    this.emit(Event::UpdateState(restored));
                }
            }
        });
    }

    async fn save_settings(self: &Arc<Self>, next: GpuiSettings) -> bool {
        let prev = self.settings_snapshot();
        let shot_conflicts = next
            .screenshot_shortcut
            .as_ref()
            .is_some_and(|shot| crate::settings_model::shortcuts_conflict(shot, &next.shortcut));
        let picker_conflicts = next.color_picker_shortcut.as_ref().is_some_and(|picker| {
            crate::settings_model::shortcuts_conflict(picker, &next.shortcut)
                || next
                    .screenshot_shortcut
                    .as_ref()
                    .is_some_and(|shot| crate::settings_model::shortcuts_conflict(picker, shot))
        });
        if shot_conflicts || picker_conflicts {
            self.emit(Event::SettingsSaved(Err("快捷键冲突".into())));
            return false;
        }
        let Ok(json) = serde_json::to_string(&next) else {
            self.emit(Event::SettingsSaved(Err("设置序列化失败".to_owned())));
            self.emit(Event::SettingsLoaded(prev));
            return false;
        };
        if let Err(err) = self.store.set_setting(SETTINGS_KEY, &json).await {
            self.emit(Event::SettingsSaved(Err(format!("写入设置库失败：{err}"))));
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

    fn spawn_touch_and_publish(self: &Arc<Self>, id: ClipId) {
        let this = Arc::clone(self);
        tokio::spawn(async move {
            this.touch_and_publish(id).await;
        });
    }

    async fn touch_and_publish(&self, id: ClipId) {
        match self.sync_engine.touch_clip(id, cards::now()).await {
            Ok(_) => {
                if let Err(err) = self.publish_cards().await {
                    tracing::warn!(%err, "failed to publish cards after touch_clip");
                }
            }
            Err(err) => {
                tracing::warn!(%err, "failed to touch clip sort_hlc after reuse");
            }
        }
    }

    async fn run_load_thumbnail(&self, id: ClipId) {
        let show_sensitive = self.settings_snapshot().show_sensitive_previews;
        let Ok(detail) = self
            .store
            .get_for_preview_with_policy(id, show_sensitive)
            .await
        else {
            self.emit(Event::Preview(id, None, None, None));
            return;
        };
        if detail.summary.sensitive && !show_sensitive {
            self.emit(Event::Preview(id, None, None, None));
            return;
        }
        let is_file_image = detail.summary.kind == Kind::Files;
        let decoded = tokio::task::spawn_blocking(move || {
            let bytes = image_files::extract_image_bytes_from_detail(&detail)?;
            let file_size = is_file_image.then_some(bytes.len() as u64);
            let (image, dims) = cards::thumbnail_with_dims(&bytes)?;
            Some((image, dims, file_size))
        })
        .await
        .ok()
        .flatten();
        match decoded {
            Some((image, dims, file_size)) => {
                self.emit(Event::Preview(id, Some(image), Some(dims), file_size))
            }
            None => self.emit(Event::Preview(id, None, None, None)),
        }
    }

    async fn run_load_clip_render_image(
        &self,
        id: ClipId,
        target: RenderPreviewTarget,
        max_w: u32,
        max_h: u32,
    ) {
        let show_sensitive = self.settings_snapshot().show_sensitive_previews;
        let Ok(detail) = self
            .store
            .get_for_preview_with_policy(id, show_sensitive)
            .await
        else {
            self.emit(Event::ClipRenderImageFailed { id, target });
            return;
        };
        if detail.summary.sensitive && !show_sensitive {
            return;
        }
        let is_file_image = detail.summary.kind == Kind::Files;
        let is_gif_path = image_files::single_image_file_path_from_detail(&detail)
            .is_some_and(|p| image_files::is_gif_extension(&p));
        let title = detail
            .summary
            .title
            .clone()
            .or_else(|| image_files::single_image_file_name(&detail.summary));
        let max_w = max_w.clamp(240, 2048);
        let max_h = max_h.clamp(240, 2048);
        let loaded = tokio::task::spawn_blocking(move || {
            let bytes = image_files::extract_image_bytes_from_detail(&detail)?;
            let file_size = is_file_image.then_some(bytes.len() as u64);
            let is_gif_file = is_gif_path || image_files::is_gif_bytes(&bytes);
            if is_gif_file
                && let Some((frames, width, height, total_frames)) =
                    image_files::decode_gif_animation_frames(&bytes, max_w.min(640), max_h.min(480))
            {
                return Some((
                    PreviewMedia::AnimatedGif {
                        frames,
                        total_frames,
                    },
                    width,
                    height,
                    file_size,
                    is_gif_file,
                ));
            }
            let (png, width, height) =
                image_files::decode_scaled_png_with_dims(&bytes, max_w, max_h)?;
            Some((
                PreviewMedia::StaticPng(png),
                width,
                height,
                file_size,
                is_gif_file,
            ))
        })
        .await
        .ok()
        .flatten();
        if let Some((media, width, height, file_size, is_gif_file)) = loaded {
            self.emit(Event::ClipRenderImageLoaded {
                id,
                target,
                media,
                width,
                height,
                file_size,
                title,
                is_gif_file,
            });
        } else {
            self.emit(Event::ClipRenderImageFailed { id, target });
        }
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

    async fn run_ocr_clip(&self, id: ClipId, silent_copy: bool) {
        let detail = match self.store.get(id).await {
            Ok(detail) => detail,
            Err(_) => {
                self.emit_toast("未找到图片记录", "Image clip not found", true);
                return;
            }
        };
        if detail.summary.sensitive {
            self.emit_toast(
                "敏感图片不可直接提取文字",
                "Sensitive image cannot run OCR",
                true,
            );
            return;
        }
        let result = tokio::task::spawn_blocking(move || {
            let img_bytes = image_files::extract_image_bytes_from_detail(&detail)
                .ok_or(OcrError::EmptyImage)?;
            ocr::recognize_png(&img_bytes)
        })
        .await;
        self.finish_ocr_result(result, silent_copy).await;
    }

    async fn run_ocr_rgba(&self, width: u32, height: u32, rgba: Vec<u8>, silent_copy: bool) {
        let result =
            tokio::task::spawn_blocking(move || ocr::recognize_rgba(width, height, &rgba)).await;
        self.finish_ocr_result(result, silent_copy).await;
    }

    async fn finish_ocr_result(
        &self,
        result: Result<Result<String, OcrError>, tokio::task::JoinError>,
        silent_copy: bool,
    ) {
        match result {
            Ok(Ok(text)) => {
                if !silent_copy {
                    // 默认不预先覆盖用户当前剪贴板，交由独立 OCR「识别结果」选字浮窗展示。
                    self.emit(Event::OcrReady { text });
                    return;
                }
                // Shift+O 静默直出：不写入 EchoGuard，让剪贴板监听自然记入历史；
                // 同时放行 5 秒内的同哈希自身进程捕获，防止 Orava 在前台时被自身进程过滤误丢弃。
                let formats = vec![Format::text(&text)];
                if let Some(hash) = compute_primary_hash(&formats) {
                    self.register_own_capture(hash, "Orava OCR");
                }
                let write_res = tokio::task::spawn_blocking(move || {
                    orava_platform::clipboard()?.write(&formats)
                })
                .await;
                if matches!(write_res, Ok(Ok(()))) {
                    self.emit_toast("已复制识别文字", "Copied recognized text", false);
                } else {
                    tracing::warn!("failed to write OCR text to system clipboard");
                    self.emit_toast(
                        "写入识别文字到剪贴板失败",
                        "Failed to copy recognized text",
                        true,
                    );
                }
            }
            Ok(Err(OcrError::NoText)) => {
                self.emit_toast("未识别到文字", "No text found", true);
            }
            Ok(Err(OcrError::NoLanguagePack)) => {
                self.emit_toast(
                    "系统未安装 OCR 语言包",
                    "Windows OCR language pack not installed",
                    true,
                );
            }
            Ok(Err(err)) => {
                tracing::warn!(%err, "offline OCR failed");
                self.emit_toast("文字识别失败", "Text recognition failed", true);
            }
            Err(_) => {
                tracing::warn!("offline OCR worker task panicked");
                self.emit_toast("文字识别失败", "Text recognition failed", true);
            }
        }
    }

    async fn run_load_clip_image(&self, id: ClipId, req_gen: u64) {
        let detail = match self.store.get_for_preview_with_policy(id, false).await {
            Ok(detail) => detail,
            Err(_) => {
                self.emit_toast("未找到图片记录", "Image clip not found", true);
                return;
            }
        };
        if detail.summary.sensitive {
            self.emit_toast(
                "敏感图片不可直接预览",
                "Sensitive image cannot be previewed",
                true,
            );
            return;
        }
        let single_file_path = image_files::single_image_file_path_from_detail(&detail);
        let is_gif_path = single_file_path
            .as_ref()
            .is_some_and(|p| image_files::is_gif_extension(p));
        let title = detail
            .summary
            .title
            .clone()
            .or_else(|| image_files::single_image_file_name(&detail.summary));
        enum LoadClipImageErr {
            MissingLocalFile,
            DecodeFailed,
        }
        let loaded = tokio::task::spawn_blocking(move || {
            if detail.summary.kind == Kind::Files
                && let Some(path) = single_file_path.as_ref()
                && !path.exists()
            {
                return Err(LoadClipImageErr::MissingLocalFile);
            }
            let bytes = image_files::extract_image_bytes_from_detail(&detail)
                .ok_or(LoadClipImageErr::DecodeFailed)?;
            let is_gif_file = is_gif_path || image_files::is_gif_bytes(&bytes);
            if is_gif_file
                && let Some((frames, width, height, total_frames)) =
                    image_files::decode_gif_animation_frames(&bytes, 1280, 960)
            {
                return Ok((
                    PreviewMedia::AnimatedGif {
                        frames,
                        total_frames,
                    },
                    width,
                    height,
                    is_gif_file,
                ));
            }
            let (png, width, height) = if is_gif_file {
                image_files::decode_scaled_png_with_dims(&bytes, 1280, 960)
                    .ok_or(LoadClipImageErr::DecodeFailed)?
            } else {
                image_files::decode_full_png_with_dims(&bytes)
                    .ok_or(LoadClipImageErr::DecodeFailed)?
            };
            Ok((PreviewMedia::StaticPng(png), width, height, is_gif_file))
        })
        .await
        .unwrap_or(Err(LoadClipImageErr::DecodeFailed));
        match loaded {
            Ok((media, width, height, is_gif_file)) => {
                self.emit(Event::ClipImageLoaded {
                    req_gen,
                    id,
                    media,
                    width,
                    height,
                    title,
                    is_gif_file,
                });
            }
            Err(LoadClipImageErr::MissingLocalFile) => self.emit_toast(
                "原图片文件不存在（可能已删除或来自其他设备）",
                "Original image file not found (deleted or from another device)",
                true,
            ),
            Err(LoadClipImageErr::DecodeFailed) => {
                self.emit_toast("无法解析图片数据", "Could not decode image data", true)
            }
        }
    }

    async fn run_pin_image_clip(&self, id: ClipId) {
        let detail = match self.store.get(id).await {
            Ok(detail) => detail,
            Err(_) => {
                self.emit_toast("未找到图片记录", "Image clip not found", true);
                return;
            }
        };
        if detail.summary.sensitive {
            self.emit_toast(
                "敏感图片不可钉到桌面",
                "Sensitive image cannot be pinned",
                true,
            );
            return;
        }
        let png = tokio::task::spawn_blocking(move || {
            let bytes = image_files::extract_image_bytes_from_detail(&detail)?;
            image_files::decode_full_png_with_dims(&bytes).map(|(png, _, _)| png)
        })
        .await
        .ok()
        .flatten();
        match png {
            Some(png) => self.emit(Event::PinImageReady { clip_id: id, png }),
            None => self.emit_toast("无法解析图片数据", "Could not decode image data", true),
        }
    }

    async fn run_save_image_clip(&self, id: ClipId) {
        let detail = match self.store.get(id).await {
            Ok(detail) => detail,
            Err(_) => {
                self.emit_toast("未找到图片记录", "Image clip not found", true);
                return;
            }
        };
        if detail.summary.sensitive {
            self.emit_toast(
                "敏感图片不可直接导出",
                "Sensitive image cannot be saved",
                true,
            );
            return;
        }
        let png = tokio::task::spawn_blocking(move || {
            let bytes = image_files::extract_image_bytes_from_detail(&detail)?;
            image_files::decode_full_png_with_dims(&bytes).map(|(png, _, _)| png)
        })
        .await
        .ok()
        .flatten();
        let Some(png) = png else {
            self.emit_toast("无法解析图片数据", "Could not decode image data", true);
            return;
        };

        let panel_hwnd = crate::native::panel_hwnd();
        let owner_hwnd = if crate::native::is_hwnd_visible(panel_hwnd) {
            panel_hwnd
        } else {
            0
        };
        let default_name = format!(
            "Orava-clip-{}.png",
            chrono::Local::now().format("%Y%m%d-%H%M%S")
        );
        let res = tokio::task::spawn_blocking(move || -> std::io::Result<bool> {
            let Some(path) = crate::native::pick_png_save_path(owner_hwnd, &default_name) else {
                return Ok(false);
            };
            std::fs::write(&path, &png)?;
            Ok(true)
        })
        .await;
        match res {
            Ok(Ok(true)) => self.emit_toast("已保存 PNG", "Saved PNG", false),
            Ok(Ok(false)) => {}
            _ => self.emit_toast("保存 PNG 失败", "Failed to save PNG", true),
        }
    }

    async fn run_open_link(&self, id: ClipId) {
        let detail = match self.store.get(id).await {
            Ok(detail) => detail,
            Err(_) => {
                self.emit_toast("未找到链接记录", "Link clip not found", true);
                return;
            }
        };
        if detail.summary.sensitive {
            self.emit_toast(
                "敏感记录不可直接打开",
                "Sensitive clip cannot be opened",
                true,
            );
            return;
        }
        let full_text = extract_clip_full_text(&detail);
        let Some(safe_url) = smart_actions::validate_openable_url(&full_text) else {
            self.emit_toast(
                "仅支持打开 http/https 链接",
                "Only http/https links can be opened",
                true,
            );
            return;
        };
        let opened =
            tokio::task::spawn_blocking(move || crate::native::open_external_url(&safe_url))
                .await
                .unwrap_or(false);
        if !opened {
            self.emit_toast("打开链接失败", "Failed to open link", true);
        }
    }

    async fn run_copy_plain_link(&self, id: ClipId) {
        let detail = match self.store.get(id).await {
            Ok(detail) => detail,
            Err(_) => {
                self.emit_toast("未找到链接记录", "Link clip not found", true);
                return;
            }
        };
        if detail.summary.sensitive {
            self.emit_toast(
                "敏感记录暂不支持此操作",
                "Sensitive clip cannot run this action",
                true,
            );
            return;
        }
        let plain = extract_clip_full_text(&detail).trim().to_owned();
        if plain.is_empty() {
            self.emit_toast("内容为空，未复制", "Nothing to copy", true);
            return;
        }
        let toast = if self.settings_snapshot().is_english() {
            "Copied plain link".to_owned()
        } else {
            "已复制纯链接".to_owned()
        };
        self.run_copy_text_direct(plain, false, Some(toast), false)
            .await;
    }

    async fn run_format_json_copy(&self, id: ClipId) {
        let detail = match self.store.get(id).await {
            Ok(detail) => detail,
            Err(_) => {
                self.emit_toast("未找到剪贴记录", "Clip not found", true);
                return;
            }
        };
        if detail.summary.sensitive {
            self.emit_toast(
                "敏感记录暂不支持此操作",
                "Sensitive clip cannot run this action",
                true,
            );
            return;
        }
        let full_text = extract_clip_full_text(&detail);
        match smart_actions::format_json_pretty(&full_text) {
            Ok(pretty) => {
                let toast = if self.settings_snapshot().is_english() {
                    "Formatted JSON copied".to_owned()
                } else {
                    "已格式化 JSON 并复制".to_owned()
                };
                self.run_copy_text_direct(pretty, false, Some(toast), true)
                    .await;
            }
            Err(_) => {
                self.emit_toast("内容不是合法的 JSON", "Content is not valid JSON", true);
            }
        }
    }

    async fn run_trim_and_paste(&self, id: ClipId) {
        let detail = match self.store.get(id).await {
            Ok(detail) => detail,
            Err(_) => {
                self.emit_toast("未找到剪贴记录", "Clip not found", true);
                return;
            }
        };
        if detail.summary.sensitive {
            self.emit_toast(
                "敏感记录暂不支持此操作",
                "Sensitive clip cannot run this action",
                true,
            );
            return;
        }
        let full_text = extract_clip_full_text(&detail);
        let trimmed = smart_actions::trim_clip_text(&full_text);
        self.run_copy_text_direct(trimmed, true, None, false).await;
    }

    async fn run_copy_text_direct(
        &self,
        text: String,
        paste: bool,
        toast: Option<String>,
        record_in_history: bool,
    ) {
        if text.is_empty() {
            self.emit_toast("内容为空，未复制", "Nothing to copy", true);
            return;
        }
        let formats = vec![Format::text(&text)];
        if let Some(hash) = compute_primary_hash(&formats) {
            if record_in_history {
                // 2A 策略：写入系统剪贴板时不写 EchoGuard，同时放行 5 秒内自身进程捕获，
                // 保留原记录不变并由监听管线自然记为新记录（兼顾多设备不可变同步模型）。
                self.register_own_capture(hash, "Orava");
            } else {
                // 非新记录复制（如颜色循环切换、复制纯链接、去空白粘贴）：写入 EchoGuard，
                // 绝不刷出重复历史卡片或挤跑用户当前悬停的卡片。
                self.capture
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .echo_guard
                    .remember(hash, cards::now());
            }
        }
        let write_res =
            tokio::task::spawn_blocking(move || orava_platform::clipboard()?.write(&formats)).await;
        if !matches!(write_res, Ok(Ok(()))) {
            tracing::warn!("failed to write direct text to system clipboard");
            self.emit_toast("写入剪贴板失败", "Failed to write clipboard", true);
            return;
        }
        if paste {
            self.emit(Event::Copied);
        } else if let Some(message) = toast {
            self.emit(Event::Toast {
                message,
                is_error: false,
            });
        } else {
            self.emit(Event::CopiedOnly);
        }
    }

    async fn run_load_clip_text(&self, id: ClipId) {
        let detail = match self.store.get(id).await {
            Ok(detail) => detail,
            Err(_) => {
                self.emit_toast("未找到剪贴记录", "Clip not found", true);
                return;
            }
        };
        if detail.summary.sensitive {
            self.emit_toast(
                "敏感记录暂不支持全文编辑",
                "Sensitive clip cannot be edited here",
                true,
            );
            return;
        }
        let text = extract_clip_full_text(&detail);
        self.emit(Event::ClipTextLoaded { id, text });
    }

    async fn run_update_clip_meta(
        self: &Arc<Self>,
        id: ClipId,
        title: Option<String>,
        board: Option<String>,
        pin: Option<bool>,
    ) {
        let existing = match self.store.get(id).await {
            Ok(detail) => detail.summary,
            Err(_) => {
                self.emit_toast("未找到剪贴记录", "Clip not found", true);
                return;
            }
        };

        let norm_title = normalize_clip_title(title.as_deref());
        let norm_board = normalize_clip_board(board.as_deref());
        let now_ms = cards::now();

        if existing.title != norm_title
            && let Err(err) = self
                .sync_engine
                .set_title(id, norm_title.as_deref(), now_ms)
                .await
        {
            tracing::warn!(%err, "failed to update clip title");
            self.emit_toast("保存备注失败", "Failed to save note", true);
            return;
        }

        if existing.board != norm_board
            && let Err(err) = self
                .sync_engine
                .set_board(id, norm_board.as_deref(), now_ms)
                .await
        {
            tracing::warn!(%err, "failed to update clip board");
            self.emit_toast("保存分组失败", "Failed to save group", true);
            return;
        }

        if let Some(pinned) = pin
            && existing.pinned != pinned
            && let Err(err) = self
                .sync_engine
                .change_meta(id, orava_store::LocalMeta::Pinned(pinned), now_ms)
                .await
        {
            tracing::warn!(%err, "failed to update clip pin state");
            self.emit_toast("更新置顶状态失败", "Failed to update pin state", true);
            return;
        }

        if let Some(ref group_name) = norm_board {
            let mut next = self.settings_snapshot();
            if next.add_custom_group(group_name).is_some() {
                self.save_settings(next).await;
            }
        }

        let _ = self.publish_cards().await;
    }

    async fn run_rename_group(self: &Arc<Self>, from: &str, to: &str) {
        let Some(from_norm) = normalize_clip_board(Some(from)) else {
            return;
        };
        let Some(to_norm) = normalize_clip_board(Some(to)) else {
            self.emit_toast("分组名称不能为空", "Group name cannot be empty", true);
            return;
        };
        if from_norm == to_norm {
            return;
        }

        let mut next = self.settings_snapshot();
        if next.rename_custom_group(&from_norm, &to_norm) {
            self.save_settings(next).await;
        }
        if let Err(err) = self
            .sync_engine
            .rename_board(&from_norm, &to_norm, cards::now())
            .await
        {
            tracing::warn!(%err, "failed to rename board across clips");
            self.emit_toast("重命名分组失败", "Failed to rename group", true);
            return;
        }
        let _ = self.publish_cards().await;
    }

    async fn run_delete_group(self: &Arc<Self>, name: &str) {
        let Some(norm) = normalize_clip_board(Some(name)) else {
            return;
        };

        let mut next = self.settings_snapshot();
        if next.delete_custom_group(&norm) {
            self.save_settings(next).await;
        }
        if let Err(err) = self.sync_engine.clear_board(&norm, cards::now()).await {
            tracing::warn!(%err, "failed to clear board across clips");
            self.emit_toast("删除分组失败", "Failed to delete group", true);
            return;
        }
        let _ = self.publish_cards().await;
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

    fn publish_recorded_gif_with(
        &self,
        path: &Path,
        writer: impl FnOnce(&[Format]) -> Result<(), orava_core::PlatformError>,
    ) -> Result<(), orava_core::PlatformError> {
        let raw = path
            .to_str()
            .ok_or_else(|| orava_core::PlatformError::WriteFailed("invalid GIF path".into()))?;
        let encoded = orava_platform::parse::files_to_uri_list(&[raw.to_owned()]);
        let formats = [Format::new("text/uri-list", encoded.into_bytes())];
        let hash = compute_primary_hash(&formats)
            .ok_or_else(|| orava_core::PlatformError::WriteFailed("empty GIF path".into()))?;
        self.register_own_capture(hash, "Orava 录屏");
        if let Err(error) = writer(&formats) {
            self.own_capture_allowlist
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .remove(&hash);
            return Err(error);
        }
        Ok(())
    }

    fn recording_command(&self, command: RecordingCommand) {
        if let Some(active) = self
            .active_recording
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_ref()
        {
            active.send(command);
        }
    }

    fn start_gif_recording(
        self: &Arc<Self>,
        region: orava_platform::screenshot::ScreenRect,
        fps: u8,
        scale_pct: u8,
        capture_cursor: bool,
    ) {
        // 在任何异步 IO 之前占位，并与滚动长截图保持严格互斥（统一加锁序：先录屏槽后长截图槽）。
        let mut slot = self
            .active_recording
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if slot.is_some() {
            return;
        }
        let scroll_active = self
            .active_scroll_capture
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .is_some();
        if scroll_active {
            drop(slot);
            let en = self.settings_snapshot().is_english();
            self.emit(Event::RecordingFailed(
                if en {
                    "Please finish the active scroll capture first."
                } else {
                    "请先结束当前滚动长截图"
                }
                .into(),
            ));
            return;
        }
        let (commands, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let auto = commands.clone();
        let cancelled = Arc::new(AtomicBool::new(false));
        let abort = cancelled.clone();
        let rt = self.clone();
        let task = tokio::spawn(async move {
            use orava_platform::recording::{
                MAX_RECORD_DURATION_SECS, RecordConfig, RecordFps, RecordScale, RecordingSession,
            };
            let settings = rt.settings_snapshot();
            let configured = settings.recordings_dir.clone();
            let ticks = rt.clone();
            let token = abort.clone();
            let result = async {
                let session = tokio::task::spawn_blocking(move || -> anyhow::Result<_> {
                    let dir = crate::settings_model::resolve_recordings_dir(configured.as_deref());
                    let output_path =
                        crate::settings_model::allocate_recording_path(&dir, chrono::Local::now())?;
                    anyhow::ensure!(!token.load(Ordering::Acquire), "recording cancelled");
                    let config = RecordConfig {
                        region,
                        fps: RecordFps::from_u8(fps),
                        scale: RecordScale::from_u8(scale_pct),
                        capture_cursor,
                        max_duration_secs: MAX_RECORD_DURATION_SECS,
                        output_path,
                    };
                    Ok(RecordingSession::start_cancellable(
                        config,
                        token,
                        move |snap| ticks.emit(Event::RecordingTick(snap)),
                        move || {
                            let _ = auto.send(RecordingCommand::Stop);
                        },
                    )?)
                })
                .await??;
                rt.emit(Event::RecordingTick(session.snapshot()));
                loop {
                    match rx.recv().await {
                        Some(RecordingCommand::Pause) => session.pause(),
                        Some(RecordingCommand::Resume) => session.resume(),
                        Some(RecordingCommand::Stop) => break,
                        Some(RecordingCommand::Cancel) | None => {
                            tokio::task::spawn_blocking(move || session.cancel()).await?;
                            return Ok::<_, anyhow::Error>(Event::RecordingCancelled);
                        }
                    }
                    rt.emit(Event::RecordingTick(session.snapshot()));
                }
                rx.close();
                rt.emit(Event::RecordingEncoding { progress: 0. });
                let progress_rt = rt.clone();
                let output = tokio::task::spawn_blocking(move || {
                    session.stop_and_encode(&mut |progress| {
                        progress_rt.emit(Event::RecordingEncoding { progress });
                    })
                })
                .await??;
                let clip_rt = rt.clone();
                let path = output.path.clone();
                let copy = tokio::task::spawn_blocking(move || {
                    clip_rt.publish_recorded_gif_with(&path, |formats| {
                        orava_platform::clipboard()?.write(formats)
                    })
                })
                .await;
                if matches!(copy, Ok(Ok(()))) {
                    Ok(Event::RecordingFinished(output))
                } else {
                    tracing::warn!("failed to publish recorded GIF file to system clipboard");
                    Ok(Event::RecordingSavedOnly(output))
                }
            }
            .await;
            let event = match result {
                Ok(event) => event,
                Err(_) if abort.load(Ordering::Acquire) => Event::RecordingCancelled,
                Err(err) => {
                    tracing::warn!(%err,"GIF recording failed");
                    Event::RecordingFailed(
                        if settings.is_english() {
                            "Recording failed. Check the capture area and output folder."
                        } else {
                            "录屏失败，请检查选区和保存目录"
                        }
                        .into(),
                    )
                }
            };
            rt.active_recording
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .take();
            rt.emit(event);
        });
        *slot = Some(ActiveRecording {
            commands,
            cancelled,
            task,
        });
    }

    async fn run_save_recorded_file_as(&self, source_path: PathBuf, owner_hwnd: isize) {
        let default_name = source_path
            .file_name()
            .and_then(|s| s.to_str())
            .filter(|s| !s.is_empty())
            .unwrap_or("orava-recording.gif")
            .to_owned();
        let owner = if owner_hwnd != 0 {
            owner_hwnd
        } else {
            let panel = crate::native::panel_hwnd();
            if crate::native::is_hwnd_visible(panel) {
                panel
            } else {
                0
            }
        };
        let res = tokio::task::spawn_blocking(move || -> anyhow::Result<bool> {
            anyhow::ensure!(
                source_path.is_file() && safe_user_file(&source_path),
                "invalid recorded GIF source file"
            );
            let Some(dest) = crate::native::save_gif_dialog(owner, &default_name) else {
                return Ok(false);
            };
            if dest != source_path {
                std::fs::copy(&source_path, &dest)?;
            }
            Ok(true)
        })
        .await;
        match res {
            Ok(Ok(true)) => self.emit_toast("已另存为 GIF", "Saved GIF", false),
            Ok(Ok(false)) => {}
            _ => self.emit_toast("另存为 GIF 失败", "Failed to save GIF", true),
        }
    }

    async fn run_reveal_recorded_file(&self, path: PathBuf) {
        let ok = tokio::task::spawn_blocking(move || crate::native::reveal_file_in_explorer(&path))
            .await
            .unwrap_or(false);
        if !ok {
            self.emit_toast("打开录屏目录失败", "Failed to open recordings folder", true);
        }
    }

    fn scroll_command(&self, command: ScrollCommand) {
        if let Some(active) = self
            .active_scroll_capture
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_ref()
        {
            active.send(command);
        }
    }

    fn start_scroll_capture(self: &Arc<Self>, region: orava_platform::screenshot::ScreenRect) {
        let default_name = format!(
            "Orava-scroll-{}.png",
            chrono::Local::now().format("%Y%m%d-%H%M%S")
        );
        self.start_scroll_capture_with(
            region,
            Box::new(|cfg, cbs| {
                orava_platform::scroll_capture::ScrollCaptureSession::start(cfg, cbs)
            }),
            Box::new(|formats| {
                orava_platform::clipboard()?
                    .write(formats)
                    .map_err(|err| anyhow::anyhow!("scroll capture clipboard write failed: {err}"))
            }),
            Box::new(move |cancel| crate::native::pick_scroll_png_save_path(&default_name, cancel)),
        );
    }

    fn start_scroll_capture_with(
        self: &Arc<Self>,
        region: orava_platform::screenshot::ScreenRect,
        start_session: ScrollSessionStarter,
        clipboard_writer: ScrollClipboardWriter,
        save_picker: ScrollSavePicker,
    ) {
        // 统一加锁序：先录屏槽，再长截图槽，杜绝互斥检查死锁。
        let rec_guard = self
            .active_recording
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if rec_guard.is_some() {
            drop(rec_guard);
            let en = self.settings_snapshot().is_english();
            self.emit(Event::ScrollCaptureFailed(
                if en {
                    "Please finish the active recording first."
                } else {
                    "请先结束当前录屏"
                }
                .into(),
            ));
            return;
        }
        let mut slot = self
            .active_scroll_capture
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if slot.is_some() {
            return;
        }

        let (commands, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let err_tx = commands.clone();
        let cancelled = Arc::new(AtomicBool::new(false));
        let abort = cancelled.clone();
        let rt = self.clone();

        let task = tokio::spawn(async move {
            use orava_platform::scroll_capture::{ScrollCaptureCallbacks, ScrollCaptureConfig};
            let settings = rt.settings_snapshot();
            let progress_rt = rt.clone();
            let token = abort.clone();

            let result = async {
                let session = tokio::task::spawn_blocking(move || -> anyhow::Result<_> {
                    anyhow::ensure!(!token.load(Ordering::Acquire), "scroll capture cancelled");
                    let config = ScrollCaptureConfig::new(region);
                    let callbacks = ScrollCaptureCallbacks {
                        on_progress: Box::new(move |p| {
                            let preview_png = p.preview_rgba.and_then(|(pw, ph, rgba)| {
                                let img = image::RgbaImage::from_raw(pw, ph, rgba)?;
                                crate::screenshot::render::encode_png(&img).ok()
                            });
                            progress_rt.emit(Event::ScrollCaptureProgress {
                                width: p.width,
                                height: p.height,
                                segments: p.segments,
                                direction: p.direction,
                                auto_scroll_direction: p.auto_scroll_direction,
                                auto_scrolling: p.auto_scrolling,
                                super_long: p.super_long,
                                limit_reached: p.limit_reached,
                                stalled_hint: p.stalled_hint,
                                preview_png,
                            });
                        }),
                        on_error: Box::new(move |err| {
                            tracing::warn!(%err, "scroll capture worker error");
                            let _ = err_tx.send(ScrollCommand::WorkerFailed);
                        }),
                    };
                    Ok(start_session(config, callbacks)?)
                })
                .await??;

                let finish_target = loop {
                    let command = rx.recv().await;
                    if abort.load(Ordering::Acquire) {
                        tokio::task::spawn_blocking(move || session.cancel()).await?;
                        return Ok(Event::ScrollCaptureCancelled);
                    }
                    match command {
                        Some(ScrollCommand::WorkerFailed) => {
                            tokio::task::spawn_blocking(move || session.cancel()).await?;
                            anyhow::bail!("scroll capture worker failed");
                        }
                        Some(ScrollCommand::SetAutoScroll(enabled)) => {
                            session.set_auto_scroll(enabled);
                        }
                        Some(ScrollCommand::SetAutoScrollDirection(direction)) => {
                            session.set_auto_scroll_direction(direction);
                        }
                        Some(ScrollCommand::Undo) => {
                            let _ = session.undo();
                        }
                        Some(ScrollCommand::Finish(target)) => {
                            if target != ScrollFinishTarget::SavePng && session.is_super_long() {
                                rt.emit_toast(
                                    "超长模式（超过 15,000px 或 3,600 万像素）仅支持另存为 PNG",
                                    "Super-long mode (>15,000 px or 36M px) only supports Save PNG",
                                    true,
                                );
                                continue;
                            }
                            break target;
                        }
                        Some(ScrollCommand::Cancel) | None => {
                            tokio::task::spawn_blocking(move || session.cancel()).await?;
                            return Ok::<_, anyhow::Error>(Event::ScrollCaptureCancelled);
                        }
                    }
                };
                rx.close();

                let output = tokio::task::spawn_blocking(move || session.finish()).await??;
                if output.super_long && finish_target != ScrollFinishTarget::SavePng {
                    return Ok(Event::ScrollCaptureFailed(
                        if settings.is_english() {
                            "Super-long mode (>15,000 px or 36M px) only supports Save PNG."
                        } else {
                            "超长模式（超过 15,000px 或 3,600 万像素）仅支持另存为 PNG"
                        }
                        .into(),
                    ));
                }
                let (width, height, rgba) = (output.width, output.height, output.rgba);
                let png = tokio::task::spawn_blocking(move || -> anyhow::Result<Vec<u8>> {
                    let img = image::RgbaImage::from_raw(width, height, rgba)
                        .ok_or_else(|| anyhow::anyhow!("invalid scroll capture RGBA buffer"))?;
                    crate::screenshot::render::encode_png(&img)
                })
                .await??;

                if abort.load(Ordering::Acquire) {
                    return Ok(Event::ScrollCaptureCancelled);
                }
                match finish_target {
                    ScrollFinishTarget::Copy => {
                        let capture = Arc::clone(&rt.capture);
                        let settings_slot = Arc::clone(&rt.settings);
                        let token = abort.clone();
                        let prepared_opt = tokio::task::spawn_blocking(move || {
                            anyhow::ensure!(!token.load(Ordering::Acquire), "capture cancelled");
                            publish_scroll_screenshot(
                                png,
                                &capture,
                                &settings_slot,
                                clipboard_writer,
                            )
                        })
                        .await??;
                        if let Some((clip, sync_allowed)) = prepared_opt {
                            let inserted = if sync_allowed {
                                rt.sync_engine.insert_clip(clip).await.is_ok()
                            } else {
                                rt.store.insert(clip).await.is_ok()
                            };
                            if !inserted {
                                return Ok(Event::ScrollCaptureFailed(
                                    if settings.is_english() {
                                        "Copied, but could not add the screenshot to history."
                                    } else {
                                        "已复制长截图，但写入历史失败"
                                    }
                                    .into(),
                                ));
                            }
                            let retention = rt.settings_snapshot().to_retention_policy();
                            if retention.max_items.is_some() || retention.max_age_ms.is_some() {
                                let _ = rt.store.evict(&retention, cards::now()).await;
                            }
                            let _ = rt.publish_cards().await;
                            rt.publish_storage_stats().await;
                            if sync_allowed
                                && let Some(mb) = rt
                                    .mailbox_engine
                                    .read()
                                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                                    .clone()
                            {
                                rt.track_job(tokio::spawn(async move {
                                    let _ = mb.push_auto(cards::now()).await;
                                }));
                            }
                        }
                        Ok(Event::ScrollCaptureFinished {
                            target: ScrollFinishTarget::Copy,
                            width,
                            height,
                        })
                    }
                    ScrollFinishTarget::Pin => {
                        rt.emit(Event::PinImageReady {
                            clip_id: ClipId::new_v7(cards::now()),
                            png,
                        });
                        Ok(Event::ScrollCaptureFinished {
                            target: ScrollFinishTarget::Pin,
                            width,
                            height,
                        })
                    }
                    ScrollFinishTarget::SavePng => {
                        let token = abort.clone();
                        let saved = tokio::task::spawn_blocking(move || -> anyhow::Result<bool> {
                            let Some(dest) = save_picker(token.clone()) else {
                                return Ok(false);
                            };
                            if token.load(Ordering::Acquire) {
                                return Ok(false);
                            }
                            write_file_atomic(&dest, &png, &token)?;
                            Ok(true)
                        })
                        .await??;
                        if saved {
                            Ok(Event::ScrollCaptureFinished {
                                target: ScrollFinishTarget::SavePng,
                                width,
                                height,
                            })
                        } else {
                            Ok(Event::ScrollCaptureCancelled)
                        }
                    }
                }
            }
            .await;

            let event = match result {
                Ok(event) => event,
                Err(_) if abort.load(Ordering::Acquire) => Event::ScrollCaptureCancelled,
                Err(err) => {
                    tracing::warn!(%err, "scroll capture failed");
                    Event::ScrollCaptureFailed(
                        if settings.is_english() {
                            "Scroll capture failed. Please retry."
                        } else {
                            "滚动长截图失败，请重试"
                        }
                        .into(),
                    )
                }
            };
            rt.active_scroll_capture
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .take();
            rt.emit(event);
        });

        *slot = Some(ActiveScrollCapture {
            commands,
            cancelled,
            task,
        });
    }

    async fn run_publish_picked_color(
        self: &Arc<Self>,
        text: String,
        done: tokio::sync::oneshot::Sender<bool>,
    ) {
        let capture = Arc::clone(&self.capture);
        let settings = Arc::clone(&self.settings);
        let color_text = text.clone();
        let publish_res = tokio::task::spawn_blocking(move || {
            publish_picked_color(color_text, &capture, &settings, |formats| {
                orava_platform::clipboard()?
                    .write(formats)
                    .map_err(|err| anyhow::anyhow!("color clipboard write failed: {err}"))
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
        self.emit(Event::ColorPicked(text));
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
                dims: None,
                file_size: None,
                image_unavailable: false,
            }));
            cursor = page.next_cursor;
            if cursor.is_none() {
                break;
            }
        }
        // 历史流严格按 store 返回的 sort_hlc DESC, id DESC 倒序发布，新复制内容始终稳居第 1 位。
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
        let has_creds = !cfg!(test)
            && tokio::task::spawn_blocking(secrets::load_mailbox_credentials)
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

fn extract_clip_full_text(detail: &orava_store::ClipDetail) -> String {
    detail
        .formats
        .iter()
        .find(|f| f.normalized_mime() == "text/plain")
        .or_else(|| {
            detail
                .formats
                .iter()
                .find(|f| f.normalized_mime().starts_with("text/"))
        })
        .map(|f| String::from_utf8_lossy(&f.bytes).into_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| detail.summary.preview_text.clone())
}

fn detect_device_name_for(is_dev: bool) -> String {
    let host = std::env::var("COMPUTERNAME")
        .or_else(|_| std::env::var("HOSTNAME"))
        .unwrap_or_else(|_| "Orava".to_owned());
    let trimmed = host.trim();
    let base = if trimmed.is_empty() { "Orava" } else { trimmed };
    if is_dev {
        format!("{base} (Dev)")
    } else {
        base.to_owned()
    }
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

/// 滚动长截图 1A「完成并复制」发布纯逻辑：
/// - 写系统剪贴板（双格式 PNG + CF_DIB）前先登记 `EchoGuard` 防止监听回环双写；
/// - 随后按全局暂停/忽略/体积策略直接生成 `PreparedClip`（来源标记 `Orava 长截图`）记入历史，
///   消除 Windows 自写剪贴板跳过回采导致长截图在历史中静默丢失的问题。
pub fn publish_scroll_screenshot(
    bytes: Vec<u8>,
    capture: &Mutex<CaptureContext>,
    settings: &RwLock<GpuiSettings>,
    publish: impl FnOnce(&[Format]) -> anyhow::Result<()>,
) -> anyhow::Result<Option<(PreparedClip, bool)>> {
    const SOURCE: &str = "Orava 长截图";
    if bytes.is_empty() {
        anyhow::bail!("empty scroll screenshot PNG");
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

    let formats = vec![Format::new("image/png", bytes)];
    publish(&formats)?;

    let (still_allowed, still_syncing) = permissions();
    if !capture_allowed || !still_allowed {
        return Ok(None);
    }

    let total_size = formats[0].bytes.len() as u64;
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
        formats,
        preview_text: String::new(),
        source_app: Some(SOURCE.to_owned()),
        total_size,
    };
    Ok(Some((clip, sync_allowed && still_syncing)))
}

fn write_file_atomic(dest: &Path, bytes: &[u8], cancelled: &AtomicBool) -> anyhow::Result<()> {
    anyhow::ensure!(
        safe_user_file(dest)
            && dest
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("png")),
        "invalid scroll export path"
    );
    use std::io::Write;
    let parent = dest
        .parent()
        .ok_or_else(|| anyhow::anyhow!("destination path has no parent directory"))?;
    // 只有 create_new 成功后才拥有临时文件，名称冲突时不能删除他人的文件。
    let tmp = parent.join(format!(".orava-{}.png", ClipId::new_v7(cards::now())));
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&tmp)?;
    let result = (|| -> anyhow::Result<()> {
        f.write_all(bytes)?;
        f.sync_all()?;
        drop(f);
        anyhow::ensure!(
            !cancelled.load(Ordering::Acquire) && safe_user_file(dest),
            "export cancelled or unsafe"
        );
        std::fs::rename(&tmp, dest)?;
        Ok(())
    })();
    if let Err(err) = result {
        let _ = std::fs::remove_file(&tmp);
        return Err(err);
    }
    Ok(())
}

/// 屏幕取色发布纯逻辑：先登记 `EchoGuard` 防回采哈希，再写系统剪贴板；随后按暂停/忽略规则入库为 `Kind::Color`。
pub fn publish_picked_color(
    text: String,
    capture: &Mutex<CaptureContext>,
    settings: &RwLock<GpuiSettings>,
    publish: impl FnOnce(&[Format]) -> anyhow::Result<()>,
) -> anyhow::Result<Option<(PreparedClip, bool)>> {
    const SOURCE: &str = "Orava Color Picker";
    let trimmed = text.trim().to_owned();
    if trimmed.is_empty() {
        anyhow::bail!("empty picked color text");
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
    let formats = vec![Format::text(&trimmed)];
    let hash = compute_primary_hash(&formats)
        .ok_or_else(|| anyhow::anyhow!("failed to hash picked color"))?;
    let captured_at_ms = cards::now();
    capture
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .echo_guard
        .remember(hash, captured_at_ms);

    // 写系统剪贴板期间绝不持有任何 Orava 锁
    publish(&formats)?;

    let (still_allowed, still_syncing) = permissions();
    if !capture_allowed || !still_allowed {
        return Ok(None);
    }

    let total_size = trimmed.len() as u64;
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
        kind: Kind::Color,
        formats,
        preview_text: trimmed,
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
        rt.handle_action(Action::Capture(raw("Orava.exe"))).await;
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

    #[tokio::test]
    async fn shutdown_aborts_pending_preview_and_mailbox_jobs_promptly() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let (bus, _) = broadcast::channel(8);
        let (events, _) = tokio::sync::mpsc::unbounded_channel();
        let (commands, _) = tokio::sync::mpsc::unbounded_channel();
        let (rt, _) = Runtime::init(
            dir.path().into(),
            events,
            bus,
            commands,
            orava_sync::DeviceIdentity::generate(),
            GroupKey::generate(),
        )
        .await?;
        let rt = Arc::new(rt);
        rt.track_job(tokio::spawn(async {
            tokio::time::sleep(Duration::from_secs(60)).await;
        }));
        *rt.preview_task
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(tokio::spawn(async {
            tokio::time::sleep(Duration::from_secs(60)).await;
        }));

        let started = std::time::Instant::now();
        rt.shutdown().await;
        assert!(started.elapsed() < Duration::from_secs(2));
        assert!(
            rt.preview_task
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .is_none()
        );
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
    fn prod_and_dev_data_dirs_enforce_isolation_and_path_safety() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let prod_root = dir.path().join("Orava");
        let dev_root = dir.path().join("Orava Dev");

        // 正式构建固定返回 <base>\Orava，忽略外部 --data-dir 覆盖尝试。
        assert_eq!(
            resolve_data_dir_for(dir.path(), false, Some(dev_root.join("escape")))?,
            prod_root
        );
        assert!(prod_root.exists());

        // 开发构建默认返回 <base>\Orava Dev，且拒绝逃逸到 Orava、父级目录、非法流名与相对路径。
        for bad in [
            dir.path().join("Orava"),
            dir.path().join("oRava"),
            dev_root.join("..").join("Orava"),
            dev_root.join(".. "),
            dev_root.join("abc:def"),
            PathBuf::from("relative"),
        ] {
            assert!(
                resolve_data_dir_for(dir.path(), true, Some(bad)).is_err(),
                "expected dev data dir escape to fail"
            );
        }
        assert_eq!(resolve_data_dir_for(dir.path(), true, None)?, dev_root);
        let custom_dev = dev_root.join("case-1");
        assert_eq!(
            resolve_data_dir_for(dir.path(), true, Some(custom_dev.clone()))?,
            custom_dev
        );

        // 禁止硬链接文件伪装数据库。
        let original = dir.path().join("file");
        std::fs::write(&original, b"test")?;
        std::fs::hard_link(&original, dev_root.join("orava.db"))?;
        assert!(resolve_data_dir_for(dir.path(), true, None).is_err());

        // 备份文件路径校验：拒绝应用内部数据目录，允许普通用户目录（含名为 Orava 的外部文件夹）。
        let protected = vec![prod_root.clone(), dev_root.clone()];
        assert!(!safe_user_file_with_protected(
            &prod_root.join("backup.oravabackup"),
            &protected
        ));
        assert!(!safe_user_file_with_protected(
            &dev_root.join("backup.oravabackup"),
            &protected
        ));
        let user_docs = dir.path().join("Documents").join("Orava");
        std::fs::create_dir_all(&user_docs)?;
        assert!(safe_user_file_with_protected(
            &user_docs.join("backup.oravabackup"),
            &protected
        ));

        // 自身进程过滤同时覆盖 Orava.exe 与历史开发名 orava-gpui.exe
        assert!(is_own_process_name("Orava.exe"));
        assert!(is_own_process_name("orava.exe"));
        assert!(is_own_process_name(
            r"C:\Users\demo\AppData\Local\Orava\Orava.exe"
        ));
        assert!(is_own_process_name("orava-gpui.exe"));
        assert!(!is_own_process_name("notepad.exe"));

        // 设备名正式版不附带 (GPUI)/(Dev)，开发版附带 (Dev)
        assert!(!detect_device_name_for(false).contains("(GPUI)"));
        assert!(!detect_device_name_for(false).contains("(Dev)"));
        assert!(detect_device_name_for(true).ends_with("(Dev)"));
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

    #[tokio::test]
    async fn publish_picked_color_sets_echo_guard_classifies_color_and_respects_pause()
    -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let store = Store::open(dir.path())?;
        let capture = Mutex::new(CaptureContext::new(DeviceId::from_bytes([9; 32])));
        let settings = RwLock::new(GpuiSettings {
            sync_enabled: true,
            ..GpuiSettings::default()
        });

        let color = "#F28C69".to_owned();
        let result = publish_picked_color(color.clone(), &capture, &settings, |formats| {
            assert_eq!(formats.len(), 1);
            assert_eq!(formats[0].mime, "text/plain");
            assert_eq!(formats[0].bytes.as_slice(), color.as_bytes());
            // 写系统剪贴板期间锁已释放且 EchoGuard 已登记防回采哈希
            let mut ctx = capture.try_lock().unwrap();
            let echo = RawClip {
                formats: formats.to_vec(),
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
        assert_eq!(clip.kind, Kind::Color);
        assert_eq!(clip.preview_text, "#F28C69");
        assert_eq!(clip.source_app.as_deref(), Some("Orava Color Picker"));
        let inserted = store.insert(clip).await?;
        assert!(!inserted.deduped);
        assert_eq!(store.count().await?, 1);

        // 暂停状态下仍写入系统剪贴板，但不入库历史
        settings.write().unwrap().paused = true;
        let paused_res =
            publish_picked_color("rgb(242, 140, 105)".to_owned(), &capture, &settings, |_| {
                Ok(())
            })?;
        assert!(paused_res.is_none());
        assert_eq!(store.count().await?, 1);
        Ok(())
    }

    #[tokio::test]
    async fn runtime_handles_clip_meta_groups_load_text_and_own_capture_allowlist()
    -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let (bus, _) = broadcast::channel(32);
        let (events, mut inbox) = tokio::sync::mpsc::unbounded_channel();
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

        // 插入一条超过预览长度的长文本，验证 LoadClipText 返回完整正文而非截断预览
        let long_body = format!("{{\"key\":\"{}\"}}", "a".repeat(800));
        let raw_long = RawClip {
            formats: vec![Format::text(&long_body)],
            source_app: Some("editor.exe".to_owned()),
            is_sensitive: false,
            captured_at_ms: cards::now(),
        };
        rt.handle_action(Action::Capture(raw_long)).await;
        let page = rt
            .store
            .page(PageQuery {
                limit: 10,
                ..Default::default()
            })
            .await?;
        let id = page.items[0].id;
        assert!(page.items[0].preview_text.len() < long_body.len());

        rt.handle_action(Action::LoadClipText(id)).await;
        let mut loaded_text = None;
        while let Ok(ev) = inbox.try_recv() {
            if let Event::ClipTextLoaded { id: got_id, text } = ev
                && got_id == id
            {
                loaded_text = Some(text);
            }
        }
        assert_eq!(loaded_text.as_deref(), Some(long_body.as_str()));

        // UpdateClipMeta 同步写入 title / board / pin，并自动补齐 settings.custom_groups
        rt.handle_action(Action::UpdateClipMeta {
            id,
            title: Some("  配置 JSON  ".to_owned()),
            board: Some("  研发  ".to_owned()),
            pin: Some(true),
        })
        .await;
        let updated = rt.store.get(id).await?.summary;
        assert_eq!(updated.title.as_deref(), Some("配置 JSON"));
        assert_eq!(updated.board.as_deref(), Some("研发"));
        assert!(updated.pinned);
        assert!(
            rt.settings_snapshot()
                .custom_groups
                .contains(&"研发".to_owned())
        );

        // RenameGroup 同步更新 settings.custom_groups 与卡片 board
        rt.handle_action(Action::RenameGroup {
            from: "研发".to_owned(),
            to: "常用片段".to_owned(),
        })
        .await;
        assert_eq!(rt.settings_snapshot().custom_groups, vec!["常用片段"]);
        assert_eq!(
            rt.store.get(id).await?.summary.board.as_deref(),
            Some("常用片段")
        );

        // DeleteGroup 仅清空卡片 board，绝不删卡
        rt.handle_action(Action::DeleteGroup("常用片段".to_owned()))
            .await;
        assert!(rt.settings_snapshot().custom_groups.is_empty());
        assert_eq!(rt.store.get(id).await?.summary.board, None);
        assert_eq!(
            rt.store.get(id).await?.summary.title.as_deref(),
            Some("配置 JSON")
        );
        assert!(rt.store.count_ops_since_origin(origin, 0).await? >= 6);

        // 自身进程回采放行表：仅放行精确登记哈希一次，未登记的自有复制仍被拦截
        let ocr_text = "第一行识别文本\n第二行识别文本";
        let ocr_formats = vec![Format::text(ocr_text)];
        let ocr_hash = compute_primary_hash(&ocr_formats).unwrap();
        rt.register_own_capture(ocr_hash, "Orava OCR");
        // 模拟 Windows 剪贴板将 LF 规范为 CRLF 后回采，哈希仍精准命中放行表
        rt.handle_action(Action::Capture(RawClip {
            formats: vec![Format::text("第一行识别文本\r\n第二行识别文本")],
            source_app: Some("Orava.exe".to_owned()),
            is_sensitive: false,
            captured_at_ms: cards::now(),
        }))
        .await;
        let after = rt
            .store
            .page(PageQuery {
                limit: 10,
                ..Default::default()
            })
            .await?;
        let captured_ocr = after
            .items
            .iter()
            .find(|c| c.preview_text == ocr_text)
            .expect("registered own capture should be recorded across CRLF normalization");
        assert_eq!(captured_ocr.source_app.as_deref(), Some("Orava OCR"));

        // 截图窗口关闭后焦点回到外部窗口时，回采来源仍被准确标注为 Orava OCR
        let ocr_text2 = "跨窗口回采\n第二行";
        let ocr_hash2 = compute_primary_hash(&[Format::text(ocr_text2)]).unwrap();
        rt.register_own_capture(ocr_hash2, "Orava OCR");
        rt.handle_action(Action::Capture(RawClip {
            formats: vec![Format::text("跨窗口回采\r\n第二行")],
            source_app: Some("notepad.exe".to_owned()),
            is_sensitive: false,
            captured_at_ms: cards::now(),
        }))
        .await;
        let after2 = rt
            .store
            .page(PageQuery {
                limit: 10,
                ..Default::default()
            })
            .await?;
        let captured_ocr2 = after2
            .items
            .iter()
            .find(|c| c.preview_text == ocr_text2)
            .expect("cross-window own capture should still be tagged");
        assert_eq!(captured_ocr2.source_app.as_deref(), Some("Orava OCR"));

        // 验证超长 JSON 正文（超过 512 字符截断预览）提取完整正文与合法格式化无截断
        let long_detail = rt.store.get(id).await?;
        let extracted = extract_clip_full_text(&long_detail);
        assert_eq!(extracted, long_body);
        assert!(smart_actions::format_json_pretty(&extracted).is_ok());

        // 未登记的 Orava.exe 复制仍被安全拦截
        rt.handle_action(Action::Capture(RawClip {
            formats: vec![Format::text("orava-pair:v1:secret")],
            source_app: Some("Orava.exe".to_owned()),
            is_sensitive: false,
            captured_at_ms: cards::now(),
        }))
        .await;
        let check = rt
            .store
            .page(PageQuery {
                limit: 20,
                ..Default::default()
            })
            .await?;
        assert!(
            !check
                .items
                .iter()
                .any(|c| c.preview_text.contains("orava-pair"))
        );

        rt.shutdown().await;
        Ok(())
    }

    #[tokio::test]
    async fn runtime_load_clip_image_blocks_sensitive_and_ocr_window_never_opens_empty()
    -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let (bus, _) = broadcast::channel(32);
        let (events, mut inbox) = tokio::sync::mpsc::unbounded_channel();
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

        // 构造一张合法 8x6 PNG
        let img = image::RgbaImage::from_pixel(8, 6, image::Rgba([242, 140, 105, 255]));
        let mut png_bytes = std::io::Cursor::new(Vec::new());
        img.write_to(&mut png_bytes, image::ImageFormat::Png)?;
        let png_bytes = png_bytes.into_inner();

        // 1. 敏感图片：即使底层存库，Action::LoadClipImage 必须拒绝并仅发错误 Toast，绝不发 ClipImageLoaded
        let mut cap = CaptureContext::new(origin);
        let sensitive_clip = match prepare(
            RawClip {
                formats: vec![Format::new("image/png", png_bytes.clone())],
                source_app: Some("keepass.exe".to_owned()),
                is_sensitive: false,
                captured_at_ms: cards::now(),
            },
            &mut cap,
        ) {
            CaptureOutcome::New(clip) => clip,
            other => panic!("expected New clip, got {other:?}"),
        };
        let sensitive_id = rt.store.insert(sensitive_clip).await?.summary.id;
        rt.store.set_sensitive(sensitive_id, true).await?;
        while inbox.try_recv().is_ok() {}

        rt.run_load_clip_image(sensitive_id, 42).await;
        let mut saw_loaded = false;
        let mut saw_error_toast = false;
        while let Ok(ev) = inbox.try_recv() {
            match ev {
                Event::ClipImageLoaded { .. } => saw_loaded = true,
                Event::Toast { is_error: true, .. } => saw_error_toast = true,
                _ => {}
            }
        }
        assert!(
            !saw_loaded,
            "sensitive image must never emit ClipImageLoaded"
        );
        assert!(
            saw_error_toast,
            "sensitive image preview must emit error toast"
        );

        // 2. 普通图片：Action::LoadClipImage 正常返回原图 PNG 与真实分辨率
        let img2 = image::RgbaImage::from_pixel(8, 6, image::Rgba([60, 120, 200, 255]));
        let png_bytes2 = crate::screenshot::render::encode_png(&img2)?;
        let normal_clip = match prepare(
            RawClip {
                formats: vec![Format::new("image/png", png_bytes2)],
                source_app: Some("mspaint.exe".to_owned()),
                is_sensitive: false,
                captured_at_ms: cards::now() + 1,
            },
            &mut cap,
        ) {
            CaptureOutcome::New(clip) => clip,
            other => panic!("expected New clip, got {other:?}"),
        };
        let normal_id = rt.store.insert(normal_clip).await?.summary.id;
        while inbox.try_recv().is_ok() {}

        rt.run_load_clip_image(normal_id, 42).await;
        let mut loaded_dims = None;
        while let Ok(ev) = inbox.try_recv() {
            if let Event::ClipImageLoaded {
                id,
                req_gen: 42,
                width,
                height,
                ..
            } = ev
                && id == normal_id
            {
                loaded_dims = Some((width, height));
            }
        }
        assert_eq!(loaded_dims, Some((8, 6)));

        // 3. OCR 默认路径 (silent_copy = false)：成功发 OcrReady；空结果/无语言包仅发错误 Toast，绝不开空窗
        rt.finish_ocr_result(Ok(Ok("识别文字".to_owned())), false)
            .await;
        let mut got_ocr_text = None;
        while let Ok(ev) = inbox.try_recv() {
            if let Event::OcrReady { text } = ev {
                got_ocr_text = Some(text);
            }
        }
        assert_eq!(got_ocr_text.as_deref(), Some("识别文字"));

        for err in [ocr::OcrError::NoText, ocr::OcrError::NoLanguagePack] {
            rt.finish_ocr_result(Ok(Err(err)), false).await;
            let mut opened_ocr = false;
            let mut err_toast = false;
            while let Ok(ev) = inbox.try_recv() {
                match ev {
                    Event::OcrReady { .. } => opened_ocr = true,
                    Event::Toast { is_error: true, .. } => err_toast = true,
                    _ => {}
                }
            }
            assert!(!opened_ocr, "OCR failure must never open empty window");
            assert!(err_toast, "OCR failure must emit error toast");
        }

        rt.shutdown().await;
        Ok(())
    }

    #[tokio::test]
    async fn history_orders_strictly_by_sort_hlc_and_reuse_touch_promotes_clip_to_top()
    -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let (bus, _) = broadcast::channel(32);
        let (events, mut inbox) = tokio::sync::mpsc::unbounded_channel();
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

        let base_ms = cards::now();
        // 1. 先插入一条旧记录并置顶
        rt.handle_action(Action::Capture(RawClip {
            formats: vec![Format::text("old pinned note")],
            source_app: Some("notepad.exe".to_owned()),
            is_sensitive: false,
            captured_at_ms: base_ms,
        }))
        .await;
        let old_id = rt
            .store
            .page(PageQuery {
                limit: 1,
                ..Default::default()
            })
            .await?
            .items[0]
            .id;
        rt.handle_action(Action::Pin(old_id, true)).await;

        // 2. 再插入两条更新的普通记录
        rt.handle_action(Action::Capture(RawClip {
            formats: vec![Format::text("middle clip")],
            source_app: Some("notepad.exe".to_owned()),
            is_sensitive: false,
            captured_at_ms: base_ms + 10,
        }))
        .await;
        let mid_id = rt
            .store
            .page(PageQuery {
                limit: 1,
                ..Default::default()
            })
            .await?
            .items[0]
            .id;

        rt.handle_action(Action::Capture(RawClip {
            formats: vec![Format::text("newest clip")],
            source_app: Some("notepad.exe".to_owned()),
            is_sensitive: false,
            captured_at_ms: base_ms + 20,
        }))
        .await;
        let newest_id = rt
            .store
            .page(PageQuery {
                limit: 1,
                ..Default::default()
            })
            .await?
            .items[0]
            .id;

        while inbox.try_recv().is_ok() {}
        rt.publish_cards().await?;
        let mut published = Vec::new();
        while let Ok(ev) = inbox.try_recv() {
            if let Event::Cards(cards) = ev {
                published = cards;
            }
        }
        assert!(published.len() >= 3);
        // 严格按 sort_hlc DESC 倒序：最新复制稳居第 1 位，老置顶不会把最新记录压在后面
        assert_eq!(published[0].clip.id, newest_id);
        assert_eq!(published[1].clip.id, mid_id);
        assert_eq!(published[2].clip.id, old_id);
        assert!(published[2].clip.pinned);

        // 3. 复用旧记录（touch_and_publish）：刷新 sort_hlc 并写入同步 oplog，使其立刻浮回第 1 位
        let ops_before = rt.store.count_ops_since_origin(origin, 0).await?;
        let old_sort_before = rt.store.get(old_id).await?.summary.sort_hlc;
        while inbox.try_recv().is_ok() {}

        rt.touch_and_publish(old_id).await;
        let old_sort_after = rt.store.get(old_id).await?.summary.sort_hlc;
        assert!(old_sort_after > old_sort_before);
        let ops_after = rt.store.count_ops_since_origin(origin, 0).await?;
        assert!(
            ops_after > ops_before,
            "touch_clip should append MetaField::Touched op to oplog"
        );

        let mut after_touch = Vec::new();
        while let Ok(ev) = inbox.try_recv() {
            if let Event::Cards(cards) = ev {
                after_touch = cards;
            }
        }
        assert_eq!(after_touch[0].clip.id, old_id);
        assert_eq!(after_touch[1].clip.id, newest_id);

        // 4. 外部重复制旧记录（dedup）：同样自动浮回第 1 位
        while inbox.try_recv().is_ok() {}
        rt.handle_action(Action::Capture(RawClip {
            formats: vec![Format::text("middle clip")],
            source_app: Some("notepad.exe".to_owned()),
            is_sensitive: false,
            captured_at_ms: base_ms + 40,
        }))
        .await;
        let mut after_recopy = Vec::new();
        while let Ok(ev) = inbox.try_recv() {
            if let Event::Cards(cards) = ev {
                after_recopy = cards;
            }
        }
        assert_eq!(after_recopy[0].clip.id, mid_id);

        rt.shutdown().await;
        Ok(())
    }

    #[tokio::test]
    async fn single_image_file_supports_thumbnail_dims_and_render_preview() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let img_path = dir.path().join("报销发票.jpg");
        let rgb_img = image::RgbImage::from_pixel(32, 20, image::Rgb([184, 82, 36]));
        rgb_img.save_with_format(&img_path, image::ImageFormat::Jpeg)?;

        let (bus, _) = broadcast::channel(32);
        let (events, mut inbox) = tokio::sync::mpsc::unbounded_channel();
        let (commands, _) = tokio::sync::mpsc::unbounded_channel();
        let identity = orava_sync::DeviceIdentity::generate();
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

        let uri = url::Url::from_file_path(&img_path)
            .map_err(|()| anyhow::anyhow!("file url"))?
            .to_string();
        rt.handle_action(Action::Capture(RawClip {
            formats: vec![Format::new("text/uri-list", uri.into_bytes())],
            source_app: Some("explorer.exe".to_owned()),
            is_sensitive: false,
            captured_at_ms: cards::now(),
        }))
        .await;
        let clip_id = rt
            .store
            .page(PageQuery {
                limit: 1,
                ..Default::default()
            })
            .await?
            .items[0]
            .id;
        assert_eq!(rt.store.get(clip_id).await?.summary.kind, Kind::Files);

        while inbox.try_recv().is_ok() {}
        rt.run_load_thumbnail(clip_id).await;
        let mut got_thumb = false;
        let mut got_dims = None;
        let mut got_file_size = None;
        while let Ok(ev) = inbox.try_recv() {
            if let Event::Preview(id, img, dims, fsize) = ev
                && id == clip_id
            {
                got_thumb = img.is_some();
                got_dims = dims;
                got_file_size = fsize;
            }
        }
        assert!(got_thumb);
        assert_eq!(got_dims, Some((32, 20)));
        assert!(got_file_size.is_some_and(|sz| sz > 0));

        while inbox.try_recv().is_ok() {}
        rt.run_load_clip_render_image(clip_id, RenderPreviewTarget::HoverBubble(7), 1280, 960)
            .await;
        let mut got_render = None;
        while let Ok(ev) = inbox.try_recv() {
            if let Event::ClipRenderImageLoaded {
                id,
                target: RenderPreviewTarget::HoverBubble(7),
                width,
                height,
                file_size,
                title,
                media: PreviewMedia::StaticPng(png),
                is_gif_file: false,
            } = ev
                && id == clip_id
            {
                got_render = Some((
                    width,
                    height,
                    title,
                    !png.is_empty(),
                    file_size.is_some_and(|sz| sz > 0),
                ));
            }
        }
        assert_eq!(
            got_render,
            Some((32, 20, Some("报销发票.jpg".to_owned()), true, true))
        );

        // 文件被用户删除后：后台读取静默回退且不弹窗刷错，且底层 Kind::Files 原 URI 语义 100% 完好
        std::fs::remove_file(&img_path)?;
        while inbox.try_recv().is_ok() {}
        rt.run_load_thumbnail(clip_id).await;
        rt.run_load_clip_render_image(clip_id, RenderPreviewTarget::HoverBubble(8), 1280, 960)
            .await;
        let mut preview_none = false;
        let mut render_failed = false;
        let mut saw_toast = false;
        while let Ok(ev) = inbox.try_recv() {
            match ev {
                Event::Preview(id, None, None, None) if id == clip_id => preview_none = true,
                Event::ClipRenderImageFailed {
                    id,
                    target: RenderPreviewTarget::HoverBubble(8),
                } if id == clip_id => render_failed = true,
                Event::Toast { .. } => saw_toast = true,
                _ => {}
            }
        }
        assert!(preview_none);
        assert!(render_failed);
        assert!(!saw_toast, "missing image file must not spam error toast");

        let detail_after = rt.store.get(clip_id).await?;
        assert_eq!(detail_after.summary.kind, Kind::Files);
        assert_eq!(
            image_files::single_image_file_path_from_detail(&detail_after),
            Some(img_path.clone())
        );

        rt.shutdown().await;
        Ok(())
    }

    #[tokio::test]
    async fn recorded_gif_publishes_to_clipboard_allows_own_recapture_and_decodes_thumbnail()
    -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let gif_path = dir.path().join("测试 #100% orava-20261229-160000.gif");
        let rgba_img = image::RgbaImage::from_pixel(32, 24, image::Rgba([230, 120, 80, 255]));
        image::DynamicImage::ImageRgba8(rgba_img)
            .save_with_format(&gif_path, image::ImageFormat::Gif)?;

        let (bus, _) = broadcast::channel(32);
        let (events, mut inbox) = tokio::sync::mpsc::unbounded_channel();
        let (commands, _) = tokio::sync::mpsc::unbounded_channel();
        let identity = orava_sync::DeviceIdentity::generate();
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

        // 1. 录屏完成写入剪贴板（测试中用内存闭包替代真实系统剪贴板，不碰宿主剪贴板）：
        //    必须产出 text/uri-list、登记 own_capture_allowlist("Orava 录屏")、且不写 EchoGuard
        let failed = dir.path().join("failed.gif");
        assert!(
            rt.publish_recorded_gif_with(&failed, |_| Err(orava_core::PlatformError::WriteFailed(
                "busy".into()
            )))
            .is_err()
        );
        assert!(rt.own_capture_allowlist.lock().unwrap().is_empty());
        let mut written_formats: Vec<Format> = Vec::new();
        rt.publish_recorded_gif_with(&gif_path, |formats| {
            written_formats = formats.to_vec();
            Ok(())
        })?;
        assert_eq!(written_formats.len(), 1);
        assert_eq!(written_formats[0].normalized_mime(), "text/uri-list");
        let raw = gif_path.to_str().unwrap();
        assert_eq!(
            orava_platform::parse::uri_list_to_files(std::str::from_utf8(
                &written_formats[0].bytes
            )?),
            [raw]
        );
        assert_eq!(
            compute_primary_hash(&written_formats),
            Some(ContentHash::compute(raw.as_bytes()))
        );

        // 2. 模拟系统剪贴板监听器以自身进程名回采同一内容：
        //    因已放行 own_capture_allowlist 且未写 EchoGuard，必须成功入库且来源被覆写为「Orava 录屏」
        rt.handle_action(Action::Capture(RawClip {
            formats: vec![
                Format::text("also on clipboard"),
                Format::new(
                    "text/uri-list",
                    format!("# CF_HDROP\r\n{}\r\n", gif_path.display()).into_bytes(),
                ),
            ],
            source_app: Some("Orava.exe".to_owned()),
            is_sensitive: false,
            captured_at_ms: cards::now(),
        }))
        .await;

        let latest = rt
            .store
            .page(PageQuery {
                limit: 1,
                ..Default::default()
            })
            .await?;
        assert_eq!(latest.items.len(), 1);
        let clip = &latest.items[0];
        assert_eq!(clip.kind, Kind::Files);
        assert_eq!(clip.source_app.as_deref(), Some("Orava 录屏"));
        assert_eq!(
            image_files::single_image_file_path(clip),
            Some(gif_path.clone())
        );

        // 3. 缩略图与分辨率解码链路对 .gif 首帧生效
        while inbox.try_recv().is_ok() {}
        rt.run_load_thumbnail(clip.id).await;
        let mut got_thumb = false;
        let mut got_dims = None;
        let mut got_size = None;
        while let Ok(ev) = inbox.try_recv() {
            if let Event::Preview(id, img, dims, sz) = ev
                && id == clip.id
            {
                got_thumb = img.is_some();
                got_dims = dims;
                got_size = sz;
            }
        }
        assert!(got_thumb);
        assert_eq!(got_dims, Some((32, 24)));
        assert_eq!(got_size, Some(std::fs::metadata(&gif_path)?.len()));
        rt.run_load_clip_render_image(clip.id, RenderPreviewTarget::HoverBubble(11), 1280, 960)
            .await;
        let mut hovered = false;
        while let Ok(ev) = inbox.try_recv() {
            if let Event::ClipRenderImageLoaded {
                id,
                target: RenderPreviewTarget::HoverBubble(11),
                width,
                height,
                file_size,
                media: PreviewMedia::StaticPng(png),
                is_gif_file: true,
                ..
            } = ev
                && id == clip.id
            {
                assert_eq!((width, height, file_size), (32, 24, got_size));
                hovered = png.starts_with(b"\x89PNG");
            }
        }
        assert!(hovered);

        rt.shutdown().await;
        Ok(())
    }

    #[tokio::test]
    async fn recording_cancel_queued_before_start_and_shutdown_do_not_leave_a_session()
    -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let output = dir.path().join("recordings");
        let (bus, _) = broadcast::channel(8);
        let (events, mut inbox) = tokio::sync::mpsc::unbounded_channel();
        let (commands, _) = tokio::sync::mpsc::unbounded_channel();
        let (rt, _) = Runtime::init(
            dir.path().into(),
            events,
            bus,
            commands,
            orava_sync::DeviceIdentity::generate(),
            GroupKey::generate(),
        )
        .await?;
        let rt = Arc::new(rt);
        rt.settings.write().unwrap().recordings_dir = Some(output.to_string_lossy().into_owned());
        let rect = orava_platform::screenshot::ScreenRect {
            x: 0,
            y: 0,
            width: 16,
            height: 16,
        };
        rt.start_gif_recording(rect, 12, 100, false);
        let old = rt
            .active_recording
            .lock()
            .unwrap()
            .as_ref()
            .unwrap()
            .commands
            .clone();
        rt.start_gif_recording(rect, 12, 100, false);
        rt.recording_command(RecordingCommand::Stop);
        rt.recording_command(RecordingCommand::Stop);
        rt.recording_command(RecordingCommand::Cancel);
        assert!(matches!(
            tokio::time::timeout(Duration::from_secs(5), inbox.recv()).await?,
            Some(Event::RecordingCancelled)
        ));
        assert!(rt.active_recording.lock().unwrap().is_none());
        rt.start_gif_recording(rect, 10, 75, false);
        assert!(old.send(RecordingCommand::Stop).is_err());
        rt.shutdown().await;
        assert!(rt.active_recording.lock().unwrap().is_none());
        assert!(!output.exists() || output.read_dir()?.next().is_none());
        Ok(())
    }

    #[tokio::test]
    async fn preview_queue_discards_superseded_decode_requests() {
        let q = PreviewQueue::default();
        let current = q.acquire(q.enqueue()).await.unwrap();
        let old = q.enqueue();
        let newest = q.enqueue();
        drop(current);
        assert!(q.acquire(old).await.is_none());
        assert!(q.acquire(newest).await.is_some());
    }

    #[tokio::test]
    async fn animated_gif_loads_multiframe_preview_media_in_hover_and_full_preview()
    -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let gif_path = dir.path().join("demo-anim.gif");
        {
            let mut f = std::fs::File::create(&gif_path)?;
            let mut enc = image::codecs::gif::GifEncoder::new(&mut f);
            for (color, delay) in [
                ([240, 80, 40, 255], 60u32),
                ([40, 180, 220, 255], 80u32),
                ([90, 210, 70, 255], 100u32),
            ] {
                let buf = image::RgbaImage::from_pixel(40, 30, image::Rgba(color));
                enc.encode_frame(image::Frame::from_parts(
                    buf,
                    0,
                    0,
                    image::Delay::from_numer_denom_ms(delay, 1),
                ))?;
            }
        }

        let (bus, _) = broadcast::channel(32);
        let (events, mut inbox) = tokio::sync::mpsc::unbounded_channel();
        let (commands, _) = tokio::sync::mpsc::unbounded_channel();
        let (rt, _) = Runtime::init(
            dir.path().into(),
            events,
            bus,
            commands,
            orava_sync::DeviceIdentity::generate(),
            GroupKey::generate(),
        )
        .await?;
        let rt = Arc::new(rt);

        let uri = url::Url::from_file_path(&gif_path)
            .map_err(|()| anyhow::anyhow!("file url"))?
            .to_string();
        rt.handle_action(Action::Capture(RawClip {
            formats: vec![Format::new("text/uri-list", uri.into_bytes())],
            source_app: Some("explorer.exe".to_owned()),
            is_sensitive: false,
            captured_at_ms: cards::now(),
        }))
        .await;
        let clip_id = rt
            .store
            .page(PageQuery {
                limit: 1,
                ..Default::default()
            })
            .await?
            .items[0]
            .id;

        while inbox.try_recv().is_ok() {}
        rt.run_load_clip_render_image(clip_id, RenderPreviewTarget::HoverBubble(21), 1280, 960)
            .await;
        let mut hover_anim = None;
        while let Ok(ev) = inbox.try_recv() {
            if let Event::ClipRenderImageLoaded {
                id,
                target: RenderPreviewTarget::HoverBubble(21),
                media:
                    PreviewMedia::AnimatedGif {
                        frames,
                        total_frames,
                    },
                width,
                height,
                is_gif_file,
                ..
            } = ev
                && id == clip_id
            {
                hover_anim = Some((frames.len(), total_frames, width, height, is_gif_file));
            }
        }
        assert_eq!(hover_anim, Some((3, 3, 40, 30, true)));

        while inbox.try_recv().is_ok() {}
        rt.run_load_clip_image(clip_id, 42).await;
        let mut full_anim = None;
        while let Ok(ev) = inbox.try_recv() {
            if let Event::ClipImageLoaded {
                id,
                media:
                    PreviewMedia::AnimatedGif {
                        frames,
                        total_frames,
                    },
                width,
                height,
                is_gif_file,
                ..
            } = ev
                && id == clip_id
            {
                full_anim = Some((frames.len(), total_frames, width, height, is_gif_file));
            }
        }
        assert_eq!(full_anim, Some((3, 3, 40, 30, true)));

        rt.shutdown().await;
        Ok(())
    }

    #[tokio::test]
    async fn scroll_capture_runtime_state_machine_delivery_and_recording_mutual_exclusion()
    -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let (bus, _) = broadcast::channel(64);
        let (events, mut inbox) = tokio::sync::mpsc::unbounded_channel();
        let (commands, _) = tokio::sync::mpsc::unbounded_channel();
        let (rt, _) = Runtime::init(
            dir.path().into(),
            events,
            bus,
            commands,
            orava_sync::DeviceIdentity::generate(),
            GroupKey::generate(),
        )
        .await?;
        let rt = Arc::new(rt);

        let rect = orava_platform::screenshot::ScreenRect {
            x: 0,
            y: 0,
            width: 120,
            height: 100,
        };
        let make_frame = |seed: u8| -> Vec<u8> {
            let mut buf = vec![0u8; 120 * 100 * 4];
            for y in 0..100u32 {
                for x in 0..120u32 {
                    let off = ((y * 120 + x) * 4) as usize;
                    buf[off] = seed.wrapping_add((y * 3) as u8);
                    buf[off + 1] = ((x * 5 + y) % 255) as u8;
                    buf[off + 2] = 140;
                    buf[off + 3] = 255;
                }
            }
            buf
        };

        // 1. 启动滚动长截图（使用注入抓帧源），随后测试与 GIF 录屏双向互斥
        let written_clip: Arc<Mutex<Vec<Format>>> = Arc::new(Mutex::new(Vec::new()));
        let writer_sink = Arc::clone(&written_clip);
        let f0 = make_frame(10);
        rt.start_scroll_capture_with(
            rect,
            Box::new(move |mut cfg, cbs| {
                cfg.capture_interval_ms = 25;
                orava_platform::scroll_capture::ScrollCaptureSession::start_with_hooks(
                    cfg,
                    cbs,
                    move || Ok(f0.clone()),
                    || Ok(()),
                )
            }),
            Box::new(move |formats| {
                *writer_sink
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner) = formats.to_vec();
                Ok(())
            }),
            Box::new(|_| None),
        );

        // 等待首帧进度事件
        let first_ev = tokio::time::timeout(Duration::from_secs(3), inbox.recv()).await?;
        assert!(matches!(
            first_ev,
            Some(Event::ScrollCaptureProgress {
                width: 120,
                height: 100,
                segments: 1,
                direction: None,
                auto_scroll_direction: orava_platform::scroll_capture::ScrollDirection::Down,
                auto_scrolling: false,
                super_long: false,
                limit_reached: false,
                stalled_hint: false,
                preview_png: Some(_),
            })
        ));

        // 长截屏进行中尝试启动 GIF 录屏 -> 必须互斥拒绝发 RecordingFailed
        rt.start_gif_recording(rect, 12, 100, false);
        let mut saw_rec_failed = false;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        while tokio::time::Instant::now() < deadline {
            if let Ok(Some(Event::RecordingFailed(_))) =
                tokio::time::timeout(Duration::from_millis(100), inbox.recv()).await
            {
                saw_rec_failed = true;
                break;
            }
        }
        assert!(
            saw_rec_failed,
            "GIF recording must be blocked while scroll capture is active"
        );

        // 2. FinishScrollCapture(Copy)：写剪贴板 PNG + 记入 Orava 历史（来源 "Orava 长截图"）
        rt.handle_action(Action::FinishScrollCapture(ScrollFinishTarget::Copy))
            .await;
        let mut saw_copy_finished = false;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
        while tokio::time::Instant::now() < deadline {
            match tokio::time::timeout(Duration::from_millis(200), inbox.recv()).await {
                Ok(Some(Event::ScrollCaptureFinished {
                    target: ScrollFinishTarget::Copy,
                    width: 120,
                    height: 100,
                })) => {
                    saw_copy_finished = true;
                    break;
                }
                Ok(Some(_)) => continue,
                _ => break,
            }
        }
        assert!(saw_copy_finished);
        assert!(rt.active_scroll_capture.lock().unwrap().is_none());
        assert_eq!(written_clip.lock().unwrap().len(), 1);
        assert_eq!(
            written_clip.lock().unwrap()[0].normalized_mime(),
            "image/png"
        );
        let latest = rt
            .store
            .page(PageQuery {
                limit: 1,
                ..Default::default()
            })
            .await?;
        assert_eq!(latest.items.len(), 1);
        assert_eq!(latest.items[0].kind, Kind::Image);
        assert_eq!(latest.items[0].source_app.as_deref(), Some("Orava 长截图"));

        // 3. FinishScrollCapture(Pin)：发 PinImageReady + ScrollCaptureFinished(Pin)
        while inbox.try_recv().is_ok() {}
        let f_pin = make_frame(20);
        rt.start_scroll_capture_with(
            rect,
            Box::new(move |mut cfg, cbs| {
                cfg.capture_interval_ms = 25;
                orava_platform::scroll_capture::ScrollCaptureSession::start_with_hooks(
                    cfg,
                    cbs,
                    move || Ok(f_pin.clone()),
                    || Ok(()),
                )
            }),
            Box::new(|_| Ok(())),
            Box::new(|_| None),
        );
        let _ = tokio::time::timeout(Duration::from_secs(2), inbox.recv()).await?;
        rt.handle_action(Action::FinishScrollCapture(ScrollFinishTarget::Pin))
            .await;
        let mut saw_pin_ready = false;
        let mut saw_pin_finished = false;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
        while tokio::time::Instant::now() < deadline && !(saw_pin_ready && saw_pin_finished) {
            match tokio::time::timeout(Duration::from_millis(200), inbox.recv()).await {
                Ok(Some(Event::PinImageReady { png, .. })) => {
                    assert!(png.starts_with(b"\x89PNG"));
                    saw_pin_ready = true;
                }
                Ok(Some(Event::ScrollCaptureFinished {
                    target: ScrollFinishTarget::Pin,
                    width: 120,
                    height: 100,
                })) => {
                    saw_pin_finished = true;
                }
                Ok(Some(_)) => continue,
                _ => break,
            }
        }
        assert!(saw_pin_ready && saw_pin_finished);

        // 4. FinishScrollCapture(SavePng)：原子落盘 PNG
        while inbox.try_recv().is_ok() {}
        let save_dest = dir.path().join("scroll-saved.png");
        let save_dest_clone = save_dest.clone();
        let f_save = make_frame(30);
        rt.start_scroll_capture_with(
            rect,
            Box::new(move |mut cfg, cbs| {
                cfg.capture_interval_ms = 25;
                orava_platform::scroll_capture::ScrollCaptureSession::start_with_hooks(
                    cfg,
                    cbs,
                    move || Ok(f_save.clone()),
                    || Ok(()),
                )
            }),
            Box::new(|_| Ok(())),
            Box::new(move |_| Some(save_dest_clone)),
        );
        let _ = tokio::time::timeout(Duration::from_secs(2), inbox.recv()).await?;
        rt.handle_action(Action::FinishScrollCapture(ScrollFinishTarget::SavePng))
            .await;
        let mut saw_save_finished = false;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
        while tokio::time::Instant::now() < deadline {
            match tokio::time::timeout(Duration::from_millis(200), inbox.recv()).await {
                Ok(Some(Event::ScrollCaptureFinished {
                    target: ScrollFinishTarget::SavePng,
                    width: 120,
                    height: 100,
                })) => {
                    saw_save_finished = true;
                    break;
                }
                Ok(Some(_)) => continue,
                _ => break,
            }
        }
        assert!(saw_save_finished);
        let saved_bytes = std::fs::read(&save_dest)?;
        assert!(saved_bytes.starts_with(b"\x89PNG"));

        // 对话框主动取消，或控制条在对话框返回前被关闭，都不得落盘或占住会话。
        for force_close in [false, true] {
            while inbox.try_recv().is_ok() {}
            let dest = dir.path().join("cancelled.png");
            let selected = dest.clone();
            let controller = rt.clone();
            rt.start_scroll_capture_with(
                rect,
                Box::new(move |cfg, cbs| {
                    orava_platform::scroll_capture::ScrollCaptureSession::start_with_hooks(
                        cfg,
                        cbs,
                        move || Ok(make_frame(40)),
                        || Ok(()),
                    )
                }),
                Box::new(|_| panic!("unexpected copy")),
                Box::new(move |_| {
                    if force_close {
                        controller.scroll_command(ScrollCommand::Cancel);
                        Some(selected)
                    } else {
                        None
                    }
                }),
            );
            rt.scroll_command(ScrollCommand::Finish(ScrollFinishTarget::SavePng));
            tokio::time::timeout(Duration::from_secs(3), async {
                loop {
                    match inbox.recv().await {
                        Some(Event::ScrollCaptureCancelled) => break,
                        Some(
                            Event::ScrollCaptureFinished { .. } | Event::ScrollCaptureFailed(_),
                        )
                        | None => panic!("expected cancellation"),
                        _ => {}
                    }
                }
            })
            .await?;
            assert!(!dest.exists());
            assert!(rt.active_scroll_capture.lock().unwrap().is_none());
        }

        // 5. GIF 录屏进行中尝试启动滚动长截图 -> 反向互斥拒绝发 ScrollCaptureFailed
        while inbox.try_recv().is_ok() {}
        rt.settings.write().unwrap().recordings_dir =
            Some(dir.path().join("recs").to_string_lossy().into_owned());
        rt.start_gif_recording(
            orava_platform::screenshot::ScreenRect {
                x: 0,
                y: 0,
                width: 16,
                height: 16,
            },
            12,
            100,
            false,
        );
        rt.start_scroll_capture(rect);
        let mut saw_scroll_failed = false;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        while tokio::time::Instant::now() < deadline {
            if let Ok(Some(Event::ScrollCaptureFailed(_))) =
                tokio::time::timeout(Duration::from_millis(100), inbox.recv()).await
            {
                saw_scroll_failed = true;
                break;
            }
        }
        assert!(
            saw_scroll_failed,
            "scroll capture must be blocked while GIF recording is active"
        );

        rt.shutdown().await;
        assert!(rt.active_recording.lock().unwrap().is_none());
        assert!(rt.active_scroll_capture.lock().unwrap().is_none());
        Ok(())
    }

    #[tokio::test]
    async fn scroll_capture_super_long_blocks_copy_and_pin_allows_save_png() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let (bus, _) = broadcast::channel(64);
        let (events, mut inbox) = tokio::sync::mpsc::unbounded_channel();
        let (commands, _) = tokio::sync::mpsc::unbounded_channel();
        let (rt, _) = Runtime::init(
            dir.path().into(),
            events,
            bus,
            commands,
            orava_sync::DeviceIdentity::generate(),
            GroupKey::generate(),
        )
        .await?;
        let rt = Arc::new(rt);

        // 120x2000 选区连续滚动 8 步（每步 1700px）达到 120x15,600 (> 15,000px 进入 L2 超长模式)
        let w = 120u32;
        let h = 2000u32;
        let doc_h = 15_800u32;
        let row_bytes = (w as usize) * 4;
        let mut doc = vec![0u8; (doc_h as usize) * row_bytes];
        for y in 0..doc_h {
            let band = y / 18;
            let in_band = y % 18;
            for x in 0..w {
                let off = (y as usize) * row_bytes + (x as usize) * 4;
                if (4..14).contains(&in_band) && x >= 10 && x < w - 20 {
                    doc[off] = ((band * 53 + x * 3) % 210) as u8;
                    doc[off + 1] = ((band * 97 + in_band * 11) % 210) as u8;
                    doc[off + 2] = ((band * 29 + (x / 4) * 7) % 210) as u8;
                } else {
                    doc[off] = 248;
                    doc[off + 1] = 246;
                    doc[off + 2] = 242;
                }
                doc[off + 3] = 255;
            }
        }
        let crop = |sy: u32| -> Vec<u8> {
            doc[(sy as usize) * row_bytes..((sy + h) as usize) * row_bytes].to_vec()
        };
        let frames = Arc::new((0..=8u32).map(|step| crop(step * 1700)).collect::<Vec<_>>());
        let grab_idx = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let save_dest = dir.path().join("super-long.png");
        let save_dest_clone = save_dest.clone();
        let copy_called = Arc::new(AtomicBool::new(false));
        let copy_flag = Arc::clone(&copy_called);

        let rect = orava_platform::screenshot::ScreenRect {
            x: 0,
            y: 0,
            width: w,
            height: h,
        };
        rt.start_scroll_capture_with(
            rect,
            Box::new(move |mut cfg, cbs| {
                cfg.capture_interval_ms = 20;
                cfg.preview_max_width = 0;
                cfg.preview_max_height = 0;
                let f_src = Arc::clone(&frames);
                let idx = Arc::clone(&grab_idx);
                orava_platform::scroll_capture::ScrollCaptureSession::start_with_hooks(
                    cfg,
                    cbs,
                    move || {
                        let cur = idx.fetch_add(1, Ordering::AcqRel).min(f_src.len() - 1);
                        Ok(f_src[cur].clone())
                    },
                    || Ok(()),
                )
            }),
            Box::new(move |_| {
                copy_flag.store(true, Ordering::Release);
                Ok(())
            }),
            Box::new(move |_| Some(save_dest_clone)),
        );

        // 等待进入超长模式（height == 15_600, super_long == true）
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        let mut saw_super_long = false;
        let mut log = Vec::new();
        while tokio::time::Instant::now() < deadline {
            match tokio::time::timeout(Duration::from_millis(200), inbox.recv()).await {
                Ok(Some(Event::ScrollCaptureProgress {
                    height,
                    segments,
                    super_long,
                    stalled_hint,
                    ..
                })) => {
                    log.push((height, segments, super_long, stalled_hint));
                    if super_long && height >= 15_600 {
                        saw_super_long = true;
                        break;
                    }
                }
                Ok(Some(Event::ScrollCaptureFailed(msg))) => {
                    panic!("unexpected ScrollCaptureFailed: {msg}");
                }
                _ => {}
            }
        }
        assert!(
            saw_super_long,
            "session should enter L2 super-long mode, log={log:?}"
        );

        // 1. Copy 被后端硬拦截，不写剪贴板，会话保持存活
        rt.handle_action(Action::FinishScrollCapture(ScrollFinishTarget::Copy))
            .await;
        let toast_copy = tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                if let Some(Event::Toast {
                    message,
                    is_error: true,
                }) = inbox.recv().await
                {
                    break message;
                }
            }
        })
        .await?;
        assert!(toast_copy.contains("超长模式"));
        assert!(!copy_called.load(Ordering::Acquire));

        // 2. Pin 同样被后端硬拦截，不发 PinImageReady
        rt.handle_action(Action::FinishScrollCapture(ScrollFinishTarget::Pin))
            .await;
        let toast_pin = tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                match inbox.recv().await {
                    Some(Event::PinImageReady { .. }) => {
                        panic!("super-long must not emit PinImageReady")
                    }
                    Some(Event::Toast {
                        message,
                        is_error: true,
                    }) => break message,
                    _ => {}
                }
            }
        })
        .await?;
        assert!(toast_pin.contains("超长模式"));

        // 3. SavePng 正常放行并落盘有效 PNG
        rt.handle_action(Action::FinishScrollCapture(ScrollFinishTarget::SavePng))
            .await;
        let mut saw_saved = false;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        while tokio::time::Instant::now() < deadline {
            match tokio::time::timeout(Duration::from_millis(200), inbox.recv()).await {
                Ok(Some(Event::ScrollCaptureFinished {
                    target: ScrollFinishTarget::SavePng,
                    width: 120,
                    height: 15_600,
                })) => {
                    saw_saved = true;
                    break;
                }
                Ok(Some(_)) => continue,
                _ => break,
            }
        }
        assert!(saw_saved);
        assert!(std::fs::read(&save_dest)?.starts_with(b"\x89PNG"));
        assert!(!copy_called.load(Ordering::Acquire));

        rt.shutdown().await;
        Ok(())
    }

    #[tokio::test]
    async fn run_load_clip_image_reports_missing_local_gif_file_accurately() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let (bus, _) = broadcast::channel(32);
        let (events, mut inbox) = tokio::sync::mpsc::unbounded_channel();
        let (commands, _) = tokio::sync::mpsc::unbounded_channel();
        let (rt, _) = Runtime::init(
            dir.path().into(),
            events,
            bus,
            commands,
            orava_sync::DeviceIdentity::generate(),
            GroupKey::generate(),
        )
        .await?;
        let rt = Arc::new(rt);

        let missing_gif = dir.path().join("from-another-device-missing.gif");
        assert!(!missing_gif.exists());
        let uri = url::Url::from_file_path(&missing_gif)
            .map_err(|()| anyhow::anyhow!("file url"))?
            .to_string();
        rt.handle_action(Action::Capture(RawClip {
            formats: vec![Format::new("text/uri-list", uri.into_bytes())],
            source_app: Some("explorer.exe".to_owned()),
            is_sensitive: false,
            captured_at_ms: cards::now(),
        }))
        .await;
        let clip_id = rt
            .store
            .page(PageQuery {
                limit: 1,
                ..Default::default()
            })
            .await?
            .items[0]
            .id;

        while inbox.try_recv().is_ok() {}
        rt.run_load_clip_image(clip_id, 7).await;

        let mut toast_msg = None;
        while let Ok(ev) = inbox.try_recv() {
            if let Event::Toast {
                message,
                is_error: true,
            } = ev
            {
                toast_msg = Some(message);
            }
        }
        assert_eq!(
            toast_msg.as_deref(),
            Some("原图片文件不存在（可能已删除或来自其他设备）")
        );

        rt.shutdown().await;
        Ok(())
    }
}
