//! 内存模拟传输层（`MemoryNetwork` / `MemoryTransport`）：
//! 供同步引擎做无真实网络的收敛性测试、随机网络分区模拟与防回环测试。

use std::collections::{BTreeMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use orava_core::{ContentHash, DeviceId};
use orava_store::Store;
use tokio::sync::mpsc;

use crate::error::TransportError;
use crate::protocol::SyncMsg;
use crate::transport::{BoxFuture, Session, Transport};

struct NodeEndpoint {
    inbound_tx: mpsc::UnboundedSender<Box<dyn Session>>,
    store: Store,
}

#[derive(Default)]
struct SwitchState {
    nodes: BTreeMap<DeviceId, NodeEndpoint>,
    partitions: HashSet<(DeviceId, DeviceId)>,
    connect_delays: BTreeMap<(DeviceId, DeviceId), Duration>,
    fetch_blob_delays: BTreeMap<(DeviceId, DeviceId), Duration>,
    drop_pings: HashSet<(DeviceId, DeviceId)>,
}

/// 内存交换机：模拟多台设备间的直连会话与任意双向网络分区。
#[derive(Clone, Default)]
pub struct MemoryNetwork {
    state: Arc<Mutex<SwitchState>>,
}

impl MemoryNetwork {
    pub fn new() -> Self {
        Self::default()
    }

    /// 在内存交换机上注册一台设备并返回对应的 [`MemoryTransport`]。
    pub fn register(&self, id: DeviceId, store: Store) -> Arc<MemoryTransport> {
        let (inbound_tx, inbound_rx) = mpsc::unbounded_channel();
        {
            let mut guard = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.nodes.insert(id, NodeEndpoint { inbound_tx, store });
        }
        Arc::new(MemoryTransport {
            local_id: id,
            network: self.clone(),
            inbound_rx: tokio::sync::Mutex::new(inbound_rx),
        })
    }

    /// 设置两台设备之间是否发生网络分区（断开后双向均无法建连与拉取 Blob）。
    pub fn set_partition(&self, a: DeviceId, b: DeviceId, partitioned: bool) {
        let pair = ordered_pair(a, b);
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if partitioned {
            guard.partitions.insert(pair);
        } else {
            guard.partitions.remove(&pair);
        }
    }

    /// 解除全部网络分区。
    pub fn heal_all(&self) {
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.partitions.clear();
    }

    /// 模拟从 `from` 向 `to` 建立连接时的额外延迟（用于测试独立拨号不互相阻塞）。
    pub fn set_connect_delay(&self, from: DeviceId, to: DeviceId, delay: Option<Duration>) {
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(delay) = delay {
            guard.connect_delays.insert((from, to), delay);
        } else {
            guard.connect_delays.remove(&(from, to));
        }
    }

    /// 模拟从 `from` 向 `to` 拉取 Blob 时的额外延迟（用于测试慢 Blob 不阻塞控制流）。
    pub fn set_fetch_blob_delay(&self, from: DeviceId, to: DeviceId, delay: Option<Duration>) {
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(delay) = delay {
            guard.fetch_blob_delays.insert((from, to), delay);
        } else {
            guard.fetch_blob_delays.remove(&(from, to));
        }
    }

    /// 模拟 `from` 发往 `to` 的 `Ping` 帧被丢弃（对端不回 `Pong`，用于测试心跳假死检测）。
    pub fn set_drop_ping(&self, from: DeviceId, to: DeviceId, drop: bool) {
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if drop {
            guard.drop_pings.insert((from, to));
        } else {
            guard.drop_pings.remove(&(from, to));
        }
    }

    fn connect_delay(&self, from: DeviceId, to: DeviceId) -> Option<Duration> {
        let guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.connect_delays.get(&(from, to)).copied()
    }

    fn fetch_blob_delay(&self, from: DeviceId, to: DeviceId) -> Option<Duration> {
        let guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.fetch_blob_delays.get(&(from, to)).copied()
    }

    fn should_drop_ping(&self, from: DeviceId, to: DeviceId) -> bool {
        let guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.drop_pings.contains(&(from, to))
    }

    fn is_partitioned(&self, a: DeviceId, b: DeviceId) -> bool {
        let guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.partitions.contains(&ordered_pair(a, b))
    }
}

fn ordered_pair(a: DeviceId, b: DeviceId) -> (DeviceId, DeviceId) {
    if a <= b { (a, b) } else { (b, a) }
}

pub struct MemoryTransport {
    local_id: DeviceId,
    network: MemoryNetwork,
    inbound_rx: tokio::sync::Mutex<mpsc::UnboundedReceiver<Box<dyn Session>>>,
}

impl Transport for MemoryTransport {
    fn local_id(&self) -> DeviceId {
        self.local_id
    }

    fn connect(&self, peer: DeviceId) -> BoxFuture<'_, Result<Box<dyn Session>, TransportError>> {
        Box::pin(async move {
            if let Some(delay) = self.network.connect_delay(self.local_id, peer) {
                tokio::time::sleep(delay).await;
            }
            if self.network.is_partitioned(self.local_id, peer) {
                return Err(TransportError::Unreachable(peer));
            }
            let inbound_tx = {
                let guard = self
                    .network
                    .state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                guard
                    .nodes
                    .get(&peer)
                    .map(|n| n.inbound_tx.clone())
                    .ok_or(TransportError::Unreachable(peer))?
            };

            let (a_to_b_tx, a_to_b_rx) = mpsc::unbounded_channel();
            let (b_to_a_tx, b_to_a_rx) = mpsc::unbounded_channel();

            let client_session: Box<dyn Session> = Box::new(MemorySession {
                local_id: self.local_id,
                peer_id: peer,
                network: self.network.clone(),
                tx: a_to_b_tx,
                rx: b_to_a_rx,
            });
            let server_session: Box<dyn Session> = Box::new(MemorySession {
                local_id: peer,
                peer_id: self.local_id,
                network: self.network.clone(),
                tx: b_to_a_tx,
                rx: a_to_b_rx,
            });

            inbound_tx
                .send(server_session)
                .map_err(|_| TransportError::Unreachable(peer))?;
            Ok(client_session)
        })
    }

    fn accept(&self) -> BoxFuture<'_, Result<Box<dyn Session>, TransportError>> {
        Box::pin(async move {
            let mut rx = self.inbound_rx.lock().await;
            rx.recv().await.ok_or(TransportError::Closed)
        })
    }

    fn fetch_blob(
        &self,
        peer: DeviceId,
        hash: ContentHash,
    ) -> BoxFuture<'_, Result<Vec<u8>, TransportError>> {
        Box::pin(async move {
            if let Some(delay) = self.network.fetch_blob_delay(self.local_id, peer) {
                tokio::time::sleep(delay).await;
            }
            if self.network.is_partitioned(self.local_id, peer) {
                return Err(TransportError::Unreachable(peer));
            }
            let peer_store = {
                let guard = self
                    .network
                    .state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                guard
                    .nodes
                    .get(&peer)
                    .map(|n| n.store.clone())
                    .ok_or(TransportError::Unreachable(peer))?
            };
            peer_store
                .read_blob(hash)
                .await
                .map_err(|e| TransportError::Io(e.to_string()))?
                .ok_or(TransportError::BlobNotFound)
        })
    }
}

struct MemorySession {
    local_id: DeviceId,
    peer_id: DeviceId,
    network: MemoryNetwork,
    tx: mpsc::UnboundedSender<SyncMsg>,
    rx: mpsc::UnboundedReceiver<SyncMsg>,
}

impl Session for MemorySession {
    fn peer_id(&self) -> DeviceId {
        self.peer_id
    }

    fn send(&mut self, msg: SyncMsg) -> BoxFuture<'_, Result<(), TransportError>> {
        Box::pin(async move {
            if matches!(msg, SyncMsg::Ping)
                && self.network.should_drop_ping(self.local_id, self.peer_id)
            {
                return Ok(());
            }
            self.tx.send(msg).map_err(|_| TransportError::Closed)
        })
    }

    fn recv(&mut self) -> BoxFuture<'_, Result<Option<SyncMsg>, TransportError>> {
        Box::pin(async move { Ok(self.rx.recv().await) })
    }
}
