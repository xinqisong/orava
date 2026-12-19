//! 离线加密信箱错误模型：区分临时弱网错误与需立即熔断的硬错误，绝不泄露凭据或剪贴板原文。

use thiserror::Error;

/// 离线信箱领域错误。
#[derive(Debug, Error)]
pub enum MailboxError {
    /// 配置参数不合法（非公网 HTTPS、私网地址、非法 Bucket 或前缀等）。
    #[error("invalid mailbox configuration: {0}")]
    InvalidConfig(String),
    /// 对象存储鉴权失败或权限不足（HTTP 401 / 403），需熔断。
    #[error("mailbox authentication or permission failed")]
    AuthFailed,
    /// 目标 Bucket 不存在或区域/端点不匹配（HTTP 404 NoSuchBucket），需熔断。
    #[error("mailbox bucket not found")]
    BucketNotFound,
    /// 设备组密钥不匹配、密文被篡改或 AAD 校验失败，需熔断。
    #[error("mailbox decryption or integrity check failed")]
    CryptoMismatch,
    /// 请求被限流（HTTP 429），按指数退避重试。
    #[error("mailbox rate limited")]
    RateLimited,
    /// 远端服务端临时错误（HTTP 5xx），按指数退避重试。
    #[error("mailbox server error (status {0})")]
    ServerError(u16),
    /// 建连或读写传输超时，按指数退避重试。
    #[error("mailbox request timed out")]
    Timeout,
    /// 临时网络错误（DNS、连接中断等），按指数退避重试。
    #[error("transient mailbox network error: {0}")]
    NetworkTransient(String),
    /// 本地 SQLite 或 Blob 文件读写失败。
    #[error("mailbox local storage error: {0}")]
    Storage(String),
    /// 本地或远端载荷编解码失败。
    #[error("mailbox codec error: {0}")]
    Codec(String),
    /// S3 XML 响应解析失败。
    #[error("mailbox xml parse error: {0}")]
    Xml(String),
}

impl MailboxError {
    /// 是否属于必须立即熔断停止自动重试的硬错误（401/403、404 Bucket、组密钥不匹配）。
    pub const fn is_fatal_circuit_breaker(&self) -> bool {
        matches!(
            self,
            Self::AuthFailed | Self::BucketNotFound | Self::CryptoMismatch
        )
    }

    /// 是否属于应进入指数退避阶梯重试的临时错误。
    pub const fn is_retryable(&self) -> bool {
        matches!(
            self,
            Self::NetworkTransient(_) | Self::Timeout | Self::RateLimited | Self::ServerError(_)
        )
    }

    /// 返回面向 IPC 与前端展示的稳定错误码（不包含任何敏感细节）。
    pub const fn error_code(&self) -> &'static str {
        match self {
            Self::InvalidConfig(_) => "mailbox_invalid_config",
            Self::AuthFailed => "mailbox_auth_failed",
            Self::BucketNotFound => "mailbox_bucket_not_found",
            Self::CryptoMismatch => "mailbox_group_key_mismatch",
            Self::RateLimited => "mailbox_rate_limited",
            Self::ServerError(_) => "mailbox_server_error",
            Self::Timeout => "mailbox_timeout",
            Self::NetworkTransient(_) => "mailbox_network_error",
            Self::Storage(_) => "mailbox_storage_error",
            Self::Codec(_) | Self::Xml(_) => "mailbox_protocol_error",
        }
    }
}

impl From<orava_store::StoreError> for MailboxError {
    fn from(_: orava_store::StoreError) -> Self {
        // 不向上透传可能包含表内细节的原始错误文本，仅保留类型摘要。
        tracing::warn!("mailbox store operation failed");
        Self::Storage("store operation failed".to_owned())
    }
}

impl From<orava_sync::SyncError> for MailboxError {
    fn from(err: orava_sync::SyncError) -> Self {
        match err {
            orava_sync::SyncError::Store(source) => source.into(),
            _ => Self::Codec("invalid sync payload".into()),
        }
    }
}
