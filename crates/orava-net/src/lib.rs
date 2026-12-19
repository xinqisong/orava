//! Orava P2P 网络传输层：基于 `iroh` 1.7（QUIC、Ed25519 公钥身份、打洞与中继）实现
//! `orava-sync` 的 [`Transport`] trait，并承载 `orava-pair/1` 配对协议与 `orava-blob/1` 按需 Blob 流。

mod framing;
mod lan_discovery;

use std::collections::BTreeMap;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use iroh::address_lookup::memory::MemoryLookup;
use iroh::endpoint::{
    ConnectError, ConnectingError, Connection, ConnectionError, RecvStream, SendStream,
    TransportErrorCode, presets,
};
use iroh::{
    Endpoint, EndpointAddr, PublicKey, RelayMap, RelayMode, RelayUrl, SecretKey, TransportAddr,
    Watcher,
};
use orava_core::{ContentHash, DeviceId};
use orava_sync::{
    BoxFuture, DeviceInfo, GroupKey, PairWireMsg, PairingInvite, RegularPath, Session, SyncError,
    SyncMsg, Transport, TransportError, compute_pairing_mac, random_challenge_nonce,
    verify_pairing_mac,
};
use thiserror::Error;
use tokio::sync::{mpsc, watch};
use tokio::task::JoinSet;
use tokio_stream::StreamExt;

use crate::framing::{
    MAX_BLOB_FRAME_BYTES, MAX_CONTROL_FRAME_BYTES, read_frame, read_raw_frame, write_frame,
    write_raw_frame,
};

/// 同步控制流 ALPN。
pub const SYNC_ALPN: &[u8] = b"orava-sync/1";
/// 按需 Blob 流式拉取 ALPN。
pub const BLOB_ALPN: &[u8] = b"orava-blob/1";
/// 一次性邀请码 / 二维码配对 ALPN。
pub const PAIR_ALPN: &[u8] = b"orava-pair/1";
/// 离线加密信箱加密配置同步 ALPN（独立于 `orava-sync/1`，兼容旧版节点）。
pub const CFG_ALPN: &[u8] = b"orava-cfg/1";
/// `orava-cfg/1` 单帧硬上限（16 KiB）。
pub const MAX_CFG_FRAME_BYTES: usize = 16 * 1024;
const PATH_PROBE_ALPN: &[u8] = b"orava-path-probe/1";
const CONTROL_FLUSH_TIMEOUT: Duration = Duration::from_secs(2);
const BLOB_FLUSH_TIMEOUT: Duration = Duration::from_secs(60);
const PAIRING_INBOUND_TIMEOUT: Duration = Duration::from_secs(30);
const CFG_INBOUND_TIMEOUT: Duration = Duration::from_secs(5);
const CFG_OUTBOUND_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_CONCURRENT_BLOB_STREAMS: usize = 4;

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum RelaySelection {
    Default,
    Custom(String),
    Disabled,
}

impl From<bool> for RelaySelection {
    fn from(enabled: bool) -> Self {
        if enabled {
            Self::Default
        } else {
            Self::Disabled
        }
    }
}

pub fn validate_relay_url(raw: &str) -> Result<RelayUrl, NetError> {
    if raw.len() > 256 {
        return Err(NetError::InvalidRelayUrl);
    }
    let authority = raw
        .strip_prefix("https://")
        .and_then(|rest| rest.split(['/', '?', '#']).next())
        .ok_or(NetError::InvalidRelayUrl)?;
    if authority.is_empty()
        || authority.contains('@')
        || raw
            .chars()
            .any(|c| c.is_whitespace() || c.is_control() || "\\\"<>^{}|#`".contains(c))
        || raw.as_bytes().iter().enumerate().any(|(i, &b)| {
            b == b'%'
                && !raw
                    .as_bytes()
                    .get(i + 1..i + 3)
                    .is_some_and(|digits| digits.iter().all(u8::is_ascii_hexdigit))
        })
    {
        return Err(NetError::InvalidRelayUrl);
    }
    let url = raw
        .parse::<RelayUrl>()
        .map_err(|_| NetError::InvalidRelayUrl)?;
    if url
        .host_str()
        .is_none_or(|host| host.trim_end_matches('.').is_empty())
    {
        return Err(NetError::InvalidRelayUrl);
    }
    Ok(url)
}

/// Measures the elapsed time until the custom relay connection comes online.
pub async fn test_relay_url(raw_url: &str) -> Result<u32, NetError> {
    let url = validate_relay_url(raw_url)?;
    let ep = Endpoint::builder(presets::Minimal)
        .relay_mode(RelayMode::Custom(RelayMap::from(url)))
        .bind()
        .await
        .map_err(|err| NetError::Bind(err.to_string()))?;
    // 调用方取消测试时也要等临时端点关闭。
    let (mut tx, rx) = tokio::sync::oneshot::channel();
    tokio::spawn(async move {
        let start = std::time::Instant::now();
        let result = tokio::select! {
            _ = tx.closed() => None,
            online = tokio::time::timeout(Duration::from_secs(4), ep.online()) => Some(
                online.map(|_| u32::try_from(start.elapsed().as_millis()).unwrap_or(u32::MAX))
                    .map_err(|_| NetError::RelayTimeout)
            ),
        };
        ep.close().await;
        if let Some(result) = result {
            let _ = tx.send(result);
        }
    });
    rx.await.map_err(|_| NetError::RelayTimeout)?
}

pub type OnPeerPathLearnedFn =
    Arc<dyn Fn(DeviceId, Vec<String>, Option<String>) -> BoxFuture<'static, ()> + Send + Sync>;

/// 入站 `orava-cfg/1` 加密配置信封回调：由宿主验证组密钥解密、LWW 裁决并原子落盘。
pub type OnConfigEnvelopeFn =
    Arc<dyn Fn(DeviceId, Vec<u8>) -> BoxFuture<'static, ()> + Send + Sync>;

/// 发送 `orava-cfg/1` 加密配置信封的结果（对端为不支持该 ALPN 的旧版节点时优雅跳过）。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ConfigSendOutcome {
    Sent,
    Unsupported,
    Unreachable,
}

#[derive(Clone, Default)]
pub struct TransportOptions {
    pub preferred_port: Option<u16>,
    pub lan_discovery: bool,
    pub on_peer_path_learned: Option<OnPeerPathLearnedFn>,
    pub on_peer_discovered: Option<Arc<dyn Fn(DeviceId) + Send + Sync>>,
    pub on_network_changed: Option<Arc<dyn Fn() + Send + Sync>>,
    pub cfg_authorizer: Option<ProbeAuthorizer>,
    pub on_config_envelope: Option<OnConfigEnvelopeFn>,
}

#[derive(Clone, Default)]
struct PeerAddresses {
    peers: Arc<RwLock<BTreeMap<DeviceId, PeerAddressEntry>>>,
    lookup: MemoryLookup,
    allow_relay: bool,
    loopback_only: bool,
}

#[derive(Default)]
struct PeerAddressEntry {
    known: Option<EndpointAddr>,
    discovered: Option<SocketAddr>,
}

impl PeerAddressEntry {
    fn endpoint_addr(&self, id: PublicKey) -> EndpointAddr {
        let mut addr = self.known.clone().unwrap_or_else(|| EndpointAddr::new(id));
        if let Some(discovered) = self.discovered {
            addr = addr.with_ip_addr(discovered);
        }
        addr
    }
}

impl PeerAddresses {
    fn filter(&self, addr: EndpointAddr) -> EndpointAddr {
        let mut filtered = EndpointAddr::new(addr.id);
        for ip in addr.ip_addrs().copied().map(canonical_addr) {
            if usable_direct(&ip) || (self.loopback_only && ip.ip().is_loopback() && ip.port() != 0)
            {
                filtered = filtered.with_ip_addr(ip);
            }
        }
        if self.allow_relay {
            for relay in addr.relay_urls() {
                filtered = filtered.with_relay_url(relay.clone());
            }
        }
        filtered
    }

    fn update(&self, addr: EndpointAddr, merge: bool) {
        let addr = self.filter(addr);
        let peer = DeviceId::from_bytes(*addr.id.as_bytes());
        let mut peers = self
            .peers
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let id = addr.id;
        if !merge && addr.addrs.is_empty() {
            peers.remove(&peer);
            self.lookup.remove_endpoint_info(id);
            return;
        }
        let entry = peers.entry(peer).or_default();
        if merge && let Some(known) = &mut entry.known {
            known.addrs.extend(addr.addrs);
        } else {
            entry.known = Some(addr);
        }
        self.lookup.set_endpoint_info(entry.endpoint_addr(id));
    }

    fn discover(&self, endpoint: EndpointAddr, addr: SocketAddr) {
        let peer = DeviceId::from_bytes(*endpoint.id.as_bytes());
        let mut peers = self
            .peers
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let entry = peers.entry(peer).or_default();
        entry.discovered = Some(addr);
        self.lookup
            .set_endpoint_info(entry.endpoint_addr(endpoint.id));
    }
}

#[derive(Debug, Error)]
pub enum NetError {
    #[error("failed to bind iroh endpoint: {0}")]
    Bind(String),
    #[error("invalid peer id: {0}")]
    InvalidPeerId(String),
    #[error("pairing failed: {0}")]
    Pairing(String),
    #[error("direct connection failed while relay is disabled")]
    PairRelayDisabled,
    #[error("pairing timed out")]
    PairTimeout,
    #[error("invite expired")]
    PairExpired,
    #[error("invite unavailable")]
    PairInvalidated,
    #[error("pairing verification failed")]
    PairVerification,
    #[error("invalid relay URL")]
    InvalidRelayUrl,
    #[error("relay did not come online within four seconds")]
    RelayTimeout,
}

/// 异步 Blob 读取回调：供 `orava-blob/1` 入站请求从 `orava-store` 读取本地已落盘的 Blob。
pub type BlobReaderFn =
    Arc<dyn Fn(DeviceId, ContentHash) -> BoxFuture<'static, Option<Vec<u8>>> + Send + Sync>;

/// 邀请方收到新设备成功配对时的回调（上层可在此写入签名的 `DeviceAdded` Op）。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PathProbeResult {
    Reached(RegularPath),
    Unsupported,
    Undetermined,
}

pub type ProbeAuthorizer = Arc<dyn Fn(DeviceId) -> BoxFuture<'static, bool> + Send + Sync>;

pub type OnPairedFn =
    Arc<dyn Fn(DeviceInfo) -> BoxFuture<'static, Result<(), SyncError>> + Send + Sync>;

/// 加入方完成配对后的结果（含邀请方设备信息与 256-bit 设备组密钥）。
#[derive(Clone)]
pub struct PairingResult {
    pub inviter: DeviceInfo,
    pub group_key: GroupKey,
    pub inviter_addr: EndpointAddr,
}

#[derive(Default)]
struct BlobSlot {
    dial: Arc<tokio::sync::Mutex<()>>,
    connection: Option<Connection>,
}

struct PendingInvite {
    failures: u8,
    claim: Arc<tokio::sync::Mutex<()>>,
    invite: PairingInvite,
    inviter_info: DeviceInfo,
    group_key: GroupKey,
    on_paired: OnPairedFn,
}

/// 基于 `iroh` 1.7 的 P2P QUIC 传输层实现。
pub struct IrohTransport {
    // None blocks redial after revocation until the engine explicitly restores trust.
    blobs: Mutex<BTreeMap<DeviceId, Option<BlobSlot>>>,
    endpoint: Endpoint,
    permit: Option<orava_sync::SyncPermit>,
    local_id: DeviceId,
    peer_addrs: PeerAddresses,
    pending_invite: Arc<Mutex<Option<PendingInvite>>>,
    inbound_sync_rx: tokio::sync::Mutex<mpsc::UnboundedReceiver<Box<dyn Session>>>,
    tasks: tokio::sync::Mutex<JoinSet<()>>,
    on_peer_path_learned: Option<OnPeerPathLearnedFn>,
}

impl IrohTransport {
    /// 启动 `iroh` QUIC 端点并开始后台路由 `orava-sync/1`、`orava-blob/1`、`orava-pair/1` 三类连接。
    ///
    /// - `enable_n0_relay = true`：使用 `presets::N0`（支持公网打洞、中继与 DNS 地址发现）。
    /// - `enable_n0_relay = false`：使用 `presets::Minimal`（纯本地/局域网直连，适合离线与回环测试）。
    pub async fn bind(
        secret_bytes: [u8; 32],
        enable_n0_relay: bool,
        blob_reader: BlobReaderFn,
    ) -> Result<Arc<Self>, NetError> {
        Self::bind_inner(
            secret_bytes,
            enable_n0_relay.into(),
            blob_reader,
            None,
            false,
            None,
            TransportOptions::default(),
        )
        .await
    }

    /// 应用运行时只让当前启用周期的端点处理数据或邀请码。
    pub async fn bind_guarded(
        secret_bytes: [u8; 32],
        enable_n0_relay: bool,
        blob_reader: BlobReaderFn,
        permit: orava_sync::SyncPermit,
    ) -> Result<Arc<Self>, NetError> {
        Self::bind_inner(
            secret_bytes,
            (enable_n0_relay && permit.allow_relay()).into(),
            blob_reader,
            Some(permit),
            false,
            None,
            TransportOptions::default(),
        )
        .await
    }

    /// Isolated local-only endpoint for transport tests. No discovery or relay.
    #[doc(hidden)]
    pub async fn bind_loopback_for_test(
        secret_bytes: [u8; 32],
        blob_reader: BlobReaderFn,
        permit: Option<orava_sync::SyncPermit>,
    ) -> Result<Arc<Self>, NetError> {
        Self::bind_inner(
            secret_bytes,
            RelaySelection::Disabled,
            blob_reader,
            permit,
            true,
            None,
            TransportOptions::default(),
        )
        .await
    }

    pub async fn bind_probing(
        secret_bytes: [u8; 32],
        relay: RelaySelection,
        blob_reader: BlobReaderFn,
        permit: orava_sync::SyncPermit,
        probe_authorizer: ProbeAuthorizer,
        options: TransportOptions,
    ) -> Result<Arc<Self>, NetError> {
        let relay = if permit.allow_relay() {
            relay
        } else {
            RelaySelection::Disabled
        };
        Self::bind_inner(
            secret_bytes,
            relay,
            blob_reader,
            Some(permit),
            false,
            Some(probe_authorizer),
            options,
        )
        .await
    }

    #[doc(hidden)]
    pub async fn bind_direct_probe_for_test(
        secret_bytes: [u8; 32],
        blob_reader: BlobReaderFn,
        probe_authorizer: ProbeAuthorizer,
    ) -> Result<Arc<Self>, NetError> {
        Self::bind_inner(
            secret_bytes,
            RelaySelection::Disabled,
            blob_reader,
            None,
            true,
            Some(probe_authorizer),
            TransportOptions::default(),
        )
        .await
    }

    #[doc(hidden)]
    pub async fn bind_loopback_with_options_for_test(
        secret_bytes: [u8; 32],
        blob_reader: BlobReaderFn,
        options: TransportOptions,
    ) -> Result<Arc<Self>, NetError> {
        Self::bind_inner(
            secret_bytes,
            RelaySelection::Disabled,
            blob_reader,
            None,
            true,
            None,
            options,
        )
        .await
    }

    async fn bind_inner(
        secret_bytes: [u8; 32],
        relay: RelaySelection,
        blob_reader: BlobReaderFn,
        permit: Option<orava_sync::SyncPermit>,
        loopback_only: bool,
        probe_authorizer: Option<ProbeAuthorizer>,
        options: TransportOptions,
    ) -> Result<Arc<Self>, NetError> {
        let secret_key = SecretKey::from_bytes(&secret_bytes);
        let mut alpns = vec![SYNC_ALPN.to_vec(), BLOB_ALPN.to_vec(), PAIR_ALPN.to_vec()];
        if probe_authorizer.is_some() {
            alpns.push(PATH_PROBE_ALPN.to_vec());
        }
        if options.on_config_envelope.is_some() {
            alpns.push(CFG_ALPN.to_vec());
        }
        let peer_addrs = PeerAddresses {
            allow_relay: relay != RelaySelection::Disabled,
            loopback_only,
            ..Default::default()
        };
        let relay_mode = match &relay {
            RelaySelection::Custom(raw) => {
                RelayMode::Custom(RelayMap::from(validate_relay_url(raw)?))
            }
            RelaySelection::Default => RelayMode::Default,
            RelaySelection::Disabled => RelayMode::Disabled,
        };
        let builder = || {
            let builder = match relay {
                RelaySelection::Default => Endpoint::builder(presets::N0),
                RelaySelection::Disabled if permit.is_none() || loopback_only => {
                    Endpoint::builder(presets::Minimal)
                }
                _ => Endpoint::builder(presets::N0DisableRelay),
            };
            let builder = if relay == RelaySelection::Default {
                builder
            } else {
                builder.relay_mode(relay_mode.clone())
            };
            builder
                .secret_key(secret_key.clone())
                .alpns(alpns.clone())
                .address_lookup(peer_addrs.lookup.clone())
        };

        let endpoint = if loopback_only {
            builder()
                .clear_ip_transports()
                .bind_addr("127.0.0.1:0")
                .map_err(|err| NetError::Bind(err.to_string()))?
                .bind()
                .await
                .map_err(|err| NetError::Bind(err.to_string()))?
        } else if let Some(port) = options.preferred_port.filter(|port| *port >= 1024) {
            // 一个地址族端口冲突时，另一个仍优先使用指定端口。
            let mut bound = None;
            for (v4, v6) in [(port, port), (port, 0), (0, port)] {
                let fixed = builder()
                    .clear_ip_transports()
                    .bind_addr((Ipv4Addr::UNSPECIFIED, v4))
                    .and_then(|builder| builder.bind_addr((Ipv6Addr::UNSPECIFIED, v6)));
                if let Ok(fixed) = fixed
                    && let Ok(ep) = fixed.bind().await
                {
                    bound = Some(ep);
                    break;
                }
            }
            if let Some(endpoint) = bound {
                endpoint
            } else {
                tracing::warn!("preferred sync port unavailable; using an automatic port");
                builder()
                    .bind()
                    .await
                    .map_err(|err| NetError::Bind(err.to_string()))?
            }
        } else {
            builder()
                .bind()
                .await
                .map_err(|err| NetError::Bind(err.to_string()))?
        };

        let local_id = DeviceId::from_bytes(*endpoint.id().as_bytes());
        let (network_tx, network_rx) = watch::channel(());
        let mut tasks = JoinSet::new();
        tasks.spawn(run_until_revoked(
            permit.clone(),
            watch_network(endpoint.clone(), network_tx, options.on_network_changed),
        ));
        if options.lan_discovery
            && !loopback_only
            && let Some(authorize) = probe_authorizer.clone()
        {
            tasks.spawn(run_until_revoked(
                permit.clone(),
                lan_discovery::run(
                    endpoint.clone(),
                    secret_key,
                    network_rx,
                    authorize,
                    peer_addrs.clone(),
                    options.on_peer_discovered,
                ),
            ));
        }
        let pending_invite = Arc::new(Mutex::new(None));
        let (inbound_sync_tx, inbound_sync_rx) = mpsc::unbounded_channel();

        let accept_ep = endpoint.clone();
        let accept_addrs = peer_addrs.clone();
        let inbound_learned = options.on_peer_path_learned.clone();
        let cfg_authorizer = options.cfg_authorizer.clone();
        let on_config_envelope = options.on_config_envelope.clone();
        let accept_pending = Arc::clone(&pending_invite);
        let inbound_permit = permit.clone();
        tasks.spawn(run_until_revoked(permit.clone(), async move {
            run_accept_router(
                accept_ep,
                accept_addrs,
                accept_pending,
                blob_reader,
                inbound_sync_tx,
                inbound_permit,
                InboundHandlers {
                    probe_authorizer,
                    on_learned: inbound_learned,
                    cfg_authorizer,
                    on_config_envelope,
                },
            )
            .await;
        }));

        Ok(Arc::new(Self {
            blobs: Mutex::default(),
            endpoint,
            permit,
            local_id,
            peer_addrs,
            pending_invite,
            inbound_sync_rx: tokio::sync::Mutex::new(inbound_sync_rx),
            tasks: tokio::sync::Mutex::new(tasks),
            on_peer_path_learned: options.on_peer_path_learned,
        }))
    }

    /// 返回当前端点完整地址（含公钥、监听直连地址与中继 URL）。
    pub fn endpoint_addr(&self) -> EndpointAddr {
        self.endpoint.addr()
    }

    /// 等待端点上线并完成中继地址发现（仅在开启中继模式时有意义）。
    pub async fn wait_online(&self) {
        self.endpoint.online().await;
    }

    /// 记录对端可达地址（直连 IP / 中继 URL），供后续 `connect` 与 `fetch_blob` 使用。
    pub fn known_peer_addrs(&self) -> Vec<EndpointAddr> {
        self.peer_addrs
            .peers
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .iter()
            .filter_map(|(peer, entry)| {
                PublicKey::from_bytes(peer.as_bytes())
                    .ok()
                    .map(|id| entry.endpoint_addr(id))
            })
            .collect()
    }

    pub fn remember_peer_addr(&self, addr: EndpointAddr) {
        self.peer_addrs.update(addr, true);
    }

    pub fn set_peer_known_addrs(
        &self,
        peer: DeviceId,
        direct_addrs: &[String],
        relay_url: Option<&str>,
    ) {
        let Ok(id) = PublicKey::from_bytes(peer.as_bytes()) else {
            return;
        };
        let mut addr = EndpointAddr::new(id);
        for direct in direct_addrs
            .iter()
            .filter_map(|raw| raw.trim().parse::<SocketAddr>().ok())
        {
            addr = addr.with_ip_addr(direct);
        }
        if let Some(url) = relay_url.and_then(|url| validate_relay_url(url).ok()) {
            addr = addr.with_relay_url(url);
        }
        if self.peer_addrs.filter(addr.clone()).addrs.is_empty() {
            let mut slots = self
                .blobs
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(Some(slot)) = slots.get_mut(&peer) {
                if let Some(conn) = slot.connection.take() {
                    conn.close(0_u32.into(), b"addresses_cleared");
                }
                slots.remove(&peer);
            }
        }
        self.peer_addrs.update(addr, false);
    }

    pub fn local_direct_addrs(&self) -> Vec<String> {
        direct_addrs(&self.endpoint.addr())
            .into_iter()
            .map(|addr| addr.to_string())
            .collect()
    }

    pub fn create_pairing_invite(
        &self,
        local_info: DeviceInfo,
        group_key: GroupKey,
        now_ms: u64,
        on_paired: OnPairedFn,
    ) -> PairingInvite {
        let addr = self.endpoint.addr();
        let relay_url = addr.relay_urls().next().map(ToString::to_string);
        let mut direct_addrs = self.local_direct_addrs();
        if direct_addrs.is_empty() && self.peer_addrs.loopback_only {
            direct_addrs.extend(addr.ip_addrs().map(ToString::to_string));
        }

        let invite = PairingInvite::generate(
            self.local_id,
            local_info.name.clone(),
            local_info.platform.clone(),
            relay_url,
            direct_addrs,
            now_ms,
        );

        let mut slot = self
            .pending_invite
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *slot = Some(PendingInvite {
            failures: 0,
            claim: Arc::default(),
            invite: invite.clone(),
            inviter_info: local_info,
            group_key,
            on_paired,
        });
        invite
    }

    /// 加入方根据邀请码连接邀请方（ALPN `orava-pair/1`），执行 HMAC 挑战应答并接收 256-bit 组密钥。
    pub async fn pair_with_invite(
        &self,
        invite: &PairingInvite,
        local_info: DeviceInfo,
    ) -> Result<PairingResult, NetError> {
        guarded(
            &self.permit,
            NetError::Pairing("transport configuration changed".to_owned()),
            async {
                tokio::time::timeout(
                    Duration::from_secs(20),
                    self.pair_with_invite_inner(invite, local_info),
                )
                .await
                .map_err(|_| NetError::PairTimeout)?
            },
        )
        .await
    }

    async fn pair_with_invite_inner(
        &self,
        invite: &PairingInvite,
        local_info: DeviceInfo,
    ) -> Result<PairingResult, NetError> {
        if invite.is_expired(current_unix_ms()) {
            return Err(NetError::PairExpired);
        }
        let inviter_addr = self.peer_addrs.filter(invite_to_endpoint_addr(invite)?);
        let direct_only = !self.peer_addrs.allow_relay;
        if direct_only
            && inviter_addr.addrs.is_empty()
            && self
                .resolve_peer_addr(invite.node_id)
                .is_ok_and(|a| a.addrs.is_empty())
        {
            return Err(NetError::PairRelayDisabled);
        }

        let conn = tokio::time::timeout(
            Duration::from_secs(18),
            self.endpoint.connect(inviter_addr.clone(), PAIR_ALPN),
        )
        .await
        .map_err(|_| {
            if direct_only {
                NetError::PairRelayDisabled
            } else {
                NetError::PairTimeout
            }
        })?
        .map_err(|_| {
            if direct_only {
                NetError::PairRelayDisabled
            } else {
                NetError::Pairing("connection failed".into())
            }
        })?;

        let (mut send, mut recv) = conn
            .open_bi()
            .await
            .map_err(|e| NetError::Pairing(format!("open_bi failed: {e}")))?;

        // QUIC 双向流由客户端先写帧触发服务端 accept_bi
        write_frame(&mut send, &PairWireMsg::Hello, MAX_CONTROL_FRAME_BYTES)
            .await
            .map_err(|e| NetError::Pairing(e.to_string()))?;

        let challenge = read_frame::<PairWireMsg>(&mut recv, MAX_CONTROL_FRAME_BYTES)
            .await
            .map_err(|e| NetError::Pairing(e.to_string()))?;
        let Some(PairWireMsg::Challenge { nonce }) = challenge else {
            return Err(NetError::Pairing("expected pairing challenge".to_owned()));
        };

        let mac = compute_pairing_mac(&invite.secret, &nonce, local_info.device_id)
            .map_err(|e| NetError::Pairing(e.to_string()))?;
        write_frame(
            &mut send,
            &PairWireMsg::Response {
                joiner: local_info,
                mac,
            },
            MAX_CONTROL_FRAME_BYTES,
        )
        .await
        .map_err(|e| NetError::Pairing(e.to_string()))?;

        let reply = read_frame::<PairWireMsg>(&mut recv, MAX_CONTROL_FRAME_BYTES)
            .await
            .map_err(|e| NetError::Pairing(e.to_string()))?;
        let _ = send.finish();

        match reply {
            Some(PairWireMsg::Accepted { inviter, group_key }) => {
                if inviter.device_id != invite.node_id {
                    return Err(NetError::PairVerification);
                }
                self.remember_peer_addr(inviter_addr.clone());
                Ok(PairingResult {
                    inviter,
                    group_key: GroupKey::from_bytes(group_key),
                    inviter_addr,
                })
            }
            Some(PairWireMsg::Rejected { reason }) => Err(match reason.as_str() {
                "no active pairing invite" => NetError::PairInvalidated,
                "pairing invite expired" => NetError::PairExpired,
                "peer identity mismatch" | "invalid pairing secret" => NetError::PairVerification,
                _ => NetError::Pairing("pairing rejected".into()),
            }),
            _ => Err(NetError::Pairing(
                "unexpected pairing response from inviter".to_owned(),
            )),
        }
    }

    /// 优雅关闭 QUIC 端点与接收路由任务。
    pub async fn close(&self) {
        self.tasks.lock().await.shutdown().await;
        self.endpoint.close().await;
    }

    pub fn local_listen_addrs(&self) -> Vec<SocketAddr> {
        self.endpoint.bound_sockets()
    }

    fn resolve_peer_addr(&self, peer: DeviceId) -> Result<EndpointAddr, TransportError> {
        let pk = PublicKey::from_bytes(peer.as_bytes())
            .map_err(|e| TransportError::Io(format!("invalid peer public key: {e}")))?;
        let peers = self
            .peer_addrs
            .peers
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        Ok(peers
            .get(&peer)
            .map_or_else(|| EndpointAddr::new(pk), |entry| entry.endpoint_addr(pk)))
    }
}

async fn run_until_revoked(permit: Option<orava_sync::SyncPermit>, task: impl Future<Output = ()>) {
    if let Some(permit) = permit {
        let _ = permit.run(task).await;
    } else {
        task.await;
    }
}

fn canonical_addr(addr: SocketAddr) -> SocketAddr {
    match addr {
        SocketAddr::V6(v6) if let Some(v4) = v6.ip().to_ipv4_mapped() => {
            SocketAddr::from((v4, addr.port()))
        }
        _ => addr,
    }
}

fn is_benchmarking_v4(ip: Ipv4Addr) -> bool {
    let [a, b, _, _] = ip.octets();
    a == 198 && (b == 18 || b == 19)
}

/// 手动输入、地址缓存与路径学习共用的直连地址检查。
pub fn usable_direct(addr: &SocketAddr) -> bool {
    let ip = addr.ip().to_canonical();
    addr.port() != 0
        && !ip.is_loopback()
        && !ip.is_unspecified()
        && !ip.is_multicast()
        && match ip {
            IpAddr::V4(v4) => !v4.is_broadcast() && !v4.is_link_local() && !is_benchmarking_v4(v4),
            IpAddr::V6(v6) => !v6.is_unicast_link_local(),
        }
}

fn direct_addrs(addr: &EndpointAddr) -> Vec<SocketAddr> {
    let mut addrs: Vec<_> = addr
        .ip_addrs()
        .copied()
        .map(canonical_addr)
        .filter(usable_direct)
        .collect();
    addrs.sort_unstable_by_key(|addr| {
        let lan = match addr.ip() {
            IpAddr::V4(ip) => ip.is_private() || ip.is_link_local(),
            IpAddr::V6(ip) => ip.is_unique_local() || ip.is_unicast_link_local(),
        };
        (addr.is_ipv6(), !lan, *addr)
    });
    addrs.dedup();
    addrs
}

async fn watch_network(
    endpoint: Endpoint,
    changed: watch::Sender<()>,
    on_change: Option<Arc<dyn Fn() + Send + Sync>>,
) {
    let watcher = endpoint.watch_addr();
    let mut previous = endpoint.addr();
    let mut addrs = std::pin::pin!(watcher.stream());
    while let Some(addr) = addrs.next().await {
        if previous.addrs != addr.addrs {
            previous = addr;
            changed.send_replace(());
            if let Some(on_change) = &on_change {
                on_change();
            }
        }
    }
}

fn watch_peer_paths(
    conn: &Connection,
    on_learned: Option<&OnPeerPathLearnedFn>,
    permit: Option<orava_sync::SyncPermit>,
) -> Option<tokio::task::JoinHandle<()>> {
    let on_learned = on_learned.cloned()?;
    let conn = conn.clone();
    let mut events = Box::pin(conn.path_events());
    Some(tokio::spawn(async move {
        let watch = async {
            let peer = DeviceId::from_bytes(*conn.remote_id().as_bytes());
            let mut previous = Vec::new();
            loop {
                let paths: Vec<_> = conn
                    .paths()
                    .iter()
                    .filter(|path| path.is_selected())
                    .map(|path| path.remote_addr().clone())
                    .collect();
                if paths != previous {
                    let mut direct = Vec::new();
                    let mut relay = None;
                    for addr in &paths {
                        match addr {
                            TransportAddr::Ip(addr) if usable_direct(addr) => {
                                direct.push(canonical_addr(*addr).to_string())
                            }
                            TransportAddr::Relay(url) => relay = Some(url.to_string()),
                            _ => {}
                        }
                    }
                    if !direct.is_empty() || relay.is_some() {
                        on_learned(peer, direct, relay).await;
                    }
                    previous = paths;
                }
                tokio::select! {
                    _ = conn.closed() => break,
                    event = events.next() => if event.is_none() { break; },
                }
            }
        };
        if let Some(permit) = permit {
            let _ = permit.run(watch).await;
        } else {
            watch.await;
        }
    }))
}

// Even a caller holding an old Arc (or a newly acquired engine permit) may
// not dial, accept or write on a transport from a revoked configuration.
async fn guarded<T, E>(
    permit: &Option<orava_sync::SyncPermit>,
    closed: E,
    operation: impl std::future::Future<Output = Result<T, E>>,
) -> Result<T, E> {
    if let Some(permit) = permit {
        permit.run(operation).await.map_err(|_| closed)?
    } else {
        operation.await
    }
}

impl IrohTransport {
    fn clear_cached_blob_connection(&self, peer: DeviceId, conn_id: usize) {
        let mut slots = self
            .blobs
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(Some(slot)) = slots.get_mut(&peer)
            && slot
                .connection
                .as_ref()
                .is_some_and(|c| c.stable_id() == conn_id)
        {
            slot.connection = None;
        }
    }

    async fn open_blob_stream(
        &self,
        peer: DeviceId,
    ) -> Result<(Connection, SendStream, RecvStream, bool), TransportError> {
        let slots = || {
            self.blobs
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
        };
        let dial = slots()
            .entry(peer)
            .or_insert_with(|| Some(BlobSlot::default()))
            .as_ref()
            .ok_or(TransportError::Closed)?
            .dial
            .clone();
        // Serialize connection setup only. Eviction can still close an in-flight stream.
        let _guard = dial.lock().await;
        let current = |slot: &&mut BlobSlot| Arc::ptr_eq(&slot.dial, &dial);
        let cached = slots()
            .get_mut(&peer)
            .and_then(Option::as_mut)
            .filter(current)
            .ok_or(TransportError::Closed)?
            .connection
            .clone();
        if let Some(conn) = cached
            && conn.close_reason().is_none()
            && let Ok((send, recv)) = conn.open_bi().await
        {
            return Ok((conn, send, recv, true));
        }
        let conn = self
            .endpoint
            .connect(self.resolve_peer_addr(peer)?, BLOB_ALPN)
            .await
            .map_err(|_| TransportError::Unreachable(peer))?;
        {
            let mut map = slots();
            let Some(slot) = map.get_mut(&peer).and_then(Option::as_mut).filter(current) else {
                conn.close(0_u32.into(), b"peer_revoked");
                return Err(TransportError::Closed);
            };
            slot.connection = Some(conn.clone());
        }
        let (send, recv) = conn
            .open_bi()
            .await
            .map_err(|e| TransportError::Io(e.to_string()))?;
        Ok((conn, send, recv, false))
    }

    async fn fetch_blob_once(
        &self,
        peer: DeviceId,
        hash: ContentHash,
    ) -> Result<Vec<u8>, (TransportError, bool)> {
        let (conn, mut send, mut recv, reused) = self
            .open_blob_stream(peer)
            .await
            .map_err(|err| (err, false))?;

        // 若在读到首个响应字节前发生 I/O 错误或被外层超时取消，摘除可能已静默半断的复用连接引用；
        // 不调用 conn.close()，避免误杀同一连接上正在健康传输的其他并发流。
        struct StaleConnGuard<'a> {
            transport: &'a IrohTransport,
            peer: DeviceId,
            conn_id: usize,
            armed: bool,
        }
        impl Drop for StaleConnGuard<'_> {
            fn drop(&mut self) {
                if self.armed {
                    self.transport
                        .clear_cached_blob_connection(self.peer, self.conn_id);
                }
            }
        }
        let mut stale_guard = StaleConnGuard {
            transport: self,
            peer,
            conn_id: conn.stable_id(),
            armed: true,
        };

        send.write_all(hash.as_bytes())
            .await
            .map_err(|e| (TransportError::Io(e.to_string()), reused))?;
        let _ = send.finish();

        let mut status = [0u8; 1];
        recv.read_exact(&mut status)
            .await
            .map_err(|e| (TransportError::Io(e.to_string()), reused))?;
        stale_guard.armed = false;

        if status[0] != 1 {
            return Err((TransportError::BlobNotFound, false));
        }

        let Some(bytes) = read_raw_frame(&mut recv, MAX_BLOB_FRAME_BYTES)
            .await
            .map_err(|err| (err, false))?
        else {
            return Err((TransportError::BlobNotFound, false));
        };
        let actual = ContentHash::compute(&bytes);
        if actual != hash {
            return Err((
                TransportError::Codec(format!(
                    "blob blake3 mismatch: expected {hash}, got {actual}"
                )),
                false,
            ));
        }
        Ok(bytes)
    }

    /// 通过独立 ALPN `orava-cfg/1` 向可信对端发送加密配置信封（硬上限 16 KiB）。
    ///
    /// 若对端是不支持 `orava-cfg/1` 的旧版节点，则优雅记录调试日志并跳过，不影响正常 P2P 同步。
    pub async fn send_config_envelope(
        &self,
        peer: DeviceId,
        payload_bytes: &[u8],
    ) -> Result<ConfigSendOutcome, TransportError> {
        if payload_bytes.len() > MAX_CFG_FRAME_BYTES {
            return Err(TransportError::Codec(format!(
                "config envelope size {} exceeds limit {}",
                payload_bytes.len(),
                MAX_CFG_FRAME_BYTES
            )));
        }
        let payload = payload_bytes.to_vec();
        let run = guarded(&self.permit, TransportError::Closed, async move {
            let conn = match self
                .endpoint
                .connect(self.resolve_peer_addr(peer)?, CFG_ALPN)
                .await
            {
                Ok(conn) => conn,
                Err(err) if alpn_unsupported(&err) => {
                    tracing::debug!(
                        peer = %peer,
                        "peer does not support orava-cfg/1; skipping mailbox config sync"
                    );
                    return Ok(ConfigSendOutcome::Unsupported);
                }
                Err(_) => {
                    tracing::debug!(
                        peer = %peer,
                        "peer unreachable for orava-cfg/1 mailbox config sync"
                    );
                    return Ok(ConfigSendOutcome::Unreachable);
                }
            };
            let (mut send, mut recv) = conn
                .open_bi()
                .await
                .map_err(|e| TransportError::Io(e.to_string()))?;
            write_raw_frame(&mut send, &payload, MAX_CFG_FRAME_BYTES).await?;
            finish_and_flush(&mut send).await;
            let mut ack = [0u8; 1];
            if !matches!(
                tokio::time::timeout(Duration::from_secs(2), recv.read_exact(&mut ack)).await,
                Ok(Ok(_))
            ) || ack != [0x01]
            {
                tracing::warn!(peer = %peer, "mailbox config frame not acknowledged");
                return Ok(ConfigSendOutcome::Unreachable);
            }
            conn.close(0_u32.into(), b"cfg_done");
            Ok(ConfigSendOutcome::Sent)
        });
        match tokio::time::timeout(CFG_OUTBOUND_TIMEOUT, run).await {
            Ok(result) => result,
            Err(_) => {
                tracing::debug!(
                    peer = %peer,
                    "timed out sending orava-cfg/1 mailbox config envelope"
                );
                Ok(ConfigSendOutcome::Unreachable)
            }
        }
    }

    /// Dedicated one-byte echo, never falls back to sync on an older endpoint.
    pub async fn probe_path(&self, peer: DeviceId) -> PathProbeResult {
        tokio::time::timeout(
            Duration::from_secs(3),
            guarded(&self.permit, TransportError::Closed, async move {
                let conn = self
                    .endpoint
                    .connect(self.resolve_peer_addr(peer)?, PATH_PROBE_ALPN)
                    .await;
                let conn = match conn {
                    Ok(conn) => conn,
                    Err(err) if alpn_unsupported(&err) => {
                        return Ok(PathProbeResult::Unsupported);
                    }
                    Err(_) => return Err(TransportError::Unreachable(peer)),
                };
                let (mut send, mut recv) =
                    conn.open_bi().await.map_err(|_| TransportError::Closed)?;
                send.write_all(&[0x51])
                    .await
                    .map_err(|_| TransportError::Closed)?;
                let _ = send.finish();
                let mut byte = [0u8; 1];
                recv.read_exact(&mut byte)
                    .await
                    .map_err(|_| TransportError::Closed)?;
                if byte != [0x41] {
                    return Err(TransportError::Closed);
                }
                Ok(PathProbeResult::Reached(selected_regular_path(&conn)))
            }),
        )
        .await
        .ok()
        .and_then(Result::ok)
        .unwrap_or(PathProbeResult::Undetermined)
    }
}

fn alpn_unsupported(error: &ConnectError) -> bool {
    let conn = match error {
        ConnectError::Connection { source, .. }
        | ConnectError::Connecting {
            source: ConnectingError::ConnectionError { source, .. },
            ..
        } => source,
        _ => return false,
    };
    // TLS no_application_protocol (120), encoded as a QUIC CRYPTO_ERROR.
    let no_alpn = TransportErrorCode::crypto(120);
    match conn {
        ConnectionError::TransportError(e) => e.code == no_alpn,
        ConnectionError::ConnectionClosed(e) => e.error_code == no_alpn,
        _ => false,
    }
}

impl Transport for IrohTransport {
    fn evict_peer_connections(&self, peer: DeviceId) {
        let mut slots = self
            .blobs
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(Some(BlobSlot {
            connection: Some(conn),
            ..
        })) = slots.insert(peer, None)
        {
            conn.close(0_u32.into(), b"peer_revoked");
        }
    }

    fn allow_peer_connections(&self, peer: DeviceId) {
        let mut slots = self
            .blobs
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if matches!(slots.get(&peer), Some(None)) {
            slots.remove(&peer);
        }
    }

    fn local_id(&self) -> DeviceId {
        self.local_id
    }

    fn connect(&self, peer: DeviceId) -> BoxFuture<'_, Result<Box<dyn Session>, TransportError>> {
        Box::pin(guarded(&self.permit, TransportError::Closed, async move {
            let addr = self.resolve_peer_addr(peer)?;
            let conn = self
                .endpoint
                .connect(addr, SYNC_ALPN)
                .await
                .map_err(|_| TransportError::Unreachable(peer))?;
            let (send, recv) = conn
                .open_bi()
                .await
                .map_err(|e| TransportError::Io(e.to_string()))?;
            Ok(Box::new(IrohSession {
                peer_id: peer,
                path_task: watch_peer_paths(
                    &conn,
                    self.on_peer_path_learned.as_ref(),
                    self.permit.clone(),
                ),
                _conn: conn,
                permit: self.permit.clone(),
                send,
                pending_frame: framing::next_control_frame(recv),
            }) as Box<dyn Session>)
        }))
    }

    fn accept(&self) -> BoxFuture<'_, Result<Box<dyn Session>, TransportError>> {
        Box::pin(guarded(&self.permit, TransportError::Closed, async move {
            let mut rx = self.inbound_sync_rx.lock().await;
            rx.recv().await.ok_or(TransportError::Closed)
        }))
    }

    fn fetch_blob(
        &self,
        peer: DeviceId,
        hash: ContentHash,
    ) -> BoxFuture<'_, Result<Vec<u8>, TransportError>> {
        Box::pin(guarded(&self.permit, TransportError::Closed, async move {
            match self.fetch_blob_once(peer, hash).await {
                Ok(bytes) => Ok(bytes),
                Err((TransportError::Io(_), true)) => self
                    .fetch_blob_once(peer, hash)
                    .await
                    .map_err(|(err, _)| err),
                Err((err, _)) => Err(err),
            }
        }))
    }
}

struct IrohSession {
    peer_id: DeviceId,
    permit: Option<orava_sync::SyncPermit>,
    _conn: Connection,
    path_task: Option<tokio::task::JoinHandle<()>>,
    send: SendStream,
    pending_frame: BoxFuture<'static, (RecvStream, framing::ControlFrameResult)>,
}

impl Drop for IrohSession {
    fn drop(&mut self) {
        self._conn.close(0_u32.into(), b"session_closed");
        if let Some(task) = &self.path_task {
            task.abort();
        }
    }
}

fn selected_regular_path(conn: &Connection) -> RegularPath {
    let paths = conn.paths();
    let mut selected = paths.iter().filter(|p| p.is_selected());
    let Some(path) = selected.next() else {
        return RegularPath::Unknown;
    };
    if selected.next().is_some() {
        return RegularPath::Unknown;
    }
    if path.is_ip() {
        RegularPath::Direct
    } else if path.is_relay() {
        RegularPath::Relay
    } else {
        RegularPath::Unknown
    }
}

impl Session for IrohSession {
    fn watch_regular_path(&self) -> Option<watch::Receiver<RegularPath>> {
        let conn = self._conn.clone();
        let mut events = Box::pin(conn.path_events());
        // Subscribe before the snapshot; every subsequent event re-reads the live selection,
        // including lag notifications. Metadata and addresses are never emitted to IPC/logging.
        let (tx, rx) = watch::channel(selected_regular_path(&conn));
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    _ = tx.closed() => break,
                    _ = conn.closed() => break,
                    event = events.next() => {
                        if event.is_none() { break; }
                        let path = selected_regular_path(&conn);
                        tx.send_if_modified(|current| {
                            if *current == path { false } else { *current = path; true }
                        });
                    }
                }
            }
        });
        Some(rx)
    }

    fn peer_id(&self) -> DeviceId {
        self.peer_id
    }

    fn send(&mut self, msg: SyncMsg) -> BoxFuture<'_, Result<(), TransportError>> {
        let send = &mut self.send;
        Box::pin(guarded(&self.permit, TransportError::Closed, async move {
            write_frame(send, &msg, MAX_CONTROL_FRAME_BYTES).await
        }))
    }

    fn recv(&mut self) -> BoxFuture<'_, Result<Option<SyncMsg>, TransportError>> {
        let pending = &mut self.pending_frame;
        Box::pin(guarded(&self.permit, TransportError::Closed, async move {
            let (recv, result) = pending.as_mut().await;
            *pending = framing::next_control_frame(recv);
            result
        }))
    }
}

#[derive(Clone)]
struct InboundHandlers {
    probe_authorizer: Option<ProbeAuthorizer>,
    on_learned: Option<OnPeerPathLearnedFn>,
    cfg_authorizer: Option<ProbeAuthorizer>,
    on_config_envelope: Option<OnConfigEnvelopeFn>,
}

async fn run_accept_router(
    endpoint: Endpoint,
    peer_addrs: PeerAddresses,
    pending_invite: Arc<Mutex<Option<PendingInvite>>>,
    blob_reader: BlobReaderFn,
    inbound_sync_tx: mpsc::UnboundedSender<Box<dyn Session>>,
    permit: Option<orava_sync::SyncPermit>,
    handlers: InboundHandlers,
) {
    while let Some(incoming) = endpoint.accept().await {
        let peer_addrs = peer_addrs.clone();
        let handlers = handlers.clone();
        let pending_invite = Arc::clone(&pending_invite);
        let blob_reader = Arc::clone(&blob_reader);
        let inbound_sync_tx = inbound_sync_tx.clone();
        let permit = permit.clone();

        tokio::spawn(async move {
            let handshake = async move { incoming.await };
            let accepted = if let Some(active) = permit.as_ref() {
                match active.run(handshake).await {
                    Ok(result) => result,
                    Err(_) => return,
                }
            } else {
                handshake.await
            };
            let conn = match accepted {
                Ok(c) => c,
                Err(_) => {
                    tracing::debug!("failed to accept incoming iroh connection");
                    return;
                }
            };

            let close_on_pause = conn.clone();
            let session_permit = permit.clone();
            let route = async move {
                let remote_ep = conn.remote_id();
                let peer_id = DeviceId::from_bytes(*remote_ep.as_bytes());
                let alpn = conn.alpn().to_vec();

                if alpn == SYNC_ALPN {
                    match conn.accept_bi().await {
                        Ok((send, recv)) => {
                            let session: Box<dyn Session> = Box::new(IrohSession {
                                peer_id,
                                path_task: watch_peer_paths(
                                    &conn,
                                    handlers.on_learned.as_ref(),
                                    session_permit.clone(),
                                ),
                                _conn: conn,
                                permit: session_permit,
                                send,
                                pending_frame: framing::next_control_frame(recv),
                            });
                            let _ = inbound_sync_tx.send(session);
                        }
                        Err(_) => {
                            tracing::debug!("failed to accept sync bi stream");
                        }
                    }
                } else if alpn == BLOB_ALPN {
                    handle_inbound_blob(conn, peer_id, blob_reader).await;
                } else if alpn == CFG_ALPN {
                    if let Some(on_cfg) = handlers.on_config_envelope {
                        let authorize = handlers.cfg_authorizer;
                        if tokio::time::timeout(
                            CFG_INBOUND_TIMEOUT,
                            handle_inbound_cfg(conn, peer_id, authorize, on_cfg),
                        )
                        .await
                        .is_err()
                        {
                            tracing::warn!(peer = %peer_id, "config frame timed out");
                        }
                    }
                } else if alpn == PATH_PROBE_ALPN {
                    if let Some(authorize) = handlers.probe_authorizer {
                        let _ = tokio::time::timeout(
                            Duration::from_secs(3),
                            answer_path_probe(conn, peer_id, authorize),
                        )
                        .await;
                    }
                } else if alpn == PAIR_ALPN {
                    let _ = tokio::time::timeout(
                        PAIRING_INBOUND_TIMEOUT,
                        handle_inbound_pairing(conn, peer_id, peer_addrs, pending_invite),
                    )
                    .await;
                }
            };
            if let Some(permit) = permit {
                if permit.run(route).await.is_err() {
                    close_on_pause.close(0_u32.into(), b"sync paused");
                }
            } else {
                route.await;
            }
        });
    }
}

async fn handle_inbound_cfg(
    conn: Connection,
    peer_id: DeviceId,
    authorize: Option<ProbeAuthorizer>,
    on_config_envelope: OnConfigEnvelopeFn,
) {
    // 强制校验对端必须为可信设备（未提供授权回调时默认拒绝）
    let Some(authorize) = authorize else {
        conn.close(0_u32.into(), b"untrusted");
        return;
    };
    if !authorize(peer_id).await {
        tracing::debug!(peer = %peer_id, "rejected orava-cfg/1 from untrusted peer");
        conn.close(0_u32.into(), b"untrusted");
        return;
    }
    let Ok((mut send, mut recv)) = conn.accept_bi().await else {
        return;
    };
    let payload = match read_raw_frame(&mut recv, MAX_CFG_FRAME_BYTES).await {
        Ok(Some(bytes)) => bytes,
        Ok(None) => return,
        Err(_) => {
            tracing::warn!(peer = %peer_id, "rejected oversized or malformed orava-cfg/1 frame");
            return;
        }
    };
    if !authorize(peer_id).await {
        conn.close(0_u32.into(), b"untrusted");
        return;
    }
    // ACK 仅表示授权帧已交给宿主。网络超时或连接撤销不能取消已开始的钥匙串事务。
    tokio::spawn(on_config_envelope(peer_id, payload));
    if send.write_all(&[0x01]).await.is_ok() {
        finish_and_flush(&mut send).await;
    }
}

async fn answer_path_probe(conn: Connection, peer: DeviceId, authorize: ProbeAuthorizer) {
    if !authorize(peer).await {
        return;
    }
    let Ok((mut send, mut recv)) = conn.accept_bi().await else {
        return;
    };
    let mut byte = [0u8; 1];
    if recv.read_exact(&mut byte).await.is_ok()
        && byte == [0x51]
        && authorize(peer).await
        && send.write_all(&[0x41]).await.is_ok()
    {
        finish_and_flush(&mut send).await;
    }
}

async fn handle_inbound_blob(conn: Connection, peer_id: DeviceId, blob_reader: BlobReaderFn) {
    let semaphore = Arc::new(tokio::sync::Semaphore::new(MAX_CONCURRENT_BLOB_STREAMS));
    let mut active = JoinSet::new();
    while let Ok((send, recv)) = conn.accept_bi().await {
        while active.try_join_next().is_some() {}
        let Ok(permit) = Arc::clone(&semaphore).acquire_owned().await else {
            break;
        };
        let reader = Arc::clone(&blob_reader);
        active.spawn(async move {
            let _permit = permit;
            let _ = tokio::time::timeout(
                BLOB_FLUSH_TIMEOUT,
                serve_blob_stream(send, recv, peer_id, &reader),
            )
            .await;
        });
    }
}

async fn serve_blob_stream(
    mut send: SendStream,
    mut recv: RecvStream,
    peer_id: DeviceId,
    blob_reader: &BlobReaderFn,
) {
    let mut hash_buf = [0u8; 32];
    if recv.read_exact(&mut hash_buf).await.is_err() {
        return;
    }
    let hash = ContentHash::from_bytes(hash_buf);
    let blob_size = if let Some(bytes) = blob_reader(peer_id, hash).await {
        let len = bytes.len();
        if send.write_all(&[1u8]).await.is_ok()
            && let Err(err) = write_raw_frame(&mut send, &bytes, MAX_BLOB_FRAME_BYTES).await
        {
            tracing::debug!(size = len, error = %err, "failed to write inbound blob frame");
        }
        Some(len)
    } else {
        let _ = send.write_all(&[0u8]).await;
        None
    };
    if let Err(status) = finish_and_flush_within(&mut send, BLOB_FLUSH_TIMEOUT).await {
        tracing::debug!(
            size = blob_size.unwrap_or(0),
            status,
            "inbound blob flush ended abnormally"
        );
    }
}

async fn finish_and_flush(send: &mut SendStream) {
    let _ = finish_and_flush_within(send, CONTROL_FLUSH_TIMEOUT).await;
}

async fn finish_and_flush_within(
    send: &mut SendStream,
    timeout: Duration,
) -> Result<(), &'static str> {
    if send.finish().is_err() {
        return Err("finish_failed");
    }
    match tokio::time::timeout(timeout, send.stopped()).await {
        Ok(Ok(_)) => Ok(()),
        Ok(Err(_)) => Err("stream_stopped_err"),
        Err(_) => Err("flush_timeout"),
    }
}

async fn reject_pairing(send: &mut SendStream, reason: &str) {
    let _ = write_frame(
        send,
        &PairWireMsg::Rejected {
            reason: reason.to_owned(),
        },
        MAX_CONTROL_FRAME_BYTES,
    )
    .await;
    finish_and_flush(send).await;
}

async fn handle_inbound_pairing(
    conn: Connection,
    peer_id: DeviceId,
    peer_addrs: PeerAddresses,
    pending_invite: Arc<Mutex<Option<PendingInvite>>>,
) {
    let Ok((mut send, mut recv)) = conn.accept_bi().await else {
        return;
    };

    let Ok(Some(PairWireMsg::Hello)) =
        read_frame::<PairWireMsg>(&mut recv, MAX_CONTROL_FRAME_BYTES).await
    else {
        return;
    };

    let nonce = random_challenge_nonce();
    if write_frame(
        &mut send,
        &PairWireMsg::Challenge { nonce },
        MAX_CONTROL_FRAME_BYTES,
    )
    .await
    .is_err()
    {
        return;
    }

    let Ok(Some(PairWireMsg::Response { joiner, mac })) =
        read_frame::<PairWireMsg>(&mut recv, MAX_CONTROL_FRAME_BYTES).await
    else {
        return;
    };

    // Claim under the slot lock. Dropping the guard on failure or cancellation
    // releases the invite without disturbing an invite issued in the meantime.
    let claim = (|| {
        let mut slot = pending_invite
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let pending = slot.as_mut().ok_or("no active pairing invite")?;
        if pending.invite.is_expired(current_unix_ms()) {
            *slot = None;
            return Err("pairing invite expired");
        }
        let guard = pending
            .claim
            .clone()
            .try_lock_owned()
            .map_err(|_| "no active pairing invite")?;
        if joiner.device_id != peer_id
            || !verify_pairing_mac(&pending.invite.secret, &nonce, peer_id, &mac)
        {
            pending.failures += 1;
            if pending.failures >= 5 {
                *slot = None;
            }
            return Err("invalid pairing secret");
        }
        Ok((
            guard,
            pending.claim.clone(),
            pending.on_paired.clone(),
            pending.inviter_info.clone(),
            pending.group_key.clone(),
        ))
    })();
    let (_guard, token, on_paired, inviter, group_key) = match claim {
        Ok(value) => value,
        Err(reason) => {
            reject_pairing(&mut send, reason).await;
            return;
        }
    };
    if on_paired(joiner).await.is_err() {
        reject_pairing(&mut send, "failed to persist paired device").await;
        return;
    }
    {
        let mut slot = pending_invite
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if slot.as_ref().is_some_and(|p| Arc::ptr_eq(&token, &p.claim)) {
            *slot = None;
        }
    }
    peer_addrs.update(EndpointAddr::new(conn.remote_id()), true);

    let _ = write_frame(
        &mut send,
        &PairWireMsg::Accepted {
            inviter,
            group_key: *group_key.as_bytes(),
        },
        MAX_CONTROL_FRAME_BYTES,
    )
    .await;
    finish_and_flush(&mut send).await;
}

fn invite_to_endpoint_addr(invite: &PairingInvite) -> Result<EndpointAddr, NetError> {
    let pk = PublicKey::from_bytes(invite.node_id.as_bytes())
        .map_err(|e| NetError::InvalidPeerId(e.to_string()))?;
    let mut addr = EndpointAddr::new(pk);
    if let Some(relay) = invite.relay_url.as_deref()
        && let Ok(url) = validate_relay_url(relay)
    {
        addr = addr.with_relay_url(url);
    }
    for raw_ip in &invite.direct_addrs {
        if let Ok(sock) = raw_ip.parse::<SocketAddr>() {
            addr = addr.with_ip_addr(sock);
        }
    }
    Ok(addr)
}

fn current_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|d| u64::try_from(d.as_millis()).ok())
        .unwrap_or(0)
}

#[cfg(test)]
mod loopback_tests;
