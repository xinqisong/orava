//! 离线加密信箱宿主运行时：
//! - 托管 `MailboxEngine` 生命周期、系统钥匙串凭据加载、后台轮询、3 秒防抖推送与定期云端过期清理；
//! - 桥接按需补拉大图回退（P2P 不可达时由信箱补拉）；
//! - 桥接 `orava-cfg/1` 加密配置信封的推送、重连补推与 LWW 接收落盘（带路线 A 4 条硬保护）。

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

use orava_core::{ClipId, DeviceId, Hlc, HlcClock};
use orava_mailbox::{
    MailboxConfig, MailboxConfigEnvelope, MailboxConfigPayload, MailboxCredentials, MailboxCrypto,
    MailboxEngine, MailboxRunState, MailboxSyncSummary, S3ObjectStore,
};
use orava_store::{Store, SyncMode};
use serde::{Deserialize, Serialize};
use specta::Type;
use tauri::{AppHandle, Emitter, Manager};
use tokio::sync::{Notify, mpsc};

use crate::error::IpcError;
use crate::hotkey;
use crate::secrets;
use crate::state::{
    ALLOWED_MAILBOX_POLL_INTERVAL_SECS, AppSettings, AppState, ClipBlobArrivedEvent,
    ClipsChangedEvent, DEFAULT_MAILBOX_POLL_INTERVAL_SECS, SETTINGS_KEY, current_unix_ms,
};
use crate::sync_runtime::SyncRuntime;

/// SQLite `settings` 表中记录当前 `mailbox_config_hlc` 对应发送方设备 ID 的键名（用于同 HLC 字节序 LWW 裁决）。
pub const SETTING_MAILBOX_CONFIG_SENDER: &str = "mailbox_config_sender_v1";

const PUSH_DEBOUNCE_WINDOW: Duration = Duration::from_secs(3);
const PUSH_DEBOUNCE_MAX_WAIT: Duration = Duration::from_secs(10);
const STARTUP_SYNC_DELAY: Duration = Duration::from_secs(2);
const PRUNE_INTERVAL_MS: u64 = 6 * 60 * 60 * 1_000;

/// 面向前端观测的信箱运行状态（对应规格 §7.3）。
#[derive(Debug, Clone, Copy, Eq, PartialEq, Serialize, Deserialize, Type)]
#[serde(rename_all = "snake_case")]
pub enum MailboxStateDto {
    Disabled,
    Idle,
    Syncing,
    Backoff,
    CircuitBroken,
}

/// 信箱状态快照 DTO（对应规格 §7.3）。
#[derive(Debug, Clone, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct MailboxStatusDto {
    pub enabled: bool,
    pub configured: bool,
    pub state: MailboxStateDto,
    pub pending_ops_count: u32,
    pub last_sync_ms: Option<f64>,
    pub last_push_ms: Option<f64>,
    pub last_pull_ms: Option<f64>,
    pub last_error_code: Option<String>,
    pub next_retry_ms: Option<f64>,
    pub circuit_broken: bool,
}

/// 单次手动同步摘要 DTO（对应规格 §7.3）。
#[derive(Debug, Clone, Default, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct MailboxSyncSummaryDto {
    pub pushed_ops: u32,
    pub pulled_ops: u32,
    pub uploaded_blobs: u32,
    pub downloaded_blobs: u32,
    pub deferred_blobs: u32,
    pub pruned_batches: u32,
}

impl From<MailboxSyncSummary> for MailboxSyncSummaryDto {
    fn from(value: MailboxSyncSummary) -> Self {
        Self {
            pushed_ops: u32::try_from(value.pushed_ops).unwrap_or(u32::MAX),
            pulled_ops: u32::try_from(value.pulled_ops).unwrap_or(u32::MAX),
            uploaded_blobs: u32::try_from(value.uploaded_blobs).unwrap_or(u32::MAX),
            downloaded_blobs: u32::try_from(value.downloaded_blobs).unwrap_or(u32::MAX),
            deferred_blobs: u32::try_from(value.deferred_blobs).unwrap_or(u32::MAX),
            pruned_batches: u32::try_from(value.pruned_batches).unwrap_or(u32::MAX),
        }
    }
}

/// `orava-cfg/1` LWW 冲突裁决纯函数（规格 §6）：
/// - 本地尚未记录配置 HLC 时直接接受；
/// - `incoming_hlc > local_hlc` 时接受；
/// - 同 HLC 时严格按 `sender` 字节序较大者胜出（相等不覆盖）。
pub fn should_accept_config_lww(
    local_hlc: Option<Hlc>,
    local_sender: Option<DeviceId>,
    incoming_hlc: Hlc,
    incoming_sender: DeviceId,
) -> bool {
    match local_hlc {
        None => true,
        Some(local) if incoming_hlc > local => true,
        Some(local) if incoming_hlc == local => {
            local_sender.is_none_or(|ls| incoming_sender.as_bytes() > ls.as_bytes())
        }
        Some(_) => false,
    }
}

/// 应用层离线加密信箱共享运行时。
#[derive(Clone)]
pub struct MailboxRuntime {
    inner: Arc<MailboxRuntimeInner>,
}

struct MailboxRuntimeInner {
    app: AppHandle,
    store: Store,
    clock: Arc<Mutex<HlcClock>>,
    settings: Arc<RwLock<AppSettings>>,
    sync: SyncRuntime,
    is_dev: bool,
    engine: RwLock<Option<MailboxEngine>>,
    init_error_code: RwLock<Option<String>>,
    credentials_checked: AtomicBool,
    has_credentials: AtomicBool,
    push_debounce_tx: mpsc::UnboundedSender<()>,
    config_notify: Arc<Notify>,
    last_prune_ms: AtomicU64,
    cfg_apply_lock: tokio::sync::Mutex<()>,
}

impl MailboxRuntime {
    /// 启动离线加密信箱后台运行时：初始化引擎、3 秒防抖推送任务与周期轮询/清理任务。
    pub fn start(
        app: AppHandle,
        store: Store,
        clock: Arc<Mutex<HlcClock>>,
        settings: Arc<RwLock<AppSettings>>,
        sync: SyncRuntime,
        is_dev: bool,
    ) -> Self {
        let (push_debounce_tx, push_debounce_rx) = mpsc::unbounded_channel();
        let runtime = Self {
            inner: Arc::new(MailboxRuntimeInner {
                app,
                store,
                clock,
                settings,
                sync,
                is_dev,
                engine: RwLock::new(None),
                init_error_code: RwLock::new(None),
                credentials_checked: AtomicBool::new(false),
                has_credentials: AtomicBool::new(false),
                push_debounce_tx,
                config_notify: Arc::new(Notify::new()),
                last_prune_ms: AtomicU64::new(0),
                cfg_apply_lock: tokio::sync::Mutex::new(()),
            }),
        };

        runtime.spawn_debounce_push_loop(push_debounce_rx);
        runtime.spawn_poll_loop();
        runtime
    }

    pub fn is_dev(&self) -> bool {
        self.inner.is_dev
    }

    pub fn local_id(&self) -> DeviceId {
        self.inner.sync.engine.local_id()
    }

    pub fn current_engine(&self) -> Option<MailboxEngine> {
        self.inner
            .engine
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    pub fn is_circuit_broken(&self) -> bool {
        self.current_engine()
            .is_some_and(|engine| engine.backoff_snapshot().circuit_broken)
    }

    pub fn set_credentials_known(&self, present: bool) {
        self.inner.has_credentials.store(present, Ordering::Release);
        self.inner
            .credentials_checked
            .store(true, Ordering::Release);
    }

    /// 通知信箱本机有新剪贴板写入或元数据变更，触发 3 秒防抖 `push_pending`。
    pub fn notify_local_change(&self) {
        let enabled = self
            .inner
            .settings
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .mailbox_enabled;
        if enabled {
            let _ = self.inner.push_debounce_tx.send(());
        }
    }

    /// 唤醒后台轮询循环立即尝试一次同步（例如启用信箱或收到新配置后）。
    pub fn trigger_sync_soon(&self) {
        self.inner.config_notify.notify_one();
    }

    /// 按当前 `AppSettings`、`GroupKey` 与系统钥匙串凭据重建 `MailboxEngine`。
    pub async fn rebuild_engine(&self) {
        let settings = self
            .inner
            .settings
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();

        if !settings.mailbox_enabled {
            *self
                .inner
                .engine
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
            *self
                .inner
                .init_error_code
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
            self.inner.config_notify.notify_one();
            self.emit_status_changed();
            return;
        }

        let is_dev = self.inner.is_dev;
        let creds_res =
            tokio::task::spawn_blocking(move || secrets::load_mailbox_credentials(is_dev))
                .await
                .unwrap_or_else(|_| Err("keyring task failed".to_owned()));

        let creds = match creds_res {
            Ok(Some(c)) => {
                self.set_credentials_known(true);
                c
            }
            Ok(None) => {
                self.set_credentials_known(false);
                self.set_init_error("mailbox_auth_failed");
                return;
            }
            Err(_) => {
                self.set_init_error("mailbox_storage_error");
                return;
            }
        };

        let Some(config) = settings.to_mailbox_config() else {
            self.set_init_error("mailbox_invalid_config");
            return;
        };

        let group_key = self.inner.sync.current_group_key();
        let object_store = match S3ObjectStore::new(&config, creds) {
            Ok(store) => Arc::new(store),
            Err(err) => {
                self.set_init_error(err.error_code());
                return;
            }
        };

        match MailboxEngine::new(
            self.local_id(),
            self.inner.store.clone(),
            Arc::clone(&self.inner.clock),
            config,
            &group_key,
            object_store,
        ) {
            Ok(engine) => {
                *self
                    .inner
                    .engine
                    .write()
                    .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(engine);
                *self
                    .inner
                    .init_error_code
                    .write()
                    .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
                self.inner.config_notify.notify_one();
                self.emit_status_changed();
            }
            Err(err) => {
                self.set_init_error(err.error_code());
            }
        }
    }

    fn set_init_error(&self, code: &str) {
        *self
            .inner
            .engine
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
        *self
            .inner
            .init_error_code
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(code.to_owned());
        self.emit_status_changed();
    }

    /// 构造一次性临时 `MailboxEngine` 执行连接探针测试（绝不修改当前运行态或落盘配置）。
    pub async fn test_connection_ephemeral(
        &self,
        config: MailboxConfig,
        creds: MailboxCredentials,
    ) -> Result<u64, orava_mailbox::MailboxError> {
        config.validate()?;
        creds.validate()?;
        let object_store = Arc::new(S3ObjectStore::new(&config, creds)?);
        let group_key = self.inner.sync.current_group_key();
        let engine = MailboxEngine::new(
            self.local_id(),
            self.inner.store.clone(),
            Arc::clone(&self.inner.clock),
            config,
            &group_key,
            object_store,
        )?;
        engine.test_connection().await
    }

    /// 检查系统钥匙串是否已保存离线信箱凭据（首次按需探测并缓存，避免高频阻塞）。
    pub async fn has_stored_credentials(&self) -> bool {
        if self.inner.credentials_checked.load(Ordering::Acquire) {
            return self.inner.has_credentials.load(Ordering::Acquire);
        }
        let is_dev = self.inner.is_dev;
        let present = tokio::task::spawn_blocking(move || {
            matches!(secrets::load_mailbox_credentials(is_dev), Ok(Some(_)))
        })
        .await
        .unwrap_or(false);
        self.set_credentials_known(present);
        present
    }

    /// 返回当前信箱实时状态机视图（对应规格 §7.3）。
    pub async fn status(&self) -> MailboxStatusDto {
        let settings = self
            .inner
            .settings
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        let has_creds = self.has_stored_credentials().await;
        let configured = has_creds && settings.to_mailbox_config().is_some();

        if !settings.mailbox_enabled {
            return MailboxStatusDto {
                enabled: false,
                configured,
                state: MailboxStateDto::Disabled,
                pending_ops_count: 0,
                last_sync_ms: None,
                last_push_ms: None,
                last_pull_ms: None,
                last_error_code: None,
                next_retry_ms: None,
                circuit_broken: false,
            };
        }

        if let Some(engine) = self.current_engine() {
            let now_ms = current_unix_ms();
            match engine.status(now_ms).await {
                Ok(st) => {
                    let state = match st.state {
                        MailboxRunState::Idle => MailboxStateDto::Idle,
                        MailboxRunState::Syncing => MailboxStateDto::Syncing,
                        MailboxRunState::Backoff => MailboxStateDto::Backoff,
                        MailboxRunState::CircuitBroken => MailboxStateDto::CircuitBroken,
                    };
                    return MailboxStatusDto {
                        enabled: true,
                        configured: true,
                        state,
                        pending_ops_count: u32::try_from(st.pending_ops_count).unwrap_or(u32::MAX),
                        last_sync_ms: st.last_sync_ms.map(|v| v as f64),
                        last_push_ms: st.last_push_ms.map(|v| v as f64),
                        last_pull_ms: st.last_pull_ms.map(|v| v as f64),
                        last_error_code: st.last_error_code,
                        next_retry_ms: st.next_retry_ms.map(|v| v as f64),
                        circuit_broken: st.circuit_broken,
                    };
                }
                Err(err) => {
                    return MailboxStatusDto {
                        enabled: true,
                        configured,
                        state: MailboxStateDto::Idle,
                        pending_ops_count: 0,
                        last_sync_ms: None,
                        last_push_ms: None,
                        last_pull_ms: None,
                        last_error_code: Some(err.error_code().to_owned()),
                        next_retry_ms: None,
                        circuit_broken: false,
                    };
                }
            }
        }

        let init_err = self
            .inner
            .init_error_code
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        MailboxStatusDto {
            enabled: true,
            configured,
            state: MailboxStateDto::CircuitBroken,
            pending_ops_count: 0,
            last_sync_ms: None,
            last_push_ms: None,
            last_pull_ms: None,
            last_error_code: init_err.or_else(|| Some("mailbox_invalid_config".to_owned())),
            next_retry_ms: None,
            circuit_broken: true,
        }
    }

    /// 手动「立即同步」：若处于熔断态先返回对应错误码提示修复配置，否则重置退避并立即单飞同步。
    pub async fn sync_now(&self) -> Result<MailboxSyncSummaryDto, IpcError> {
        let Some(engine) = self.current_engine() else {
            let enabled = self
                .inner
                .settings
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .mailbox_enabled;
            if !enabled {
                return Err(IpcError::Platform("mailbox_disabled".to_owned()));
            }
            let code = self
                .inner
                .init_error_code
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clone()
                .unwrap_or_else(|| "mailbox_invalid_config".to_owned());
            return Err(IpcError::Platform(code));
        };

        let backoff = engine.backoff_snapshot();
        if backoff.circuit_broken {
            let code = backoff
                .last_error_code
                .unwrap_or("mailbox_auth_failed")
                .to_owned();
            return Err(IpcError::Platform(code));
        }

        let now_ms = current_unix_ms();
        self.emit_status_changed();
        match engine.sync_now(now_ms).await {
            Ok(summary) => {
                self.notify_pulled_updates(&summary);
                self.emit_status_changed();
                Ok(summary.into())
            }
            Err(err) => {
                tracing::warn!(error_code = err.error_code(), "manual mailbox sync failed");
                self.emit_status_changed();
                Err(IpcError::Platform(err.error_code().to_owned()))
            }
        }
    }

    /// 按需从云端信箱补拉某条记录缺失的 Blob（P2P 不可达或失败时由宿主回退调用）。
    pub async fn fetch_clip_missing_blobs(&self, clip_id: ClipId) -> bool {
        let Some(engine) = self.current_engine() else {
            return false;
        };
        if engine.backoff_snapshot().circuit_broken {
            return false;
        }
        let Ok(missing) = self.inner.store.missing_blobs_for_clip(clip_id).await else {
            return false;
        };
        if missing.is_empty() {
            return true;
        }
        let mut any_downloaded = false;
        for hash in missing {
            match engine.fetch_blob_by_hash(hash).await {
                Ok(true) => {
                    any_downloaded = true;
                }
                Ok(false) => {}
                Err(err) => {
                    tracing::warn!(
                        blob_hash = %hash,
                        error_code = err.error_code(),
                        "mailbox on-demand blob fallback failed"
                    );
                }
            }
        }
        let remaining = self
            .inner
            .store
            .missing_blobs_for_clip(clip_id)
            .await
            .map(|m| !m.is_empty())
            .unwrap_or(true);
        if any_downloaded {
            if let Some(state) = self.inner.app.try_state::<AppState>() {
                state.image_previews.clear_thumbnails();
            }
            let _ = self.inner.app.emit(
                "clip_blob_arrived",
                ClipBlobArrivedEvent {
                    clip_ids: vec![clip_id.to_string()],
                },
            );
        }
        !remaining
    }

    /// 将当前已测通的信箱配置封装为 `orava-cfg/1` 加密信封，推送给所有已信任设备。
    pub fn broadcast_config_to_trusted_peers(&self) {
        let runtime = self.clone();
        tauri::async_runtime::spawn(async move {
            let Some(encoded) = runtime.build_outbound_config_envelope().await else {
                return;
            };
            let Some(transport) = runtime.inner.sync.current_transport() else {
                return;
            };
            let Ok(devices) = runtime.inner.store.list_devices().await else {
                return;
            };
            let local_id = runtime.local_id();
            for dev in devices {
                if dev.device_id == local_id || !dev.trusted || dev.sync_mode == SyncMode::Off {
                    continue;
                }
                let _ = transport
                    .send_config_envelope(dev.device_id, &encoded)
                    .await;
            }
        });
    }

    /// 当某台可信设备重新建立 P2P `Live` 连接时，若本机开启了配置同步且已有测通配置，补推最新信封。
    pub fn push_config_to_peer_if_enabled(&self, peer: DeviceId) {
        let runtime = self.clone();
        tauri::async_runtime::spawn(async move {
            if peer == runtime.local_id() {
                return;
            }
            let Some(encoded) = runtime.build_outbound_config_envelope().await else {
                return;
            };
            let Some(transport) = runtime.inner.sync.current_transport() else {
                return;
            };
            let _ = transport.send_config_envelope(peer, &encoded).await;
        });
    }

    async fn build_outbound_config_envelope(&self) -> Option<Vec<u8>> {
        let settings = self
            .inner
            .settings
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        if !settings.mailbox_sync_config || !settings.mailbox_ever_synced_config {
            return None;
        }
        let raw_hlc = settings.mailbox_config_hlc?;
        let config_hlc = Hlc::from_i64(raw_hlc).ok()?;
        let config = settings.to_mailbox_config()?;
        config.validate().ok()?;

        let is_dev = self.inner.is_dev;
        let creds = tokio::task::spawn_blocking(move || secrets::load_mailbox_credentials(is_dev))
            .await
            .ok()?
            .ok()??;
        creds.validate().ok()?;

        let sender = self
            .inner
            .store
            .get_setting(SETTING_MAILBOX_CONFIG_SENDER)
            .await
            .ok()
            .flatten()
            .and_then(|hex| DeviceId::from_hex(&hex))
            .unwrap_or_else(|| self.local_id());

        let group_key = self.inner.sync.current_group_key();
        let crypto = MailboxCrypto::from_group_key(&group_key).ok()?;
        let payload = MailboxConfigPayload {
            enabled: settings.mailbox_enabled,
            config,
            credentials: creds,
            config_hlc,
            sender,
        };
        let envelope = crypto.seal_config_envelope(&payload).ok()?;
        envelope.encode().ok()
    }

    /// 处理入站 `orava-cfg/1` 加密配置信封：遵守保护 3、验证可信设备与组密钥、执行 LWW 裁决并原子落盘。
    pub async fn handle_inbound_config_envelope(&self, peer_id: DeviceId, raw_bytes: Vec<u8>) {
        let _guard = self.inner.cfg_apply_lock.lock().await;

        if peer_id == self.local_id() {
            return;
        }

        // 保护 3（单机退出开关）：关闭配置同步时绝不接受远端覆盖
        let sync_config_enabled = self
            .inner
            .settings
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .mailbox_sync_config;
        if !sync_config_enabled {
            tracing::debug!(
                peer = %peer_id,
                "ignoring inbound orava-cfg/1 because mailbox_sync_config is disabled"
            );
            return;
        }

        // 二次校验发送方必须为当前可信设备
        let is_trusted = self
            .inner
            .store
            .get_device(peer_id)
            .await
            .ok()
            .flatten()
            .is_some_and(|dev| dev.trusted);
        if !is_trusted {
            tracing::debug!(peer = %peer_id, "ignoring orava-cfg/1 from untrusted peer");
            return;
        }

        let envelope = match MailboxConfigEnvelope::decode(&raw_bytes) {
            Ok(env) => env,
            Err(_) => {
                tracing::warn!(peer = %peer_id, "failed to decode inbound orava-cfg/1 envelope");
                return;
            }
        };

        let group_key = self.inner.sync.current_group_key();
        let crypto = match MailboxCrypto::from_group_key(&group_key) {
            Ok(c) => c,
            Err(_) => return,
        };

        // 解密 + 复验公网 HTTPS 与凭据格式
        let payload = match crypto.open_config_envelope(&envelope) {
            Ok(p) => p,
            Err(err) => {
                tracing::warn!(
                    peer = %peer_id,
                    error_code = err.error_code(),
                    "rejected invalid or tampered orava-cfg/1 envelope"
                );
                return;
            }
        };

        let local_sender = self
            .inner
            .store
            .get_setting(SETTING_MAILBOX_CONFIG_SENDER)
            .await
            .ok()
            .flatten()
            .and_then(|hex| DeviceId::from_hex(&hex));

        // 序列化写入设置，避免与设置页并发覆盖
        let writer_state = self.inner.app.try_state::<hotkey::Runtime>();
        let _settings_writer = match &writer_state {
            Some(rt) => Some(rt.writer.lock().await),
            None => None,
        };

        let prev = self
            .inner
            .settings
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        if !prev.mailbox_sync_config {
            return;
        }
        let local_hlc = prev
            .mailbox_config_hlc
            .and_then(|raw| Hlc::from_i64(raw).ok());
        if !should_accept_config_lww(local_hlc, local_sender, payload.config_hlc, payload.sender) {
            tracing::debug!(
                peer = %peer_id,
                "ignoring stale or equal orava-cfg/1 mailbox configuration"
            );
            return;
        }

        // 先推进本地时钟（忽略过度超前错误）
        {
            let mut clock = self
                .inner
                .clock
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let _ = clock.observe(payload.config_hlc, current_unix_ms());
        }

        // 先原子写入系统钥匙串，失败则中止，绝不让 settings.json 与钥匙串撕裂
        let is_dev = self.inner.is_dev;
        let creds_to_save = payload.credentials.clone();
        let save_creds_res = tokio::task::spawn_blocking(move || {
            secrets::save_mailbox_credentials(is_dev, &creds_to_save)
        })
        .await
        .unwrap_or_else(|_| Err("keyring task failed".to_owned()));
        if save_creds_res.is_err() {
            tracing::warn!("failed to save synced mailbox credentials into OS keyring");
            return;
        }
        self.set_credentials_known(true);

        let normalized_prefix = payload
            .config
            .normalized_prefix()
            .unwrap_or_else(|_| payload.config.prefix.clone());
        let effective_region = payload
            .config
            .effective_region()
            .unwrap_or_else(|_| payload.config.region.clone());

        let next = AppSettings {
            mailbox_enabled: payload.enabled,
            mailbox_provider: payload.config.provider.into(),
            mailbox_account_id: payload.config.account_id.clone(),
            mailbox_endpoint: payload.config.endpoint.clone(),
            mailbox_region: effective_region,
            mailbox_bucket: Some(payload.config.bucket.clone()),
            mailbox_prefix: normalized_prefix,
            mailbox_path_style: payload.config.path_style,
            mailbox_retention_days: payload.config.retention_days,
            mailbox_config_hlc: Some(payload.config_hlc.to_i64()),
            mailbox_ever_synced_config: true,
            ..prev
        };

        let Ok(json) = serde_json::to_string(&next) else {
            return;
        };
        if self
            .inner
            .store
            .set_setting(SETTINGS_KEY, &json)
            .await
            .is_err()
        {
            tracing::warn!("failed to persist synced mailbox settings");
            return;
        }
        if self
            .inner
            .store
            .set_setting(SETTING_MAILBOX_CONFIG_SENDER, &payload.sender.to_hex())
            .await
            .is_err()
        {
            tracing::warn!("failed to persist mailbox config sender");
        }

        {
            let mut guard = self
                .inner
                .settings
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            *guard = next.clone();
        }
        drop(_settings_writer);

        self.rebuild_engine().await;
        let _ = self.inner.app.emit("settings_changed", &next);
        self.emit_status_changed();
        tracing::info!(
            peer = %peer_id,
            enabled = next.mailbox_enabled,
            "applied synced mailbox configuration via orava-cfg/1"
        );
    }

    fn spawn_debounce_push_loop(&self, mut rx: mpsc::UnboundedReceiver<()>) {
        let runtime = self.clone();
        tauri::async_runtime::spawn(async move {
            while rx.recv().await.is_some() {
                let first_at = tokio::time::Instant::now();
                let mut deadline = first_at + PUSH_DEBOUNCE_WINDOW;
                let max_deadline = first_at + PUSH_DEBOUNCE_MAX_WAIT;

                loop {
                    tokio::select! {
                        maybe = rx.recv() => {
                            if maybe.is_none() {
                                return;
                            }
                            let next = tokio::time::Instant::now() + PUSH_DEBOUNCE_WINDOW;
                            deadline = next.min(max_deadline);
                        }
                        _ = tokio::time::sleep_until(deadline) => break,
                    }
                }

                let Some(engine) = runtime.current_engine() else {
                    continue;
                };
                let now_ms = current_unix_ms();
                if !engine.backoff_snapshot().should_auto_run(now_ms) {
                    continue;
                }
                match engine.push_pending(now_ms).await {
                    Ok(summary) => {
                        if summary.pushed_ops > 0 || summary.uploaded_blobs > 0 {
                            tracing::debug!(
                                pushed_ops = summary.pushed_ops,
                                uploaded_blobs = summary.uploaded_blobs,
                                deferred_blobs = summary.deferred_blobs,
                                "debounced mailbox push completed"
                            );
                        }
                    }
                    Err(err) => {
                        tracing::warn!(
                            error_code = err.error_code(),
                            "debounced mailbox push failed"
                        );
                    }
                }
                runtime.emit_status_changed();
            }
        });
    }

    fn spawn_poll_loop(&self) {
        let runtime = self.clone();
        tauri::async_runtime::spawn(async move {
            // 延迟 2 秒完成首次引擎构建与同步，避免争抢主面板首帧启动预算
            tokio::time::sleep(STARTUP_SYNC_DELAY).await;
            runtime.rebuild_engine().await;
            runtime.run_auto_cycle().await;

            loop {
                let poll_secs = {
                    let s = runtime
                        .inner
                        .settings
                        .read()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .mailbox_poll_interval_secs;
                    if ALLOWED_MAILBOX_POLL_INTERVAL_SECS.contains(&s) {
                        s
                    } else {
                        DEFAULT_MAILBOX_POLL_INTERVAL_SECS
                    }
                };
                tokio::select! {
                    _ = tokio::time::sleep(Duration::from_secs(u64::from(poll_secs))) => {
                        runtime.run_auto_cycle().await;
                    }
                    _ = runtime.inner.config_notify.notified() => {
                        runtime.run_auto_cycle().await;
                    }
                }
            }
        });
    }

    async fn run_auto_cycle(&self) {
        let Some(engine) = self.current_engine() else {
            return;
        };
        let now_ms = current_unix_ms();
        if !engine.backoff_snapshot().should_auto_run(now_ms) {
            return;
        }
        self.emit_status_changed();
        match engine.sync_auto(now_ms).await {
            Ok(Some(summary)) => {
                self.notify_pulled_updates(&summary);
                let last_prune = self.inner.last_prune_ms.load(Ordering::Acquire);
                if last_prune == 0 || now_ms.saturating_sub(last_prune) >= PRUNE_INTERVAL_MS {
                    match engine.prune_expired(now_ms).await {
                        Ok(pruned) => {
                            self.inner.last_prune_ms.store(now_ms, Ordering::Release);
                            if pruned > 0 {
                                tracing::info!(
                                    pruned_batches = pruned,
                                    "pruned expired mailbox batches"
                                );
                            }
                        }
                        Err(err) => {
                            tracing::warn!(
                                error_code = err.error_code(),
                                "mailbox periodic prune failed"
                            );
                        }
                    }
                }
                self.emit_status_changed();
            }
            Ok(None) => {}
            Err(err) => {
                tracing::warn!(
                    error_code = err.error_code(),
                    "mailbox background auto sync failed"
                );
                self.emit_status_changed();
            }
        }
    }

    fn notify_pulled_updates(&self, summary: &MailboxSyncSummary) {
        if summary.downloaded_blobs > 0
            && let Some(state) = self.inner.app.try_state::<AppState>()
        {
            state.image_previews.clear_thumbnails();
        }
        if summary.pulled_ops > 0 || summary.downloaded_blobs > 0 {
            let _ = self.inner.app.emit(
                "clips_changed",
                ClipsChangedEvent {
                    id: String::new(),
                    deduped: false,
                },
            );
        }
    }

    pub fn emit_status_changed(&self) {
        let _ = self.inner.app.emit("mailbox_status_changed", ());
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn lww_accepts_strictly_newer_hlc_or_higher_sender_tiebreak() {
        let a = DeviceId::from_bytes([1u8; 32]);
        let b = DeviceId::from_bytes([2u8; 32]);
        let h1 = Hlc::new(1_000, 0).unwrap();
        let h2 = Hlc::new(2_000, 0).unwrap();

        // 本地为空时直接接受
        assert!(should_accept_config_lww(None, None, h1, a));
        // 更高 HLC 胜出
        assert!(should_accept_config_lww(Some(h1), Some(b), h2, a));
        // 更低 HLC 被拒绝
        assert!(!should_accept_config_lww(Some(h2), Some(a), h1, b));
        // 同 HLC 按 sender 字节序裁决：b > a 胜出，a < b 与 a == a 拒绝
        assert!(should_accept_config_lww(Some(h1), Some(a), h1, b));
        assert!(!should_accept_config_lww(Some(h1), Some(b), h1, a));
        assert!(!should_accept_config_lww(Some(h1), Some(a), h1, a));
    }
}
