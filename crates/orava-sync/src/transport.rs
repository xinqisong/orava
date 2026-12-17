//! 同步引擎的网络传输抽象端口（`Transport` 与 `Session`）。
//!
//! `orava-sync` 只依赖这两个 trait，不认识 `iroh` 或任何底层网络库，
//! 便于用内存实现做大规模 `proptest` 收敛测试，并在未来无缝接入离线信箱（WebDAV / S3）。

use std::future::Future;
use std::pin::Pin;

use orava_core::{ContentHash, DeviceId};

use crate::error::TransportError;
use crate::protocol::SyncMsg;

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// 单条双向加密同步会话（对端公钥已在 QUIC/TLS 握手层完成认证）。
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum RegularPath {
    #[default]
    Unknown,
    Direct,
    Relay,
    Mixed,
}

pub trait Session: Send {
    fn watch_regular_path(&self) -> Option<tokio::sync::watch::Receiver<RegularPath>> {
        None
    }
    fn peer_id(&self) -> DeviceId;
    fn send(&mut self, msg: SyncMsg) -> BoxFuture<'_, Result<(), TransportError>>;
    /// 读取下一条同步消息；对端正常关闭会话时返回 `Ok(None)`。
    fn recv(&mut self) -> BoxFuture<'_, Result<Option<SyncMsg>, TransportError>>;
}

/// 同步传输层抽象（由 `orava-net` 的 `iroh` 与测试用的 `MemoryTransport` 实现）。
pub trait Transport: Send + Sync {
    fn evict_peer_connections(&self, _peer: DeviceId) {}
    fn allow_peer_connections(&self, _peer: DeviceId) {}
    fn local_id(&self) -> DeviceId;
    fn connect(&self, peer: DeviceId) -> BoxFuture<'_, Result<Box<dyn Session>, TransportError>>;
    fn accept(&self) -> BoxFuture<'_, Result<Box<dyn Session>, TransportError>>;
    fn fetch_blob(
        &self,
        peer: DeviceId,
        hash: ContentHash,
    ) -> BoxFuture<'_, Result<Vec<u8>, TransportError>>;
}
