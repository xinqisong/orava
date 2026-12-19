//! 离线信箱配置、敏感凭据封装（`Zeroizing`）与严格公网 HTTPS 安全校验。

use std::fmt;
use std::net::{Ipv4Addr, Ipv6Addr};

use orava_core::DeviceId;
use orava_sync::AUTO_FETCH_BLOB_MAX_BYTES;
use serde::{Deserialize, Serialize};
use url::{Host, Url};
use zeroize::Zeroizing;

use crate::error::MailboxError;

/// 默认云端 `ops` 批次保留天数（见规格 §5）。
pub const DEFAULT_RETENTION_DAYS: u16 = 30;
/// 允许选择的云端保留天数集合。
pub const ALLOWED_RETENTION_DAYS: [u16; 3] = [7, 30, 90];
/// 默认对象路径前缀。
pub const DEFAULT_PREFIX: &str = "orava/";
/// Endpoint URL 最大长度。
pub const MAX_ENDPOINT_LEN: usize = 256;
/// 对象路径前缀最大长度。
pub const MAX_PREFIX_LEN: usize = 128;

/// 离线信箱后端预设类型。
#[derive(Debug, Copy, Clone, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MailboxProvider {
    /// Cloudflare R2 极简预设（按 Account ID 自动拼装端点，默认 region = `auto`）。
    #[default]
    R2,
    /// 标准 S3 兼容服务（阿里云 OSS / 腾讯云 COS / AWS S3 / 公网 MinIO 等）。
    CustomS3,
}

/// 对象存储访问凭据：内存使用 `Zeroizing` 托管，drop 时擦除，且 `Debug` 永不输出明文。
#[derive(Clone, Eq, PartialEq)]
pub struct MailboxCredentials {
    access_key_id: Zeroizing<String>,
    secret_access_key: Zeroizing<String>,
}

impl MailboxCredentials {
    /// 构造受 `Zeroizing` 保护的 S3 / R2 凭据。
    pub fn new(access_key_id: impl Into<String>, secret_access_key: impl Into<String>) -> Self {
        Self {
            access_key_id: Zeroizing::new(access_key_id.into()),
            secret_access_key: Zeroizing::new(secret_access_key.into()),
        }
    }

    pub fn access_key_id(&self) -> &str {
        self.access_key_id.as_str()
    }

    pub fn secret_access_key(&self) -> &str {
        self.secret_access_key.as_str()
    }

    /// 校验凭据格式合法性，绝不在错误消息中回显凭据文本。
    pub fn validate(&self) -> Result<(), MailboxError> {
        validate_secret_field("access_key_id", self.access_key_id.as_str())?;
        if !self.access_key_id.is_ascii() || self.access_key_id.contains(['/', ',', '=']) {
            return Err(MailboxError::InvalidConfig(
                "invalid S3 access key ID".into(),
            ));
        }
        validate_secret_field("secret_access_key", self.secret_access_key.as_str())?;
        Ok(())
    }
}

impl fmt::Debug for MailboxCredentials {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MailboxCredentials")
            .field("access_key_id", &"<redacted>")
            .field("secret_access_key", &"<redacted>")
            .finish()
    }
}

fn validate_secret_field(name: &str, raw: &str) -> Result<(), MailboxError> {
    if raw.is_empty() || raw.len() > 256 {
        return Err(MailboxError::InvalidConfig(format!(
            "{name} must be 1..=256 characters"
        )));
    }
    if raw.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err(MailboxError::InvalidConfig(format!(
            "{name} must not contain whitespace or control characters"
        )));
    }
    Ok(())
}

/// 离线信箱非敏感运行配置。
#[derive(Debug, Clone, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MailboxConfig {
    #[serde(default)]
    pub provider: MailboxProvider,
    /// Cloudflare R2 账号 ID（仅在 `provider == R2` 时必填）。
    #[serde(default)]
    pub account_id: Option<String>,
    /// 自定义 S3 公网 HTTPS 端点（`provider == CustomS3` 必填）。
    #[serde(default)]
    pub endpoint: Option<String>,
    /// S3 SigV4 签名区域（R2 默认 `"auto"`，自定义 S3 常见如 `"us-east-1"`）。
    #[serde(default = "default_region")]
    pub region: String,
    /// 目标 Bucket 名称。
    pub bucket: String,
    /// 对象路径前缀（默认 `"orava/"`）。
    #[serde(default = "default_prefix")]
    pub prefix: String,
    /// 是否采用 Path-Style 访问（`https://endpoint/bucket/key`），默认 `true`。
    #[serde(default = "default_true")]
    pub path_style: bool,
    /// 本设备云端旧 `ops` 批次保留天数（`7 / 30 / 90`，默认 `30`）。
    #[serde(default = "default_retention_days")]
    pub retention_days: u16,
    /// 自动上传/拉取大对象（图片）的字节上限；`0` 表示仅同步文字与元数据，图片按需拉取。
    #[serde(default = "default_auto_fetch_blob_max_bytes")]
    pub auto_fetch_blob_max_bytes: u64,
}

fn default_region() -> String {
    "auto".to_owned()
}

fn default_prefix() -> String {
    DEFAULT_PREFIX.to_owned()
}

fn default_true() -> bool {
    true
}

fn default_retention_days() -> u16 {
    DEFAULT_RETENTION_DAYS
}

fn default_auto_fetch_blob_max_bytes() -> u64 {
    AUTO_FETCH_BLOB_MAX_BYTES
}

impl MailboxConfig {
    /// 快捷构造 Cloudflare R2 预设配置。
    pub fn cloudflare_r2(account_id: impl Into<String>, bucket: impl Into<String>) -> Self {
        Self {
            provider: MailboxProvider::R2,
            account_id: Some(account_id.into()),
            endpoint: None,
            region: "auto".to_owned(),
            bucket: bucket.into(),
            prefix: DEFAULT_PREFIX.to_owned(),
            path_style: true,
            retention_days: DEFAULT_RETENTION_DAYS,
            auto_fetch_blob_max_bytes: AUTO_FETCH_BLOB_MAX_BYTES,
        }
    }

    /// 快捷构造自定义 S3 兼容端点配置。
    pub fn custom_s3(
        endpoint: impl Into<String>,
        region: impl Into<String>,
        bucket: impl Into<String>,
    ) -> Self {
        Self {
            provider: MailboxProvider::CustomS3,
            account_id: None,
            endpoint: Some(endpoint.into()),
            region: region.into(),
            bucket: bucket.into(),
            prefix: DEFAULT_PREFIX.to_owned(),
            path_style: true,
            retention_days: DEFAULT_RETENTION_DAYS,
            auto_fetch_blob_max_bytes: AUTO_FETCH_BLOB_MAX_BYTES,
        }
    }

    /// 解析并校验最终使用的公网 HTTPS Endpoint。
    pub fn resolved_endpoint(&self) -> Result<Url, MailboxError> {
        match self.provider {
            MailboxProvider::R2 => {
                let raw_id = self
                    .account_id
                    .as_deref()
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| {
                        MailboxError::InvalidConfig("Cloudflare R2 account_id is required".into())
                    })?;
                validate_r2_account_id(raw_id)?;
                let derived = format!("https://{raw_id}.r2.cloudflarestorage.com");
                validate_public_https_url(&derived)
            }
            MailboxProvider::CustomS3 => {
                let raw_url = self
                    .endpoint
                    .as_deref()
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| {
                        MailboxError::InvalidConfig("custom S3 endpoint is required".into())
                    })?;
                validate_public_https_url(raw_url)
            }
        }
    }

    /// 规范化对象前缀：空串保持空，非空以单个 `/` 结尾，禁止 `..` 与反斜杠。
    pub fn normalized_prefix(&self) -> Result<String, MailboxError> {
        let prefix = self.prefix.as_str();
        if prefix.is_empty() {
            return Ok(String::new());
        }
        if prefix.chars().count() + usize::from(!prefix.ends_with('/')) > MAX_PREFIX_LEN {
            return Err(MailboxError::InvalidConfig(
                "prefix exceeds maximum length".into(),
            ));
        }
        if prefix.starts_with('/')
            || prefix.contains('\\')
            || prefix.contains("..")
            || prefix.split('/').any(|component| component == ".")
            || prefix.contains("//")
            || prefix.trim() != prefix
            || prefix.chars().any(char::is_control)
        {
            return Err(MailboxError::InvalidConfig(
                "prefix contains forbidden path characters".into(),
            ));
        }
        if prefix.ends_with('/') {
            Ok(prefix.to_owned())
        } else {
            Ok(format!("{prefix}/"))
        }
    }

    /// 返回规范化后的签名区域（R2 下若为空自动回退 `"auto"`）。
    pub fn effective_region(&self) -> Result<String, MailboxError> {
        let raw = self.region.as_str();
        let region = if raw.is_empty() && self.provider == MailboxProvider::R2 {
            "auto"
        } else {
            raw
        };
        if region.is_empty()
            || region.len() > 64
            || !region
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
        {
            return Err(MailboxError::InvalidConfig("invalid S3 region".into()));
        }
        Ok(region.to_owned())
    }

    /// 完整校验信箱配置项。
    pub fn validate(&self) -> Result<(), MailboxError> {
        if (self.provider == MailboxProvider::R2 && self.endpoint.is_some())
            || (self.provider == MailboxProvider::CustomS3 && self.account_id.is_some())
        {
            return Err(MailboxError::InvalidConfig(
                "unexpected provider fields".into(),
            ));
        }
        let endpoint = self.resolved_endpoint()?;
        if !self.path_style && endpoint.domain().is_none() {
            return Err(MailboxError::InvalidConfig(
                "virtual hosting requires a domain".into(),
            ));
        }
        self.effective_region()?;
        validate_bucket_name(&self.bucket)?;
        self.normalized_prefix()?;
        if !ALLOWED_RETENTION_DAYS.contains(&self.retention_days) {
            return Err(MailboxError::InvalidConfig(
                "retention_days must be one of 7, 30, or 90".into(),
            ));
        }
        Ok(())
    }

    /// 计算非敏感目标指纹（不含密钥），用于检测更换 Bucket/Prefix/GroupKey 时重置推送游标。
    pub fn target_fingerprint(
        &self,
        group_id: &str,
        local_id: DeviceId,
    ) -> Result<String, MailboxError> {
        let endpoint = self.resolved_endpoint()?;
        let prefix = self.normalized_prefix()?;
        let mut hasher = blake3::Hasher::new();
        hasher.update(b"orava:mailbox:target-fp:v1:");
        hasher.update(endpoint.as_str().as_bytes());
        hasher.update(b"\0");
        hasher.update(self.bucket.as_bytes());
        hasher.update(b"\0");
        hasher.update(prefix.as_bytes());
        hasher.update(b"\0");
        hasher.update(group_id.as_bytes());
        hasher.update(b"\0");
        hasher.update(local_id.as_bytes());
        Ok(hasher.finalize().to_hex().to_string())
    }
}

fn validate_r2_account_id(raw: &str) -> Result<(), MailboxError> {
    if !(16..=64).contains(&raw.len()) {
        return Err(MailboxError::InvalidConfig(
            "R2 account_id must be 16..=64 characters".into(),
        ));
    }
    let bytes = raw.as_bytes();
    let valid_chars = bytes
        .iter()
        .all(|b| b.is_ascii_alphanumeric() || *b == b'-');
    let valid_edges = bytes.first().is_some_and(u8::is_ascii_alphanumeric)
        && bytes.last().is_some_and(u8::is_ascii_alphanumeric);
    if !valid_chars || !valid_edges {
        return Err(MailboxError::InvalidConfig("invalid R2 account_id".into()));
    }
    Ok(())
}

fn validate_bucket_name(name: &str) -> Result<(), MailboxError> {
    if !(3..=63).contains(&name.len()) {
        return Err(MailboxError::InvalidConfig(
            "bucket name must be 3..=63 characters".into(),
        ));
    }
    let bytes = name.as_bytes();
    let valid_chars = bytes
        .iter()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'-' || *b == b'.');
    let valid_edges = bytes
        .first()
        .is_some_and(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
        && bytes
            .last()
            .is_some_and(|b| b.is_ascii_lowercase() || b.is_ascii_digit());
    if !valid_chars || !valid_edges || name.contains("..") || name.parse::<Ipv4Addr>().is_ok() {
        return Err(MailboxError::InvalidConfig("invalid S3 bucket name".into()));
    }
    Ok(())
}

/// 强制校验公网 HTTPS URL：拒绝明文 `http://`、`localhost`、回环、链路本地及 RFC1918/ULA 私网 IP。
pub fn validate_public_https_url(raw: &str) -> Result<Url, MailboxError> {
    if raw.is_empty() || raw.chars().count() > MAX_ENDPOINT_LEN {
        return Err(MailboxError::InvalidConfig(
            "endpoint URL must be 1..=256 characters".into(),
        ));
    }
    if raw.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err(MailboxError::InvalidConfig(
            "endpoint URL must not contain whitespace or control characters".into(),
        ));
    }
    // URL 解析器会容忍缺失的斜杠、反斜杠并丢弃空用户信息，先检查原始 authority。
    let authority = raw
        .split_once("://")
        .filter(|(scheme, _)| scheme.eq_ignore_ascii_case("https"))
        .and_then(|(_, rest)| rest.split('/').next());
    if raw.contains('\\') || authority.is_none_or(|s| s.is_empty() || s.contains('@')) {
        return Err(MailboxError::InvalidConfig(
            "invalid endpoint authority".into(),
        ));
    }
    let url = Url::parse(raw)
        .map_err(|_| MailboxError::InvalidConfig("malformed endpoint URL".into()))?;
    if url.path().split('%').skip(1).any(|suffix| {
        suffix
            .as_bytes()
            .get(..2)
            .is_none_or(|pair| !pair.iter().all(u8::is_ascii_hexdigit))
    }) {
        return Err(MailboxError::InvalidConfig("invalid endpoint path".into()));
    }
    if url.scheme() != "https" || url.port() == Some(0) {
        return Err(MailboxError::InvalidConfig(
            "endpoint must use https://".into(),
        ));
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err(MailboxError::InvalidConfig(
            "endpoint URL must not embed credentials".into(),
        ));
    }
    if url.query().is_some() || url.fragment().is_some() {
        return Err(MailboxError::InvalidConfig(
            "endpoint URL must not contain query or fragment".into(),
        ));
    }

    match url.host() {
        Some(Host::Domain(domain)) => {
            validate_public_domain(domain)?;
        }
        Some(Host::Ipv4(v4)) => {
            if !is_public_ipv4(v4) {
                return Err(MailboxError::InvalidConfig(
                    "endpoint IPv4 address must be publicly routable".into(),
                ));
            }
        }
        Some(Host::Ipv6(v6)) => {
            if !is_public_ipv6(v6) {
                return Err(MailboxError::InvalidConfig(
                    "endpoint IPv6 address must be publicly routable".into(),
                ));
            }
        }
        None => {
            return Err(MailboxError::InvalidConfig(
                "endpoint URL is missing host".into(),
            ));
        }
    }

    Ok(url)
}

fn validate_public_domain(domain: &str) -> Result<(), MailboxError> {
    let lower = domain
        .strip_suffix('.')
        .unwrap_or(domain)
        .to_ascii_lowercase();
    if !lower.contains('.')
        || lower.len() > 253
        || lower.split('.').any(|label| {
            label.is_empty()
                || label.starts_with('-')
                || label.ends_with('-')
                || !label
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        })
    {
        return Err(MailboxError::InvalidConfig(
            "endpoint host must be a public domain".into(),
        ));
    }
    if lower == "home.arpa"
        || lower.ends_with(".localhost")
        || lower.ends_with(".local")
        || lower.ends_with(".internal")
        || lower.ends_with(".home.arpa")
    {
        return Err(MailboxError::InvalidConfig(
            "localhost and local domains are forbidden".into(),
        ));
    }
    // 防止某些带尾点或非常规数字表示的 IP 字面量绕过域名检查
    if let Ok(v4) = lower.parse::<Ipv4Addr>()
        && !is_public_ipv4(v4)
    {
        return Err(MailboxError::InvalidConfig(
            "endpoint IPv4 address must be publicly routable".into(),
        ));
    }
    Ok(())
}

/// 判断 IPv4 地址是否为可公网路由的单播地址（拒绝回环、RFC1918、链路本地、CGNAT、文档/基准与保留段）。
pub(crate) fn is_public_ipv4(ip: Ipv4Addr) -> bool {
    let [a, b, c, _] = ip.octets();
    let is_unspecified = a == 0;
    let is_private_10 = a == 10;
    let is_cgnat = a == 100 && (64..=127).contains(&b);
    let is_loopback = a == 127;
    let is_link_local = a == 169 && b == 254;
    let is_private_172 = a == 172 && (16..=31).contains(&b);
    let is_ietf_protocol = a == 192 && b == 0 && c == 0;
    let is_doc_1 = a == 192 && b == 0 && c == 2;
    let is_deprecated_relay = a == 192 && b == 88 && c == 99;
    let is_private_192 = a == 192 && b == 168;
    let is_benchmark = a == 198 && (b == 18 || b == 19);
    let is_doc_2 = a == 198 && b == 51 && c == 100;
    let is_doc_3 = a == 203 && b == 0 && c == 113;
    let is_multicast_or_reserved = a >= 224;

    !(is_unspecified
        || is_private_10
        || is_cgnat
        || is_loopback
        || is_link_local
        || is_private_172
        || is_ietf_protocol
        || is_doc_1
        || is_deprecated_relay
        || is_private_192
        || is_benchmark
        || is_doc_2
        || is_doc_3
        || is_multicast_or_reserved)
}

/// 判断 IPv6 地址是否为可公网路由的全局单播地址（拒绝回环、ULA `fc00::/7`、链路本地、多播、文档与映射私网 IPv4）。
pub(crate) fn is_public_ipv6(ip: Ipv6Addr) -> bool {
    if let Some(v4) = ip.to_ipv4_mapped() {
        return is_public_ipv4(v4);
    }
    let segs = ip.segments();
    let seg0 = segs[0];
    let seg1 = segs[1];
    // 仅放行 2000::/3，保守排除 IETF 协议/基准段、6to4 和两个文档段。
    (seg0 & 0xe000) == 0x2000
        && !(seg0 == 0x2001 && (seg1 < 0x0200 || seg1 == 0x0db8))
        && seg0 != 0x2002
        && !(seg0 == 0x3fff && seg1 < 0x1000)
}
