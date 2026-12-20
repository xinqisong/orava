//! 离线加密信箱宿主运行时：
//! - 托管 `MailboxEngine` 生命周期、系统钥匙串凭据加载、后台轮询、3 秒防抖推送与定期云端过期清理；
//! - 桥接按需补拉大图回退（P2P 不可达时由信箱补拉）；
//! - 桥接 `orava-cfg/1` 加密配置信封的推送、重连补推与 LWW 接收落盘（带路线 A 4 条硬保护）。

mod config;
mod peers;
pub(crate) use config::{CredentialChange, next_hlc};

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

use orava_core::{ClipId, DeviceId, Hlc, HlcClock};
use orava_mailbox::{
    MailboxConfig, MailboxConfigEnvelope, MailboxConfigPayload, MailboxCredentials, MailboxCrypto,
    MailboxEngine, MailboxError, MailboxRunState, MailboxSyncSummary, S3ObjectStore,
};
use orava_store::{Store, SyncMode};
use serde::{Deserialize, Serialize};
use specta::Type;
use tauri::{AppHandle, Emitter, Manager};
use tokio::sync::{Notify, mpsc, watch};

use crate::error::IpcError;
use crate::hotkey;
use crate::lifecycle::{Lifecycle, ShutdownToken};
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
    engine: watch::Sender<Option<MailboxEngine>>,
    stopping: AtomicBool,
    init_error_code: RwLock<Option<String>>,
    credentials_checked: AtomicBool,
    has_credentials: AtomicBool,
    push_debounce_tx: mpsc::UnboundedSender<()>,
    config_notify: Notify,
    retry_changed: Notify,
    cfg_apply_lock: tokio::sync::Mutex<()>,
}

fn poll_delay(backoff: &orava_mailbox::BackoffState, now: u64, poll: u32) -> Option<Duration> {
    if backoff.circuit_broken {
        return None;
    }
    let poll = if ALLOWED_MAILBOX_POLL_INTERVAL_SECS.contains(&poll) {
        poll
    } else {
        DEFAULT_MAILBOX_POLL_INTERVAL_SECS
    };
    Some(match backoff.next_retry_ms {
        Some(at) => Duration::from_millis(at.saturating_sub(now)),
        None => Duration::from_secs(u64::from(poll)),
    })
}

fn reset_backoff_on_network_restore(engine: &MailboxEngine) -> bool {
    if engine.backoff_snapshot().circuit_broken {
        return false;
    }
    engine.reset_backoff();
    true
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
        lifecycle: &Lifecycle,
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
                engine: watch::channel(None).0,
                stopping: AtomicBool::new(false),
                init_error_code: RwLock::new(None),
                credentials_checked: AtomicBool::new(false),
                has_credentials: AtomicBool::new(false),
                push_debounce_tx,
                config_notify: Notify::new(),
                retry_changed: Notify::new(),
                cfg_apply_lock: tokio::sync::Mutex::new(()),
            }),
        };

        let retire_runtime = runtime.clone();
        lifecycle.register_stop_hook("mailbox_engine", move || {
            retire_runtime.inner.stopping.store(true, Ordering::Release);
            retire_runtime.retire_engine();
        });
        let debounce_handle = runtime.spawn_debounce_push_loop(push_debounce_rx, lifecycle.token());
        lifecycle.register_tauri_task("mailbox_debounce", debounce_handle);
        let poll_handle = runtime.spawn_poll_loop(lifecycle.token());
        lifecycle.register_tauri_task("mailbox_poll", poll_handle);
        runtime
    }

    pub fn network_restored(&self) {
        if let Some(engine) = self.current_engine()
            && reset_backoff_on_network_restore(&engine)
        {
            self.trigger_sync_soon();
        }
    }

    pub fn is_dev(&self) -> bool {
        self.inner.is_dev
    }

    pub fn local_id(&self) -> DeviceId {
        self.inner.sync.engine.local_id()
    }

    pub(crate) fn subscribe_engine(&self) -> watch::Receiver<Option<MailboxEngine>> {
        self.inner.engine.subscribe()
    }

    pub(crate) fn current_engine(&self) -> Option<MailboxEngine> {
        self.inner.engine.borrow().clone()
    }

    pub(crate) fn retire_engine(&self) {
        self.inner.engine.send_replace(None);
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
        if enabled
            && !self.inner.stopping.load(Ordering::Acquire)
            && self.inner.push_debounce_tx.send(()).is_err()
        {
            tracing::warn!("mailbox debounce task stopped");
        }
    }

    /// 唤醒后台轮询循环立即尝试一次同步（例如启用信箱或收到新配置后）。
    pub fn trigger_sync_soon(&self) {
        self.inner.config_notify.notify_one();
    }

    /// 按当前 `AppSettings`、`GroupKey` 与系统钥匙串凭据重建 `MailboxEngine`。
    pub(crate) async fn rebuild_engine(&self) {
        self.retire_engine();
        let settings = self.settings_snapshot();
        if !settings.mailbox_enabled {
            *self
                .inner
                .init_error_code
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
            self.trigger_sync_soon();
            self.emit_status_changed();
            return;
        }
        let creds = match self.load_committed_credentials().await {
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
        let Some(config) = self.settings_snapshot().to_mailbox_config() else {
            self.set_init_error("mailbox_invalid_config");
            return;
        };
        match self.make_engine(config, creds) {
            Ok(engine) => {
                // 引擎构造期间通用设置可能更新。与通用写入按同一顺序读取设置、发布引擎。
                {
                    let settings = self
                        .inner
                        .settings
                        .read()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    engine.set_auto_fetch_blob_max_bytes(
                        u64::from(settings.auto_fetch_image_max_mb) * 1024 * 1024,
                    );
                    self.inner.engine.send_modify(|slot| {
                        if !self.inner.stopping.load(Ordering::Acquire) {
                            *slot = Some(engine);
                        }
                    });
                }
                *self
                    .inner
                    .init_error_code
                    .write()
                    .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
                self.trigger_sync_soon();
                self.emit_status_changed();
            }
            Err(err) => self.set_init_error(err.error_code()),
        }
    }

    fn set_init_error(&self, code: &str) {
        tracing::warn!(error_code = code, "mailbox engine unavailable");
        self.retire_engine();
        *self
            .inner
            .init_error_code
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(code.to_owned());
        self.emit_status_changed();
    }

    fn make_engine(
        &self,
        config: MailboxConfig,
        creds: MailboxCredentials,
    ) -> Result<MailboxEngine, MailboxError> {
        let object_store = Arc::new(S3ObjectStore::new(&config, creds)?);
        MailboxEngine::new(
            self.local_id(),
            self.inner.store.clone(),
            Arc::clone(&self.inner.clock),
            config,
            &self.inner.sync.current_group_key(),
            object_store,
        )
    }

    /// 构造一次性临时 `MailboxEngine` 执行连接探针测试（绝不修改当前运行态或落盘配置）。
    pub async fn test_connection_ephemeral(
        &self,
        config: MailboxConfig,
        creds: MailboxCredentials,
    ) -> Result<u64, orava_mailbox::MailboxError> {
        self.make_engine(config, creds)?.test_connection().await
    }

    async fn has_stored_credentials(&self) -> bool {
        if self.inner.credentials_checked.load(Ordering::Acquire) {
            return self.inner.has_credentials.load(Ordering::Acquire);
        }
        let _guard = self.lock_config().await;
        match self.load_committed_credentials().await {
            Ok(creds) => {
                self.set_credentials_known(creds.is_some());
                creds.is_some()
            }
            Err(_) => {
                tracing::warn!("mailbox credential lookup failed");
                false
            }
        }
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
        let configured = has_creds
            && settings
                .to_mailbox_config()
                .is_some_and(|c| c.validate().is_ok());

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
        let mut generation = self.subscribe_engine();
        let Some(engine) = self.current_engine() else {
            let enabled = self
                .inner
                .settings
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .mailbox_enabled;
            if !enabled {
                return Err(IpcError::InvalidArgument(
                    "mailbox_invalid_config".to_owned(),
                ));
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
        let result = tokio::select! {
            biased;
            _ = generation.changed() => return Err(IpcError::InvalidArgument("mailbox_invalid_config".into())),
            result = engine.sync_now(now_ms) => result,
        };
        self.inner.retry_changed.notify_one();
        match result {
            Ok(summary) => {
                self.notify_pulled_updates(&summary);
                self.emit_status_changed();
                Ok(summary.into())
            }
            Err(err) => {
                self.refresh_after_pull();
                tracing::warn!(error_code = err.error_code(), "manual mailbox sync failed");
                self.emit_status_changed();
                Err(IpcError::Platform(err.error_code().to_owned()))
            }
        }
    }

    /// 按需从云端信箱补拉某条记录缺失的 Blob（P2P 不可达或失败时由宿主回退调用）。
    pub async fn fetch_clip_missing_blobs(&self, clip_id: ClipId) -> bool {
        let mut generation = self.subscribe_engine();
        let Some(engine) = self.current_engine() else {
            return false;
        };
        if engine.backoff_snapshot().circuit_broken {
            return false;
        }
        let Ok(missing) = self.inner.store.missing_blobs_for_clip(clip_id).await else {
            tracing::warn!("failed to read missing attachment list");
            return false;
        };
        if missing.is_empty() {
            return true;
        }
        let mut any_downloaded = false;
        for hash in missing {
            let result = tokio::select! {
                biased;
                _ = generation.changed() => return false,
                result = engine.fetch_blob_by_hash(hash) => result,
            };
            match result {
                Ok(true) => {
                    any_downloaded = true;
                }
                Ok(false) => {}
                Err(err) => {
                    tracing::warn!(
                        error_code = err.error_code(),
                        "mailbox on-demand blob fallback failed"
                    );
                    self.inner.retry_changed.notify_one();
                    self.emit_status_changed();
                    if err.is_fatal_circuit_breaker() {
                        break;
                    }
                }
            }
        }
        let remaining = self
            .inner
            .store
            .missing_blobs_for_clip(clip_id)
            .await
            .map(|m| !m.is_empty())
            .unwrap_or_else(|_| {
                tracing::warn!("cannot check remaining attachments");
                true
            });
        if any_downloaded {
            if let Some(state) = self.inner.app.try_state::<AppState>() {
                state.image_previews.clear_thumbnails();
            }
            if self
                .inner
                .app
                .emit(
                    "clip_blob_arrived",
                    ClipBlobArrivedEvent {
                        clip_ids: vec![clip_id.to_string()],
                    },
                )
                .is_err()
            {
                tracing::warn!("cannot notify attachment arrival");
            }
        }
        !remaining
    }

    fn spawn_debounce_push_loop(
        &self,
        mut rx: mpsc::UnboundedReceiver<()>,
        mut shutdown: ShutdownToken,
    ) -> tauri::async_runtime::JoinHandle<()> {
        let runtime = self.clone();
        tauri::async_runtime::spawn(async move {
            loop {
                let received = tokio::select! {
                    biased;
                    _ = shutdown.cancelled() => return,
                    msg = rx.recv() => msg,
                };
                if received.is_none() {
                    return;
                }
                let first_at = tokio::time::Instant::now();
                let mut deadline = first_at + PUSH_DEBOUNCE_WINDOW;
                let max_deadline = first_at + PUSH_DEBOUNCE_MAX_WAIT;

                loop {
                    tokio::select! {
                        biased;
                        _ = shutdown.cancelled() => return,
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

                let mut generation = runtime.subscribe_engine();
                let Some(engine) = runtime.current_engine() else {
                    continue;
                };
                let now_ms = current_unix_ms();
                if !engine.backoff_snapshot().should_auto_run(now_ms) {
                    continue;
                }
                let result = tokio::select! {
                    biased;
                    _ = shutdown.cancelled() => return,
                    _ = generation.changed() => continue,
                    result = engine.push_auto(now_ms) => result,
                };
                match result {
                    Ok(None) => continue,
                    Ok(Some(summary)) => {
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
                if engine.backoff_snapshot().last_error_code.is_some() {
                    runtime.inner.retry_changed.notify_one();
                }
                runtime.emit_status_changed();
            }
        })
    }

    fn spawn_poll_loop(&self, mut shutdown: ShutdownToken) -> tauri::async_runtime::JoinHandle<()> {
        let runtime = self.clone();
        tauri::async_runtime::spawn(async move {
            // 延迟 2 秒完成首次引擎构建与同步，避免争抢主面板首帧启动预算
            tokio::select! {
                biased;
                _ = shutdown.cancelled() => return,
                _ = tokio::time::sleep(STARTUP_SYNC_DELAY) => {}
            }
            {
                let _guard = runtime.lock_config().await;
                if shutdown.is_cancelled() {
                    return;
                }
                if runtime.current_engine().is_none() {
                    runtime.rebuild_engine().await;
                }
            }
            loop {
                if shutdown.is_cancelled() {
                    return;
                }
                let wait = runtime.current_engine().and_then(|engine| {
                    let poll = runtime.settings_snapshot().mailbox_poll_interval_secs;
                    poll_delay(&engine.backoff_snapshot(), current_unix_ms(), poll)
                });
                tokio::select! {
                    biased;
                    _ = shutdown.cancelled() => return,
                    _ = runtime.inner.retry_changed.notified() => continue,
                    _ = runtime.inner.config_notify.notified() => {}
                    _ = tokio::time::sleep(wait.unwrap_or_default()), if wait.is_some() => {}
                }
                if shutdown.is_cancelled() {
                    return;
                }
                runtime.run_auto_cycle(&mut shutdown).await;
            }
        })
    }

    async fn run_auto_cycle(&self, shutdown: &mut ShutdownToken) {
        let mut generation = self.subscribe_engine();
        let Some(engine) = self.current_engine() else {
            return;
        };
        let now_ms = current_unix_ms();
        if !engine.backoff_snapshot().should_auto_run(now_ms) {
            return;
        }
        self.emit_status_changed();
        let result = tokio::select! {
            biased;
            _ = shutdown.cancelled() => return,
            _ = generation.changed() => return,
            result = engine.sync_auto(now_ms) => result,
        };
        match result {
            Ok(Some(summary)) => {
                self.notify_pulled_updates(&summary);
                self.emit_status_changed();
            }
            Ok(None) => {
                // 到期时另有单飞任务持锁，避免循环以零延迟抢锁。
                tokio::select! {
                    biased;
                    _ = shutdown.cancelled() => {}
                    _ = tokio::time::sleep(Duration::from_millis(250)) => {}
                }
            }
            Err(err) => {
                self.refresh_after_pull();
                tracing::warn!(
                    error_code = err.error_code(),
                    "mailbox background auto sync failed"
                );
                self.emit_status_changed();
            }
        }
    }

    fn notify_pulled_updates(&self, summary: &MailboxSyncSummary) {
        if summary.pulled_ops > 0 || summary.downloaded_blobs > 0 {
            self.refresh_after_pull();
        }
    }

    // 批次逐条提交，后续网络失败也不能让前端错过已落库的变更。
    fn refresh_after_pull(&self) {
        if let Some(state) = self.inner.app.try_state::<AppState>() {
            state.image_previews.clear_thumbnails();
        }
        if self
            .inner
            .app
            .emit(
                "clips_changed",
                ClipsChangedEvent {
                    id: String::new(),
                    deduped: false,
                },
            )
            .is_err()
        {
            tracing::warn!("cannot notify mailbox clip changes");
        }
        if self.inner.app.emit("sync_changed", ()).is_err() {
            tracing::warn!("cannot notify mailbox device changes");
        }
    }

    pub fn emit_status_changed(&self) {
        if self.inner.app.emit("mailbox_status_changed", ()).is_err() {
            tracing::warn!("cannot notify mailbox status change");
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn poll_obeys_retry_deadlines_and_stops_on_fatal_errors() {
        let mut backoff = orava_mailbox::BackoffState::default();
        assert_eq!(poll_delay(&backoff, 0, 300), Some(Duration::from_secs(300)));
        // 非法轮询间隔自动回退默认 60 秒，避免 0 秒空转。
        assert_eq!(poll_delay(&backoff, 0, 0), Some(Duration::from_secs(60)));
        for delay in [15, 45, 120, 300, 900] {
            backoff.record_error(&MailboxError::Timeout, 1000);
            assert_eq!(
                poll_delay(&backoff, 1000, 60),
                Some(Duration::from_secs(delay))
            );
        }
        // 到期前保持剩余时长，到期时刻立即触发而不负溢出。
        let deadline = backoff.next_retry_ms.unwrap();
        assert_eq!(
            poll_delay(&backoff, deadline - 1, 60),
            Some(Duration::from_millis(1))
        );
        assert_eq!(poll_delay(&backoff, deadline, 60), Some(Duration::ZERO));
        assert_eq!(
            poll_delay(&backoff, deadline + 500, 60),
            Some(Duration::ZERO)
        );
        // 同步成功后恢复正常轮询间隔，不再以 0ms 紧循环空转。
        backoff.record_success(deadline, true, false);
        assert_eq!(
            poll_delay(&backoff, deadline, 60),
            Some(Duration::from_secs(60))
        );
        backoff.record_error(&MailboxError::AuthFailed, 2000);
        backoff.reset_backoff();
        assert_eq!(poll_delay(&backoff, 3000, 60), None);
    }

    #[tokio::test]
    async fn network_restore_clears_transient_backoff_but_preserves_circuit_breaker() {
        struct FailingStore;
        impl orava_mailbox::MailboxObjectStore for FailingStore {
            fn put_object<'a>(
                &'a self,
                _: &'a str,
                _: Vec<u8>,
                _: orava_mailbox::RequestClass,
            ) -> orava_mailbox::BoxFuture<'a, Result<(), MailboxError>> {
                Box::pin(async { Err(MailboxError::Timeout) })
            }
            fn get_object<'a>(
                &'a self,
                _: &'a str,
                _: orava_mailbox::RequestClass,
            ) -> orava_mailbox::BoxFuture<'a, Result<Option<Vec<u8>>, MailboxError>> {
                Box::pin(async { Err(MailboxError::Timeout) })
            }
            fn head_object<'a>(
                &'a self,
                _: &'a str,
                _: orava_mailbox::RequestClass,
            ) -> orava_mailbox::BoxFuture<'a, Result<Option<orava_mailbox::ObjectMeta>, MailboxError>>
            {
                Box::pin(async { Err(MailboxError::Timeout) })
            }
            fn delete_object<'a>(
                &'a self,
                _: &'a str,
            ) -> orava_mailbox::BoxFuture<'a, Result<(), MailboxError>> {
                Box::pin(async { Err(MailboxError::Timeout) })
            }
            fn list_prefix<'a>(
                &'a self,
                _: &'a str,
            ) -> orava_mailbox::BoxFuture<'a, Result<Vec<orava_mailbox::ObjectMeta>, MailboxError>>
            {
                Box::pin(async { Err(MailboxError::Timeout) })
            }
        }

        struct AuthFailingStore;
        impl orava_mailbox::MailboxObjectStore for AuthFailingStore {
            fn put_object<'a>(
                &'a self,
                _: &'a str,
                _: Vec<u8>,
                _: orava_mailbox::RequestClass,
            ) -> orava_mailbox::BoxFuture<'a, Result<(), MailboxError>> {
                Box::pin(async { Err(MailboxError::AuthFailed) })
            }
            fn get_object<'a>(
                &'a self,
                _: &'a str,
                _: orava_mailbox::RequestClass,
            ) -> orava_mailbox::BoxFuture<'a, Result<Option<Vec<u8>>, MailboxError>> {
                Box::pin(async { Err(MailboxError::AuthFailed) })
            }
            fn head_object<'a>(
                &'a self,
                _: &'a str,
                _: orava_mailbox::RequestClass,
            ) -> orava_mailbox::BoxFuture<'a, Result<Option<orava_mailbox::ObjectMeta>, MailboxError>>
            {
                Box::pin(async { Err(MailboxError::AuthFailed) })
            }
            fn delete_object<'a>(
                &'a self,
                _: &'a str,
            ) -> orava_mailbox::BoxFuture<'a, Result<(), MailboxError>> {
                Box::pin(async { Err(MailboxError::AuthFailed) })
            }
            fn list_prefix<'a>(
                &'a self,
                _: &'a str,
            ) -> orava_mailbox::BoxFuture<'a, Result<Vec<orava_mailbox::ObjectMeta>, MailboxError>>
            {
                Box::pin(async { Err(MailboxError::AuthFailed) })
            }
        }

        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path()).unwrap();
        let cfg = MailboxConfig::cloudflare_r2("0123456789abcdef0123456789abcdef", "orava-box");
        let group_key = orava_sync::GroupKey::generate();
        let engine = MailboxEngine::new(
            DeviceId::from_bytes([7; 32]),
            store.clone(),
            Arc::default(),
            cfg.clone(),
            &group_key,
            Arc::new(FailingStore),
        )
        .unwrap();

        assert!(engine.sync_auto(10_000).await.is_err());
        assert_eq!(engine.backoff_snapshot().consecutive_failures, 1);
        assert!(engine.backoff_snapshot().next_retry_ms.is_some());
        assert!(reset_backoff_on_network_restore(&engine));
        assert_eq!(engine.backoff_snapshot().consecutive_failures, 0);
        assert_eq!(engine.backoff_snapshot().next_retry_ms, None);

        let broken = MailboxEngine::new(
            DeviceId::from_bytes([8; 32]),
            store,
            Arc::default(),
            cfg,
            &group_key,
            Arc::new(AuthFailingStore),
        )
        .unwrap();
        assert!(broken.sync_auto(10_000).await.is_err());
        assert!(broken.backoff_snapshot().circuit_broken);
        assert!(!reset_backoff_on_network_restore(&broken));
        assert!(broken.backoff_snapshot().circuit_broken);
    }

    #[tokio::test]
    async fn engine_retirement_cancels_inflight_old_namespace_push() {
        struct BlockingStore {
            entered: Arc<Notify>,
            release: Arc<Notify>,
            heads_written: Arc<Mutex<Vec<String>>>,
        }
        impl orava_mailbox::MailboxObjectStore for BlockingStore {
            fn put_object<'a>(
                &'a self,
                key: &'a str,
                _: Vec<u8>,
                _: orava_mailbox::RequestClass,
            ) -> orava_mailbox::BoxFuture<'a, Result<(), MailboxError>> {
                Box::pin(async move {
                    if key.contains("/ops/") {
                        self.entered.notify_one();
                        self.release.notified().await;
                    } else if key.contains("/heads/") {
                        self.heads_written.lock().unwrap().push(key.to_owned());
                    }
                    Ok(())
                })
            }
            fn get_object<'a>(
                &'a self,
                _: &'a str,
                _: orava_mailbox::RequestClass,
            ) -> orava_mailbox::BoxFuture<'a, Result<Option<Vec<u8>>, MailboxError>> {
                Box::pin(async { Ok(None) })
            }
            fn head_object<'a>(
                &'a self,
                _: &'a str,
                _: orava_mailbox::RequestClass,
            ) -> orava_mailbox::BoxFuture<'a, Result<Option<orava_mailbox::ObjectMeta>, MailboxError>>
            {
                Box::pin(async { Ok(None) })
            }
            fn delete_object<'a>(
                &'a self,
                _: &'a str,
            ) -> orava_mailbox::BoxFuture<'a, Result<(), MailboxError>> {
                Box::pin(async { Ok(()) })
            }
            fn list_prefix<'a>(
                &'a self,
                _: &'a str,
            ) -> orava_mailbox::BoxFuture<'a, Result<Vec<orava_mailbox::ObjectMeta>, MailboxError>>
            {
                Box::pin(async { Ok(Vec::new()) })
            }
        }

        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path()).unwrap();
        let identity = orava_sync::DeviceIdentity::generate();
        let local_id = identity.device_id();
        let clock = Arc::new(Mutex::new(HlcClock::default()));
        let sync = orava_sync::SyncEngine::new(
            identity,
            "local",
            "windows",
            store.clone(),
            Arc::clone(&clock),
            orava_sync::SyncConfig::default(),
        );
        let hlc = clock.lock().unwrap().tick(10_000).unwrap();
        let bytes = b"before-rotation".to_vec();
        let clip = orava_core::PreparedClip {
            id: ClipId::new_v7(10_000),
            content_hash: orava_core::ContentHash::compute(&bytes),
            origin_device: local_id,
            created_hlc: hlc,
            kind: orava_core::Kind::Text,
            preview_text: "before-rotation".into(),
            source_app: None,
            total_size: bytes.len() as u64,
            formats: vec![orava_core::Format::new("text/plain", bytes)],
        };
        sync.insert_clip(clip).await.unwrap();

        let entered = Arc::new(Notify::new());
        let release = Arc::new(Notify::new());
        let heads_written = Arc::new(Mutex::new(Vec::new()));
        let cloud = Arc::new(BlockingStore {
            entered: Arc::clone(&entered),
            release: Arc::clone(&release),
            heads_written: Arc::clone(&heads_written),
        });
        let cfg = MailboxConfig::cloudflare_r2("0123456789abcdef0123456789abcdef", "orava-box");
        let old_key = orava_sync::GroupKey::generate();
        let old_engine =
            MailboxEngine::new(local_id, store.clone(), clock, cfg, &old_key, cloud).unwrap();
        let (tx, mut rx) = watch::channel(Some(old_engine.clone()));

        let inflight = tokio::spawn(async move {
            tokio::select! {
                biased;
                _ = rx.changed() => false,
                res = old_engine.push_auto(10_000) => res.is_ok(),
            }
        });
        entered.notified().await;
        // 退役旧引擎（模拟移除设备/密钥轮换）立即中断旧命名空间上传，不推进 Head 与游标。
        tx.send_replace(None);
        assert!(!inflight.await.unwrap());
        release.notify_one();
        assert!(heads_written.lock().unwrap().is_empty());
        assert_eq!(
            store
                .get_setting(orava_mailbox::SETTING_PUSHED_SEQ)
                .await
                .unwrap(),
            None
        );
    }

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
