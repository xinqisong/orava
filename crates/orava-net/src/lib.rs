//! Orava P2P 网络传输层：基于 `iroh` 1.7（QUIC、Ed25519 公钥身份、打洞与中继）实现
//! `orava-sync` 的 [`Transport`] trait，并承载 `orava-pair/1` 配对协议与 `orava-blob/1` 按需 Blob 流。

mod framing;

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::str::FromStr;
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use iroh::endpoint::{Connection, RecvStream, SendStream, presets};
use iroh::{Endpoint, EndpointAddr, PublicKey, RelayUrl, SecretKey};
use orava_core::{ContentHash, DeviceId};
use orava_sync::{
    BoxFuture, DeviceInfo, GroupKey, PairWireMsg, PairingInvite, RegularPath, Session, SyncError,
    SyncMsg, Transport, TransportError, compute_pairing_mac, random_challenge_nonce,
    verify_pairing_mac,
};
use thiserror::Error;
use tokio::sync::{mpsc, watch};
use tokio_stream::StreamExt;

use crate::framing::{
    MAX_BLOB_FRAME_BYTES, MAX_CONTROL_FRAME_BYTES, read_frame, read_raw_frame, write_frame,
    write_raw_frame,
};

/// 同步控制流 ALPN。
const PRIVATE_ALPN: &[u8] = b"orava-private-text/1";
const MAX_PRIVATE_BYTES: usize = 16 * 1024;
pub type PrivateTextHandler =
    Arc<dyn Fn(DeviceId, u64, Option<String>) -> BoxFuture<'static, bool> + Send + Sync>;

pub const SYNC_ALPN: &[u8] = b"orava-sync/1";
/// 按需 Blob 流式拉取 ALPN。
pub const BLOB_ALPN: &[u8] = b"orava-blob/1";
/// 一次性邀请码 / 二维码配对 ALPN。
pub const PAIR_ALPN: &[u8] = b"orava-pair/1";

#[derive(Debug, Error, PartialEq, Eq)]
#[error("private transfer unavailable")]
pub struct PrivateTransferError;
#[derive(Debug, Error)]
pub enum NetError {
    #[error("failed to bind iroh endpoint: {0}")]
    Bind(String),
    #[error("invalid peer id: {0}")]
    InvalidPeerId(String),
    #[error("pairing failed: {0}")]
    Pairing(String),
}

/// 异步 Blob 读取回调：供 `orava-blob/1` 入站请求从 `orava-store` 读取本地已落盘的 Blob。
pub type BlobReaderFn =
    Arc<dyn Fn(ContentHash) -> BoxFuture<'static, Option<Vec<u8>>> + Send + Sync>;

/// 邀请方收到新设备成功配对时的回调（上层可在此写入签名的 `DeviceAdded` Op）。
pub type OnPairedFn =
    Arc<dyn Fn(DeviceInfo) -> BoxFuture<'static, Result<(), SyncError>> + Send + Sync>;

/// 加入方完成配对后的结果（含邀请方设备信息与 256-bit 设备组密钥）。
#[derive(Clone)]
pub struct PairingResult {
    pub inviter: DeviceInfo,
    pub group_key: GroupKey,
    pub inviter_addr: EndpointAddr,
}

struct PendingInvite {
    invite: PairingInvite,
    inviter_info: DeviceInfo,
    group_key: GroupKey,
    on_paired: OnPairedFn,
}

/// 基于 `iroh` 1.7 的 P2P QUIC 传输层实现。
pub struct IrohTransport {
    endpoint: Endpoint,
    permit: Option<orava_sync::SyncPermit>,
    local_id: DeviceId,
    peer_addrs: Arc<RwLock<BTreeMap<DeviceId, EndpointAddr>>>,
    pending_invite: Arc<Mutex<Option<PendingInvite>>>,
    inbound_sync_rx: tokio::sync::Mutex<mpsc::UnboundedReceiver<Box<dyn Session>>>,
    accept_task: tokio::task::JoinHandle<()>,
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
            enable_n0_relay,
            blob_reader,
            None,
            None,
            false,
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
            enable_n0_relay && permit.allow_relay(),
            blob_reader,
            Some(permit),
            None,
            false,
        )
        .await
    }

    pub async fn bind_private_guarded(
        secret_bytes: [u8; 32],
        blob_reader: BlobReaderFn,
        permit: orava_sync::SyncPermit,
        handler: PrivateTextHandler,
    ) -> Result<Arc<Self>, NetError> {
        Self::bind_inner(
            secret_bytes,
            permit.allow_relay(),
            blob_reader,
            Some(permit),
            Some(handler),
            false,
        )
        .await
    }

    /// Isolated local-only endpoint for transport tests. No discovery or relay.
    #[doc(hidden)]
    pub async fn bind_loopback_for_test(
        secret_bytes: [u8; 32],
        blob_reader: BlobReaderFn,
        private: Option<(orava_sync::SyncPermit, PrivateTextHandler)>,
    ) -> Result<Arc<Self>, NetError> {
        let (permit, handler) = private.map_or((None, None), |(permit, handler)| {
            (Some(permit), Some(handler))
        });
        Self::bind_inner(secret_bytes, false, blob_reader, permit, handler, true).await
    }

    async fn bind_inner(
        secret_bytes: [u8; 32],
        enable_n0_relay: bool,
        blob_reader: BlobReaderFn,
        permit: Option<orava_sync::SyncPermit>,
        private_handler: Option<PrivateTextHandler>,
        loopback_only: bool,
    ) -> Result<Arc<Self>, NetError> {
        let secret_key = SecretKey::from_bytes(&secret_bytes);
        let mut alpns = vec![SYNC_ALPN.to_vec(), BLOB_ALPN.to_vec(), PAIR_ALPN.to_vec()];
        if private_handler.is_some() {
            alpns.push(PRIVATE_ALPN.to_vec());
        }

        let endpoint = if loopback_only {
            Endpoint::builder(presets::Minimal)
                .relay_mode(iroh::RelayMode::Disabled)
                .clear_ip_transports()
                .bind_addr("127.0.0.1:0")
                .map_err(|e| NetError::Bind(e.to_string()))?
                .secret_key(secret_key)
                .alpns(alpns)
                .bind()
                .await
                .map_err(|e| NetError::Bind(e.to_string()))?
        } else if enable_n0_relay {
            Endpoint::builder(presets::N0)
                .secret_key(secret_key)
                .alpns(alpns)
                .bind()
                .await
                .map_err(|e| NetError::Bind(e.to_string()))?
        } else if private_handler.is_some() {
            Endpoint::builder(presets::N0DisableRelay)
                .secret_key(secret_key)
                .alpns(alpns)
                .bind()
                .await
                .map_err(|e| NetError::Bind(e.to_string()))?
        } else {
            Endpoint::builder(presets::Minimal)
                .relay_mode(iroh::RelayMode::Disabled)
                .secret_key(secret_key)
                .alpns(alpns)
                .bind()
                .await
                .map_err(|e| NetError::Bind(e.to_string()))?
        };

        let local_id = DeviceId::from_bytes(*endpoint.id().as_bytes());
        let peer_addrs = Arc::new(RwLock::new(BTreeMap::new()));
        let pending_invite = Arc::new(Mutex::new(None));
        let (inbound_sync_tx, inbound_sync_rx) = mpsc::unbounded_channel();

        let accept_ep = endpoint.clone();
        let accept_addrs = Arc::clone(&peer_addrs);
        let accept_pending = Arc::clone(&pending_invite);
        let inbound_permit = permit.clone();
        let accept_task = tokio::spawn(async move {
            run_accept_router(
                accept_ep,
                accept_addrs,
                accept_pending,
                blob_reader,
                inbound_sync_tx,
                inbound_permit,
                private_handler,
            )
            .await;
        });

        Ok(Arc::new(Self {
            endpoint,
            permit,
            local_id,
            peer_addrs,
            pending_invite,
            inbound_sync_rx: tokio::sync::Mutex::new(inbound_sync_rx),
            accept_task,
        }))
    }

    /// 返回当前端点完整地址（含公钥、监听直连地址与中继 URL）。
    pub fn endpoint_addr(&self) -> EndpointAddr {
        self.endpoint.addr()
    }

    /// 等待端点上线并完成中继地址发现（仅在开启中继模式时有意义）。
    pub async fn send_private_text<F>(
        &self,
        peer: DeviceId,
        load: impl FnOnce() -> F,
    ) -> Result<bool, PrivateTransferError>
    where
        F: std::future::Future<Output = Option<String>>,
    {
        guarded(&self.permit, (), self.send_private_text_inner(peer, load))
            .await
            .map_err(|()| PrivateTransferError)
    }

    async fn send_private_text_inner<F>(
        &self,
        peer: DeviceId,
        load: impl FnOnce() -> F,
    ) -> Result<bool, ()>
    where
        F: std::future::Future<Output = Option<String>>,
    {
        tokio::time::timeout(std::time::Duration::from_secs(8), async {
            let addr = self.resolve_peer_addr(peer).map_err(|_| ())?;
            let conn = self
                .endpoint
                .connect(addr, PRIVATE_ALPN)
                .await
                .map_err(|_| ())?;
            let (mut send, mut recv) = conn.open_bi().await.map_err(|_| ())?;
            send.write_all(&[1]).await.map_err(|_| ())?;
            let mut status = [0];
            recv.read_exact(&mut status).await.map_err(|_| ())?;
            if status != [1] {
                return Ok(false);
            }
            let text = load().await.ok_or(())?;
            if text.is_empty() || text.len() > MAX_PRIVATE_BYTES {
                return Err(());
            }
            write_raw_frame(&mut send, text.as_bytes(), MAX_PRIVATE_BYTES)
                .await
                .map_err(|_| ())?;
            send.finish().map_err(|_| ())?;
            recv.read_exact(&mut status).await.map_err(|_| ())?;
            Ok(status == [2])
        })
        .await
        .map_err(|_| ())?
    }

    pub async fn wait_online(&self) {
        self.endpoint.online().await;
    }

    /// 记录对端可达地址（直连 IP / 中继 URL），供后续 `connect` 与 `fetch_blob` 使用。
    pub fn known_peer_addrs(&self) -> Vec<EndpointAddr> {
        self.peer_addrs
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .values()
            .cloned()
            .collect()
    }

    pub fn remember_peer_addr(&self, addr: EndpointAddr) {
        let peer_id = DeviceId::from_bytes(*addr.id.as_bytes());
        let mut guard = self
            .peer_addrs
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.insert(peer_id, addr);
    }

    /// 生成一次性配对邀请并挂起等待加入方通过 `orava-pair/1` 连接完成 HMAC 认证。
    pub fn create_pairing_invite(
        &self,
        local_info: DeviceInfo,
        group_key: GroupKey,
        now_ms: u64,
        on_paired: OnPairedFn,
    ) -> PairingInvite {
        let addr = self.endpoint.addr();
        let relay_url = addr.relay_urls().next().map(ToString::to_string);
        let direct_addrs: Vec<String> = addr.ip_addrs().map(ToString::to_string).collect();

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
            self.pair_with_invite_inner(invite, local_info),
        )
        .await
    }

    async fn pair_with_invite_inner(
        &self,
        invite: &PairingInvite,
        local_info: DeviceInfo,
    ) -> Result<PairingResult, NetError> {
        let inviter_addr = invite_to_endpoint_addr(invite)?;
        self.remember_peer_addr(inviter_addr.clone());

        let conn = self
            .endpoint
            .connect(inviter_addr.clone(), PAIR_ALPN)
            .await
            .map_err(|e| NetError::Pairing(format!("connect failed: {e}")))?;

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
            Some(PairWireMsg::Accepted { inviter, group_key }) => Ok(PairingResult {
                inviter,
                group_key: GroupKey::from_bytes(group_key),
                inviter_addr,
            }),
            Some(PairWireMsg::Rejected { reason }) => Err(NetError::Pairing(reason)),
            _ => Err(NetError::Pairing(
                "unexpected pairing response from inviter".to_owned(),
            )),
        }
    }

    /// 优雅关闭 QUIC 端点与接收路由任务。
    pub async fn close(&self) {
        self.accept_task.abort();
        self.endpoint.close().await;
    }

    fn resolve_peer_addr(&self, peer: DeviceId) -> Result<EndpointAddr, TransportError> {
        {
            let guard = self
                .peer_addrs
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(addr) = guard.get(&peer) {
                return Ok(addr.clone());
            }
        }
        let pk = PublicKey::from_bytes(peer.as_bytes())
            .map_err(|e| TransportError::Io(format!("invalid peer public key: {e}")))?;
        Ok(EndpointAddr::new(pk))
    }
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

impl Transport for IrohTransport {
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
                _conn: conn,
                permit: self.permit.clone(),
                send,
                recv,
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
            let addr = self.resolve_peer_addr(peer)?;
            let conn = self
                .endpoint
                .connect(addr, BLOB_ALPN)
                .await
                .map_err(|_| TransportError::Unreachable(peer))?;
            let (mut send, mut recv) = conn
                .open_bi()
                .await
                .map_err(|e| TransportError::Io(e.to_string()))?;

            send.write_all(hash.as_bytes())
                .await
                .map_err(|e| TransportError::Io(e.to_string()))?;
            let _ = send.finish();

            let mut status = [0u8; 1];
            recv.read_exact(&mut status)
                .await
                .map_err(|e| TransportError::Io(e.to_string()))?;
            if status[0] != 1 {
                return Err(TransportError::BlobNotFound);
            }

            let Some(bytes) = read_raw_frame(&mut recv, MAX_BLOB_FRAME_BYTES).await? else {
                return Err(TransportError::BlobNotFound);
            };
            let actual = ContentHash::compute(&bytes);
            if actual != hash {
                return Err(TransportError::Codec(format!(
                    "blob blake3 mismatch: expected {hash}, got {actual}"
                )));
            }
            Ok(bytes)
        }))
    }
}

struct IrohSession {
    peer_id: DeviceId,
    permit: Option<orava_sync::SyncPermit>,
    _conn: Connection,
    send: SendStream,
    recv: RecvStream,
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
        Box::pin(guarded(
            &self.permit,
            TransportError::Closed,
            read_frame(&mut self.recv, MAX_CONTROL_FRAME_BYTES),
        ))
    }
}

async fn recv_private_text(conn: Connection, peer: DeviceId, handler: &PrivateTextHandler) {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    let offer_id = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let _ = tokio::time::timeout(std::time::Duration::from_secs(8), async {
        let (mut send, mut recv) = conn.accept_bi().await.map_err(|_| ())?;
        let mut version = [0];
        recv.read_exact(&mut version).await.map_err(|_| ())?;
        if version != [1] || !handler(peer, offer_id, None).await {
            let _ = send.write_all(&[0]).await;
            let _ = send.finish();
            let _ = send.stopped().await;
            return Ok(());
        }
        send.write_all(&[1]).await.map_err(|_| ())?;
        let Some(raw) = read_raw_frame(&mut recv, MAX_PRIVATE_BYTES)
            .await
            .map_err(|_| ())?
        else {
            return Err(());
        };
        if raw.is_empty() {
            return Err(());
        }
        // Read EOF before accepting the one and only frame. No append, stream forwarding or retries.
        if recv.read_chunk(1).await.map_err(|_| ())?.is_some() {
            return Err(());
        }
        let text = String::from_utf8(raw).map_err(|_| ())?;
        let accepted = handler(peer, offer_id, Some(text)).await;
        send.write_all(&[if accepted { 2 } else { 0 }])
            .await
            .map_err(|_| ())?;
        send.finish().map_err(|_| ())?;
        let _ = send.stopped().await;
        Ok::<_, ()>(())
    })
    .await;
}

async fn run_accept_router(
    endpoint: Endpoint,
    peer_addrs: Arc<RwLock<BTreeMap<DeviceId, EndpointAddr>>>,
    pending_invite: Arc<Mutex<Option<PendingInvite>>>,
    blob_reader: BlobReaderFn,
    inbound_sync_tx: mpsc::UnboundedSender<Box<dyn Session>>,
    permit: Option<orava_sync::SyncPermit>,
    private_handler: Option<PrivateTextHandler>,
) {
    let private_slots = Arc::new(tokio::sync::Semaphore::new(4));
    while let Some(incoming) = endpoint.accept().await {
        let peer_addrs = Arc::clone(&peer_addrs);
        let pending_invite = Arc::clone(&pending_invite);
        let blob_reader = Arc::clone(&blob_reader);
        let inbound_sync_tx = inbound_sync_tx.clone();
        let permit = permit.clone();
        let private_handler = private_handler.clone();
        let private_slots = private_slots.clone();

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
                Err(err) => {
                    tracing::debug!(error = %err, "failed to accept incoming iroh connection");
                    return;
                }
            };

            let close_on_pause = conn.clone();
            let session_permit = permit.clone();
            let route = async move {
                let remote_ep = conn.remote_id();
                let peer_id = DeviceId::from_bytes(*remote_ep.as_bytes());
                let alpn = conn.alpn().to_vec();

                if alpn == PRIVATE_ALPN {
                    if let (Some(handler), Ok(_slot)) =
                        (private_handler, private_slots.try_acquire_owned())
                    {
                        recv_private_text(conn, peer_id, &handler).await;
                    }
                } else if alpn == SYNC_ALPN {
                    match conn.accept_bi().await {
                        Ok((send, recv)) => {
                            let session: Box<dyn Session> = Box::new(IrohSession {
                                peer_id,
                                _conn: conn,
                                permit: session_permit,
                                send,
                                recv,
                            });
                            let _ = inbound_sync_tx.send(session);
                        }
                        Err(err) => {
                            tracing::debug!(peer = %peer_id, error = %err, "failed to accept sync bi stream");
                        }
                    }
                } else if alpn == BLOB_ALPN {
                    handle_inbound_blob(conn, blob_reader).await;
                } else if alpn == PAIR_ALPN {
                    handle_inbound_pairing(conn, peer_id, peer_addrs, pending_invite).await;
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

async fn handle_inbound_blob(conn: Connection, blob_reader: BlobReaderFn) {
    let Ok((mut send, mut recv)) = conn.accept_bi().await else {
        return;
    };
    let mut hash_buf = [0u8; 32];
    if recv.read_exact(&mut hash_buf).await.is_err() {
        return;
    }
    let hash = ContentHash::from_bytes(hash_buf);
    if let Some(bytes) = blob_reader(hash).await {
        if send.write_all(&[1u8]).await.is_ok() {
            let _ = write_raw_frame(&mut send, &bytes, MAX_BLOB_FRAME_BYTES).await;
        }
    } else {
        let _ = send.write_all(&[0u8]).await;
    }
    finish_and_flush(&mut send).await;
}

async fn finish_and_flush(send: &mut SendStream) {
    let _ = send.finish();
    let _ = tokio::time::timeout(Duration::from_secs(2), send.stopped()).await;
}

async fn handle_inbound_pairing(
    conn: Connection,
    peer_id: DeviceId,
    peer_addrs: Arc<RwLock<BTreeMap<DeviceId, EndpointAddr>>>,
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

    // 校验 QUIC 认证公钥与声称的 joiner.device_id 完全一致，防止冒充
    if joiner.device_id != peer_id {
        let _ = write_frame(
            &mut send,
            &PairWireMsg::Rejected {
                reason: "peer identity mismatch".to_owned(),
            },
            MAX_CONTROL_FRAME_BYTES,
        )
        .await;
        finish_and_flush(&mut send).await;
        return;
    }

    let pending = {
        let mut slot = pending_invite
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        slot.take()
    };

    let Some(pending) = pending else {
        let _ = write_frame(
            &mut send,
            &PairWireMsg::Rejected {
                reason: "no active pairing invite".to_owned(),
            },
            MAX_CONTROL_FRAME_BYTES,
        )
        .await;
        finish_and_flush(&mut send).await;
        return;
    };

    let now_ms = current_unix_ms();
    if pending.invite.is_expired(now_ms) {
        let _ = write_frame(
            &mut send,
            &PairWireMsg::Rejected {
                reason: "pairing invite expired".to_owned(),
            },
            MAX_CONTROL_FRAME_BYTES,
        )
        .await;
        finish_and_flush(&mut send).await;
        return;
    }

    if !verify_pairing_mac(&pending.invite.secret, &nonce, peer_id, &mac) {
        let _ = write_frame(
            &mut send,
            &PairWireMsg::Rejected {
                reason: "invalid pairing secret".to_owned(),
            },
            MAX_CONTROL_FRAME_BYTES,
        )
        .await;
        finish_and_flush(&mut send).await;
        return;
    }

    if let Err(err) = (pending.on_paired)(joiner).await {
        let _ = write_frame(
            &mut send,
            &PairWireMsg::Rejected {
                reason: format!("failed to persist paired device: {err}"),
            },
            MAX_CONTROL_FRAME_BYTES,
        )
        .await;
        finish_and_flush(&mut send).await;
        return;
    }

    if let Ok(pk) = PublicKey::from_bytes(peer_id.as_bytes()) {
        let mut guard = peer_addrs
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard
            .entry(peer_id)
            .or_insert_with(|| EndpointAddr::new(pk));
    }

    let _ = write_frame(
        &mut send,
        &PairWireMsg::Accepted {
            inviter: pending.inviter_info,
            group_key: *pending.group_key.as_bytes(),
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
        && let Ok(url) = RelayUrl::from_str(relay)
    {
        addr = addr.with_relay_url(url);
    }
    for raw_ip in &invite.direct_addrs {
        if let Ok(sock) = SocketAddr::from_str(raw_ip) {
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
