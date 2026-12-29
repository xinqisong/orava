//! 同步引擎核心（`SyncEngine`）：
//! - 本地事件写入 `oplog` 并向在线会话实时推送
//! - 远端 Op 验权（信任列表 / 已信任设备签名的成员 Op）、按 `(origin, seq)` 严格顺序应用 + 乱序缓冲
//! - 握手交换版本向量 → 批量差量补发（≤64 条 / ≤128 KiB）→ 按需自动拉取 ≤16 MiB Blob → 实时 Push + 30s Ping 保活
//! - 连接退避状态机（1s → 2s → … → 5min；本地新 Op 或发现对端时立即唤醒重连）
//! - 可选“通用剪贴板”模式（到达时间窗口内通知上层写回系统剪贴板，上层写回前登记 `EchoGuard` 防回环）

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::future::Future;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use orava_core::{
    ClipId, ClipSummary, ContentHash, DeviceId, Format, Hlc, HlcClock, PreparedClip,
    normalize_clip_board, normalize_clip_title,
};
use orava_store::{
    AppliedRemoteOp, ClipEncoder, DeviceRecord, INLINE_THRESHOLD_BYTES, Inserted, LocalMeta,
    OpEncoder, RemoteFormat, RemoteOpMutation, Store, StoreError, SyncMode,
};
use serde::{Deserialize, Serialize};
use tokio::sync::{broadcast, watch};

use crate::crypto::{DeviceIdentity, verify_device_added, verify_device_removed};
use crate::error::{SyncError, TransportError};
use crate::protocol::{
    AUTO_FETCH_BLOB_MAX_BYTES, DeviceInfo, FormatManifest, MAX_OPS_BATCH_BYTES,
    MAX_OPS_BATCH_COUNT, MetaField, Op, OpEnvelope, SYNC_PROTO_VERSION, SyncMsg, VersionVector,
};
use crate::transport::{RegularPath, Session, Transport};

/// 通用剪贴板默认自动写回窗口（30 秒，见 sync-design.md §6）。
pub const DEFAULT_UNIVERSAL_CLIPBOARD_WINDOW_MS: u64 = 30_000;
const KEEPALIVE_INTERVAL: Duration = Duration::from_secs(30);
const PING_PONG_TIMEOUT: Duration = Duration::from_secs(10);
const MANUAL_EXCHANGE_TIMEOUT: Duration = Duration::from_secs(45);
const BLOB_FETCH_TIMEOUT: Duration = Duration::from_secs(60);
const HANDSHAKE_EXCHANGE_TIMEOUT: Duration = Duration::from_secs(30);
/// 单设备独立退避阶梯（秒）：1s → 2s → 4s → 8s → 16s → 32s → 60s → 120s → 300s。
const BACKOFF_SCHEDULE_SECS: &[u64] = &[1, 2, 4, 8, 16, 32, 60, 120, 300];
/// 后台 Blob 拉取失败后的有界退避阶梯（秒）：5s → 15s → 45s → 120s（最多重试 4 轮）。
const BLOB_RETRY_BACKOFF_SECS: &[u64] = &[5, 15, 45, 120];
/// 通用剪贴板等待大对象 Blob 落盘的待写回队列上限（防内存无界增长）。
const MAX_PENDING_UNIVERSAL: usize = 8;

/// 默认后台自动拉取大对象上限（16 MiB）。
fn default_auto_fetch_blob_max_bytes() -> u64 {
    AUTO_FETCH_BLOB_MAX_BYTES
}

/// 同步引擎运行配置。
#[derive(Debug, Clone, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SyncConfig {
    pub enabled: bool,
    /// 可选“通用剪贴板”模式：近期远端内容到达后自动写回本机系统剪贴板。
    pub universal_clipboard: bool,
    pub universal_clipboard_window_ms: u64,
    /// 后台自动拉取远端大对象（如图片）的字节上限；`0` 表示仅手动按需拉取。
    #[serde(default = "default_auto_fetch_blob_max_bytes")]
    pub auto_fetch_blob_max_bytes: u64,
}

impl Default for SyncConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            universal_clipboard: false,
            universal_clipboard_window_ms: DEFAULT_UNIVERSAL_CLIPBOARD_WINDOW_MS,
            auto_fetch_blob_max_bytes: AUTO_FETCH_BLOB_MAX_BYTES,
        }
    }
}

/// 本机同步开关和代际。开关翻转后，之前取得的许可永久失效。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SyncTransportConfig {
    pub allow_relay: bool,
    pub custom_relay_url: Option<String>,
    pub lan_discovery: bool,
    pub preferred_port: Option<u16>,
}

impl Default for SyncTransportConfig {
    fn default() -> Self {
        Self {
            allow_relay: true,
            custom_relay_url: None,
            lan_discovery: true,
            preferred_port: Some(41842),
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SyncSwitch {
    pub enabled: bool,
    pub allow_relay: bool,
    transport: SyncTransportConfig,
    generation: u64,
}

/// 绑定到一次启用周期的同步许可，同时用于取消正在等待网络的任务。
#[derive(Clone, Debug)]
pub struct SyncPermit {
    state: watch::Receiver<SyncSwitch>,
    transport: SyncTransportConfig,
    generation: u64,
}

impl SyncPermit {
    pub fn allow_relay(&self) -> bool {
        self.transport.allow_relay
    }

    pub fn transport_config(&self) -> &SyncTransportConfig {
        &self.transport
    }
    pub fn is_current(&self) -> bool {
        let now = self.state.borrow();
        now.enabled && now.generation == self.generation
    }

    /// 只让仍属于此启用周期的同步副作用开始，并与关闭开关排序。
    pub fn if_current<R>(&self, call: impl FnOnce() -> R) -> Option<R> {
        let state = self.state.borrow();
        if state.enabled && state.generation == self.generation {
            Some(call())
        } else {
            None
        }
    }

    pub async fn cancelled(&self) {
        let mut state = self.state.clone();
        let _ = state
            .wait_for(|now| !now.enabled || now.generation != self.generation)
            .await;
    }

    /// 关闭分支优先，旧会话不能在快速关开之后继续。
    pub async fn run<F: Future>(&self, future: F) -> Result<F::Output, SyncError> {
        tokio::select! {
            biased;
            _ = self.cancelled() => Err(SyncError::Paused),
            result = future => Ok(result),
        }
    }
}

/// 单个对端的连接状态机（见 sync-design.md §8）。
#[derive(Debug, Copy, Clone, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PeerConnectionState {
    Idle,
    Connecting,
    Handshaking,
    CatchingUp,
    Live,
    Backoff,
}

/// 同步引擎对外发出的领域事件（供 `app` 刷新 UI 与执行通用剪贴板防回环写回）。
#[derive(Debug, Clone)]
pub enum SyncEvent {
    RemoteClipArrived {
        summary: ClipSummary,
        merged: bool,
    },
    RemoteMetaApplied {
        clip_id: ClipId,
        field: MetaField,
        value: Vec<u8>,
    },
    /// 远端大对象附件完成落盘，供上层定向刷新受影响卡片的图片加载状态。
    BlobArrived {
        hash: ContentHash,
    },
    /// 通用剪贴板模式触发：调用方写回系统剪贴板前必须先用 `content_hash` 登记 `EchoGuard`！
    UniversalClipboardWrite {
        content_hash: ContentHash,
        formats: Vec<Format>,
        permit: SyncPermit,
    },
    DeviceListChanged,
    ExchangeChanged,
    RegularPathChanged,
    PeerStateChanged {
        peer: DeviceId,
        state: PeerConnectionState,
    },
}

/// 单条远端 Op 的应用结果。
#[derive(Debug, Clone, Eq, PartialEq)]
pub enum ApplyOutcome {
    Applied,
    AlreadyApplied,
    Buffered,
}

/// 同步引擎句柄（内部使用 `Arc`，可在后台任务与 IPC Command 间自由共享）。
#[derive(Clone)]
pub struct SyncEngine {
    inner: Arc<EngineInner>,
}

/// 单台设备的移除租约：存活期间该设备在 `removing` 集合中受保护，Drop 时自动清理。
pub struct DeviceRemovalLease {
    engine: SyncEngine,
    target: DeviceId,
}

impl Drop for DeviceRemovalLease {
    fn drop(&mut self) {
        self.engine
            .inner
            .removing
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&self.target);
        self.engine.notify_supervisor();
    }
}

struct LiveSessionSlot {
    attempt_id: u64,
    is_initiator: bool,
    cancel_tx: watch::Sender<bool>,
}

#[derive(Default)]
struct PeerStatus {
    next_id: u64,
    active: BTreeMap<u64, PeerConnectionState>,
    paths: BTreeMap<u64, RegularPath>,
    live_session: Option<LiveSessionSlot>,
    session_cancel: Option<watch::Sender<()>>,
    terminal: Option<(u64, PeerConnectionState)>,
    exchange: Option<(u64, bool)>,
    last_ack_ms: Option<u64>,
    last_received_ms: Option<u64>,
    last_rtt_ms: Option<u32>,
    next_retry_ms: Option<u64>,
    diagnostic_alias: u32,
    diagnostic_rate: BTreeMap<&'static str, (Instant, u32)>,
}

impl PeerStatus {
    fn diagnostic(&mut self, event: &'static str, phase: &'static str, duration_ms: Option<u64>) {
        let now = Instant::now();
        let mut coalesced = 0;
        if let Some((last, total)) = self.diagnostic_rate.get_mut(event) {
            if now.duration_since(*last) < Duration::from_secs(10) {
                *total = total.saturating_add(1);
                return;
            }
            coalesced = *total;
        }
        self.diagnostic_rate.insert(event, (now, 0));
        tracing::info!(
            target:"orava.sync.diagnostic", kind=event, phase=phase,
            peer_trace=%format_args!("{:08x}",self.diagnostic_alias),
            duration_ms=duration_ms.map_or(0,|ms|ms.min(60_000)), coalesced,
            "sync diagnostic"
        );
    }

    fn phase_log(&mut self, old: PeerConnectionState) {
        let next = self.connection();
        if old == next {
            return;
        }
        let phase = match next {
            PeerConnectionState::Idle => "idle",
            PeerConnectionState::Connecting => "connecting",
            PeerConnectionState::Handshaking => "handshaking",
            PeerConnectionState::CatchingUp => "catching_up",
            PeerConnectionState::Live => "live",
            PeerConnectionState::Backoff => "backoff",
        };
        let kind = match next {
            PeerConnectionState::Handshaking => "handshake_started",
            PeerConnectionState::Live => "session_ready",
            PeerConnectionState::Backoff => "reconnect_waiting",
            _ => "phase_changed",
        };
        self.diagnostic(kind, phase, None);
    }

    fn regular_path(&self) -> RegularPath {
        let mut result = None;
        for (&id, phase) in &self.active {
            if *phase != PeerConnectionState::Live {
                continue;
            }
            let path = self.paths.get(&id).copied().unwrap_or_default();
            if path == RegularPath::Unknown {
                return path;
            }
            result = Some(match result {
                Some(prev) if prev != path => RegularPath::Mixed,
                _ => path,
            });
        }
        result.unwrap_or_default()
    }
    fn connection(&self) -> PeerConnectionState {
        let priority = |phase: PeerConnectionState| match phase {
            PeerConnectionState::Live => 4,
            PeerConnectionState::CatchingUp => 3,
            PeerConnectionState::Handshaking => 2,
            PeerConnectionState::Connecting => 1,
            _ => 0,
        };
        self.active
            .values()
            .copied()
            .max_by_key(|phase| priority(*phase))
            .or_else(|| self.terminal.map(|(_, phase)| phase))
            .unwrap_or(PeerConnectionState::Idle)
    }
}

/// One dial or accepted session. Connection state and exchange result have
/// different lifetimes: a short manual exchange must not demote a live stream.
struct PeerAttempt {
    engine: SyncEngine,
    permit: SyncPermit,
    peer: DeviceId,
    id: u64,
    started: Instant,
    reached_live: AtomicBool,
    session_cancel: watch::Receiver<()>,
}

enum LiveExit {
    Normal,
    Superseded,
    KeepaliveTimeout,
}

impl PeerAttempt {
    fn has_reached_live(&self) -> bool {
        self.reached_live.load(Ordering::Acquire)
    }

    fn update(&self, f: impl FnOnce(&mut PeerStatus) -> bool) {
        let _ = self.permit.if_current(|| {
            let mut peers = self
                .engine
                .inner
                .peer_status
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let Some(status) = peers.get_mut(&self.peer) else {
                return;
            };
            if !status.active.contains_key(&self.id) {
                return;
            }
            let previous = status.connection();
            let path = status.regular_path();
            if f(status) {
                let _ = self.engine.inner.event_tx.send(SyncEvent::ExchangeChanged);
            }
            status.phase_log(previous);
            self.engine
                .emit_peer_change(self.peer, previous, status.connection());
            if path != status.regular_path() {
                let _ = self
                    .engine
                    .inner
                    .event_tx
                    .send(SyncEvent::RegularPathChanged);
            }
        });
    }

    fn phase(&self, phase: PeerConnectionState) {
        self.update(|status| {
            status.active.insert(self.id, phase);
            false
        });
    }

    fn path(&self, path: RegularPath) {
        self.update(|s| {
            s.paths.insert(self.id, path);
            false
        });
    }

    fn note_rtt(&self, rtt_ms: u32) {
        self.update(|status| {
            status.last_rtt_ms = Some(rtt_ms);
            false
        });
    }

    /// 尝试登记为该 peer 唯一的活跃 Live 会话，并执行双端同时建连赢家裁决：
    /// - `local_id < peer_id` 优先保留出站（`is_initiator == true`）；
    /// - `local_id > peer_id` 优先保留入站（`is_initiator == false`）；
    /// - 同方向则保留最新会话并优雅关闭旧会话。
    ///
    /// 返回 `Some(cancel_rx)` 表示本会话成为唯一赢家；返回 `None` 表示本会话作为败者立即优雅退出。
    fn enter_live(&self, is_initiator: bool) -> Result<Option<watch::Receiver<bool>>, SyncError> {
        let preferred_initiator = self.engine.local_id() < self.peer;
        let outcome = self.permit.if_current(|| {
            let mut peers = self
                .engine
                .inner
                .peer_status
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let status = peers.get_mut(&self.peer)?;
            if !status.active.contains_key(&self.id) {
                return None;
            }
            let previous = status.connection();
            let path = status.regular_path();

            let winner_rx = if let Some(existing) = status.live_session.as_ref() {
                let incoming_wins = if existing.is_initiator == is_initiator {
                    // 同方向：保留较新会话，优雅关闭旧会话
                    self.id >= existing.attempt_id
                } else {
                    // 异方向：按设备 ID 字典序确定性裁决
                    is_initiator == preferred_initiator
                };

                if incoming_wins {
                    if let Some(old) = status.live_session.take() {
                        let _ = old.cancel_tx.send(true);
                        status.active.remove(&old.attempt_id);
                        status.paths.remove(&old.attempt_id);
                        status.last_rtt_ms = None;
                    }
                    let (cancel_tx, cancel_rx) = watch::channel(false);
                    status.live_session = Some(LiveSessionSlot {
                        attempt_id: self.id,
                        is_initiator,
                        cancel_tx,
                    });
                    status.active.insert(self.id, PeerConnectionState::Live);
                    status.next_retry_ms = None;
                    self.reached_live.store(true, Ordering::Release);
                    Some(cancel_rx)
                } else {
                    // 败者会话立即脱离 active，避免污染 terminal / exchange 或触发闪烁
                    status.active.remove(&self.id);
                    status.paths.remove(&self.id);
                    None
                }
            } else {
                let (cancel_tx, cancel_rx) = watch::channel(false);
                status.live_session = Some(LiveSessionSlot {
                    attempt_id: self.id,
                    is_initiator,
                    cancel_tx,
                });
                status.active.insert(self.id, PeerConnectionState::Live);
                status.next_retry_ms = None;
                self.reached_live.store(true, Ordering::Release);
                Some(cancel_rx)
            };

            status.phase_log(previous);
            self.engine
                .emit_peer_change(self.peer, previous, status.connection());
            if path != status.regular_path() {
                let _ = self
                    .engine
                    .inner
                    .event_tx
                    .send(SyncEvent::RegularPathChanged);
            }
            winner_rx
        });
        outcome.ok_or(SyncError::Paused)
    }

    fn exchange(&self, success: bool) {
        self.update(|status| {
            let previous_ack = status.last_ack_ms;
            let previous_failed = status.exchange.is_some_and(|(_, failed)| failed);
            if success {
                let now = current_unix_ms();
                status.last_ack_ms = Some(status.last_ack_ms.map_or(now, |last| last.max(now)));
            }
            // Closing an ACKed stream does not undo its completed data exchange.
            // Also, an older attempt cannot supersede a newer published outcome.
            if status
                .exchange
                .is_none_or(|(id, failed)| self.id > id || (self.id == id && (success || failed)))
            {
                status.exchange = Some((self.id, !success));
            }
            status.diagnostic(
                if success {
                    "exchange_confirmed"
                } else {
                    "exchange_failed"
                },
                "none",
                Some(self.started.elapsed().as_millis().min(60_000) as u64),
            );
            status.last_ack_ms != previous_ack
                || status.exchange.is_some_and(|(_, failed)| failed) != previous_failed
        });
    }

    fn note_receive(&self, when_ms: u64) {
        self.update(|status| {
            if status
                .last_received_ms
                .is_none_or(|previous| previous < when_ms)
            {
                status.last_received_ms = Some(when_ms);
                status.diagnostic("content_applied", "none", None);
                self.engine
                    .inner
                    .receive_activity
                    .send_modify(|notice| *notice = notice.wrapping_add(1));
            }
            // This is not a handshake acknowledgement or proven outbound delivery.
            false
        });
    }

    fn finish(&self, phase: PeerConnectionState) {
        let mut wake_peer = false;
        self.update(|status| {
            status.active.remove(&self.id);
            status.paths.remove(&self.id);
            if status
                .live_session
                .as_ref()
                .is_some_and(|slot| slot.attempt_id == self.id)
            {
                status.live_session = None;
            }
            if status.connection() != PeerConnectionState::Live {
                status.last_rtt_ms = None;
                wake_peer = true;
            }
            if status.terminal.is_none_or(|(id, _)| self.id >= id) {
                status.terminal = Some((self.id, phase));
            }
            false
        });
        if wake_peer {
            self.engine.wake_peer(self.peer, false);
        }
    }
}

impl Drop for PeerAttempt {
    fn drop(&mut self) {
        self.finish(PeerConnectionState::Idle);
    }
}

#[derive(Clone, Copy, Debug, Default)]
struct PeerWakeSignal {
    wake_seq: u64,
    reset_seq: u64,
}

struct PeerWaker {
    tx: watch::Sender<PeerWakeSignal>,
}

impl Default for PeerWaker {
    fn default() -> Self {
        let (tx, _) = watch::channel(PeerWakeSignal::default());
        Self { tx }
    }
}

impl PeerWaker {
    fn wake(&self, reset_backoff: bool) {
        self.tx.send_modify(|sig| {
            sig.wake_seq = sig.wake_seq.wrapping_add(1);
            if reset_backoff {
                sig.reset_seq = sig.reset_seq.wrapping_add(1);
            }
        });
    }

    fn subscribe(&self) -> watch::Receiver<PeerWakeSignal> {
        self.tx.subscribe()
    }
}

struct BlobJobState {
    job_id: u64,
    pending_rerun: bool,
    transport: Arc<dyn Transport>,
    generation: u64,
    wake_tx: watch::Sender<u64>,
}

#[derive(Debug, Default, Clone, Copy)]
struct BlobFetchStats {
    failed: usize,
}

struct PendingUniversalClip {
    clip_id: ClipId,
    content_hash: ContentHash,
    created_hlc: Hlc,
    missing_blobs: BTreeSet<ContentHash>,
}

struct InflightBlobGuard {
    engine: SyncEngine,
    hash: ContentHash,
    tx: watch::Sender<Option<bool>>,
    succeeded: bool,
}

impl InflightBlobGuard {
    fn succeed(&mut self) {
        self.succeeded = true;
    }
}

impl Drop for InflightBlobGuard {
    fn drop(&mut self) {
        {
            let mut inflight = self
                .engine
                .inner
                .inflight_blob_fetches
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            inflight.remove(&self.hash);
        }
        let _ = self.tx.send(Some(self.succeeded));
    }
}

struct BlobJobGuard {
    engine: SyncEngine,
    peer: DeviceId,
    job_id: u64,
}

impl Drop for BlobJobGuard {
    fn drop(&mut self) {
        let mut jobs = self
            .engine
            .inner
            .blob_jobs
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if jobs
            .get(&self.peer)
            .is_some_and(|j| j.job_id == self.job_id)
        {
            jobs.remove(&self.peer);
        }
    }
}

struct ManagedDialer {
    handle: tokio::task::JoinHandle<()>,
}

impl Drop for ManagedDialer {
    fn drop(&mut self) {
        self.handle.abort();
    }
}

struct EngineInner {
    identity: DeviceIdentity,
    device_name: String,
    platform: String,
    store: Store,
    clock: Arc<Mutex<HlcClock>>,
    config: Arc<RwLock<SyncConfig>>,
    handshake_timeout: RwLock<Duration>,
    removing: RwLock<BTreeSet<DeviceId>>,
    membership_lock: tokio::sync::Mutex<()>,
    background_transport: RwLock<Option<std::sync::Weak<dyn Transport>>>,
    keepalive_timings: RwLock<(Duration, Duration)>,
    blob_retry_backoff: RwLock<Vec<Duration>>,
    sync_switch: watch::Sender<SyncSwitch>,
    stopping: AtomicBool,
    out_of_order: Mutex<BTreeMap<DeviceId, BTreeMap<u64, OpEnvelope>>>,
    local_append_lock: tokio::sync::Mutex<()>,
    peer_status: RwLock<BTreeMap<DeviceId, PeerStatus>>,
    peer_wakers: Mutex<BTreeMap<DeviceId, Arc<PeerWaker>>>,
    local_op_tx: broadcast::Sender<OpEnvelope>,
    event_tx: broadcast::Sender<SyncEvent>,
    receive_activity: watch::Sender<u64>,
    supervisor_wake: watch::Sender<u64>,
    blob_jobs: Mutex<BTreeMap<DeviceId, BlobJobState>>,
    next_blob_job_id: AtomicU64,
    inflight_blob_fetches: Mutex<HashMap<ContentHash, watch::Receiver<Option<bool>>>>,
    pending_universal: Mutex<VecDeque<PendingUniversalClip>>,
}

/// `SyncEngine::insert_clip` 的提交结果。
#[derive(Debug, Clone)]
pub struct LocalClipCommit {
    pub inserted: Inserted,
    /// 本次写入是否同事务追加了可同步的 `oplog` 信封。
    pub synced: bool,
}

/// `SyncEngine::change_meta` 的提交结果。
#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub struct LocalMetaCommit {
    pub won: bool,
    /// 本次写入是否同事务追加了可同步的 `oplog` 信封。
    pub synced: bool,
}

impl SyncEngine {
    pub fn new(
        identity: DeviceIdentity,
        device_name: impl Into<String>,
        platform: impl Into<String>,
        store: Store,
        clock: Arc<Mutex<HlcClock>>,
        config: SyncConfig,
    ) -> Self {
        let (local_op_tx, _) = broadcast::channel(256);
        let (event_tx, _) = broadcast::channel(256);
        let (receive_activity, _) = watch::channel(0);
        let (supervisor_wake, _) = watch::channel(0);
        let (sync_switch, _) = watch::channel(SyncSwitch {
            enabled: config.enabled,
            allow_relay: true,
            transport: SyncTransportConfig::default(),
            generation: 0,
        });
        Self {
            inner: Arc::new(EngineInner {
                identity,
                device_name: device_name.into(),
                platform: platform.into(),
                store,
                clock,
                config: Arc::new(RwLock::new(config)),
                handshake_timeout: RwLock::new(HANDSHAKE_EXCHANGE_TIMEOUT),
                removing: RwLock::new(BTreeSet::new()),
                membership_lock: tokio::sync::Mutex::new(()),
                background_transport: RwLock::new(None),
                keepalive_timings: RwLock::new((KEEPALIVE_INTERVAL, PING_PONG_TIMEOUT)),
                blob_retry_backoff: RwLock::new(
                    BLOB_RETRY_BACKOFF_SECS
                        .iter()
                        .copied()
                        .map(Duration::from_secs)
                        .collect(),
                ),
                sync_switch,
                stopping: AtomicBool::new(false),
                out_of_order: Mutex::new(BTreeMap::new()),
                local_append_lock: tokio::sync::Mutex::new(()),
                peer_status: RwLock::new(BTreeMap::new()),
                peer_wakers: Mutex::new(BTreeMap::new()),
                local_op_tx,
                event_tx,
                receive_activity,
                supervisor_wake,
                blob_jobs: Mutex::new(BTreeMap::new()),
                next_blob_job_id: AtomicU64::new(1),
                inflight_blob_fetches: Mutex::new(HashMap::new()),
                pending_universal: Mutex::new(VecDeque::new()),
            }),
        }
    }

    pub fn local_id(&self) -> DeviceId {
        self.inner.identity.device_id()
    }

    pub fn local_device_info(&self) -> DeviceInfo {
        DeviceInfo {
            device_id: self.local_id(),
            name: self.inner.device_name.clone(),
            platform: self.inner.platform.clone(),
        }
    }

    pub fn identity(&self) -> &DeviceIdentity {
        &self.inner.identity
    }

    pub fn store(&self) -> &Store {
        &self.inner.store
    }

    pub fn config(&self) -> SyncConfig {
        self.inner
            .config
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    pub fn set_config(&self, config: SyncConfig) {
        self.set_config_and_relay(config, None);
    }

    pub fn set_config_and_relay(&self, config: SyncConfig, relay: Option<bool>) {
        self.update_config(config, |transport| {
            if let Some(relay) = relay {
                transport.allow_relay = relay;
                if !relay {
                    transport.custom_relay_url = None;
                }
            }
        });
    }

    pub fn set_config_and_transport(&self, config: SyncConfig, transport: SyncTransportConfig) {
        self.update_config(config, |current| *current = transport);
    }

    /// 退役全部传输许可。退出期间的晚到设置提交不能重新开启网络。
    pub fn stop_sync(&self) {
        self.inner.stopping.store(true, Ordering::Release);
        self.set_config(self.config());
    }

    fn update_config(&self, mut config: SyncConfig, update: impl FnOnce(&mut SyncTransportConfig)) {
        let mut guard = self
            .inner
            .config
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if self.inner.stopping.load(Ordering::Acquire) {
            config.enabled = false;
        }
        let prior_transport = self.inner.sync_switch.borrow().transport.clone();
        let mut new_transport = prior_transport.clone();
        update(&mut new_transport);
        let toggled = guard.enabled != config.enabled || prior_transport != new_transport;
        let blob_limit_increased =
            config.enabled && config.auto_fetch_blob_max_bytes > guard.auto_fetch_blob_max_bytes;
        let enabled = config.enabled;
        let universal_enabled = config.universal_clipboard;
        *guard = config;
        if !enabled || !universal_enabled {
            self.inner
                .pending_universal
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clear();
        }
        if toggled {
            // Block permit reads while advancing the epoch and clearing the old sessions.
            // Lock order is also switch then peer_status in PeerAttempt::update.
            self.inner.sync_switch.send_modify(|state| {
                state.enabled = enabled;
                state.allow_relay = new_transport.allow_relay;
                state.transport = new_transport;
                state.generation = state.generation.wrapping_add(1);
                self.inner
                    .peer_wakers
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .clear();
                let mut peers = self
                    .inner
                    .peer_status
                    .write()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                for (&peer, status) in peers.iter_mut() {
                    let previous = status.connection();
                    status.active.clear();
                    status.paths.clear();
                    status.live_session = None;
                    status.session_cancel = None;
                    status.last_rtt_ms = None;
                    status.next_retry_ms = None;
                    status.terminal = None;
                    self.emit_peer_change(peer, previous, status.connection());
                }
                let _ = self.inner.event_tx.send(SyncEvent::RegularPathChanged);
            });
        }
        drop(guard);
        if !toggled && blob_limit_increased {
            self.trigger_missing_blobs_for_live_peers();
        }
        self.notify_supervisor();
    }

    pub fn subscribe_sync_switch(&self) -> watch::Receiver<SyncSwitch> {
        self.inner.sync_switch.subscribe()
    }

    pub fn sync_permit(&self) -> Result<SyncPermit, SyncError> {
        let state = self.subscribe_sync_switch();
        let now = state.borrow().clone();
        if !now.enabled {
            return Err(SyncError::Paused);
        }
        Ok(SyncPermit {
            state,
            generation: now.generation,
            transport: now.transport,
        })
    }

    /// 订阅引擎对外推送的同步事件（远端剪贴板到达、设备变更、状态切换、通用剪贴板写回）。
    pub fn subscribe_events(&self) -> broadcast::Receiver<SyncEvent> {
        self.inner.event_tx.subscribe()
    }

    /// 立即唤醒退避中的后台连接任务（例如局域网 mDNS 发现了对端或刚完成配对）。
    pub fn notify_peer_discovered(&self) {
        self.reconnect_all();
    }

    /// 单独唤醒某台受信任设备的拨号任务并清零其退避状态。
    pub fn reconnect_peer(&self, peer: DeviceId) {
        if self.is_peer_live(peer) {
            return;
        }
        self.set_peer_next_retry(peer, None);
        self.wake_peer(peer, true);
        self.notify_supervisor();
    }

    /// 唤醒全部受信任设备的拨号任务并清零退避状态。
    pub fn reconnect_all(&self) {
        {
            let mut peers = self
                .inner
                .peer_status
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            for status in peers.values_mut() {
                status.next_retry_ms = None;
            }
        }
        self.wake_non_live_peers_reset();
        self.notify_supervisor();
    }

    /// 返回该对端最近一次心跳 `Ping`/`Pong` 测得的往返延迟（毫秒）。
    pub fn peer_rtt_ms(&self, peer: DeviceId) -> Option<u32> {
        self.inner
            .peer_status
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(&peer)
            .and_then(|status| status.last_rtt_ms)
    }

    /// 返回该对端在 `Backoff` 期间的下一次重试 Unix 毫秒时间戳。
    pub fn peer_next_retry_ms(&self, peer: DeviceId) -> Option<u64> {
        self.inner
            .peer_status
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(&peer)
            .and_then(|status| status.next_retry_ms)
    }

    /// 覆盖心跳间隔与超时阈值（生产环境保持默认 30s / 10s，仅用于确定性测试缩短等待窗口）。
    #[doc(hidden)]
    pub fn set_keepalive_timings(&self, interval: Duration, timeout: Duration) {
        let mut guard = self
            .inner
            .keepalive_timings
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *guard = (interval, timeout);
    }

    /// 覆盖后台 Blob 拉取退避阶梯（生产环境默认 5s→15s→45s→120s，仅用于确定性测试缩短等待窗口）。
    #[doc(hidden)]
    pub fn set_blob_retry_backoff(&self, schedule: Vec<Duration>) {
        let mut guard = self
            .inner
            .blob_retry_backoff
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *guard = schedule;
    }

    fn blob_retry_schedule(&self) -> Vec<Duration> {
        self.inner
            .blob_retry_backoff
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// 检查某对端是否已记录指定类型的诊断事件（供确定性测试断言）。
    #[doc(hidden)]
    pub fn has_peer_diagnostic(&self, peer: DeviceId, kind: &str) -> bool {
        self.inner
            .peer_status
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(&peer)
            .is_some_and(|status| status.diagnostic_rate.contains_key(kind))
    }

    /// 返回某对端当前活跃 Live 会话数量与唯一主会话的发起方向（供确定性测试断言）。
    #[doc(hidden)]
    pub fn active_live_session_summary(&self, peer: DeviceId) -> (usize, Option<bool>) {
        self.inner
            .peer_status
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(&peer)
            .map_or((0, None), |status| {
                let live_count = status
                    .active
                    .values()
                    .filter(|phase| **phase == PeerConnectionState::Live)
                    .count();
                let is_initiator = status.live_session.as_ref().map(|slot| slot.is_initiator);
                (live_count, is_initiator)
            })
    }

    fn keepalive_timings(&self) -> (Duration, Duration) {
        *self
            .inner
            .keepalive_timings
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn notify_supervisor(&self) {
        self.inner
            .supervisor_wake
            .send_modify(|seq| *seq = seq.wrapping_add(1));
    }

    fn peer_waker(&self, peer: DeviceId) -> Arc<PeerWaker> {
        let mut guard = self
            .inner
            .peer_wakers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard
            .entry(peer)
            .or_insert_with(|| Arc::new(PeerWaker::default()))
            .clone()
    }

    fn wake_peer(&self, peer: DeviceId, reset_backoff: bool) {
        let waker = self
            .inner
            .peer_wakers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(&peer)
            .cloned();
        if let Some(waker) = waker {
            waker.wake(reset_backoff);
        }
    }

    fn wake_non_live_peers_reset(&self) {
        let live_peers: BTreeSet<DeviceId> = {
            let peers = self
                .inner
                .peer_status
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            peers
                .iter()
                .filter(|(_, status)| status.connection() == PeerConnectionState::Live)
                .map(|(&peer, _)| peer)
                .collect()
        };
        let wakers: Vec<Arc<PeerWaker>> = {
            let guard = self
                .inner
                .peer_wakers
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard
                .iter()
                .filter(|(peer, _)| !live_peers.contains(peer))
                .map(|(_, waker)| Arc::clone(waker))
                .collect()
        };
        for waker in wakers {
            waker.wake(true);
        }
    }

    fn is_peer_live(&self, peer: DeviceId) -> bool {
        self.inner
            .peer_status
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(&peer)
            .is_some_and(|status| status.connection() == PeerConnectionState::Live)
    }

    fn set_peer_next_retry(&self, peer: DeviceId, next_retry_ms: Option<u64>) {
        let mut peers = self
            .inner
            .peer_status
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(status) = peers.get_mut(&peer) {
            status.next_retry_ms = next_retry_ms;
        } else if next_retry_ms.is_some() {
            peers.insert(
                peer,
                PeerStatus {
                    next_retry_ms,
                    diagnostic_alias: rand::random(),
                    ..PeerStatus::default()
                },
            );
        }
    }

    fn background_transport(&self) -> Option<Arc<dyn Transport>> {
        self.inner
            .background_transport
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_ref()?
            .upgrade()
    }

    /// 立即断开指定对端的活跃同步会话与缓存的 Blob 连接（例如将该设备设为 `SyncMode::Off` 时）。
    pub fn disconnect_peer(&self, peer: DeviceId) {
        self.cancel_peer_sessions(peer);
    }

    fn cancel_peer_sessions(&self, peer: DeviceId) {
        if let Some(transport) = self.background_transport() {
            transport.evict_peer_connections(peer);
        }
        let mut peers = self
            .inner
            .peer_status
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(status) = peers.get_mut(&peer) {
            let previous = status.connection();
            let path = status.regular_path();
            if let Some(slot) = status.live_session.take() {
                let _ = slot.cancel_tx.send(true);
            }
            // 清除握手中的尝试，阻止查库与进入 Live 之间的旧会话重新登记。
            status.session_cancel = None;
            status.active.clear();
            status.paths.clear();
            status.terminal = None;
            status.next_retry_ms = None;
            status.last_rtt_ms = None;
            status.phase_log(previous);
            self.emit_peer_change(peer, previous, status.connection());
            if path != status.regular_path() {
                let _ = self.inner.event_tx.send(SyncEvent::RegularPathChanged);
            }
        }
    }

    /// 返回当前所有对端的连接状态快照。
    /// Last acknowledged exchange (process-local), and whether the latest
    /// completed attempt failed. Acknowledged does not mean full parity.
    pub fn peer_exchange(&self, peer: DeviceId) -> (Option<u64>, bool) {
        self.inner
            .peer_status
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(&peer)
            .map_or((None, false), |s| {
                (s.last_ack_ms, s.exchange.is_some_and(|(_, failed)| failed))
            })
    }

    pub fn peer_diagnostic_alias(&self, peer: DeviceId) -> Option<String> {
        self.inner
            .peer_status
            .read()
            .ok()?
            .get(&peer)
            .map(|p| format!("{:08x}", p.diagnostic_alias))
    }

    fn log_peer_diagnostic(&self, peer: DeviceId, kind: &'static str) {
        if let Ok(mut peers) = self.inner.peer_status.write() {
            peers
                .entry(peer)
                .or_insert_with(|| PeerStatus {
                    diagnostic_alias: rand::random(),
                    ..PeerStatus::default()
                })
                .diagnostic(kind, "none", None);
        }
    }

    pub fn note_probe_diagnostic(&self, peer: DeviceId, result: Option<bool>) {
        self.log_peer_diagnostic(
            peer,
            match result {
                Some(true) => "probe_reached",
                Some(false) => "probe_unsupported",
                None => "probe_undetermined",
            },
        );
    }

    pub fn peer_last_received(&self, peer: DeviceId) -> Option<u64> {
        self.inner
            .peer_status
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(&peer)
            .and_then(|status| status.last_received_ms)
    }

    /// Coalesced state-only notifications; never clones payload bytes into the settings path.
    pub fn subscribe_receive_activity(&self) -> watch::Receiver<u64> {
        self.inner.receive_activity.subscribe()
    }

    pub fn peer_regular_path(&self, peer: DeviceId) -> RegularPath {
        self.inner
            .peer_status
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(&peer)
            .map_or(RegularPath::Unknown, PeerStatus::regular_path)
    }

    pub fn peer_states(&self) -> BTreeMap<DeviceId, PeerConnectionState> {
        self.inner
            .peer_status
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .iter()
            .map(|(&peer, status)| (peer, status.connection()))
            .collect()
    }

    fn begin_attempt(
        &self,
        permit: &SyncPermit,
        peer: DeviceId,
        phase: PeerConnectionState,
    ) -> Result<PeerAttempt, SyncError> {
        permit
            .if_current(|| {
                let mut peers = self
                    .inner
                    .peer_status
                    .write()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let status = peers.entry(peer).or_insert_with(|| PeerStatus {
                    diagnostic_alias: rand::random(),
                    ..PeerStatus::default()
                });
                let previous = status.connection();
                status.next_id += 1;
                let id = status.next_id;
                status.active.insert(id, phase);
                status.phase_log(previous);
                self.emit_peer_change(peer, previous, status.connection());
                PeerAttempt {
                    engine: self.clone(),
                    permit: permit.clone(),
                    peer,
                    id,
                    started: Instant::now(),
                    reached_live: AtomicBool::new(false),
                    session_cancel: status
                        .session_cancel
                        .get_or_insert_with(|| watch::channel(()).0)
                        .subscribe(),
                }
            })
            .ok_or(SyncError::Paused)
    }

    fn emit_peer_change(
        &self,
        peer: DeviceId,
        previous: PeerConnectionState,
        state: PeerConnectionState,
    ) {
        if previous != state {
            let _ = self
                .inner
                .event_tx
                .send(SyncEvent::PeerStateChanged { peer, state });
        }
    }

    /// 在写线程中按实际去重结果生成信封，提交后才广播。
    pub async fn insert_clip(&self, clip: PreparedClip) -> Result<LocalClipCommit, StoreError> {
        let _guard = self.inner.local_append_lock.lock().await;
        let origin = self.local_id();
        if origin != clip.origin_device {
            tracing::warn!("clip origin device does not match local sync identity");
            return Err(StoreError::EncodeOp);
        }
        let encode: ClipEncoder<OpEnvelope> = Box::new(move |seq, clip, inserted| {
            let hlc = clip.created_hlc;
            let op = if inserted.deduped {
                Op::MetaSet {
                    clip_id: inserted.summary.id,
                    field: MetaField::Touched,
                    value: hlc.to_i64().to_be_bytes().to_vec(),
                }
            } else {
                Self::clip_op(clip, origin)
            };
            Self::encode_local(origin, seq, hlc, op)
        });
        let (inserted, env) = self
            .inner
            .store
            .insert_local(clip, self.config().enabled.then_some(encode))
            .await?;
        let synced = env.is_some();
        if let Some(env) = env {
            self.broadcast_committed(env);
        }
        Ok(LocalClipCommit { inserted, synced })
    }

    /// 与远端接收共用时钟，避免本机物理时钟落后导致取消置顶或元数据清空失效。
    pub async fn change_meta(
        &self,
        id: ClipId,
        change: LocalMeta,
        now_ms: u64,
    ) -> Result<LocalMetaCommit, SyncError> {
        let _guard = self.inner.local_append_lock.lock().await;
        let origin = self.local_id();
        let hlc = self
            .inner
            .clock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .tick(now_ms)
            .map_err(|e| SyncError::Clock(e.to_string()))?;
        let normalized = match change {
            LocalMeta::Title(raw) => LocalMeta::Title(normalize_clip_title(raw.as_deref())),
            LocalMeta::Board(raw) => LocalMeta::Board(normalize_clip_board(raw.as_deref())),
            other => other,
        };
        let (field, value) = match &normalized {
            LocalMeta::Pinned(p) => (MetaField::Pinned, vec![u8::from(*p)]),
            LocalMeta::Deleted => (MetaField::Deleted, vec![1]),
            LocalMeta::Touched => (MetaField::Touched, hlc.to_i64().to_be_bytes().to_vec()),
            LocalMeta::Title(t) => (
                MetaField::Title,
                t.as_deref().unwrap_or("").as_bytes().to_vec(),
            ),
            LocalMeta::Board(b) => (
                MetaField::Board,
                b.as_deref().unwrap_or("").as_bytes().to_vec(),
            ),
        };
        let encode: OpEncoder<OpEnvelope> = Box::new(move |seq| {
            Self::encode_local(
                origin,
                seq,
                hlc,
                Op::MetaSet {
                    clip_id: id,
                    field,
                    value,
                },
            )
        });
        let (won, env) = self
            .inner
            .store
            .change_local_meta(
                id,
                normalized,
                hlc,
                origin,
                self.config().enabled.then_some(encode),
            )
            .await?;
        let synced = env.is_some();
        if let Some(env) = env {
            self.broadcast_committed(env);
        }
        Ok(LocalMetaCommit { won, synced })
    }

    /// 刷新某条记录的 `touched` 与 `sort_hlc` 并写入同步 `oplog`，使其在历史流中浮回第 1 位。
    pub async fn touch_clip(&self, id: ClipId, now_ms: u64) -> Result<LocalMetaCommit, SyncError> {
        self.change_meta(id, LocalMeta::Touched, now_ms).await
    }

    /// 设置或清空备注名并同步写入 `MetaField::Title`。
    pub async fn set_title(
        &self,
        id: ClipId,
        title: Option<&str>,
        now_ms: u64,
    ) -> Result<LocalMetaCommit, SyncError> {
        self.change_meta(id, LocalMeta::Title(normalize_clip_title(title)), now_ms)
            .await
    }

    /// 设置或清空所属自定义分组并同步写入 `MetaField::Board`。
    pub async fn set_board(
        &self,
        id: ClipId,
        board: Option<&str>,
        now_ms: u64,
    ) -> Result<LocalMetaCommit, SyncError> {
        self.change_meta(id, LocalMeta::Board(normalize_clip_board(board)), now_ms)
            .await
    }

    /// 批量重命名分组：为原分组下每条活跃记录逐条写入 `MetaSet { field: Board, value: to }`，确保多设备最终一致。
    pub async fn rename_board(
        &self,
        from: &str,
        to: &str,
        now_ms: u64,
    ) -> Result<usize, SyncError> {
        let Some(from_norm) = normalize_clip_board(Some(from)) else {
            return Ok(0);
        };
        let Some(to_norm) = normalize_clip_board(Some(to)) else {
            return Ok(0);
        };
        if from_norm == to_norm {
            return Ok(0);
        }
        let ids = self.inner.store.clip_ids_in_board(&from_norm).await?;
        let mut updated = 0usize;
        for id in ids {
            if self
                .change_meta(id, LocalMeta::Board(Some(to_norm.clone())), now_ms)
                .await?
                .won
            {
                updated += 1;
            }
        }
        Ok(updated)
    }

    /// 批量删除分组：仅清空受影响记录的 `board`（逐条写 `MetaSet { field: Board, value: [] }`），绝不删除卡片。
    pub async fn clear_board(&self, board: &str, now_ms: u64) -> Result<usize, SyncError> {
        let Some(board_norm) = normalize_clip_board(Some(board)) else {
            return Ok(0);
        };
        let ids = self.inner.store.clip_ids_in_board(&board_norm).await?;
        let mut updated = 0usize;
        for id in ids {
            if self
                .change_meta(id, LocalMeta::Board(None), now_ms)
                .await?
                .won
            {
                updated += 1;
            }
        }
        Ok(updated)
    }

    /// 将一条本机新入库的剪贴记录写入 `oplog` 并广播给在线对端。
    pub async fn record_local_clip(&self, clip: &PreparedClip) -> Result<OpEnvelope, SyncError> {
        self.sync_permit()?;
        self.append_and_broadcast_local_op(clip.created_hlc, Self::clip_op(clip, self.local_id()))
            .await
    }

    fn clip_op(clip: &PreparedClip, origin: DeviceId) -> Op {
        let formats = clip
            .formats
            .iter()
            .map(|f| {
                if f.bytes.len() < INLINE_THRESHOLD_BYTES {
                    FormatManifest::Inline {
                        mime: f.mime.clone(),
                        bytes: f.bytes.clone(),
                    }
                } else {
                    FormatManifest::Blob {
                        mime: f.mime.clone(),
                        hash: ContentHash::compute(&f.bytes),
                        size: f.bytes.len() as u64,
                    }
                }
            })
            .collect();

        Op::ClipAdded {
            id: clip.id,
            content_hash: clip.content_hash,
            origin_device: origin,
            created_hlc: clip.created_hlc,
            kind: clip.kind,
            preview_text: clip.preview_text.clone(),
            source_app: clip.source_app.clone(),
            total_size: clip.total_size,
            formats,
        }
    }

    /// 记录本地元数据变更（置顶 / 删除墓碑 / 再次复制 `touched`）并广播。
    pub async fn record_local_meta(
        &self,
        clip_id: ClipId,
        field: MetaField,
        value: Vec<u8>,
        hlc: Hlc,
    ) -> Result<Option<OpEnvelope>, SyncError> {
        if !self.config().enabled || self.inner.store.is_local_restore(clip_id).await? {
            return Ok(None);
        }
        let op = Op::MetaSet {
            clip_id,
            field,
            value,
        };
        self.append_and_broadcast_local_op(hlc, op).await.map(Some)
    }

    /// 配对成功后，由已信任本机签名并写入一条 `DeviceAdded` 成员 Op（随同步传播给组内其他设备）。
    pub async fn record_device_added(
        &self,
        device: DeviceInfo,
        now_ms: u64,
    ) -> Result<OpEnvelope, SyncError> {
        if self.removing(device.device_id) {
            return Err(SyncError::Paused);
        }
        let _guard = self.inner.membership_lock.lock().await;
        if self.removing(device.device_id) {
            return Err(SyncError::Paused);
        }
        let hlc = self.membership_tick(device.device_id, now_ms).await?;
        let peer = device.device_id;
        self.inner
            .store
            .upsert_device(DeviceRecord {
                device_id: device.device_id,
                name: device.name.clone(),
                platform: device.platform.clone(),
                trusted: true,
                sync_mode: SyncMode::Both,
                added_by: Some(self.local_id()),
                added_hlc: Some(hlc),
                last_seen_ms: Some(now_ms),
                last_direct_addrs: Vec::new(),
                last_relay_url: None,
                manual_direct_addrs: Vec::new(),
            })
            .await?;

        let signature = self.inner.identity.sign_device_added(&device, hlc);
        let op = Op::DeviceAdded {
            device,
            signer: self.local_id(),
            signature,
        };
        let env = self.append_and_broadcast_local_op(hlc, op).await?;
        if let Some(transport) = self.background_transport() {
            transport.allow_peer_connections(peer);
        }
        let _ = self.inner.event_tx.send(SyncEvent::DeviceListChanged);
        Ok(env)
    }

    /// 判断指定对端当前是否正处于设备移除流程中（用于上层锁外移除时阻断并发配置/修改）。
    pub fn is_removing(&self, peer: DeviceId) -> bool {
        self.removing(peer)
    }

    /// 登记目标设备的移除租约，阻断该设备在 250ms 广播刷新窗口内收发配置或被并发操作。
    /// 若调用方在调用 [`Self::finish_device_removal`] 前提前返回，租约 `Drop` 会自动清理标记。
    pub fn begin_device_removal(&self, target: DeviceId) -> Result<DeviceRemovalLease, SyncError> {
        if target == self.local_id() {
            return Err(SyncError::Pairing("cannot remove self".into()));
        }
        let inserted = self
            .inner
            .removing
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(target);
        if !inserted {
            return Err(SyncError::Pairing(
                "device removal already in progress".into(),
            ));
        }
        Ok(DeviceRemovalLease {
            engine: self.clone(),
            target,
        })
    }

    /// 在不持有外部配置锁与地址锁的前提下完成成员移除（含在线对端 250ms 广播刷新等待与数据库撤销）。
    pub async fn finish_device_removal(
        &self,
        lease: DeviceRemovalLease,
        now_ms: u64,
    ) -> Result<OpEnvelope, SyncError> {
        if !Arc::ptr_eq(&self.inner, &lease.engine.inner) {
            return Err(SyncError::Pairing("foreign removal lease".into()));
        }
        let engine = self.clone();
        // Finish revocation even if the initiating IPC is cancelled during the flush.
        tokio::spawn(async move {
            let _lease = lease;
            let _guard = engine.inner.membership_lock.lock().await;
            engine.remove_member(_lease.target, now_ms).await
        })
        .await
        .map_err(|_| SyncError::Pairing("removal interrupted".into()))?
    }

    /// 移除设备并签名广播 `DeviceRemoved` 成员 Op。
    pub async fn record_device_removed(
        &self,
        target: DeviceId,
        now_ms: u64,
    ) -> Result<OpEnvelope, SyncError> {
        let lease = self.begin_device_removal(target)?;
        self.finish_device_removal(lease, now_ms).await
    }

    fn removing(&self, peer: DeviceId) -> bool {
        self.inner
            .removing
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .contains(&peer)
    }

    async fn remove_member(&self, target: DeviceId, now_ms: u64) -> Result<OpEnvelope, SyncError> {
        let hlc = self.membership_tick(target, now_ms).await?;
        let live = self.is_peer_live(target);
        let signature = self.inner.identity.sign_device_removed(target, hlc);
        let op = Op::DeviceRemoved {
            device_id: target,
            signer: self.local_id(),
            signature,
        };
        let env = self.append_and_broadcast_local_op(hlc, op).await?;
        if live {
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
        if self.inner.store.remove_device_at(target, hlc).await? {
            self.cancel_peer_sessions(target);
        }
        self.notify_supervisor();
        let _ = self.inner.event_tx.send(SyncEvent::DeviceListChanged);
        Ok(env)
    }

    /// 校验、按序缓存并幂等应用一条远端 Op 信封（见 sync-design.md §4.3）。
    pub async fn apply_envelope(
        &self,
        env: OpEnvelope,
        now_ms: u64,
    ) -> Result<ApplyOutcome, SyncError> {
        self.apply_envelope_inner(env, now_ms, None).await
    }

    async fn apply_envelope_inner(
        &self,
        env: OpEnvelope,
        now_ms: u64,
        mut defer_self_revocation: Option<&mut BTreeMap<DeviceId, Hlc>>,
    ) -> Result<ApplyOutcome, SyncError> {
        // 1. 信任与签名校验：来源设备必须已在可信列表，或是由已信任设备签名的成员变更 Op
        self.verify_envelope_trust(&env).await?;

        // 2. 保证同一 origin 按 seq 严格连续应用，防止版本向量出现空洞
        let current_vv = self.inner.store.version_vector().await?;
        let expected_seq = current_vv.get(&env.origin).copied().unwrap_or(0) + 1;

        if env.seq < expected_seq {
            return Ok(ApplyOutcome::AlreadyApplied);
        }
        if env.seq > expected_seq {
            let mut buf = self
                .inner
                .out_of_order
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let slot = buf.entry(env.origin).or_default();
            // 防止恶意或故障节点撑爆乱序缓存
            if slot.len() < 1_024 {
                slot.insert(env.seq, env);
            }
            return Ok(ApplyOutcome::Buffered);
        }

        // 3. 顺序应用当前 Op，并连带排空后续已经连续到齐的缓存 Op
        let origin = env.origin;
        self.apply_in_order(env, now_ms, defer_self_revocation.as_deref_mut())
            .await?;

        let mut next_seq = expected_seq + 1;
        loop {
            let next_env = {
                let mut buf = self
                    .inner
                    .out_of_order
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let found = buf.get_mut(&origin).and_then(|m| m.remove(&next_seq));
                if buf.get(&origin).is_some_and(BTreeMap::is_empty) {
                    buf.remove(&origin);
                }
                found
            };
            let Some(queued) = next_env else {
                break;
            };
            if let Err(err) = self.verify_envelope_trust(&queued).await {
                let _ = err;
                tracing::warn!("dropped buffered untrusted op");
                break;
            }
            self.apply_in_order(queued, now_ms, defer_self_revocation.as_deref_mut())
                .await?;
            next_seq += 1;
        }

        Ok(ApplyOutcome::Applied)
    }

    /// Run one exchange and wait for opportunistic attachments (deterministic callers).
    pub async fn sync_once_with_peer(
        &self,
        transport: Arc<dyn Transport>,
        peer: DeviceId,
    ) -> Result<usize, SyncError> {
        self.sync_once_inner(transport, peer, true).await
    }

    /// Finish a user-requested round at the record ACK; images catch up independently.
    pub async fn sync_records_with_peer(
        &self,
        transport: Arc<dyn Transport>,
        peer: DeviceId,
    ) -> Result<usize, SyncError> {
        self.sync_once_inner(transport, peer, false).await
    }

    async fn sync_once_inner(
        &self,
        transport: Arc<dyn Transport>,
        peer: DeviceId,
        wait_for_images: bool,
    ) -> Result<usize, SyncError> {
        let permit = self.sync_permit()?;
        permit
            .run(async {
                self.require_enabled_peer(peer).await?;
                let attempt = self.begin_attempt(&permit, peer, PeerConnectionState::Connecting)?;
                let exchange = async {
                    let mut session = transport.connect(peer).await?;
                    self.run_catchup_handshake(&mut *session, peer, true, &attempt)
                        .await
                };
                let result = if wait_for_images {
                    exchange.await
                } else {
                    tokio::time::timeout(MANUAL_EXCHANGE_TIMEOUT, exchange)
                        .await
                        .unwrap_or_else(|_| {
                            Err(SyncError::Transport(crate::error::TransportError::Io(
                                "record exchange timed out".to_owned(),
                            )))
                        })
                };
                match result {
                    Ok((applied, true, _)) => {
                        if wait_for_images {
                            let _ = self.fetch_missing_blobs_from(&transport, peer).await;
                        } else {
                            self.queue_missing_blobs(transport, peer, permit.clone());
                        }
                        Ok(applied)
                    }
                    Ok((applied, false, _)) => Ok(applied),
                    Err(error) => {
                        attempt.exchange(false);
                        attempt.finish(PeerConnectionState::Backoff);
                        Err(error)
                    }
                }
            })
            .await?
    }

    fn queue_missing_blobs(
        &self,
        transport: Arc<dyn Transport>,
        peer: DeviceId,
        permit: SyncPermit,
    ) {
        let Some(Some((job_id, mut wake_rx))) = permit.if_current(|| {
            let mut jobs = self
                .inner
                .blob_jobs
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(job) = jobs.get_mut(&peer)
                && job.generation == permit.generation
            {
                job.pending_rerun = true;
                job.transport = Arc::clone(&transport);
                job.wake_tx.send_modify(|n| *n = n.wrapping_add(1));
                return None;
            }
            let job_id = self.inner.next_blob_job_id.fetch_add(1, Ordering::Relaxed);
            let (wake_tx, wake_rx) = watch::channel(0u64);
            jobs.insert(
                peer,
                BlobJobState {
                    job_id,
                    pending_rerun: false,
                    transport: Arc::clone(&transport),
                    generation: permit.generation,
                    wake_tx,
                },
            );
            Some((job_id, wake_rx))
        }) else {
            return;
        };

        let engine = self.clone();
        tokio::spawn(async move {
            let _guard = BlobJobGuard {
                engine: engine.clone(),
                peer,
                job_id,
            };
            let mut cur_transport = transport;
            let mut retry_idx = 0usize;

            loop {
                let stats = match permit
                    .run(engine.fetch_missing_blobs_from(&cur_transport, peer))
                    .await
                {
                    Ok(Ok(stats)) => stats,
                    _ => break,
                };

                // 若拉取过程中收到了新 Push 或重连请求，立刻以最新 transport 重置退避并开拉
                let pending = {
                    let mut jobs = engine
                        .inner
                        .blob_jobs
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    if let Some(job) = jobs.get_mut(&peer)
                        && job.job_id == job_id
                        && job.pending_rerun
                    {
                        job.pending_rerun = false;
                        Some(Arc::clone(&job.transport))
                    } else {
                        None
                    }
                };
                if let Some(next_transport) = pending {
                    cur_transport = next_transport;
                    retry_idx = 0;
                    continue;
                }

                // 若本轮存在可重试的拉取失败项，按有界退避阶梯重试，避免跨网抖动导致永久 present = 0
                let schedule = engine.blob_retry_schedule();
                if stats.failed > 0 && retry_idx < schedule.len() {
                    if !engine.peer_allows_recv(peer).await.unwrap_or(false) {
                        break;
                    }
                    let delay = schedule[retry_idx];
                    retry_idx += 1;
                    let _ = wake_rx.borrow_and_update();
                    tokio::select! {
                        biased;
                        _ = permit.cancelled() => break,
                        res = wake_rx.changed() => {
                            if res.is_err() {
                                break;
                            }
                            let next = {
                                let mut jobs = engine
                                    .inner
                                    .blob_jobs
                                    .lock()
                                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                                if let Some(job) = jobs.get_mut(&peer)
                                    && job.job_id == job_id
                                    && job.pending_rerun
                                {
                                    job.pending_rerun = false;
                                    Some(Arc::clone(&job.transport))
                                } else {
                                    None
                                }
                            };
                            if let Some(next_transport) = next {
                                cur_transport = next_transport;
                            }
                            retry_idx = 0;
                            continue;
                        }
                        _ = tokio::time::sleep(delay) => {
                            if !engine.peer_allows_recv(peer).await.unwrap_or(false) {
                                break;
                            }
                            continue;
                        }
                    }
                }

                // 没有失败项或已达最大重试轮数：退出前再检查一次锁内是否有新到达的 rerun 请求
                let next = {
                    let mut jobs = engine
                        .inner
                        .blob_jobs
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    if let Some(job) = jobs.get_mut(&peer)
                        && job.job_id == job_id
                        && job.pending_rerun
                    {
                        job.pending_rerun = false;
                        Some(Arc::clone(&job.transport))
                    } else {
                        if jobs.get(&peer).is_some_and(|j| j.job_id == job_id) {
                            jobs.remove(&peer);
                        }
                        None
                    }
                };
                let Some(next) = next else { break };
                cur_transport = next;
                retry_idx = 0;
            }
        });
    }

    /// 按需向当前在线且允许接收的对端补拉指定剪贴记录缺失的 Blob（含同 hash 并发合并去重）。
    /// 返回 `Ok(true)` 表示全部缺失 Blob 已补齐（或原本就不缺）；`Ok(false)` 表示对端不可达或超时仍有缺失。
    pub async fn fetch_clip_missing_blobs(
        &self,
        transport: Arc<dyn Transport>,
        clip_id: ClipId,
        timeout: Duration,
    ) -> Result<bool, SyncError> {
        let missing = self.inner.store.missing_blobs_for_clip(clip_id).await?;
        if missing.is_empty() {
            return Ok(true);
        }
        let Ok(permit) = self.sync_permit() else {
            return Ok(false);
        };
        let local_id = self.local_id();
        let peers: Vec<DeviceId> = self
            .inner
            .store
            .list_devices()
            .await?
            .into_iter()
            .filter(|dev| {
                dev.device_id != local_id
                    && dev.trusted
                    && dev.sync_mode.allows_recv()
                    && !self.removing(dev.device_id)
                    && self.is_peer_live(dev.device_id)
            })
            .map(|dev| dev.device_id)
            .collect();
        if peers.is_empty() {
            return Ok(false);
        }

        let _ = permit
            .run(tokio::time::timeout(timeout, async {
                for hash in missing {
                    let _ = self
                        .fetch_single_blob_coalesced(&transport, &peers, hash)
                        .await;
                }
            }))
            .await;

        Ok(self
            .inner
            .store
            .missing_blobs_for_clip(clip_id)
            .await?
            .is_empty())
    }

    async fn fetch_single_blob_coalesced(
        &self,
        transport: &Arc<dyn Transport>,
        peers: &[DeviceId],
        hash: ContentHash,
    ) -> bool {
        if self
            .inner
            .store
            .read_blob(hash)
            .await
            .ok()
            .flatten()
            .is_some()
        {
            return true;
        }

        enum Role {
            Leader(InflightBlobGuard),
            Follower(watch::Receiver<Option<bool>>),
        }

        let role = {
            let mut inflight = self
                .inner
                .inflight_blob_fetches
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(existing) = inflight.get(&hash) {
                Role::Follower(existing.clone())
            } else {
                let (tx, rx) = watch::channel(None);
                inflight.insert(hash, rx);
                Role::Leader(InflightBlobGuard {
                    engine: self.clone(),
                    hash,
                    tx,
                    succeeded: false,
                })
            }
        };

        match role {
            Role::Follower(mut rx) => rx
                .wait_for(|done| done.is_some())
                .await
                .ok()
                .and_then(|v| *v)
                .unwrap_or(false),
            Role::Leader(mut guard) => {
                // 拿到 leader 身份后再快速复查一次磁盘，避免刚好与后台落盘擦肩
                if self
                    .inner
                    .store
                    .read_blob(hash)
                    .await
                    .ok()
                    .flatten()
                    .is_some()
                {
                    guard.succeed();
                    return true;
                }
                for &peer in peers {
                    if !self.peer_allows_recv(peer).await.unwrap_or(false) {
                        continue;
                    }
                    let Ok(bytes) = transport.fetch_blob(peer, hash).await else {
                        self.log_peer_diagnostic(peer, "attachment_failed");
                        continue;
                    };
                    if !self.peer_allows_recv(peer).await.unwrap_or(false) {
                        continue;
                    }
                    if self.store_fetched_blob(hash, bytes).await.is_ok() {
                        self.log_peer_diagnostic(peer, "attachment_applied");
                        guard.succeed();
                        return true;
                    }
                    self.log_peer_diagnostic(peer, "attachment_failed");
                }
                false
            }
        }
    }

    async fn store_fetched_blob(&self, hash: ContentHash, bytes: Vec<u8>) -> Result<(), SyncError> {
        self.inner.store.put_blob(hash, bytes).await?;
        let _ = self.inner.event_tx.send(SyncEvent::BlobArrived { hash });
        self.on_blob_arrived_for_universal(hash).await;
        Ok(())
    }

    /// 处理一条已建立的同步会话：握手 → 差量追赶 → 自动拉取 Blob → 实时 `Push` + `Ping`/`Pong`。
    pub async fn handle_session(
        &self,
        session: Box<dyn Session>,
        transport: Arc<dyn Transport>,
        is_initiator: bool,
    ) -> Result<(), SyncError> {
        let permit = self.sync_permit()?;
        self.handle_session_with_permit(session, transport, is_initiator, &permit)
            .await
    }

    async fn handle_session_with_permit(
        &self,
        session: Box<dyn Session>,
        transport: Arc<dyn Transport>,
        is_initiator: bool,
        permit: &SyncPermit,
    ) -> Result<(), SyncError> {
        let peer = session.peer_id();
        permit
            .run(async {
                self.require_enabled_peer(peer).await?;
                let attempt = self.begin_attempt(permit, peer, PeerConnectionState::Handshaking)?;
                match self
                    .run_live_attempt(session, transport, is_initiator, &attempt)
                    .await?
                {
                    LiveExit::KeepaliveTimeout => Err(SyncError::Transport(TransportError::Io(
                        "keepalive timeout".to_owned(),
                    ))),
                    LiveExit::Normal | LiveExit::Superseded => Ok(()),
                }
            })
            .await?
    }

    async fn run_live_attempt(
        &self,
        session: Box<dyn Session>,
        transport: Arc<dyn Transport>,
        is_initiator: bool,
        attempt: &PeerAttempt,
    ) -> Result<LiveExit, SyncError> {
        let mut cancelled = attempt.session_cancel.clone();
        let result = tokio::select! {
            biased;
            _ = cancelled.changed() => return Err(SyncError::Paused),
            result = self.handle_active_session(session, transport, is_initiator, attempt) => result,
        };
        match &result {
            Ok(LiveExit::Superseded) => {
                // 败者会话已在赢家裁决时脱离 active，不触发 exchange(false) 或 Backoff
            }
            Ok(LiveExit::KeepaliveTimeout) => {
                attempt.finish(PeerConnectionState::Backoff);
                // 无论超时发生在出站还是入站会话，都立刻唤醒独立拨号任务并重置退避
                self.wake_peer(attempt.peer, true);
            }
            Ok(LiveExit::Normal) => {}
            Err(err) if !matches!(err, SyncError::UntrustedDevice(_) | SyncError::Paused) => {
                attempt.exchange(false);
                attempt.finish(PeerConnectionState::Backoff);
            }
            Err(_) => {}
        }
        result
    }

    async fn apply_received_clip_or_meta(
        &self,
        attempt: &PeerAttempt,
        op: OpEnvelope,
        defer_self_revocation: Option<&mut BTreeMap<DeviceId, Hlc>>,
    ) -> Result<ApplyOutcome, SyncError> {
        let self_contained = matches!(&op.op, Op::ClipAdded{formats,..}
            if !formats.is_empty() && formats.iter().all(|fmt|matches!(fmt,FormatManifest::Inline{bytes,..} if !bytes.is_empty())));
        let when = current_unix_ms();
        let result = self
            .apply_envelope_inner(op, when, defer_self_revocation)
            .await?;
        if self_contained && result == ApplyOutcome::Applied {
            attempt.note_receive(when);
        }
        Ok(result)
    }

    // A send-only peer may have skipped earlier clipboard sequences. Honour a
    // directly signed revocation without advancing the version vector over gaps.
    async fn direct_revocation(&self, peer: DeviceId, env: &OpEnvelope) -> Result<bool, SyncError> {
        if env.origin != peer
            || !matches!(&env.op, Op::DeviceRemoved { signer, device_id, .. }
            if *signer == peer && *device_id == self.local_id())
        {
            return Ok(false);
        }
        self.require_enabled_peer(peer).await?;
        let next = self
            .inner
            .store
            .version_vector()
            .await?
            .get(&peer)
            .copied()
            .unwrap_or(0)
            + 1;
        if env.seq > next {
            self.verify_envelope_trust(env).await?;
            if self.inner.store.remove_device_at(peer, env.hlc).await? {
                self.cancel_peer_sessions(peer);
                let _ = self.inner.event_tx.send(SyncEvent::DeviceListChanged);
                self.notify_supervisor();
            }
        }
        Ok(env.seq == next)
    }

    async fn handle_active_session(
        &self,
        mut session: Box<dyn Session>,
        transport: Arc<dyn Transport>,
        is_initiator: bool,
        attempt: &PeerAttempt,
    ) -> Result<LiveExit, SyncError> {
        let peer = session.peer_id();
        self.require_enabled_peer(peer).await?;
        // 在取差量快照前订阅，覆盖最后一批 Ops 与进入 Live 之间的提交。
        // 两条路径重叠的事件由对端按 (origin, seq) 幂等处理。
        let mut local_rx = self.inner.local_op_tx.subscribe();
        let (_, receives_images, mut peer_vv) = self
            .run_catchup_handshake(&mut *session, peer, is_initiator, attempt)
            .await?;
        let _ = self
            .inner
            .store
            .touch_device_seen(peer, current_unix_ms())
            .await;

        self.require_enabled_peer(peer).await?;
        let mut path_rx = session.watch_regular_path();
        if let Some(rx) = path_rx.as_mut() {
            attempt.path(*rx.borrow_and_update());
        }
        let Some(mut cancel_rx) = attempt.enter_live(is_initiator)? else {
            return Ok(LiveExit::Superseded);
        };
        if receives_images {
            self.queue_missing_blobs(transport.clone(), peer, attempt.permit.clone());
        }
        let (keepalive_interval, ping_pong_timeout) = self.keepalive_timings();
        let mut ping_interval = tokio::time::interval(keepalive_interval);
        ping_interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        ping_interval.tick().await;
        let mut pending_ping_sent: Option<Instant> = None;
        let ping_deadline = tokio::time::sleep(ping_pong_timeout);
        tokio::pin!(ping_deadline);

        loop {
            // 先裁决已到期心跳。其余就绪分支公平竞争，持续收包不能饿死发包或路径更新。
            if *cancel_rx.borrow() {
                return Ok(LiveExit::Superseded);
            }
            if pending_ping_sent.is_some()
                && tokio::time::Instant::now() >= ping_deadline.deadline()
            {
                self.log_peer_diagnostic(peer, "keepalive_timeout");
                return Ok(LiveExit::KeepaliveTimeout);
            }
            tokio::select! {
                changed = cancel_rx.changed() => {
                    if !attempt.permit.is_current() {
                        return Err(SyncError::Paused);
                    }
                    if changed.is_err() || *cancel_rx.borrow_and_update() {
                        return Ok(LiveExit::Superseded);
                    }
                }
                incoming = session.recv() => {
                    let Some(msg) = incoming? else {
                        return Ok(LiveExit::Normal);
                    };
                    match msg {
                        SyncMsg::Push { op } => {
                            if self.direct_revocation(peer, &op).await? || self.peer_allows_recv(peer).await? {
                                if let Err(err) = self.apply_received_clip_or_meta(attempt, op, None).await {
                                    let _ = err;
                                    self.log_peer_diagnostic(peer, "content_rejected");
                                }
                                self.queue_missing_blobs(
                                    transport.clone(),
                                    peer,
                                    attempt.permit.clone(),
                                );
                            }
                        }
                        SyncMsg::Ops { ops, has_more } => {
                            if !ops.is_empty() && self.peer_allows_recv(peer).await? {
                                for op in ops {
                                    if !self.peer_allows_recv(peer).await? { break; }
                                    if let Err(err) = self.apply_received_clip_or_meta(attempt, op, None).await {
                                        let _ = err;
                                        self.log_peer_diagnostic(peer, "content_rejected");
                                    }
                                }
                                if !has_more {
                                    let vv = VersionVector::from_map(self.inner.store.version_vector().await?);
                                    session.send(SyncMsg::Ack { vv }).await?;
                                }
                                self.queue_missing_blobs(
                                    transport.clone(),
                                    peer,
                                    attempt.permit.clone(),
                                );
                            }
                        }
                        SyncMsg::Ack { vv } => {
                            peer_vv = vv;
                            if self.peer_allows_send(peer).await? {
                                self.send_missing_ops(
                                    &mut *session,
                                    peer,
                                    &peer_vv,
                                    OpsSendMode::Live,
                                )
                                .await?;
                            }
                        }
                        SyncMsg::Ping => {
                            session.send(SyncMsg::Pong).await?;
                        }
                        SyncMsg::Pong => {
                            if let Some(sent_at) = pending_ping_sent.take() {
                                let rtt_ms =
                                    sent_at.elapsed().as_millis().min(u32::MAX as u128) as u32;
                                attempt.note_rtt(rtt_ms);
                            }
                        }
                        SyncMsg::Hello { .. } => {}
                    }
                }
                _ = &mut ping_deadline, if pending_ping_sent.is_some() => {
                    self.log_peer_diagnostic(peer, "keepalive_timeout");
                    return Ok(LiveExit::KeepaliveTimeout);
                }
                path = async {
                    let Some(rx) = path_rx.as_mut() else { return std::future::pending().await; };
                    if rx.changed().await.is_err() { return None; }
                    Some(*rx.borrow_and_update())
                } => {
                    attempt.path(path.unwrap_or_default());
                    if path.is_none() { path_rx = None; }
                }
                _ = ping_interval.tick(), if pending_ping_sent.is_none() => {
                    session.send(SyncMsg::Ping).await?;
                    pending_ping_sent = Some(Instant::now());
                    ping_deadline
                        .as_mut()
                        .reset(tokio::time::Instant::now() + ping_pong_timeout);
                }
                local = local_rx.recv() => {
                    match local {
                        Ok(op) => {
                            if matches!(&op.op, Op::DeviceRemoved { device_id, .. } if *device_id == peer)
                                || self.peer_allows_send(peer).await? {
                                session.send(SyncMsg::Push { op }).await?;
                            }
                        }
                        Err(broadcast::error::RecvError::Lagged(_)) => {
                            // 先重新订阅再按 peer_vv 补发缺口：避免重推已包含在差量里的旧积压，同时覆盖补发期间的新提交。
                            local_rx = self.inner.local_op_tx.subscribe();
                            if self.peer_allows_send(peer).await? {
                                self.send_missing_ops(
                                    &mut *session,
                                    peer,
                                    &peer_vv,
                                    OpsSendMode::Live,
                                )
                                .await?;
                            }
                        }
                        Err(broadcast::error::RecvError::Closed) => break,
                    }
                }
            }
        }

        Ok(LiveExit::Normal)
    }

    /// 启动后台常驻同步任务：接收远端入站会话，并由轻量监督任务为每台已信任设备维护独立拨号任务与独立退避。
    pub fn spawn_background(
        self,
        transport: Arc<dyn Transport>,
        transport_permit: SyncPermit,
    ) -> Vec<tokio::task::JoinHandle<()>> {
        *self
            .inner
            .background_transport
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(Arc::downgrade(&transport));
        let accept_engine = self.clone();
        let accept_transport = Arc::clone(&transport);
        let accept_permit = transport_permit.clone();
        let accept_task = tokio::spawn(async move {
            loop {
                match accept_permit.run(accept_transport.accept()).await {
                    Ok(Ok(session)) => {
                        let eng = accept_engine.clone();
                        let tr = Arc::clone(&accept_transport);
                        let permit = accept_permit.clone();
                        tokio::spawn(async move {
                            let peer = session.peer_id();
                            if let Err(err) = eng
                                .handle_session_with_permit(session, tr, false, &permit)
                                .await
                            {
                                let _ = err;
                                eng.log_peer_diagnostic(peer, "session_ended");
                            }
                        });
                    }
                    Err(_) => break,
                    Ok(Err(err)) => {
                        let _ = err;
                        tracing::warn!("sync transport accept loop ended");
                        break;
                    }
                }
            }
        });

        let supervisor_engine = self;
        let supervisor_task = tokio::spawn(async move {
            let mut dialers: BTreeMap<DeviceId, ManagedDialer> = BTreeMap::new();
            let mut wake_rx = supervisor_engine.inner.supervisor_wake.subscribe();
            let mut event_rx = supervisor_engine.inner.event_tx.subscribe();

            loop {
                if !transport_permit.is_current() {
                    break;
                }
                // 先记录当前唤醒版本，再查库，杜绝查库期间丢失唤醒信号
                let _ = wake_rx.borrow_and_update();

                let Ok(devices) = supervisor_engine.inner.store.list_devices().await else {
                    // 暂时读库失败不等于所有设备都已删除。
                    tokio::select! {
                        _ = transport_permit.cancelled() => return,
                        _ = tokio::time::sleep(Duration::from_secs(1)) => continue,
                    }
                };
                let local_id = supervisor_engine.local_id();
                let eligible: BTreeSet<DeviceId> = devices
                    .into_iter()
                    .filter(|dev| {
                        dev.trusted && dev.sync_mode != SyncMode::Off && dev.device_id != local_id
                    })
                    .map(|dev| dev.device_id)
                    .collect();

                // 查库期间可能已重建传输。代际核验与共享状态变更必须在同一读锁内。
                let Some(()) = transport_permit.if_current(|| {
                    dialers.retain(|&peer, _| {
                        if eligible.contains(&peer) {
                            return true;
                        }
                        supervisor_engine
                            .inner
                            .peer_wakers
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                            .remove(&peer);
                        supervisor_engine.cancel_peer_sessions(peer);
                        false
                    });
                    for peer in eligible {
                        if dialers.get(&peer).is_some_and(|m| !m.handle.is_finished()) {
                            continue;
                        }
                        transport.allow_peer_connections(peer);
                        let waker = supervisor_engine.peer_waker(peer);
                        let eng = supervisor_engine.clone();
                        let tr = Arc::clone(&transport);
                        let permit = transport_permit.clone();
                        let handle = tokio::spawn(async move {
                            run_peer_dialer(eng, tr, permit, peer, waker).await;
                        });
                        dialers.insert(peer, ManagedDialer { handle });
                    }
                }) else {
                    return;
                };

                // 纯事件驱动等待设备列表变化或唤醒信号，保持 0% 空闲 CPU
                loop {
                    tokio::select! {
                        biased;
                        _ = transport_permit.cancelled() => return,
                        res = wake_rx.changed() => {
                            if res.is_err() {
                                return;
                            }
                            break;
                        }
                        ev = event_rx.recv() => {
                            match ev {
                                Ok(SyncEvent::DeviceListChanged)
                                | Err(broadcast::error::RecvError::Lagged(_)) => break,
                                Ok(_) => {}
                                Err(broadcast::error::RecvError::Closed) => return,
                            }
                        }
                    }
                }
            }
        });

        vec![accept_task, supervisor_task]
    }

    /// 供 `sync_once_with_peer` 对应的响应端单轮处理（主要供确定性测试使用）。
    pub async fn accept_once(&self, transport: Arc<dyn Transport>) -> Result<usize, SyncError> {
        let permit = self.sync_permit()?;
        permit
            .run(self.accept_once_active(transport, &permit))
            .await?
    }

    async fn accept_once_active(
        &self,
        transport: Arc<dyn Transport>,
        permit: &SyncPermit,
    ) -> Result<usize, SyncError> {
        let mut session = transport.accept().await?;
        let peer = session.peer_id();
        self.require_enabled_peer(peer).await?;
        let attempt = self.begin_attempt(permit, peer, PeerConnectionState::Handshaking)?;
        match self
            .run_catchup_handshake(&mut *session, peer, false, &attempt)
            .await
        {
            Ok((applied, receives_images, _)) => {
                if receives_images {
                    let _ = self.fetch_missing_blobs_from(&transport, peer).await;
                }
                Ok(applied)
            }
            Err(error) => {
                attempt.exchange(false);
                attempt.finish(PeerConnectionState::Backoff);
                Err(error)
            }
        }
    }

    #[doc(hidden)]
    pub fn set_handshake_timeout(&self, timeout: Duration) {
        *self
            .inner
            .handshake_timeout
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = timeout;
    }

    async fn run_catchup_handshake(
        &self,
        session: &mut dyn Session,
        peer: DeviceId,
        is_initiator: bool,
        attempt: &PeerAttempt,
    ) -> Result<(usize, bool, VersionVector), SyncError> {
        let step_timeout = *self
            .inner
            .handshake_timeout
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        self.exchange_handshake(session, peer, is_initiator, attempt, step_timeout)
            .await
    }

    async fn exchange_handshake(
        &self,
        session: &mut dyn Session,
        peer: DeviceId,
        is_initiator: bool,
        attempt: &PeerAttempt,
        step_timeout: Duration,
    ) -> Result<(usize, bool, VersionVector), SyncError> {
        attempt.phase(PeerConnectionState::Handshaking);
        let local_vv = VersionVector::from_map(self.inner.store.version_vector().await?);
        let hello = SyncMsg::Hello {
            device_id: self.local_id(),
            proto_ver: SYNC_PROTO_VERSION,
            vv: local_vv,
            device_name: self.inner.device_name.clone(),
            platform: self.inner.platform.clone(),
        };

        let remote_vv = if is_initiator {
            handshake_send(session, hello, step_timeout).await?;
            self.expect_hello(session, step_timeout).await?
        } else {
            let rv = self.expect_hello(session, step_timeout).await?;
            handshake_send(session, hello, step_timeout).await?;
            rv
        };

        attempt.phase(PeerConnectionState::CatchingUp);
        let allow_send = self.peer_allows_send(peer).await?;
        let allow_recv = self.peer_allows_recv(peer).await?;

        // 发起方先推自己多出的 Op，响应方接收并回推；避免双方同时写满缓冲区死锁
        let mut applied_count = 0usize;
        if is_initiator {
            if allow_send {
                self.send_missing_ops(
                    session,
                    peer,
                    &remote_vv,
                    OpsSendMode::Handshake { step_timeout },
                )
                .await?;
            } else {
                handshake_send_empty_ops(session, step_timeout).await?;
            }
            applied_count += self
                .recv_ops_batches(session, peer, allow_recv, attempt, step_timeout)
                .await?;
        } else {
            applied_count += self
                .recv_ops_batches(session, peer, allow_recv, attempt, step_timeout)
                .await?;
            if allow_send {
                self.send_missing_ops(
                    session,
                    peer,
                    &remote_vv,
                    OpsSendMode::Handshake { step_timeout },
                )
                .await?;
            } else {
                handshake_send_empty_ops(session, step_timeout).await?;
            }
        }

        let final_vv = VersionVector::from_map(self.inner.store.version_vector().await?);
        handshake_send(session, SyncMsg::Ack { vv: final_vv }, step_timeout).await?;
        let peer_vv = match handshake_recv(session, step_timeout).await? {
            Some(SyncMsg::Ack { vv }) => {
                attempt.exchange(true);
                vv
            }
            None => return Err(SyncError::Transport(crate::error::TransportError::Closed)),
            Some(_) => return Err(SyncError::Codec("expected Ack during catchup".to_owned())),
        };

        Ok((applied_count, allow_recv, peer_vv))
    }

    async fn expect_hello(
        &self,
        session: &mut dyn Session,
        step_timeout: Duration,
    ) -> Result<VersionVector, SyncError> {
        let Some(msg) = handshake_recv(session, step_timeout).await? else {
            return Err(SyncError::Transport(crate::error::TransportError::Closed));
        };
        match msg {
            SyncMsg::Hello { proto_ver, vv, .. } => {
                if proto_ver != SYNC_PROTO_VERSION {
                    return Err(SyncError::ProtocolMismatch {
                        local: SYNC_PROTO_VERSION,
                        remote: proto_ver,
                    });
                }
                Ok(vv)
            }
            _ => Err(SyncError::Codec(
                "expected Hello during handshake".to_owned(),
            )),
        }
    }

    async fn send_missing_ops(
        &self,
        session: &mut dyn Session,
        peer: DeviceId,
        remote_vv: &VersionVector,
        mode: OpsSendMode,
    ) -> Result<(), SyncError> {
        let mut cursor_vv = remote_vv.entries.clone();
        let local_id = self.local_id();
        loop {
            let batch = self
                .inner
                .store
                .ops_since_trusted(
                    &cursor_vv,
                    local_id,
                    MAX_OPS_BATCH_COUNT,
                    MAX_OPS_BATCH_BYTES,
                )
                .await?;

            if batch.is_empty() || !self.peer_allows_send(peer).await? {
                // 只有握手需要空批次标记结束，Live 下回复空批次会触发 Ack 回环。
                if let OpsSendMode::Handshake { step_timeout } = mode {
                    handshake_send_empty_ops(session, step_timeout).await?;
                }
                break;
            }

            let mut envelopes = Vec::with_capacity(batch.len());
            for stored in &batch {
                let slot = cursor_vv.entry(stored.origin).or_insert(0);
                if stored.seq > *slot {
                    *slot = stored.seq;
                }
                match OpEnvelope::decode(&stored.payload) {
                    Ok(env) => envelopes.push(env),
                    Err(err) => {
                        let _ = err;
                        self.log_peer_diagnostic(peer, "content_rejected");
                    }
                }
            }

            let probe = self
                .inner
                .store
                .ops_since_trusted(&cursor_vv, local_id, 1, MAX_OPS_BATCH_BYTES)
                .await?;
            let has_more = !probe.is_empty();
            // A direction change can occur while the database batch is loading.
            if !self.peer_allows_send(peer).await? {
                if let OpsSendMode::Handshake { step_timeout } = mode {
                    handshake_send_empty_ops(session, step_timeout).await?;
                }
                break;
            }
            match mode {
                OpsSendMode::Handshake { step_timeout } => {
                    handshake_send(
                        session,
                        SyncMsg::Ops {
                            ops: envelopes,
                            has_more,
                        },
                        step_timeout,
                    )
                    .await?;
                }
                OpsSendMode::Live if !envelopes.is_empty() => {
                    session
                        .send(SyncMsg::Ops {
                            ops: envelopes,
                            has_more,
                        })
                        .await?;
                }
                OpsSendMode::Live => {}
            }
            if !has_more {
                break;
            }
        }
        Ok(())
    }

    async fn recv_ops_batches(
        &self,
        session: &mut dyn Session,
        peer: DeviceId,
        allow_recv: bool,
        attempt: &PeerAttempt,
        step_timeout: Duration,
    ) -> Result<usize, SyncError> {
        const MAX_DEFERRED_UNTRUSTED: usize = 4096;

        let mut applied = 0usize;
        // 同一轮 catchup 中，新加入设备 C 的 Op 可能按 origin_device 字典序排在
        // A 签发的 `DeviceAdded(C)` 之前到达；暂存待本轮结束后做不动点重试。
        let mut deferred_untrusted: Vec<OpEnvelope> = Vec::new();
        // 重配对后若两机存在时钟偏差，历史 `DeviceRemoved(local_id)` 的 HLC 可能晚于本机新配对时间；
        // 延迟到本轮 catchup 结束后统一裁决，若后续同一签发者已有更新的 `DeviceAdded(local_id)` 则自动抵消。
        let mut deferred_self_revocations: BTreeMap<DeviceId, Hlc> = BTreeMap::new();
        loop {
            let Some(msg) = handshake_recv(session, step_timeout).await? else {
                return Err(SyncError::Transport(crate::error::TransportError::Closed));
            };
            match msg {
                SyncMsg::Ops { ops, has_more } => {
                    if allow_recv {
                        for env in ops {
                            if !self.peer_allows_recv(peer).await? {
                                break;
                            }
                            match self
                                .apply_received_clip_or_meta(
                                    attempt,
                                    env.clone(),
                                    Some(&mut deferred_self_revocations),
                                )
                                .await
                            {
                                Ok(ApplyOutcome::Applied) => applied += 1,
                                Ok(ApplyOutcome::AlreadyApplied | ApplyOutcome::Buffered) => {}
                                Err(SyncError::UntrustedDevice(_))
                                    if deferred_untrusted.len() < MAX_DEFERRED_UNTRUSTED =>
                                {
                                    deferred_untrusted.push(env);
                                }
                                Err(err) => {
                                    let _ = err;
                                    self.log_peer_diagnostic(peer, "content_rejected");
                                }
                            }
                        }
                    }
                    if !has_more {
                        break;
                    }
                }
                _ => {
                    return Err(SyncError::Codec(
                        "expected Ops message during catchup".to_owned(),
                    ));
                }
            }
        }

        // 不动点重试：若本轮新接收的签名 `DeviceAdded` 信任了新成员（含多层传递），
        // 立即重放先前因尚未信任而被延后的 Op；仍不可信的 Op 在循环结束后丢弃。
        while !deferred_untrusted.is_empty() {
            let mut next_deferred = Vec::new();
            let mut progressed = false;
            for env in deferred_untrusted {
                if !self.peer_allows_recv(peer).await? {
                    break;
                }
                match self
                    .apply_received_clip_or_meta(
                        attempt,
                        env.clone(),
                        Some(&mut deferred_self_revocations),
                    )
                    .await
                {
                    Ok(ApplyOutcome::Applied) => {
                        applied += 1;
                        progressed = true;
                    }
                    Ok(ApplyOutcome::AlreadyApplied | ApplyOutcome::Buffered) => {
                        progressed = true;
                    }
                    Err(SyncError::UntrustedDevice(_)) => {
                        next_deferred.push(env);
                    }
                    Err(err) => {
                        let _ = err;
                        self.log_peer_diagnostic(peer, "content_rejected");
                    }
                }
            }
            if !progressed {
                if !next_deferred.is_empty() {
                    tracing::warn!(
                        count = next_deferred.len(),
                        "dropped untrusted remote ops after catchup"
                    );
                }
                break;
            }
            deferred_untrusted = next_deferred;
        }

        // 本轮 catchup 全部收齐后再应用未被更新的 `DeviceAdded(local_id)` 抵消的自身吊销。
        for (signer, removed_hlc) in deferred_self_revocations {
            if self
                .inner
                .store
                .remove_device_at(signer, removed_hlc)
                .await?
            {
                self.cancel_peer_sessions(signer);
                let _ = self.inner.event_tx.send(SyncEvent::DeviceListChanged);
                self.notify_supervisor();
            }
        }

        Ok(applied)
    }

    fn trigger_missing_blobs_for_live_peers(&self) {
        if tokio::runtime::Handle::try_current().is_err() {
            return;
        }
        let Some(transport) = self.background_transport() else {
            return;
        };
        let Ok(permit) = self.sync_permit() else {
            return;
        };
        let live_peers: Vec<DeviceId> = self
            .inner
            .peer_status
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .iter()
            .filter(|(_, status)| status.connection() == PeerConnectionState::Live)
            .map(|(&peer, _)| peer)
            .collect();
        for peer in live_peers {
            self.queue_missing_blobs(Arc::clone(&transport), peer, permit.clone());
        }
    }

    async fn fetch_missing_blobs_from(
        &self,
        transport: &Arc<dyn Transport>,
        peer: DeviceId,
    ) -> Result<BlobFetchStats, SyncError> {
        const PAGE_SIZE: usize = 32;
        if self.config().auto_fetch_blob_max_bytes == 0 {
            return Ok(BlobFetchStats::default());
        }
        let mut cursor: Option<orava_store::MissingBlobCursor> = None;
        let mut stats = BlobFetchStats::default();
        loop {
            let page = self
                .inner
                .store
                .missing_blobs_after(cursor, PAGE_SIZE)
                .await?;
            let full = page.len() == PAGE_SIZE;
            for entry in page {
                // 以扫描过的 (sort_hlc DESC, hash ASC) 游标单调推进，避免翻页循环或漏项。
                if cursor.is_some_and(|prev| !prev.precedes(entry.sort_hlc, entry.hash)) {
                    return Ok(stats);
                }
                cursor = Some(orava_store::MissingBlobCursor {
                    sort_hlc: entry.sort_hlc,
                    hash: entry.hash,
                });
                let hash = entry.hash;
                let size = entry.size;
                let max_bytes = self.config().auto_fetch_blob_max_bytes;
                if max_bytes == 0 {
                    return Ok(stats);
                }
                if size > max_bytes {
                    continue;
                }
                if !self.peer_allows_recv(peer).await? {
                    return Ok(stats);
                }
                // 每个附件单独计时，慢页不会耗尽后续页的时间。
                let bytes = match tokio::time::timeout(
                    BLOB_FETCH_TIMEOUT,
                    transport.fetch_blob(peer, hash),
                )
                .await
                {
                    Ok(Ok(bytes)) => bytes,
                    Ok(Err(TransportError::BlobNotFound)) => {
                        // 对端明确没有该 Blob（如已本地淘汰），跳过且不触发无意义退避重试。
                        continue;
                    }
                    Ok(Err(_)) | Err(_) => {
                        stats.failed += 1;
                        self.log_peer_diagnostic(peer, "attachment_failed");
                        continue;
                    }
                };
                if !self.peer_allows_recv(peer).await? {
                    return Ok(stats);
                }
                if self.store_fetched_blob(hash, bytes).await.is_err() {
                    stats.failed += 1;
                    self.log_peer_diagnostic(peer, "attachment_failed");
                } else {
                    self.log_peer_diagnostic(peer, "attachment_applied");
                }
            }
            if !full {
                return Ok(stats);
            }
        }
    }

    async fn append_and_broadcast_local_op(
        &self,
        hlc: Hlc,
        op: Op,
    ) -> Result<OpEnvelope, SyncError> {
        let _guard = self.inner.local_append_lock.lock().await;
        let origin = self.local_id();
        let env = self
            .inner
            .store
            .append_encoded_op(
                origin,
                hlc,
                Box::new(move |seq| Self::encode_local(origin, seq, hlc, op)),
            )
            .await?;
        self.broadcast_committed(env.clone());
        Ok(env)
    }

    fn encode_local(
        origin: DeviceId,
        seq: u64,
        hlc: Hlc,
        op: Op,
    ) -> Result<(Vec<u8>, OpEnvelope), StoreError> {
        let env = OpEnvelope {
            origin,
            seq,
            hlc,
            op,
        };
        let encoded = env.encode().map_err(|err| {
            tracing::warn!(error = %err, "failed to encode local sync envelope");
            StoreError::EncodeOp
        })?;
        Ok((encoded, env))
    }

    fn broadcast_committed(&self, env: OpEnvelope) {
        let _ = self.inner.local_op_tx.send(env);
        self.wake_non_live_peers_reset();
        self.notify_supervisor();
    }

    async fn verify_envelope_trust(&self, env: &OpEnvelope) -> Result<(), SyncError> {
        match &env.op {
            Op::DeviceAdded {
                device,
                signer,
                signature,
            } => {
                if !self.is_peer_trusted(*signer).await? {
                    return Err(SyncError::UntrustedDevice(*signer));
                }
                if env.origin != *signer
                    || !verify_device_added(*signer, device, env.hlc, signature)
                {
                    return Err(SyncError::InvalidSignature(*signer));
                }
                Ok(())
            }
            Op::DeviceRemoved {
                device_id,
                signer,
                signature,
            } => {
                if !self.is_peer_trusted(*signer).await? {
                    return Err(SyncError::UntrustedDevice(*signer));
                }
                if env.origin != *signer
                    || (*device_id == self.local_id() && *signer == self.local_id())
                    || !verify_device_removed(*signer, *device_id, env.hlc, signature)
                {
                    return Err(SyncError::InvalidSignature(*signer));
                }
                Ok(())
            }
            Op::ClipAdded { .. } | Op::MetaSet { .. } => {
                if !self.is_peer_trusted(env.origin).await? {
                    return Err(SyncError::UntrustedDevice(env.origin));
                }
                Ok(())
            }
        }
    }

    async fn apply_in_order(
        &self,
        env: OpEnvelope,
        now_ms: u64,
        defer_self_revocation: Option<&mut BTreeMap<DeviceId, Hlc>>,
    ) -> Result<(), SyncError> {
        let raw_bytes = env.encode()?;
        let mut universal_payload: Option<(ContentHash, Vec<Format>, Hlc)> = None;
        let mut universal_blob_meta: Option<(ContentHash, Hlc)> = None;

        let mutation = match &env.op {
            Op::ClipAdded {
                id,
                content_hash,
                origin_device,
                created_hlc,
                kind,
                preview_text,
                source_app,
                total_size,
                formats,
            } => {
                let mut remote_formats = Vec::with_capacity(formats.len());
                let mut inline_formats = Vec::new();
                let mut has_blob = false;
                for f in formats {
                    match f {
                        FormatManifest::Inline { mime, bytes } => {
                            inline_formats.push(Format::new(mime.clone(), bytes.clone()));
                            remote_formats.push(RemoteFormat::Inline {
                                mime: mime.clone(),
                                bytes: bytes.clone(),
                            });
                        }
                        FormatManifest::Blob { mime, hash, size } => {
                            has_blob = true;
                            remote_formats.push(RemoteFormat::BlobRef {
                                mime: mime.clone(),
                                hash: *hash,
                                size: *size,
                            });
                        }
                    }
                }
                if has_blob {
                    universal_blob_meta = Some((*content_hash, *created_hlc));
                } else if !inline_formats.is_empty() {
                    universal_payload = Some((*content_hash, inline_formats, *created_hlc));
                }
                RemoteOpMutation::ClipAdded {
                    id: *id,
                    content_hash: *content_hash,
                    origin_device: *origin_device,
                    created_hlc: *created_hlc,
                    kind: *kind,
                    preview_text: preview_text.clone(),
                    source_app: source_app.clone(),
                    total_size: *total_size,
                    formats: remote_formats,
                }
            }
            Op::MetaSet {
                clip_id,
                field,
                value,
            } => RemoteOpMutation::MetaSet {
                clip_id: *clip_id,
                field: field.as_str().to_owned(),
                value: value.clone(),
                hlc: env.hlc,
                device: env.origin,
            },
            Op::DeviceAdded { device, signer, .. } => {
                if device.device_id == self.local_id()
                    && let Some(deferred) = defer_self_revocation
                    && deferred
                        .get(signer)
                        .is_some_and(|&removed_hlc| env.hlc > removed_hlc)
                {
                    deferred.remove(signer);
                }
                RemoteOpMutation::DeviceAdded {
                    device: DeviceRecord {
                        device_id: device.device_id,
                        name: device.name.clone(),
                        platform: device.platform.clone(),
                        trusted: true,
                        sync_mode: SyncMode::Both,
                        added_by: Some(*signer),
                        added_hlc: Some(env.hlc),
                        last_seen_ms: Some(now_ms),
                        last_direct_addrs: Vec::new(),
                        last_relay_url: None,
                        manual_direct_addrs: Vec::new(),
                    },
                }
            }
            Op::DeviceRemoved {
                device_id, signer, ..
            } => {
                if *device_id == self.local_id() {
                    if let Some(deferred) = defer_self_revocation {
                        deferred
                            .entry(*signer)
                            .and_modify(|prev| {
                                if env.hlc > *prev {
                                    *prev = env.hlc;
                                }
                            })
                            .or_insert(env.hlc);
                        RemoteOpMutation::OplogOnly
                    } else {
                        RemoteOpMutation::DeviceRemoved { device_id: *signer }
                    }
                } else {
                    RemoteOpMutation::DeviceRemoved {
                        device_id: *device_id,
                    }
                }
            }
        };

        let local_sort_cap = Hlc::new(
            now_ms.min(orava_core::MAX_PHYSICAL_MS),
            orava_core::MAX_LOGICAL,
        )
        .unwrap_or(Hlc::MAX);
        let applied = self
            .inner
            .store
            .apply_remote_op_capped(
                env.origin,
                env.seq,
                env.hlc,
                raw_bytes,
                mutation,
                local_sort_cap,
            )
            .await?;

        // 推进本地混合逻辑时钟（即使时钟漂移超出默认窗口也不阻塞数据应用）
        {
            let mut clock = self
                .inner
                .clock
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let _ = clock.observe(env.hlc, now_ms);
        }

        match applied {
            AppliedRemoteOp::AlreadyApplied => {}
            AppliedRemoteOp::ClipInserted {
                summary,
                missing_blobs,
            } => {
                let clip_id = summary.id;
                let _ = self.inner.event_tx.send(SyncEvent::RemoteClipArrived {
                    summary,
                    merged: false,
                });
                if !missing_blobs.is_empty() {
                    if let Some((content_hash, created_hlc)) = universal_blob_meta {
                        self.register_pending_universal(
                            clip_id,
                            content_hash,
                            created_hlc,
                            missing_blobs,
                            now_ms,
                        );
                    }
                } else if let Some((content_hash, created_hlc)) = universal_blob_meta {
                    // Blob 已在本地磁盘就绪时直接读取完整格式并尝试触发通用剪贴板写回
                    if self.config().universal_clipboard
                        && let Ok(detail) = self.inner.store.get(clip_id).await
                        && !detail.formats.is_empty()
                    {
                        self.maybe_emit_universal_clipboard(
                            Some((content_hash, detail.formats, created_hlc)),
                            now_ms,
                        );
                    }
                } else {
                    self.maybe_emit_universal_clipboard(universal_payload, now_ms);
                }
            }
            AppliedRemoteOp::ClipMerged { summary } => {
                let _ = self.inner.event_tx.send(SyncEvent::RemoteClipArrived {
                    summary,
                    merged: true,
                });
            }
            AppliedRemoteOp::MetaApplied {
                clip_id, won: true, ..
            } => {
                if let Op::MetaSet { field, value, .. } = env.op {
                    let _ = self.inner.event_tx.send(SyncEvent::RemoteMetaApplied {
                        clip_id,
                        field,
                        value,
                    });
                }
            }
            AppliedRemoteOp::MetaApplied { won: false, .. } => {}
            AppliedRemoteOp::DeviceRemoved(peer) => {
                self.cancel_peer_sessions(peer);
                let _ = self.inner.event_tx.send(SyncEvent::DeviceListChanged);
                self.notify_supervisor();
            }
            AppliedRemoteOp::DeviceAdded(_) => {
                let _ = self.inner.event_tx.send(SyncEvent::DeviceListChanged);
                self.notify_supervisor();
            }
        }

        Ok(())
    }

    fn maybe_emit_universal_clipboard(
        &self,
        payload: Option<(ContentHash, Vec<Format>, Hlc)>,
        now_ms: u64,
    ) {
        let Ok(permit) = self.sync_permit() else {
            return;
        };
        let cfg = self.config();
        if !cfg.universal_clipboard {
            return;
        }
        let Some((content_hash, formats, created_hlc)) = payload else {
            return;
        };
        if within_universal_window(now_ms, created_hlc, cfg.universal_clipboard_window_ms) {
            let _ = self
                .inner
                .event_tx
                .send(SyncEvent::UniversalClipboardWrite {
                    content_hash,
                    formats,
                    permit,
                });
        }
    }

    fn register_pending_universal(
        &self,
        clip_id: ClipId,
        content_hash: ContentHash,
        created_hlc: Hlc,
        missing_blobs: Vec<ContentHash>,
        now_ms: u64,
    ) {
        if self.sync_permit().is_err() {
            return;
        }
        let cfg = self.config();
        if !cfg.universal_clipboard {
            return;
        }
        if !within_universal_window(now_ms, created_hlc, cfg.universal_clipboard_window_ms) {
            return;
        }
        let missing_set: BTreeSet<ContentHash> = missing_blobs.into_iter().collect();
        if missing_set.is_empty() {
            return;
        }
        let mut queue = self
            .inner
            .pending_universal
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        queue.retain(|item| {
            item.clip_id != clip_id
                && within_universal_window(
                    now_ms,
                    item.created_hlc,
                    cfg.universal_clipboard_window_ms,
                )
        });
        while queue.len() >= MAX_PENDING_UNIVERSAL {
            queue.pop_front();
        }
        queue.push_back(PendingUniversalClip {
            clip_id,
            content_hash,
            created_hlc,
            missing_blobs: missing_set,
        });
    }

    async fn on_blob_arrived_for_universal(&self, hash: ContentHash) {
        let cfg = self.config();
        let now_ms = current_unix_ms();
        let ready: Vec<PendingUniversalClip> = {
            let mut queue = self
                .inner
                .pending_universal
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if !cfg.universal_clipboard {
                queue.clear();
                return;
            }
            let mut completed = Vec::new();
            let mut remaining = VecDeque::with_capacity(queue.len());
            while let Some(mut item) = queue.pop_front() {
                if !within_universal_window(
                    now_ms,
                    item.created_hlc,
                    cfg.universal_clipboard_window_ms,
                ) {
                    continue;
                }
                item.missing_blobs.remove(&hash);
                if item.missing_blobs.is_empty() {
                    completed.push(item);
                } else {
                    remaining.push_back(item);
                }
            }
            *queue = remaining;
            completed
        };

        if ready.is_empty() {
            return;
        }
        let Ok(permit) = self.sync_permit() else {
            return;
        };
        for item in ready {
            let latest_cfg = self.config();
            if !latest_cfg.universal_clipboard {
                break;
            }
            let latest_now = current_unix_ms();
            if !within_universal_window(
                latest_now,
                item.created_hlc,
                latest_cfg.universal_clipboard_window_ms,
            ) {
                continue;
            }
            if let Ok(detail) = self.inner.store.get(item.clip_id).await
                && !detail.formats.is_empty()
            {
                let _ = self
                    .inner
                    .event_tx
                    .send(SyncEvent::UniversalClipboardWrite {
                        content_hash: item.content_hash,
                        formats: detail.formats,
                        permit: permit.clone(),
                    });
            }
        }
    }

    async fn require_enabled_peer(&self, peer: DeviceId) -> Result<(), SyncError> {
        if self.removing(peer) {
            return Err(SyncError::Paused);
        }
        match self.inner.store.get_device(peer).await? {
            _ if self.removing(peer) => Err(SyncError::Paused),
            Some(dev) if dev.trusted && dev.sync_mode == SyncMode::Off => Err(SyncError::Paused),
            Some(dev) if dev.trusted => Ok(()),
            _ => Err(SyncError::UntrustedDevice(peer)),
        }
    }

    async fn is_peer_trusted(&self, peer: DeviceId) -> Result<bool, SyncError> {
        if self.removing(peer) {
            return Ok(false);
        }
        if peer == self.local_id() {
            return Ok(true);
        }
        Ok(self
            .inner
            .store
            .get_device(peer)
            .await?
            .is_some_and(|d| !self.removing(peer) && d.trusted))
    }

    /// Return a clipboard blob only to an approved recipient allowed to receive from us.
    pub async fn read_shared_blob(&self, peer: DeviceId, hash: ContentHash) -> Option<Vec<u8>> {
        if !self.peer_allows_send(peer).await.ok()? {
            return None;
        }
        let bytes = self.inner.store.read_blob(hash).await.ok()??;
        self.peer_allows_send(peer).await.ok()?.then_some(bytes)
    }

    async fn peer_allows_send(&self, peer: DeviceId) -> Result<bool, SyncError> {
        if self.removing(peer) {
            return Ok(false);
        }
        Ok(self
            .inner
            .store
            .get_device(peer)
            .await?
            .is_some_and(|d| !self.removing(peer) && d.trusted && d.sync_mode.allows_send()))
    }

    async fn peer_allows_recv(&self, peer: DeviceId) -> Result<bool, SyncError> {
        if self.removing(peer) {
            return Ok(false);
        }
        Ok(self
            .inner
            .store
            .get_device(peer)
            .await?
            .is_some_and(|d| !self.removing(peer) && d.trusted && d.sync_mode.allows_recv()))
    }

    async fn membership_tick(&self, peer: DeviceId, now_ms: u64) -> Result<Hlc, SyncError> {
        let previous = self
            .inner
            .store
            .get_device(peer)
            .await?
            .and_then(|d| d.added_hlc)
            .unwrap_or(Hlc::ZERO);
        let mut clock = self
            .inner
            .clock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if previous > clock.last() {
            if previous.physical_ms().saturating_sub(now_ms) > orava_core::DEFAULT_MAX_DRIFT_MS {
                // 超前过多的历史成员记录不能污染共享剪贴板时钟，仅确保本次成员事件严格晚于它。
                return HlcClock::new(previous)
                    .tick(now_ms)
                    .map_err(|e| SyncError::Clock(e.to_string()));
            }
            return clock
                .observe(previous, now_ms)
                .map_err(|e| SyncError::Clock(e.to_string()));
        }
        clock
            .tick(now_ms)
            .map_err(|e| SyncError::Clock(e.to_string()))
    }
}

async fn run_peer_dialer(
    engine: SyncEngine,
    transport: Arc<dyn Transport>,
    permit: SyncPermit,
    peer: DeviceId,
    waker: Arc<PeerWaker>,
) {
    enum DialOutcome {
        Cancelled,
        CleanExit,
        KeepaliveTimeout,
        Failed { reached_live: bool },
    }

    let mut backoff_idx: usize = 0;
    let mut wake_rx = waker.subscribe();
    let set_retry = |retry| {
        permit.if_current(|| engine.set_peer_next_retry(peer, retry));
    };

    loop {
        if !permit.is_current() {
            break;
        }

        // 先刷新已观察到的唤醒版本再检查 Live 状态，防止 Live 在检查间隙退出导致丢失唤醒
        let before_check = *wake_rx.borrow_and_update();
        if engine.is_peer_live(peer) {
            backoff_idx = 0;
            set_retry(None);
            tokio::select! {
                biased;
                _ = permit.cancelled() => break,
                res = wake_rx.changed() => {
                    if res.is_err() {
                        break;
                    }
                    if wake_rx.borrow_and_update().reset_seq != before_check.reset_seq {
                        backoff_idx = 0;
                    }
                    continue;
                }
            }
        }

        match engine.inner.store.get_device(peer).await {
            Ok(Some(dev))
                if dev.trusted && dev.sync_mode != SyncMode::Off && !engine.removing(peer) => {}
            Ok(_) => {
                engine.notify_supervisor();
                tokio::select! {
                    _ = permit.cancelled() => break,
                    _ = wake_rx.changed() => continue,
                }
            }
            Err(_) => {
                tokio::select! {
                    _ = permit.cancelled() => break,
                    _ = tokio::time::sleep(Duration::from_secs(1)) => continue,
                }
            }
        }

        set_retry(None);
        let before_dial = *wake_rx.borrow_and_update();

        let Ok(attempt) = engine.begin_attempt(&permit, peer, PeerConnectionState::Connecting)
        else {
            break;
        };

        let outcome = match permit.run(transport.connect(peer)).await {
            Ok(Ok(session)) => {
                match permit
                    .run(engine.run_live_attempt(session, Arc::clone(&transport), true, &attempt))
                    .await
                {
                    Ok(Ok(LiveExit::Normal | LiveExit::Superseded)) => DialOutcome::CleanExit,
                    Ok(Ok(LiveExit::KeepaliveTimeout)) => DialOutcome::KeepaliveTimeout,
                    Ok(Err(err)) => {
                        let _ = err;
                        engine.log_peer_diagnostic(peer, "session_ended");
                        DialOutcome::Failed {
                            reached_live: attempt.has_reached_live(),
                        }
                    }
                    Err(_) => DialOutcome::Cancelled,
                }
            }
            Ok(Err(err)) => {
                let _ = err;
                engine.log_peer_diagnostic(peer, "dial_failed");
                attempt.exchange(false);
                attempt.finish(PeerConnectionState::Backoff);
                DialOutcome::Failed {
                    reached_live: false,
                }
            }
            Err(_) => DialOutcome::Cancelled,
        };

        drop(attempt);

        match outcome {
            DialOutcome::Cancelled => break,
            DialOutcome::KeepaliveTimeout => {
                // 心跳超时后重置为初始退避并立刻重连一次
                backoff_idx = 0;
                set_retry(None);
                continue;
            }
            DialOutcome::CleanExit => {
                backoff_idx = 0;
                set_retry(None);
                let before_wait = *wake_rx.borrow_and_update();
                if engine.is_peer_live(peer) {
                    tokio::select! {
                        biased;
                        _ = permit.cancelled() => break,
                        res = wake_rx.changed() => {
                            if res.is_err() {
                                break;
                            }
                            if wake_rx.borrow_and_update().reset_seq != before_wait.reset_seq {
                                backoff_idx = 0;
                            }
                        }
                    }
                } else {
                    let wait_secs = BACKOFF_SCHEDULE_SECS[0];
                    let wait = Duration::from_secs(wait_secs);
                    let retry_at = current_unix_ms().saturating_add(wait_secs * 1_000);
                    set_retry(Some(retry_at));
                    tokio::select! {
                        biased;
                        _ = permit.cancelled() => break,
                        res = wake_rx.changed() => {
                            if res.is_err() {
                                break;
                            }
                            let _ = wake_rx.borrow_and_update();
                        }
                        _ = tokio::time::sleep(wait) => {}
                    }
                    set_retry(None);
                }
            }
            DialOutcome::Failed { reached_live } => {
                if engine.is_peer_live(peer) {
                    backoff_idx = 0;
                    set_retry(None);
                    continue;
                }
                if reached_live {
                    backoff_idx = 0;
                }
                let after_dial = *wake_rx.borrow_and_update();
                if after_dial.reset_seq != before_dial.reset_seq {
                    backoff_idx = 0;
                    set_retry(None);
                    continue;
                }
                let wait_secs = BACKOFF_SCHEDULE_SECS[backoff_idx];
                backoff_idx = (backoff_idx + 1).min(BACKOFF_SCHEDULE_SECS.len() - 1);
                let wait = Duration::from_secs(wait_secs);
                let retry_at = current_unix_ms().saturating_add(wait_secs * 1_000);
                set_retry(Some(retry_at));
                tokio::select! {
                    biased;
                    _ = permit.cancelled() => break,
                    res = wake_rx.changed() => {
                        if res.is_err() {
                            break;
                        }
                        if wake_rx.borrow_and_update().reset_seq != after_dial.reset_seq {
                            backoff_idx = 0;
                        }
                    }
                    _ = tokio::time::sleep(wait) => {}
                }
                set_retry(None);
            }
        }
    }

    set_retry(None);
}

#[derive(Clone, Copy)]
enum OpsSendMode {
    Handshake { step_timeout: Duration },
    Live,
}

fn within_universal_window(now_ms: u64, created_hlc: Hlc, window_ms: u64) -> bool {
    now_ms.abs_diff(created_hlc.physical_ms()) <= window_ms
}

async fn handshake_send_empty_ops(
    session: &mut dyn Session,
    step_timeout: Duration,
) -> Result<(), SyncError> {
    handshake_send(
        session,
        SyncMsg::Ops {
            ops: Vec::new(),
            has_more: false,
        },
        step_timeout,
    )
    .await
}

async fn handshake_send(
    session: &mut dyn Session,
    msg: SyncMsg,
    step_timeout: Duration,
) -> Result<(), SyncError> {
    tokio::time::timeout(step_timeout, session.send(msg))
        .await
        .map_err(|_| {
            SyncError::Transport(TransportError::Io("catchup handshake timed out".to_owned()))
        })??;
    Ok(())
}

async fn handshake_recv(
    session: &mut dyn Session,
    step_timeout: Duration,
) -> Result<Option<SyncMsg>, SyncError> {
    tokio::time::timeout(step_timeout, session.recv())
        .await
        .map_err(|_| {
            SyncError::Transport(TransportError::Io("catchup handshake timed out".to_owned()))
        })?
        .map_err(SyncError::from)
}

fn current_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|d| u64::try_from(d.as_millis()).ok())
        .unwrap_or(0)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod regular_path_tests {
    use super::*;

    fn fixture() -> (tempfile::TempDir, SyncEngine, DeviceId) {
        let dir = tempfile::tempdir().unwrap();
        let engine = SyncEngine::new(
            DeviceIdentity::generate(),
            "local",
            "test",
            Store::open(dir.path()).unwrap(),
            Arc::new(Mutex::new(HlcClock::default())),
            SyncConfig::default(),
        );
        (dir, engine, DeviceIdentity::generate().device_id())
    }

    #[tokio::test]
    async fn regression_old_dialer_cannot_clear_new_retry() {
        let (_dir, engine, peer) = fixture();
        let transport =
            crate::MemoryNetwork::new().register(engine.local_id(), engine.store().clone());
        let old = engine.sync_permit().unwrap();
        engine.set_config_and_relay(engine.config(), Some(false));
        assert!(!old.is_current());
        engine.set_peer_next_retry(peer, Some(42));
        run_peer_dialer(
            engine.clone(),
            transport,
            old,
            peer,
            engine.peer_waker(peer),
        )
        .await;
        assert_eq!(engine.peer_next_retry_ms(peer), Some(42));
    }

    #[tokio::test]
    async fn regression_collision_replaces_rtt_and_path_and_ignores_old_finish() {
        let (_dir, engine, peer) = fixture();
        let permit = engine.sync_permit().unwrap();
        let begin = || {
            engine
                .begin_attempt(&permit, peer, PeerConnectionState::Handshaking)
                .unwrap()
        };
        let preferred = engine.local_id() < peer;
        let old = begin();
        old.path(RegularPath::Relay);
        let _old_rx = old.enter_live(!preferred).unwrap().unwrap();
        old.note_rtt(90);
        let new = begin();
        new.path(RegularPath::Direct);
        let _new_rx = new.enter_live(preferred).unwrap().unwrap();
        assert_eq!(engine.peer_rtt_ms(peer), None);
        new.note_rtt(5);
        old.path(RegularPath::Relay);
        old.note_rtt(120);
        drop(old);
        assert_eq!(engine.peer_regular_path(peer), RegularPath::Direct);
        assert_eq!(engine.peer_rtt_ms(peer), Some(5));
    }

    #[tokio::test]
    async fn regression_wakes_skip_unknown_and_live_peers() {
        let (_dir, engine, peer) = fixture();
        engine.reconnect_peer(peer);
        assert!(engine.inner.peer_wakers.lock().unwrap().is_empty());
        let mut wake = engine.peer_waker(peer).subscribe();
        let permit = engine.sync_permit().unwrap();
        let attempt = engine
            .begin_attempt(&permit, peer, PeerConnectionState::Handshaking)
            .unwrap();
        let _rx = attempt.enter_live(true).unwrap().unwrap();
        for _ in 0..10 {
            engine.reconnect_peer(peer);
        }
        assert!(!wake.has_changed().unwrap());
        drop(attempt);
        wake.changed().await.unwrap();
    }

    #[test]
    fn peer_path_tracks_selected_migrations_and_concurrent_streams() {
        let mut peer = PeerStatus::default();
        peer.active.insert(1, PeerConnectionState::CatchingUp);
        peer.paths.insert(1, RegularPath::Relay);
        assert_eq!(peer.regular_path(), RegularPath::Unknown);
        peer.active.insert(1, PeerConnectionState::Live);
        assert_eq!(peer.regular_path(), RegularPath::Relay);
        peer.paths.insert(1, RegularPath::Direct);
        assert_eq!(peer.regular_path(), RegularPath::Direct);
        peer.active.insert(2, PeerConnectionState::Live);
        assert_eq!(peer.regular_path(), RegularPath::Unknown);
        peer.paths.insert(2, RegularPath::Relay);
        assert_eq!(peer.regular_path(), RegularPath::Mixed);
        peer.active.remove(&1);
        assert_eq!(peer.regular_path(), RegularPath::Relay);
        peer.paths.insert(2, RegularPath::Unknown);
        assert_eq!(peer.regular_path(), RegularPath::Unknown);
    }
}
