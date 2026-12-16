//! 同步引擎核心（`SyncEngine`）：
//! - 本地事件写入 `oplog` 并向在线会话实时推送
//! - 远端 Op 验权（信任列表 / 已信任设备签名的成员 Op）、按 `(origin, seq)` 严格顺序应用 + 乱序缓冲
//! - 握手交换版本向量 → 批量差量补发（≤256 条 / ≤1 MiB）→ 按需自动拉取 <5 MiB Blob → 实时 Push + 30s Ping 保活
//! - 连接退避状态机（1s → 2s → … → 5min；本地新 Op 或发现对端时立即唤醒重连）
//! - 可选“通用剪贴板”模式（到达时间窗口内通知上层写回系统剪贴板，上层写回前登记 `EchoGuard` 防回环）

use std::collections::{BTreeMap, BTreeSet};
use std::future::Future;
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use orava_core::{ClipId, ClipSummary, ContentHash, DeviceId, Format, Hlc, HlcClock, PreparedClip};
use orava_store::{
    AppliedRemoteOp, DeviceRecord, INLINE_THRESHOLD_BYTES, RemoteFormat, RemoteOpMutation, Store,
    SyncMode,
};
use serde::{Deserialize, Serialize};
use tokio::sync::{Notify, broadcast, watch};

use crate::crypto::{DeviceIdentity, verify_device_added, verify_device_removed};
use crate::error::SyncError;
use crate::protocol::{
    AUTO_FETCH_BLOB_MAX_BYTES, DeviceInfo, FormatManifest, MAX_OPS_BATCH_BYTES,
    MAX_OPS_BATCH_COUNT, MetaField, Op, OpEnvelope, SYNC_PROTO_VERSION, SyncMsg, VersionVector,
};
use crate::transport::{RegularPath, Session, Transport};

/// 通用剪贴板默认自动写回窗口（30 秒，见 sync-design.md §6）。
pub const DEFAULT_UNIVERSAL_CLIPBOARD_WINDOW_MS: u64 = 30_000;
const KEEPALIVE_INTERVAL: Duration = Duration::from_secs(30);
const MANUAL_EXCHANGE_TIMEOUT: Duration = Duration::from_secs(45);
const BACKGROUND_BLOB_BUDGET: Duration = Duration::from_secs(60);
const LIVE_IDLE_TIMEOUT: Duration = Duration::from_secs(10 * 60);
const BACKOFF_INITIAL_SECS: u64 = 1;
const BACKOFF_MAX_SECS: u64 = 300;

/// 同步引擎运行配置。
#[derive(Debug, Clone, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SyncConfig {
    pub enabled: bool,
    /// 可选“通用剪贴板”模式：近期远端内容到达后自动写回本机系统剪贴板。
    pub universal_clipboard: bool,
    pub universal_clipboard_window_ms: u64,
}

impl Default for SyncConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            universal_clipboard: false,
            universal_clipboard_window_ms: DEFAULT_UNIVERSAL_CLIPBOARD_WINDOW_MS,
        }
    }
}

/// 本机同步开关和代际。开关翻转后，之前取得的许可永久失效。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SyncSwitch {
    pub enabled: bool,
    pub allow_relay: bool,
    generation: u64,
}

/// 绑定到一次启用周期的同步许可，同时用于取消正在等待网络的任务。
#[derive(Clone, Debug)]
pub struct SyncPermit {
    state: watch::Receiver<SyncSwitch>,
    allow_relay: bool,
    generation: u64,
}

impl SyncPermit {
    pub fn allow_relay(&self) -> bool {
        self.allow_relay
    }
    pub fn is_current(&self) -> bool {
        let now = *self.state.borrow();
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

#[derive(Default)]
struct PeerStatus {
    next_id: u64,
    active: BTreeMap<u64, PeerConnectionState>,
    paths: BTreeMap<u64, RegularPath>,
    terminal: Option<(u64, PeerConnectionState)>,
    exchange: Option<(u64, bool)>,
    last_ack_ms: Option<u64>,
    last_received_ms: Option<u64>,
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
}

impl PeerAttempt {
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
        self.update(|status| {
            status.active.remove(&self.id);
            status.paths.remove(&self.id);
            if status.terminal.is_none_or(|(id, _)| self.id >= id) {
                status.terminal = Some((self.id, phase));
            }
            false
        });
        self.engine.inner.wake_notify.notify_waiters();
    }
}

impl Drop for PeerAttempt {
    fn drop(&mut self) {
        self.finish(PeerConnectionState::Idle);
    }
}

struct EngineInner {
    identity: DeviceIdentity,
    device_name: String,
    platform: String,
    store: Store,
    clock: Arc<Mutex<HlcClock>>,
    config: Arc<RwLock<SyncConfig>>,
    sync_switch: watch::Sender<SyncSwitch>,
    out_of_order: Mutex<BTreeMap<DeviceId, BTreeMap<u64, OpEnvelope>>>,
    local_append_lock: tokio::sync::Mutex<()>,
    peer_status: RwLock<BTreeMap<DeviceId, PeerStatus>>,
    local_op_tx: broadcast::Sender<OpEnvelope>,
    event_tx: broadcast::Sender<SyncEvent>,
    receive_activity: watch::Sender<u64>,
    wake_notify: Notify,
    blob_jobs: Mutex<BTreeSet<DeviceId>>,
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
        let (sync_switch, _) = watch::channel(SyncSwitch {
            enabled: config.enabled,
            allow_relay: true,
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
                sync_switch,
                out_of_order: Mutex::new(BTreeMap::new()),
                local_append_lock: tokio::sync::Mutex::new(()),
                peer_status: RwLock::new(BTreeMap::new()),
                local_op_tx,
                event_tx,
                receive_activity,
                wake_notify: Notify::new(),
                blob_jobs: Mutex::new(BTreeSet::new()),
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
        let mut guard = self
            .inner
            .config
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let prior_relay = self.inner.sync_switch.borrow().allow_relay;
        let new_relay = relay.unwrap_or(prior_relay);
        let toggled = guard.enabled != config.enabled || prior_relay != new_relay;
        let enabled = config.enabled;
        *guard = config;
        if toggled {
            // Block permit reads while advancing the epoch and clearing the old sessions.
            // Lock order is also switch then peer_status in PeerAttempt::update.
            self.inner.sync_switch.send_modify(|state| {
                state.enabled = enabled;
                state.allow_relay = new_relay;
                state.generation = state.generation.wrapping_add(1);
                let mut peers = self
                    .inner
                    .peer_status
                    .write()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                for (&peer, status) in peers.iter_mut() {
                    let previous = status.connection();
                    status.active.clear();
                    status.paths.clear();
                    status.terminal = None;
                    self.emit_peer_change(peer, previous, status.connection());
                }
                let _ = self.inner.event_tx.send(SyncEvent::RegularPathChanged);
            });
        }
        drop(guard);
        self.inner.wake_notify.notify_waiters();
    }

    pub fn subscribe_sync_switch(&self) -> watch::Receiver<SyncSwitch> {
        self.inner.sync_switch.subscribe()
    }

    pub fn sync_permit(&self) -> Result<SyncPermit, SyncError> {
        let state = self.subscribe_sync_switch();
        let now = *state.borrow();
        if !now.enabled {
            return Err(SyncError::Paused);
        }
        Ok(SyncPermit {
            state,
            generation: now.generation,
            allow_relay: now.allow_relay,
        })
    }

    /// 订阅引擎对外推送的同步事件（远端剪贴板到达、设备变更、状态切换、通用剪贴板写回）。
    pub fn subscribe_events(&self) -> broadcast::Receiver<SyncEvent> {
        self.inner.event_tx.subscribe()
    }

    /// 立即唤醒退避中的后台连接任务（例如局域网 mDNS 发现了对端或刚完成配对）。
    pub fn notify_peer_discovered(&self) {
        self.inner.wake_notify.notify_waiters();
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

    /// 将一条本机新入库的剪贴记录写入 `oplog` 并广播给在线对端。
    pub async fn record_local_clip(&self, clip: &PreparedClip) -> Result<OpEnvelope, SyncError> {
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

        let op = Op::ClipAdded {
            id: clip.id,
            content_hash: clip.content_hash,
            origin_device: self.local_id(),
            created_hlc: clip.created_hlc,
            kind: clip.kind,
            preview_text: clip.preview_text.clone(),
            source_app: clip.source_app.clone(),
            total_size: clip.total_size,
            formats,
        };
        self.append_and_broadcast_local_op(clip.created_hlc, op)
            .await
    }

    /// 记录本地元数据变更（置顶 / 删除墓碑 / 再次复制 `touched`）并广播。
    pub async fn record_local_meta(
        &self,
        clip_id: ClipId,
        field: MetaField,
        value: Vec<u8>,
        hlc: Hlc,
    ) -> Result<Option<OpEnvelope>, SyncError> {
        if self.inner.store.is_local_restore(clip_id).await? {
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
        let hlc = self.tick_clock(now_ms)?;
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
        let _ = self.inner.event_tx.send(SyncEvent::DeviceListChanged);
        Ok(env)
    }

    /// 移除设备并签名广播 `DeviceRemoved` 成员 Op。
    pub async fn record_device_removed(
        &self,
        target: DeviceId,
        now_ms: u64,
    ) -> Result<OpEnvelope, SyncError> {
        let hlc = self.tick_clock(now_ms)?;
        self.inner.store.remove_device(target).await?;

        let signature = self.inner.identity.sign_device_removed(target, hlc);
        let op = Op::DeviceRemoved {
            device_id: target,
            signer: self.local_id(),
            signature,
        };
        let env = self.append_and_broadcast_local_op(hlc, op).await?;
        let _ = self.inner.event_tx.send(SyncEvent::DeviceListChanged);
        Ok(env)
    }

    /// 校验、按序缓存并幂等应用一条远端 Op 信封（见 sync-design.md §4.3）。
    pub async fn apply_envelope(
        &self,
        env: OpEnvelope,
        now_ms: u64,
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
        self.apply_in_order(env, now_ms).await?;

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
            self.apply_in_order(queued, now_ms).await?;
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
                if !self.is_peer_trusted(peer).await? {
                    return Err(SyncError::UntrustedDevice(peer));
                }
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
                    Ok((applied, true)) => {
                        if wait_for_images {
                            let _ = self.fetch_missing_blobs_from(&transport, peer).await;
                        } else {
                            self.queue_missing_blobs(transport, peer, permit.clone());
                        }
                        Ok(applied)
                    }
                    Ok((applied, false)) => Ok(applied),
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
        if !self
            .inner
            .blob_jobs
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(peer)
        {
            return;
        }
        let engine = self.clone();
        tokio::spawn(async move {
            let _ = permit
                .run(tokio::time::timeout(
                    BACKGROUND_BLOB_BUDGET,
                    engine.fetch_missing_blobs_from(&transport, peer),
                ))
                .await;
            engine
                .inner
                .blob_jobs
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .remove(&peer);
        });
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
                if !self.is_peer_trusted(peer).await? {
                    return Err(SyncError::UntrustedDevice(peer));
                }
                let attempt = self.begin_attempt(permit, peer, PeerConnectionState::Handshaking)?;
                self.run_live_attempt(session, transport, is_initiator, &attempt)
                    .await
            })
            .await?
    }

    async fn run_live_attempt(
        &self,
        session: Box<dyn Session>,
        transport: Arc<dyn Transport>,
        is_initiator: bool,
        attempt: &PeerAttempt,
    ) -> Result<(), SyncError> {
        let result = self
            .handle_active_session(session, transport, is_initiator, attempt)
            .await;
        if result
            .as_ref()
            .is_err_and(|err| !matches!(err, SyncError::UntrustedDevice(_)))
        {
            attempt.exchange(false);
            attempt.finish(PeerConnectionState::Backoff);
        }
        result
    }

    async fn apply_received_clip_or_meta(
        &self,
        attempt: &PeerAttempt,
        op: OpEnvelope,
    ) -> Result<ApplyOutcome, SyncError> {
        let self_contained = matches!(&op.op, Op::ClipAdded{formats,..}
            if !formats.is_empty() && formats.iter().all(|fmt|matches!(fmt,FormatManifest::Inline{bytes,..} if !bytes.is_empty())));
        let when = current_unix_ms();
        let result = self.apply_envelope(op, when).await?;
        if self_contained && result == ApplyOutcome::Applied {
            attempt.note_receive(when);
        }
        Ok(result)
    }

    async fn handle_active_session(
        &self,
        mut session: Box<dyn Session>,
        transport: Arc<dyn Transport>,
        is_initiator: bool,
        attempt: &PeerAttempt,
    ) -> Result<(), SyncError> {
        let peer = session.peer_id();
        if !self.is_peer_trusted(peer).await? {
            return Err(SyncError::UntrustedDevice(peer));
        }
        let (_, receives_images) = self
            .run_catchup_handshake(&mut *session, peer, is_initiator, attempt)
            .await?;
        let _ = self
            .inner
            .store
            .touch_device_seen(peer, current_unix_ms())
            .await;

        let mut path_rx = session.watch_regular_path();
        if let Some(rx) = path_rx.as_mut() {
            attempt.path(*rx.borrow_and_update());
        }
        attempt.phase(PeerConnectionState::Live);
        if receives_images {
            self.queue_missing_blobs(transport.clone(), peer, attempt.permit.clone());
        }
        let mut local_rx = self.inner.local_op_tx.subscribe();
        let mut ping_interval = tokio::time::interval(KEEPALIVE_INTERVAL);
        ping_interval.tick().await;
        let idle_deadline = tokio::time::sleep(LIVE_IDLE_TIMEOUT);
        tokio::pin!(idle_deadline);

        loop {
            tokio::select! {
                path = async {
                    let Some(rx) = path_rx.as_mut() else { return std::future::pending().await; };
                    if rx.changed().await.is_err() { return None; }
                    Some(*rx.borrow_and_update())
                } => {
                    attempt.path(path.unwrap_or_default());
                    if path.is_none() { path_rx = None; }
                }
                _ = &mut idle_deadline => {
                    self.log_peer_diagnostic(peer,"session_idle_close");
                    return Ok(());
                }
                _ = ping_interval.tick() => {
                    session.send(SyncMsg::Ping).await?;
                }
                local = local_rx.recv() => {
                    match local {
                        Ok(op) => {
                            if self.peer_allows_send(peer).await? {
                                session.send(SyncMsg::Push { op }).await?;
                                idle_deadline.as_mut().reset(tokio::time::Instant::now() + LIVE_IDLE_TIMEOUT);
                            }
                        }
                        Err(broadcast::error::RecvError::Lagged(_)) => {
                            // 滞后时补发一轮版本向量差量即可恢复
                            let local_vv = VersionVector::from_map(self.inner.store.version_vector().await?);
                            session.send(SyncMsg::Ack { vv: local_vv }).await?;
                        }
                        Err(broadcast::error::RecvError::Closed) => break,
                    }
                }
                incoming = session.recv() => {
                    let Some(msg) = incoming? else {
                        return Ok(());
                    };
                    idle_deadline.as_mut().reset(tokio::time::Instant::now() + LIVE_IDLE_TIMEOUT);
                    match msg {
                        SyncMsg::Push { op } => {
                            if self.peer_allows_recv(peer).await? {
                                if let Err(err) = self.apply_received_clip_or_meta(attempt,op).await {
                                    let _ = err;
                                    self.log_peer_diagnostic(peer,"content_rejected");
                                }
                                let _ = self.fetch_missing_blobs_from(&transport, peer).await;
                            }
                        }
                        SyncMsg::Ops { ops, .. } => {
                            if self.peer_allows_recv(peer).await? {
                                for op in ops {
                                    if let Err(err) = self.apply_received_clip_or_meta(attempt,op).await {
                                        let _ = err;
                                        self.log_peer_diagnostic(peer,"content_rejected");
                                    }
                                }
                                let vv = VersionVector::from_map(self.inner.store.version_vector().await?);
                                session.send(SyncMsg::Ack { vv }).await?;
                                let _ = self.fetch_missing_blobs_from(&transport, peer).await;
                            }
                        }
                        SyncMsg::Ack { vv } => {
                            if self.peer_allows_send(peer).await? {
                                self.send_missing_ops(&mut *session, peer, &vv).await?;
                            }
                        }
                        SyncMsg::Ping => {
                            session.send(SyncMsg::Pong).await?;
                        }
                        SyncMsg::Pong | SyncMsg::Hello { .. } => {}
                    }
                }
            }
        }

        Ok(())
    }

    /// 启动后台常驻同步任务：接收远端入站会话，并对已信任设备维护退避重连循环。
    pub fn spawn_background(
        self,
        transport: Arc<dyn Transport>,
        transport_permit: SyncPermit,
    ) -> Vec<tokio::task::JoinHandle<()>> {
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

        let dial_engine = self;
        let dial_task = tokio::spawn(async move {
            let mut backoff_secs = BACKOFF_INITIAL_SECS;
            let mut local_rx = dial_engine.inner.local_op_tx.subscribe();

            loop {
                if !transport_permit.is_current() {
                    break;
                }

                let devices = dial_engine
                    .inner
                    .store
                    .list_devices()
                    .await
                    .unwrap_or_default();
                let mut any_attempted = false;
                let mut any_succeeded = false;

                for dev in devices {
                    if !dev.trusted
                        || dev.sync_mode == SyncMode::Off
                        || dev.device_id == dial_engine.local_id()
                    {
                        continue;
                    }
                    let current_state = dial_engine
                        .peer_states()
                        .get(&dev.device_id)
                        .copied()
                        .unwrap_or(PeerConnectionState::Idle);
                    if current_state == PeerConnectionState::Live {
                        continue;
                    }

                    let permit = transport_permit.clone();
                    if !permit.is_current() {
                        break;
                    }
                    let Ok(attempt) = dial_engine.begin_attempt(
                        &permit,
                        dev.device_id,
                        PeerConnectionState::Connecting,
                    ) else {
                        break;
                    };
                    any_attempted = true;
                    match permit.run(transport.connect(dev.device_id)).await {
                        Ok(Ok(session)) => {
                            any_succeeded = true;
                            let eng = dial_engine.clone();
                            let tr = Arc::clone(&transport);
                            tokio::spawn(async move {
                                let peer = session.peer_id();
                                if let Ok(Err(err)) = permit
                                    .run(eng.run_live_attempt(session, tr, true, &attempt))
                                    .await
                                {
                                    let _ = err;
                                    eng.log_peer_diagnostic(peer, "session_ended");
                                }
                            });
                        }
                        Ok(Err(err)) => {
                            let _ = err;
                            dial_engine.log_peer_diagnostic(dev.device_id, "dial_failed");
                            attempt.exchange(false);
                            attempt.finish(PeerConnectionState::Backoff);
                        }
                        Err(_) => break,
                    }
                }

                if any_attempted {
                    if any_succeeded {
                        backoff_secs = BACKOFF_INITIAL_SECS;
                    } else {
                        backoff_secs = (backoff_secs * 2).min(BACKOFF_MAX_SECS);
                    }
                    tokio::select! {
                        _ = tokio::time::sleep(Duration::from_secs(backoff_secs)) => {}
                        _ = dial_engine.inner.wake_notify.notified() => {
                            backoff_secs = BACKOFF_INITIAL_SECS;
                        }
                        _ = local_rx.recv() => {
                            backoff_secs = BACKOFF_INITIAL_SECS;
                        }
                    }
                } else {
                    // 无待连接设备或所有已信任设备均已在线时纯事件驱动等待，保持 0% 空闲 CPU
                    backoff_secs = BACKOFF_INITIAL_SECS;
                    tokio::select! {
                        _ = dial_engine.inner.wake_notify.notified() => {}
                        _ = local_rx.recv() => {}
                    }
                }
            }
        });

        vec![accept_task, dial_task]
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
        if !self.is_peer_trusted(peer).await? {
            return Err(SyncError::UntrustedDevice(peer));
        }
        let attempt = self.begin_attempt(permit, peer, PeerConnectionState::Handshaking)?;
        match self
            .run_catchup_handshake(&mut *session, peer, false, &attempt)
            .await
        {
            Ok((applied, receives_images)) => {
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

    async fn run_catchup_handshake(
        &self,
        session: &mut dyn Session,
        peer: DeviceId,
        is_initiator: bool,
        attempt: &PeerAttempt,
    ) -> Result<(usize, bool), SyncError> {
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
            session.send(hello).await?;
            self.expect_hello(session).await?
        } else {
            let rv = self.expect_hello(session).await?;
            session.send(hello).await?;
            rv
        };

        attempt.phase(PeerConnectionState::CatchingUp);
        let allow_send = self.peer_allows_send(peer).await?;
        let allow_recv = self.peer_allows_recv(peer).await?;

        // 发起方先推自己多出的 Op，响应方接收并回推；避免双方同时写满缓冲区死锁
        let mut applied_count = 0usize;
        if is_initiator {
            if allow_send {
                self.send_missing_ops(session, peer, &remote_vv).await?;
            } else {
                session
                    .send(SyncMsg::Ops {
                        ops: Vec::new(),
                        has_more: false,
                    })
                    .await?;
            }
            applied_count += self
                .recv_ops_batches(session, peer, allow_recv, attempt)
                .await?;
        } else {
            applied_count += self
                .recv_ops_batches(session, peer, allow_recv, attempt)
                .await?;
            if allow_send {
                self.send_missing_ops(session, peer, &remote_vv).await?;
            } else {
                session
                    .send(SyncMsg::Ops {
                        ops: Vec::new(),
                        has_more: false,
                    })
                    .await?;
            }
        }

        let final_vv = VersionVector::from_map(self.inner.store.version_vector().await?);
        session.send(SyncMsg::Ack { vv: final_vv }).await?;
        match session.recv().await? {
            Some(SyncMsg::Ack { .. }) => attempt.exchange(true),
            None => return Err(SyncError::Transport(crate::error::TransportError::Closed)),
            Some(_) => return Err(SyncError::Codec("expected Ack during catchup".to_owned())),
        }

        Ok((applied_count, allow_recv))
    }

    async fn expect_hello(&self, session: &mut dyn Session) -> Result<VersionVector, SyncError> {
        let Some(msg) = session.recv().await? else {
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
    ) -> Result<(), SyncError> {
        let mut cursor_vv = remote_vv.entries.clone();
        loop {
            let batch = self
                .inner
                .store
                .ops_since(&cursor_vv, MAX_OPS_BATCH_COUNT, MAX_OPS_BATCH_BYTES)
                .await?;

            if batch.is_empty() || !self.peer_allows_send(peer).await? {
                session
                    .send(SyncMsg::Ops {
                        ops: Vec::new(),
                        has_more: false,
                    })
                    .await?;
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
                .ops_since(&cursor_vv, 1, MAX_OPS_BATCH_BYTES)
                .await?;
            let has_more = !probe.is_empty();
            // A direction change can occur while the database batch is loading.
            if !self.peer_allows_send(peer).await? {
                session
                    .send(SyncMsg::Ops {
                        ops: Vec::new(),
                        has_more: false,
                    })
                    .await?;
                break;
            }
            session
                .send(SyncMsg::Ops {
                    ops: envelopes,
                    has_more,
                })
                .await?;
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
    ) -> Result<usize, SyncError> {
        const MAX_DEFERRED_UNTRUSTED: usize = 4096;

        let mut applied = 0usize;
        // 同一轮 catchup 中，新加入设备 C 的 Op 可能按 origin_device 字典序排在
        // A 签发的 `DeviceAdded(C)` 之前到达；暂存待本轮结束后做不动点重试。
        let mut deferred_untrusted: Vec<OpEnvelope> = Vec::new();
        loop {
            let Some(msg) = session.recv().await? else {
                return Err(SyncError::Transport(crate::error::TransportError::Closed));
            };
            match msg {
                SyncMsg::Ops { ops, has_more } => {
                    if allow_recv {
                        for env in ops {
                            if !self.peer_allows_recv(peer).await? {
                                break;
                            }
                            match self.apply_received_clip_or_meta(attempt, env.clone()).await {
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
                    return Ok(applied);
                }
                match self.apply_received_clip_or_meta(attempt, env.clone()).await {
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

        Ok(applied)
    }

    async fn fetch_missing_blobs_from(
        &self,
        transport: &Arc<dyn Transport>,
        peer: DeviceId,
    ) -> Result<(), SyncError> {
        let missing = self.inner.store.missing_blobs(32).await?;
        for (hash, size) in missing {
            if size > AUTO_FETCH_BLOB_MAX_BYTES {
                continue;
            }
            if !self.peer_allows_recv(peer).await? {
                break;
            }
            match transport.fetch_blob(peer, hash).await {
                Ok(bytes) => {
                    if !self.peer_allows_recv(peer).await? {
                        break;
                    }
                    if self.inner.store.put_blob(hash, bytes).await.is_err() {
                        self.log_peer_diagnostic(peer, "attachment_failed");
                    } else {
                        self.log_peer_diagnostic(peer, "attachment_applied");
                    }
                }
                Err(err) => {
                    let _ = err;
                    self.log_peer_diagnostic(peer, "attachment_failed");
                }
            }
        }
        Ok(())
    }

    async fn append_and_broadcast_local_op(
        &self,
        hlc: Hlc,
        op: Op,
    ) -> Result<OpEnvelope, SyncError> {
        let _guard = self.inner.local_append_lock.lock().await;
        let origin = self.local_id();
        let current_vv = self.inner.store.version_vector().await?;
        let expected_seq = current_vv.get(&origin).copied().unwrap_or(0) + 1;
        let env = OpEnvelope {
            origin,
            seq: expected_seq,
            hlc,
            op,
        };
        let encoded = env.encode()?;
        let _actual_seq = self
            .inner
            .store
            .append_local_op(origin, hlc, encoded)
            .await?;
        let _ = self.inner.local_op_tx.send(env.clone());
        self.inner.wake_notify.notify_waiters();
        Ok(env)
    }

    async fn verify_envelope_trust(&self, env: &OpEnvelope) -> Result<(), SyncError> {
        if env.origin == self.local_id() {
            return Ok(());
        }

        match &env.op {
            Op::DeviceAdded {
                device,
                signer,
                signature,
            } => {
                if !self.is_peer_trusted(*signer).await? {
                    return Err(SyncError::UntrustedDevice(*signer));
                }
                if !verify_device_added(*signer, device, env.hlc, signature) {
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
                if !verify_device_removed(*signer, *device_id, env.hlc, signature) {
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

    async fn apply_in_order(&self, env: OpEnvelope, now_ms: u64) -> Result<(), SyncError> {
        let raw_bytes = env.encode()?;
        let mut universal_payload: Option<(ContentHash, Vec<Format>, Hlc)> = None;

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
                            remote_formats.push(RemoteFormat::BlobRef {
                                mime: mime.clone(),
                                hash: *hash,
                                size: *size,
                            });
                        }
                    }
                }
                if !inline_formats.is_empty() {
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
            Op::DeviceAdded { device, signer, .. } => RemoteOpMutation::DeviceAdded {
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
            },
            Op::DeviceRemoved { device_id, .. } => RemoteOpMutation::DeviceRemoved {
                device_id: *device_id,
            },
        };

        let applied = self
            .inner
            .store
            .apply_remote_op(env.origin, env.seq, env.hlc, raw_bytes, mutation)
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
            AppliedRemoteOp::ClipInserted { summary, .. } => {
                let _ = self.inner.event_tx.send(SyncEvent::RemoteClipArrived {
                    summary,
                    merged: false,
                });
                self.maybe_emit_universal_clipboard(universal_payload, now_ms);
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
            AppliedRemoteOp::DeviceAdded(_) | AppliedRemoteOp::DeviceRemoved(_) => {
                let _ = self.inner.event_tx.send(SyncEvent::DeviceListChanged);
                self.inner.wake_notify.notify_waiters();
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
        let age_ms = now_ms.saturating_sub(created_hlc.physical_ms());
        if age_ms <= cfg.universal_clipboard_window_ms {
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

    async fn is_peer_trusted(&self, peer: DeviceId) -> Result<bool, SyncError> {
        if peer == self.local_id() {
            return Ok(true);
        }
        Ok(self
            .inner
            .store
            .get_device(peer)
            .await?
            .is_some_and(|d| d.trusted))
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
        Ok(self
            .inner
            .store
            .get_device(peer)
            .await?
            .is_some_and(|d| d.trusted && d.sync_mode.allows_send()))
    }

    async fn peer_allows_recv(&self, peer: DeviceId) -> Result<bool, SyncError> {
        Ok(self
            .inner
            .store
            .get_device(peer)
            .await?
            .is_some_and(|d| d.trusted && d.sync_mode.allows_recv()))
    }

    fn tick_clock(&self, now_ms: u64) -> Result<Hlc, SyncError> {
        let mut clock = self
            .inner
            .clock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        clock
            .tick(now_ms)
            .map_err(|e| SyncError::Clock(e.to_string()))
    }
}

fn current_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|d| u64::try_from(d.as_millis()).ok())
        .unwrap_or(0)
}

#[cfg(test)]
mod regular_path_tests {
    use super::*;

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
