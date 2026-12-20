//! Orava 同步引擎：操作日志、版本向量、差量补发、乱序缓存、LWW 合并、Ed25519 成员签名、配对协议与防回环。
//!
//! 依赖规则：
//! - 仅依赖 workspace 内的 `orava-core` 与 `orava-store`。
//! - 网络访问全部抽象为 [`Transport`] 与 [`Session`] trait，不感知 `iroh` 或任何底层传输库。

pub mod crypto;
pub mod engine;
pub mod error;
pub mod memory;
pub mod protocol;
pub mod transport;

pub use crypto::{
    DEFAULT_INVITE_TTL_MS, DeviceIdentity, GroupKey, PairWireMsg, PairingInvite,
    compute_pairing_mac, random_challenge_nonce, verify_device_added, verify_device_removed,
    verify_pairing_mac,
};
pub use engine::{
    ApplyOutcome, DEFAULT_UNIVERSAL_CLIPBOARD_WINDOW_MS, DeviceRemovalLease, LocalClipCommit,
    LocalMetaCommit, PeerConnectionState, SyncConfig, SyncEngine, SyncEvent, SyncPermit,
    SyncSwitch,
};
pub use error::{SyncError, TransportError};
pub use memory::{MemoryNetwork, MemoryTransport};
pub use protocol::{
    AUTO_FETCH_BLOB_MAX_BYTES, DeviceInfo, FormatManifest, MAX_OPS_BATCH_BYTES,
    MAX_OPS_BATCH_COUNT, MetaField, Op, OpEnvelope, SYNC_PROTO_VERSION, SignatureBytes, SyncMsg,
    VersionVector,
};
pub use transport::{BoxFuture, RegularPath, Session, Transport};
