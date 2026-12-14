//! 同步引擎与传输层错误定义（不包含任何剪贴板原文内容）。

use orava_core::DeviceId;
use orava_store::StoreError;
use thiserror::Error;

#[derive(Debug, Error)]
pub enum TransportError {
    #[error("peer unreachable: {0}")]
    Unreachable(DeviceId),
    #[error("connection closed")]
    Closed,
    #[error("network io error: {0}")]
    Io(String),
    #[error("wire codec error: {0}")]
    Codec(String),
    #[error("blob not found on peer")]
    BlobNotFound,
}

#[derive(Debug, Error)]
pub enum SyncError {
    #[error("synchronization is paused")]
    Paused,
    #[error("storage error: {0}")]
    Store(#[from] StoreError),
    #[error("transport error: {0}")]
    Transport(#[from] TransportError),
    #[error("serialization error: {0}")]
    Codec(String),
    #[error("untrusted origin device: {0}")]
    UntrustedDevice(DeviceId),
    #[error("invalid member op signature from {0}")]
    InvalidSignature(DeviceId),
    #[error("protocol version mismatch: local={local}, remote={remote}")]
    ProtocolMismatch { local: u16, remote: u16 },
    #[error("pairing failed: {0}")]
    Pairing(String),
    #[error("clock error: {0}")]
    Clock(String),
}
