//! Orava 离线加密信箱核心 crate：Cloudflare R2 / S3 兼容对象存储后端 + 端到端加密 + 弱网容错引擎。
//!
//! 依赖规则：
//! - 仅依赖 `orava-core`、`orava-store`、`orava-sync`，不出现平台条件编译或 `unsafe` 代码。
//! - 所有对象存储访问通过 [`MailboxObjectStore`] trait 抽象，首版提供 [`S3ObjectStore`]，预留未来 WebDAV 扩展接缝。
//! - 凭据使用 `Zeroizing` 保护，绝不在日志或错误信息中泄露密钥或剪贴板原文。

pub mod config;
pub mod crypto;
pub mod engine;
pub mod error;
pub mod s3;

pub use config::{
    ALLOWED_RETENTION_DAYS, DEFAULT_PREFIX, DEFAULT_RETENTION_DAYS, MAX_ENDPOINT_LEN,
    MAX_PREFIX_LEN, MailboxConfig, MailboxCredentials, MailboxProvider, validate_public_https_url,
};
pub use crypto::{
    CIPHER_HEADER_V1, CONFIG_ENVELOPE_VERSION, MailboxConfigEnvelope, MailboxConfigPayload,
    MailboxCrypto,
};
pub use engine::{
    BACKOFF_SCHEDULE_SECS, BackoffState, BatchEntry, DeviceHead, MailboxEngine, MailboxRunState,
    MailboxStatus, MailboxSyncSummary, SETTING_PUSHED_SEQ, SETTING_TARGET_FINGERPRINT,
};
pub use error::MailboxError;
pub use s3::{
    BLOB_REQUEST_TIMEOUT, BoxFuture, CONNECT_TIMEOUT, ListObjectsPage, MailboxObjectStore,
    ObjectMeta, RequestClass, S3ObjectStore, SMALL_REQUEST_TIMEOUT, SigV4Output,
    parse_list_objects_v2_xml, parse_s3_error_code, sign_v4,
};
