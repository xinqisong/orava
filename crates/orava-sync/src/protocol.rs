//! 同步协议数据结构：`Op`、`OpEnvelope`、`VersionVector`、`SyncMsg` 与 `postcard` 编解码。

use std::collections::BTreeMap;

use orava_core::{ClipId, ContentHash, DeviceId, Hlc, Kind};
use serde::{Deserialize, Serialize};

use crate::error::SyncError;

/// 当前同步协议版本号（ALPN `orava-sync/1`）。
pub const SYNC_PROTO_VERSION: u16 = 1;
/// 单批 `Ops` 消息最大条数（见 sync-design.md §4.1）。
pub const MAX_OPS_BATCH_COUNT: usize = 256;
/// 单批 `Ops` 消息最大字节数（1 MiB）。
pub const MAX_OPS_BATCH_BYTES: usize = 1024 * 1024;
/// 非计费网络下后台自动拉取大对象的体积上限（5 MiB，见 sync-design.md §5）。
pub const AUTO_FETCH_BLOB_MAX_BYTES: u64 = 5 * 1024 * 1024;

/// 同步用的格式清单项：小于 64 KB 直接内联，否则只传内容哈希与体积。
#[derive(Debug, Clone, Eq, PartialEq, Serialize, Deserialize)]
pub enum FormatManifest {
    Inline {
        mime: String,
        bytes: Vec<u8>,
    },
    Blob {
        mime: String,
        hash: ContentHash,
        size: u64,
    },
}

/// 可同步的剪贴可变元数据字段（LWW 寄存器）。
#[derive(Debug, Copy, Clone, Eq, PartialEq, Hash, Serialize, Deserialize)]
pub enum MetaField {
    Pinned,
    Deleted,
    Touched,
    Tags,
    Title,
    Board,
}

impl MetaField {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Pinned => "pinned",
            Self::Deleted => "deleted",
            Self::Touched => "touched",
            Self::Tags => "tags",
            Self::Title => "title",
            Self::Board => "board",
        }
    }
}

/// 同步中携带的设备基础描述。
#[derive(Debug, Clone, Eq, PartialEq, Serialize, Deserialize)]
pub struct DeviceInfo {
    pub device_id: DeviceId,
    pub name: String,
    pub platform: String,
}

/// 64 字节 Ed25519 签名（用 `Vec<u8>` 或 serde-friendly 包装以兼容任意 serde 数组限制）。
#[derive(Debug, Clone, Eq, PartialEq, Serialize, Deserialize)]
pub struct SignatureBytes(pub Vec<u8>);

impl SignatureBytes {
    pub fn from_array(arr: [u8; 64]) -> Self {
        Self(arr.to_vec())
    }

    pub fn to_array(&self) -> Option<[u8; 64]> {
        <[u8; 64]>::try_from(self.0.as_slice()).ok()
    }
}

/// 同步操作日志载荷（见 sync-design.md §2.3）。
#[derive(Debug, Clone, Eq, PartialEq, Serialize, Deserialize)]
pub enum Op {
    ClipAdded {
        id: ClipId,
        content_hash: ContentHash,
        origin_device: DeviceId,
        created_hlc: Hlc,
        kind: Kind,
        preview_text: String,
        source_app: Option<String>,
        total_size: u64,
        formats: Vec<FormatManifest>,
    },
    MetaSet {
        clip_id: ClipId,
        field: MetaField,
        value: Vec<u8>,
    },
    DeviceAdded {
        device: DeviceInfo,
        signer: DeviceId,
        signature: SignatureBytes,
    },
    DeviceRemoved {
        device_id: DeviceId,
        signer: DeviceId,
        signature: SignatureBytes,
    },
}

impl Op {
    pub fn is_member_op(&self) -> bool {
        matches!(self, Self::DeviceAdded { .. } | Self::DeviceRemoved { .. })
    }
}

/// 带来源设备、单调序号与 HLC 的完整操作日志信封，主键 `(origin, seq)`。
#[derive(Debug, Clone, Eq, PartialEq, Serialize, Deserialize)]
pub struct OpEnvelope {
    pub origin: DeviceId,
    pub seq: u64,
    pub hlc: Hlc,
    pub op: Op,
}

impl OpEnvelope {
    pub fn encode(&self) -> Result<Vec<u8>, SyncError> {
        postcard::to_allocvec(self).map_err(|e| SyncError::Codec(e.to_string()))
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, SyncError> {
        postcard::from_bytes(bytes).map_err(|e| SyncError::Codec(e.to_string()))
    }
}

/// 版本向量：记录每个来源设备已连续应用的最大 `seq`。
#[derive(Debug, Clone, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct VersionVector {
    pub entries: BTreeMap<DeviceId, u64>,
}

impl VersionVector {
    pub fn from_map(entries: BTreeMap<DeviceId, u64>) -> Self {
        Self { entries }
    }

    pub fn get(&self, device: &DeviceId) -> u64 {
        self.entries.get(device).copied().unwrap_or(0)
    }

    pub fn advance(&mut self, device: DeviceId, seq: u64) {
        let slot = self.entries.entry(device).or_insert(0);
        if seq > *slot {
            *slot = seq;
        }
    }

    pub fn merge(&mut self, other: &Self) {
        for (&dev, &seq) in &other.entries {
            self.advance(dev, seq);
        }
    }
}

/// 同步会话消息（ALPN `orava-sync/1`，`postcard` 编码 + 长度前缀分帧）。
#[derive(Debug, Clone, Eq, PartialEq, Serialize, Deserialize)]
pub enum SyncMsg {
    Hello {
        device_id: DeviceId,
        proto_ver: u16,
        vv: VersionVector,
        device_name: String,
        platform: String,
    },
    Ops {
        ops: Vec<OpEnvelope>,
        has_more: bool,
    },
    Ack {
        vv: VersionVector,
    },
    Push {
        op: OpEnvelope,
    },
    Ping,
    Pong,
}

impl SyncMsg {
    pub fn encode(&self) -> Result<Vec<u8>, SyncError> {
        postcard::to_allocvec(self).map_err(|e| SyncError::Codec(e.to_string()))
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, SyncError> {
        postcard::from_bytes(bytes).map_err(|e| SyncError::Codec(e.to_string()))
    }
}
