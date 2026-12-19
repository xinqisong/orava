//! 对象存储抽象（`MailboxObjectStore`）与纯 Rust AWS SigV4 / S3 兼容客户端实现（`S3ObjectStore`）。
//!
//! 预留清晰端口 trait，首版实现标准 S3 / Cloudflare R2，后续扩展 WebDAV 仅需新增 trait 实现。

use std::collections::HashSet;
use std::future::Future;
use std::net::{IpAddr, ToSocketAddrs};
use std::pin::Pin;
use std::time::Duration;

use chrono::{DateTime, Utc};
use hmac::{Hmac, KeyInit, Mac};
use quick_xml::Reader;
use quick_xml::events::Event;
use reqwest::dns::{Addrs, Name, Resolve, Resolving};
use reqwest::header::{
    AUTHORIZATION, CONTENT_LENGTH, CONTENT_TYPE, HOST, HeaderMap, HeaderName, HeaderValue,
};
use reqwest::{Client, Method, StatusCode};
use sha2::{Digest, Sha256};
use url::Url;
use zeroize::{Zeroize, Zeroizing};

use crate::config::{MailboxConfig, MailboxCredentials, is_public_ipv4, is_public_ipv6};
use crate::crypto::encode_hex;
use crate::error::MailboxError;

type HmacSha256 = Hmac<Sha256>;

/// 建连超时（10 秒，规格 §5）。
pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// 小对象读写/列举/删除超时（30 秒，规格 §5）。
pub const SMALL_REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
/// 大图片 / Blob 对象读写超时（60 秒，规格 §5）。
pub const BLOB_REQUEST_TIMEOUT: Duration = Duration::from_secs(60);
/// 防止异常 S3 服务端无限分页的安全上限。
const MAX_LIST_PAGES: usize = 1_000;
const MAX_SMALL_RESPONSE: usize = 8 * 1024 * 1024;
// 与 P2P 64 MiB Blob 上限一致，并为 ORMB 帧留出空间。
const MAX_BLOB_RESPONSE: usize = 64 * 1024 * 1024 + 5 + 12 + 16;

/// 异步对象存储返回值类型别名，与 `orava-sync::BoxFuture` 保持一致风格。
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// 对象元信息（来自 `HEAD` 或 `ListObjectsV2`）。
#[derive(Debug, Clone, Eq, PartialEq)]
pub struct ObjectMeta {
    pub key: String,
    pub size: u64,
    pub last_modified_ms: Option<u64>,
}

/// 请求体量分类，决定单次请求的超时预算。
#[derive(Debug, Copy, Clone, Eq, PartialEq)]
pub enum RequestClass {
    /// Head / Ops / Probe / List / Delete（30s 超时）。
    Small,
    /// 大图片 / Blob 对象传输（60s 超时）。
    Blob,
}

impl RequestClass {
    pub const fn timeout(self) -> Duration {
        match self {
            Self::Small => SMALL_REQUEST_TIMEOUT,
            Self::Blob => BLOB_REQUEST_TIMEOUT,
        }
    }

    const fn max_object_bytes(self) -> usize {
        match self {
            Self::Small => MAX_SMALL_RESPONSE,
            Self::Blob => MAX_BLOB_RESPONSE,
        }
    }
}

/// 离线信箱底层对象存储端口 trait（S3 / Cloudflare R2 / 未来 WebDAV / 测试内存替身）。
pub trait MailboxObjectStore: Send + Sync {
    /// 写入或覆盖指定对象。
    fn put_object<'a>(
        &'a self,
        key: &'a str,
        bytes: Vec<u8>,
        class: RequestClass,
    ) -> BoxFuture<'a, Result<(), MailboxError>>;

    /// 读取指定对象；对象不存在返回 `Ok(None)`，Bucket 不存在返回 `Err(BucketNotFound)`。
    fn get_object<'a>(
        &'a self,
        key: &'a str,
        class: RequestClass,
    ) -> BoxFuture<'a, Result<Option<Vec<u8>>, MailboxError>>;

    /// 探测对象元信息；对象不存在返回 `Ok(None)`，Bucket 不存在返回 `Err(BucketNotFound)`。
    fn head_object<'a>(
        &'a self,
        key: &'a str,
        class: RequestClass,
    ) -> BoxFuture<'a, Result<Option<ObjectMeta>, MailboxError>>;

    /// 删除指定对象（对象已不存在视为幂等成功）。
    fn delete_object<'a>(&'a self, key: &'a str) -> BoxFuture<'a, Result<(), MailboxError>>;

    /// 按前缀列举对象并自动翻页汇总。
    fn list_prefix<'a>(
        &'a self,
        prefix: &'a str,
    ) -> BoxFuture<'a, Result<Vec<ObjectMeta>, MailboxError>>;
}

/// 单页 `ListObjectsV2` XML 解析结果。
#[derive(Debug, Clone, Eq, PartialEq)]
pub struct ListObjectsPage {
    pub objects: Vec<ObjectMeta>,
    pub is_truncated: bool,
    pub next_continuation_token: Option<String>,
}

/// AWS SigV4 签名结果（供 HTTP 请求注入与测试向量验证）。
#[derive(Clone, Eq, PartialEq)]
pub struct SigV4Output {
    pub amz_date: String,
    pub payload_hash: String,
    pub canonical_request: String,
    pub string_to_sign: String,
    pub signature: String,
    pub authorization: String,
    pub signed_headers: String,
}

impl std::fmt::Debug for SigV4Output {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("SigV4Output(<redacted>)")
    }
}

impl Drop for SigV4Output {
    fn drop(&mut self) {
        self.authorization.zeroize();
        self.signature.zeroize();
        self.canonical_request.zeroize();
    }
}

fn canonical_query_string(query: &[(&str, &str)]) -> String {
    let mut pairs: Vec<_> = query
        .iter()
        .map(|(k, v)| (aws_uri_encode(k, true), aws_uri_encode(v, true)))
        .collect();
    pairs.sort();
    pairs
        .into_iter()
        .map(|(k, v)| format!("{k}={v}"))
        .collect::<Vec<_>>()
        .join("&")
}

/// 计算纯 Rust AWS SigV4 签名（默认 `service = "s3"`）。
#[allow(clippy::too_many_arguments)]
pub fn sign_v4(
    method: &str,
    canonical_uri: &str,
    query_params: &[(&str, &str)],
    host: &str,
    extra_headers: &[(&str, &str)],
    payload: &[u8],
    credentials: &MailboxCredentials,
    region: &str,
    service: &str,
    timestamp: DateTime<Utc>,
) -> Result<SigV4Output, MailboxError> {
    let amz_date = timestamp.format("%Y%m%dT%H%M%SZ").to_string();
    let date_stamp = timestamp.format("%Y%m%d").to_string();
    let payload_hash = sha256_hex(payload);

    // 规范化查询串：按编码后的键名与键值字典序排列
    let canonical_query = canonical_query_string(query_params);

    // 合并参与签名的请求头（强制含 host、x-amz-content-sha256、x-amz-date）
    let mut headers: Vec<(String, String)> = Vec::with_capacity(extra_headers.len() + 3);
    headers.push(("host".to_owned(), normalize_header_value(host)));
    headers.push(("x-amz-content-sha256".to_owned(), payload_hash.clone()));
    headers.push(("x-amz-date".to_owned(), amz_date.clone()));
    for (k, v) in extra_headers {
        let lower = k.trim().to_ascii_lowercase();
        if lower == "host" || lower == "x-amz-content-sha256" || lower == "x-amz-date" {
            continue;
        }
        headers.push((lower, normalize_header_value(v)));
    }
    headers.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));

    let mut canonical_headers = String::new();
    let mut signed_names = Vec::with_capacity(headers.len());
    for (name, val) in &headers {
        canonical_headers.push_str(name);
        canonical_headers.push(':');
        canonical_headers.push_str(val);
        canonical_headers.push('\n');
        signed_names.push(name.as_str());
    }
    let signed_headers = signed_names.join(";");

    let uri = if canonical_uri.is_empty() {
        "/"
    } else {
        canonical_uri
    };
    let canonical_request = format!(
        "{method}\n{uri}\n{canonical_query}\n{canonical_headers}\n{signed_headers}\n{payload_hash}"
    );
    let canonical_request_hash = sha256_hex(canonical_request.as_bytes());
    let credential_scope = format!("{date_stamp}/{region}/{service}/aws4_request");
    let string_to_sign =
        format!("AWS4-HMAC-SHA256\n{amz_date}\n{credential_scope}\n{canonical_request_hash}");

    let mut k_secret = Zeroizing::new(Vec::with_capacity(
        4 + credentials.secret_access_key().len(),
    ));
    k_secret.extend_from_slice(b"AWS4");
    k_secret.extend_from_slice(credentials.secret_access_key().as_bytes());
    let k_date = hmac_sha256(&k_secret, date_stamp.as_bytes())?;
    let k_region = hmac_sha256(&*k_date, region.as_bytes())?;
    let k_service = hmac_sha256(&*k_region, service.as_bytes())?;
    let k_signing = hmac_sha256(&*k_service, b"aws4_request")?;
    let sig_bytes = hmac_sha256(&*k_signing, string_to_sign.as_bytes())?;
    let signature = encode_hex(&*sig_bytes);

    let authorization = format!(
        "AWS4-HMAC-SHA256 Credential={}/{credential_scope}, SignedHeaders={signed_headers}, Signature={signature}",
        credentials.access_key_id()
    );

    Ok(SigV4Output {
        amz_date,
        payload_hash,
        canonical_request,
        string_to_sign,
        signature,
        authorization,
        signed_headers,
    })
}

fn is_tun_fake_ipv4(ip: std::net::Ipv4Addr) -> bool {
    let [a, b, _, _] = ip.octets();
    // Clash / Mihomo / Sing-box / Surge 标准 TUN Fake-IP 段 198.18.0.0/15
    a == 198 && (b == 18 || b == 19)
}

fn is_tun_fake_ipv6(ip: std::net::Ipv6Addr) -> bool {
    let segs = ip.segments();
    // 常见 TUN IPv6 Fake-IP 段 fc00::/18（segs[0] == 0xfc00）与 fdfe:dcba:9876::/48
    segs[0] == 0xfc00 || (segs[0] == 0xfdfe && segs[1] == 0xdcba && segs[2] == 0x9876)
}

/// 用于 `EndpointResolver` 过滤已校验公网域名的 DNS 解析结果。
/// 连接层仍强制 `https_only(true)` 与公网 TLS 证书校验，因此放行 TUN Fake-IP 段安全可控；
/// 手填字面量 URL 仍由 `config::validate_public_https_url` 严格拒绝非公网 IP。
pub fn is_allowed_resolved_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_public_ipv4(v4) || is_tun_fake_ipv4(v4),
        IpAddr::V6(v6) => {
            if let Some(v4) = v6.to_ipv4_mapped() {
                is_public_ipv4(v4) || is_tun_fake_ipv4(v4)
            } else {
                is_public_ipv6(v6) || is_tun_fake_ipv6(v6)
            }
        }
    }
}

// 在实际建连时筛选目标地址，避免预检与使用之间的二次解析。系统代理本身可位于内网。
struct EndpointResolver(String);

impl Resolve for EndpointResolver {
    fn resolve(&self, name: Name) -> Resolving {
        let host = name.as_str().to_owned();
        let direct = self
            .0
            .trim_end_matches('.')
            .eq_ignore_ascii_case(host.trim_end_matches('.'));
        Box::pin(async move {
            let addresses: Vec<_> =
                tokio::task::spawn_blocking(move || (name.as_str(), 0).to_socket_addrs())
                    .await??
                    .collect();
            let raw_non_empty = !addresses.is_empty();
            let allowed: Vec<_> = addresses
                .into_iter()
                .filter(|addr| !direct || is_allowed_resolved_ip(addr.ip()))
                .collect();
            if direct && raw_non_empty && allowed.is_empty() {
                tracing::warn!(
                    host = %host,
                    "S3 endpoint resolved only to blocked non-public addresses"
                );
            }
            Ok(Box::new(allowed.into_iter()) as Addrs)
        })
    }
}

/// 标准 S3 / Cloudflare R2 对象存储实现（纯 Rust SigV4 + `reqwest` TLS + 代理支持）。
pub struct S3ObjectStore {
    client: Client,
    endpoint: Url,
    bucket: String,
    region: String,
    path_style: bool,
    credentials: MailboxCredentials,
}

impl std::fmt::Debug for S3ObjectStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("S3ObjectStore")
            .field("endpoint", &self.endpoint.as_str())
            .field("bucket", &self.bucket)
            .field("region", &self.region)
            .field("path_style", &self.path_style)
            .field("credentials", &self.credentials)
            .finish()
    }
}

impl S3ObjectStore {
    /// 校验配置与凭据后构造 S3 兼容客户端（强制公网 HTTPS、禁用重定向防凭据泄露）。
    pub fn new(
        config: &MailboxConfig,
        credentials: MailboxCredentials,
    ) -> Result<Self, MailboxError> {
        config.validate()?;
        credentials.validate()?;
        let mut endpoint = config.resolved_endpoint()?;
        if !config.path_style {
            let domain = endpoint.domain().ok_or_else(|| {
                MailboxError::InvalidConfig("virtual hosting requires a domain".into())
            })?;
            let host = format!("{}.{domain}", config.bucket);
            endpoint
                .set_host(Some(&host))
                .map_err(|_| MailboxError::InvalidConfig("invalid virtual-host bucket".into()))?;
        }
        let hostname = endpoint
            .host_str()
            .ok_or_else(|| MailboxError::InvalidConfig("missing S3 endpoint host".into()))?;
        let region = config.effective_region()?;

        // 复用 workspace 已有的 ring 密码提供者（避免引入 aws-lc-sys / cmake 构建依赖）。
        #[allow(deprecated)]
        if rustls::crypto::CryptoProvider::get_default().is_none()
            && rustls::crypto::ring::default_provider()
                .install_default()
                .is_err()
        {
            tracing::debug!("using the TLS provider installed concurrently");
        }

        // 禁用 HTTP 重定向，防止服务端重定向到非公网地址或把 SigV4 Authorization 转发给第三方。
        let client = Client::builder()
            .dns_resolver(EndpointResolver(hostname.to_owned()))
            .connect_timeout(CONNECT_TIMEOUT)
            .https_only(true)
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|_| {
                MailboxError::NetworkTransient("failed to initialize HTTP client".into())
            })?;

        Ok(Self {
            client,
            endpoint,
            bucket: config.bucket.clone(),
            region,
            path_style: config.path_style,
            credentials,
        })
    }

    /// 根据 `path_style` 构造目标请求 URL、Host 头与已编码 CanonicalURI。
    fn build_target(
        &self,
        key: Option<&str>,
        query: &[(&str, &str)],
    ) -> Result<(Url, String, String), MailboxError> {
        let mut url = self.endpoint.clone();
        let mut canonical_uri = encode_endpoint_path(self.endpoint.path().trim_end_matches('/'))?;
        if self.path_style {
            canonical_uri.push('/');
            canonical_uri.push_str(&aws_uri_encode(&self.bucket, true));
        }
        if let Some(k) = key {
            // 空对象名会把 DeleteObject 的 URL 变为桶根路径。
            if k.is_empty() || k.starts_with('/') || k.len() > 1024 {
                return Err(MailboxError::InvalidConfig("invalid S3 object key".into()));
            }
            canonical_uri.push('/');
            canonical_uri.push_str(&aws_uri_encode(k, false));
        }
        if canonical_uri.is_empty() {
            canonical_uri.push('/');
        }
        url.set_path(&canonical_uri);
        if url.path() != canonical_uri {
            return Err(MailboxError::InvalidConfig("invalid S3 object path".into()));
        }

        if !query.is_empty() {
            url.set_query(Some(&canonical_query_string(query)));
        } else {
            url.set_query(None);
        }

        let host_only = url
            .host_str()
            .ok_or_else(|| MailboxError::InvalidConfig("endpoint missing host".into()))?;
        let host_header = match url.port() {
            Some(port) if port != 443 => format!("{host_only}:{port}"),
            _ => host_only.to_owned(),
        };

        Ok((url, host_header, canonical_uri))
    }

    async fn send_signed(
        &self,
        method: Method,
        key: Option<&str>,
        query: &[(&str, &str)],
        body: Vec<u8>,
        content_type: Option<&str>,
        class: RequestClass,
    ) -> Result<reqwest::Response, MailboxError> {
        let (url, host_header, canonical_uri) = self.build_target(key, query)?;
        let mut extra_headers: Vec<(&str, &str)> = Vec::new();
        if let Some(ct) = content_type {
            extra_headers.push(("content-type", ct));
        }

        let signed = sign_v4(
            method.as_str(),
            &canonical_uri,
            query,
            &host_header,
            &extra_headers,
            &body,
            &self.credentials,
            &self.region,
            "s3",
            Utc::now(),
        )?;

        let mut headers = HeaderMap::new();
        headers.insert(
            HOST,
            HeaderValue::from_str(&host_header)
                .map_err(|_| MailboxError::InvalidConfig("invalid host header".into()))?,
        );
        headers.insert(
            HeaderName::from_static("x-amz-date"),
            HeaderValue::from_str(&signed.amz_date)
                .map_err(|_| MailboxError::Codec("invalid x-amz-date header".into()))?,
        );
        headers.insert(
            HeaderName::from_static("x-amz-content-sha256"),
            HeaderValue::from_str(&signed.payload_hash)
                .map_err(|_| MailboxError::Codec("invalid x-amz-content-sha256 header".into()))?,
        );
        let mut authorization = HeaderValue::from_str(&signed.authorization)
            .map_err(|_| MailboxError::Codec("invalid authorization header".into()))?;
        authorization.set_sensitive(true);
        headers.insert(AUTHORIZATION, authorization);
        if let Some(ct) = content_type {
            headers.insert(
                CONTENT_TYPE,
                HeaderValue::from_str(ct)
                    .map_err(|_| MailboxError::Codec("invalid content-type header".into()))?,
            );
        }

        let mut req = self
            .client
            .request(method, url)
            .timeout(class.timeout())
            .headers(headers);
        if !body.is_empty() {
            req = req.body(body);
        }

        req.send().await.map_err(map_reqwest_error)
    }
}

impl MailboxObjectStore for S3ObjectStore {
    fn put_object<'a>(
        &'a self,
        key: &'a str,
        bytes: Vec<u8>,
        class: RequestClass,
    ) -> BoxFuture<'a, Result<(), MailboxError>> {
        Box::pin(async move {
            if bytes.len() > class.max_object_bytes() {
                return Err(MailboxError::Codec("object too large".into()));
            }
            let resp = self
                .send_signed(
                    Method::PUT,
                    Some(key),
                    &[],
                    bytes,
                    Some("application/octet-stream"),
                    class,
                )
                .await?;
            let status = resp.status();
            if status.is_success() {
                return Ok(());
            }
            Err(map_s3_http_error(status))
        })
    }

    fn get_object<'a>(
        &'a self,
        key: &'a str,
        class: RequestClass,
    ) -> BoxFuture<'a, Result<Option<Vec<u8>>, MailboxError>> {
        Box::pin(async move {
            let resp = self
                .send_signed(Method::GET, Some(key), &[], Vec::new(), None, class)
                .await?;
            let status = resp.status();
            if status.is_success() {
                return read_limited(resp, class.max_object_bytes()).await.map(Some);
            }
            if status == StatusCode::NOT_FOUND && missing_key(resp).await? {
                return Ok(None);
            }
            Err(map_s3_http_error(status))
        })
    }

    fn head_object<'a>(
        &'a self,
        key: &'a str,
        class: RequestClass,
    ) -> BoxFuture<'a, Result<Option<ObjectMeta>, MailboxError>> {
        Box::pin(async move {
            let resp = self
                .send_signed(Method::HEAD, Some(key), &[], Vec::new(), None, class)
                .await?;
            let status = resp.status();
            if status.is_success() {
                let size = resp
                    .headers()
                    .get(CONTENT_LENGTH)
                    .and_then(|v| v.to_str().ok())
                    .and_then(|s| s.parse::<u64>().ok())
                    .unwrap_or(0);
                let last_modified_ms = resp
                    .headers()
                    .get(reqwest::header::LAST_MODIFIED)
                    .and_then(|v| v.to_str().ok())
                    .and_then(|s| DateTime::parse_from_rfc2822(s).ok())
                    .and_then(|dt| u64::try_from(dt.timestamp_millis()).ok());
                return Ok(Some(ObjectMeta {
                    key: key.to_owned(),
                    size,
                    last_modified_ms,
                }));
            }
            // HeadObject 通常没有错误体。未指定错误码时按缺失 Blob 处理，后续 PUT 能区分桶不存在。
            if status == StatusCode::NOT_FOUND
                && !resp
                    .headers()
                    .get("x-amz-error-code")
                    .is_some_and(|code| code == "NoSuchBucket")
            {
                return Ok(None);
            }
            Err(map_s3_http_error(status))
        })
    }

    fn delete_object<'a>(&'a self, key: &'a str) -> BoxFuture<'a, Result<(), MailboxError>> {
        Box::pin(async move {
            let resp = self
                .send_signed(
                    Method::DELETE,
                    Some(key),
                    &[],
                    Vec::new(),
                    None,
                    RequestClass::Small,
                )
                .await?;
            let status = resp.status();
            if status.is_success() {
                return Ok(());
            }
            if status == StatusCode::NOT_FOUND && missing_key(resp).await? {
                return Ok(());
            }
            Err(map_s3_http_error(status))
        })
    }

    fn list_prefix<'a>(
        &'a self,
        prefix: &'a str,
    ) -> BoxFuture<'a, Result<Vec<ObjectMeta>, MailboxError>> {
        Box::pin(async move {
            let mut listing = Listing::default();
            let mut continuation: Option<String> = None;

            for _ in 0..MAX_LIST_PAGES {
                let mut query: Vec<(&str, &str)> =
                    vec![("list-type", "2"), ("max-keys", "1000"), ("prefix", prefix)];
                if let Some(token) = continuation.as_deref() {
                    query.push(("continuation-token", token));
                }
                let resp = self
                    .send_signed(
                        Method::GET,
                        None,
                        &query,
                        Vec::new(),
                        None,
                        RequestClass::Small,
                    )
                    .await?;
                let status = resp.status();
                if !status.is_success() {
                    return Err(map_s3_http_error(status));
                }
                let body = read_limited(resp, MAX_SMALL_RESPONSE).await?;
                continuation = listing.append(parse_list_objects_v2_xml(&body)?)?;
                if continuation.is_none() {
                    return Ok(listing.objects);
                }
            }

            Err(MailboxError::Xml("too many list pages".into()))
        })
    }
}

async fn read_limited(mut resp: reqwest::Response, limit: usize) -> Result<Vec<u8>, MailboxError> {
    let size = resp.content_length().unwrap_or(0);
    if size > limit as u64 {
        return Err(MailboxError::Codec("response too large".into()));
    }
    let mut body = Vec::with_capacity(size as usize);
    while let Some(chunk) = resp.chunk().await.map_err(map_reqwest_error)? {
        if chunk.len() > limit - body.len() {
            return Err(MailboxError::Codec("response too large".into()));
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

#[derive(Default)]
struct Listing {
    objects: Vec<ObjectMeta>,
    tokens: HashSet<String>,
    bytes: usize,
}

impl Listing {
    fn append(&mut self, page: ListObjectsPage) -> Result<Option<String>, MailboxError> {
        for object in page.objects {
            self.bytes += object.key.len() + size_of::<ObjectMeta>();
            if self.bytes > 64 * 1024 * 1024 {
                return Err(MailboxError::Xml("object listing too large".into()));
            }
            self.objects.push(object);
        }
        if !page.is_truncated {
            return Ok(None);
        }
        let next = page.next_continuation_token.ok_or_else(invalid_list)?;
        if !self.tokens.insert(next.clone()) {
            return Err(MailboxError::Xml("repeated continuation token".into()));
        }
        Ok(Some(next))
    }
}

fn invalid_list() -> MailboxError {
    MailboxError::Xml("invalid ListObjectsV2 response".into())
}

/// 解析 S3 `ListObjectsV2` XML 响应体（支持 `<Contents>`、`<IsTruncated>`、`<NextContinuationToken>`）。
pub fn parse_list_objects_v2_xml(xml: &[u8]) -> Result<ListObjectsPage, MailboxError> {
    let xml_str = std::str::from_utf8(xml).map_err(|_| invalid_list())?;
    let mut reader = Reader::from_str(xml_str);
    reader.config_mut().trim_text(false);

    let mut path: Vec<String> = Vec::new();
    let mut objects = Vec::new();
    let mut is_truncated = None;
    let mut found_root = false;
    let mut next_continuation_token: Option<String> = None;

    let mut cur_key = String::new();
    let mut cur_size: u64 = 0;
    let mut cur_last_modified: Option<u64> = None;
    let mut text_acc = String::new();

    loop {
        match reader.read_event() {
            Ok(Event::Start(e)) => {
                let name = e.local_name().as_ref().to_owned();
                if path.is_empty() {
                    if found_root || name != "ListBucketResult" {
                        return Err(invalid_list());
                    }
                    found_root = true;
                }
                if path.len() >= 32 || (name == "Contents" && path.len() != 1) {
                    return Err(invalid_list());
                }
                if name == "Contents" {
                    cur_key.clear();
                    cur_size = 0;
                    cur_last_modified = None;
                }
                path.push(name);
                text_acc.clear();
            }
            Ok(Event::Text(e)) => {
                if path.is_empty() && !e.as_ref().trim().is_empty() {
                    return Err(invalid_list());
                }
                text_acc.push_str(e.as_ref());
            }
            Ok(Event::GeneralRef(e)) => {
                if let Some(resolved) = quick_xml::escape::resolve_xml_entity(e.as_ref()) {
                    text_acc.push_str(resolved);
                } else if let Ok(Some(ch)) = e.resolve_char_ref() {
                    text_acc.push(ch);
                } else {
                    return Err(invalid_list());
                }
            }
            Ok(Event::CData(e)) => {
                text_acc.push_str(e.as_ref());
            }
            Ok(Event::End(e)) => {
                let name = e.local_name().as_ref().to_owned();
                let parent = path
                    .len()
                    .checked_sub(2)
                    .and_then(|idx| path.get(idx))
                    .map(String::as_str);

                match (parent, name.as_str()) {
                    (Some("Contents"), "Key") => {
                        cur_key = text_acc.clone();
                    }
                    (Some("Contents"), "Size") => {
                        cur_size = text_acc.trim().parse::<u64>().map_err(|_| invalid_list())?;
                    }
                    (Some("Contents"), "LastModified") => {
                        cur_last_modified = DateTime::parse_from_rfc3339(text_acc.trim())
                            .ok()
                            .and_then(|dt| u64::try_from(dt.timestamp_millis()).ok());
                    }
                    (_, "Contents") => {
                        if cur_key.is_empty() || cur_key.len() > 1024 || objects.len() >= 1000 {
                            return Err(invalid_list());
                        }
                        objects.push(ObjectMeta {
                            key: std::mem::take(&mut cur_key),
                            size: cur_size,
                            last_modified_ms: cur_last_modified.take(),
                        });
                    }
                    (Some("ListBucketResult"), "IsTruncated") => {
                        if is_truncated.is_some() || path.len() != 2 {
                            return Err(invalid_list());
                        }
                        is_truncated = Some(
                            text_acc
                                .trim()
                                .parse::<bool>()
                                .map_err(|_| invalid_list())?,
                        );
                    }
                    (Some("ListBucketResult"), "NextContinuationToken") => {
                        let tok = text_acc.trim();
                        if tok.is_empty()
                            || tok.len() > 8192
                            || next_continuation_token.is_some()
                            || path.len() != 2
                        {
                            return Err(invalid_list());
                        }
                        next_continuation_token = Some(tok.to_owned());
                    }
                    _ => {}
                }
                path.pop();
                text_acc.clear();
            }
            Ok(Event::Eof) => break,
            Ok(Event::DocType(_)) => return Err(invalid_list()),
            Ok(Event::Empty(e)) if path.is_empty() || e.local_name().as_ref() == "Contents" => {
                return Err(invalid_list());
            }
            Ok(_) => {}
            Err(_) => return Err(invalid_list()),
        }
    }

    let is_truncated = is_truncated.ok_or_else(invalid_list)?;
    if !path.is_empty() || (is_truncated && next_continuation_token.is_none()) {
        return Err(invalid_list());
    }
    Ok(ListObjectsPage {
        objects,
        is_truncated,
        next_continuation_token,
    })
}

/// 提取 S3 XML 错误体中的 `<Code>` 标签值，用于区分 `NoSuchBucket` 与 `NoSuchKey`。
pub fn parse_s3_error_code(xml: &[u8]) -> Option<String> {
    let xml_str = std::str::from_utf8(xml).ok()?;
    if xml_str.is_empty() {
        return None;
    }
    let mut reader = Reader::from_str(xml_str);
    let mut in_code = false;
    let mut code = String::new();
    loop {
        match reader.read_event() {
            Ok(Event::Start(e)) if e.local_name().as_ref() == "Code" => {
                in_code = true;
                code.clear();
            }
            Ok(Event::Text(e)) if in_code => {
                code.push_str(e.as_ref());
            }
            Ok(Event::End(e)) if e.local_name().as_ref() == "Code" => {
                let trimmed = code.trim();
                return (!trimmed.is_empty()).then(|| trimmed.to_owned());
            }
            Ok(Event::Eof) | Err(_) => return None,
            _ => {}
        }
    }
}

async fn missing_key(resp: reqwest::Response) -> Result<bool, MailboxError> {
    if let Some(code) = resp.headers().get("x-amz-error-code") {
        return Ok(code == "NoSuchKey" || code == "NotFound");
    }
    let body = read_limited(resp, 64 * 1024).await.map_err(|err| {
        tracing::warn!(
            code = err.error_code(),
            "could not classify S3 404 response"
        );
        MailboxError::BucketNotFound
    })?;
    Ok(matches!(
        parse_s3_error_code(&body).as_deref(),
        Some("NoSuchKey" | "NotFound")
    ))
}

fn map_s3_http_error(status: StatusCode) -> MailboxError {
    match status {
        StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => MailboxError::AuthFailed,
        StatusCode::NOT_FOUND => MailboxError::BucketNotFound,
        StatusCode::TOO_MANY_REQUESTS => MailboxError::RateLimited,
        s if s.is_server_error() => MailboxError::ServerError(s.as_u16()),
        s => MailboxError::NetworkTransient(format!("object store HTTP {}", s.as_u16())),
    }
}

fn map_reqwest_error(err: reqwest::Error) -> MailboxError {
    tracing::warn!(
        is_timeout = err.is_timeout(),
        is_connect = err.is_connect(),
        "S3 HTTP transport error"
    );
    if err.is_timeout() {
        MailboxError::Timeout
    } else if err.is_connect() {
        MailboxError::NetworkTransient("connection failed".into())
    } else {
        // 不透传原始 reqwest::Error 文本（可能包含完整 URL），仅记录类别。
        MailboxError::NetworkTransient("http transport failure".into())
    }
}

fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    encode_hex(&digest)
}

fn hmac_sha256(key: &[u8], msg: &[u8]) -> Result<Zeroizing<[u8; 32]>, MailboxError> {
    let mut mac =
        <HmacSha256 as KeyInit>::new_from_slice(key).map_err(|_| MailboxError::CryptoMismatch)?;
    mac.update(msg);
    let mut bytes = mac.finalize().into_bytes();
    let mut result = Zeroizing::new([0; 32]);
    result.copy_from_slice(bytes.as_slice());
    bytes.as_mut_slice().zeroize();
    Ok(result)
}

fn normalize_header_value(raw: &str) -> String {
    let trimmed = raw.trim();
    let mut out = String::with_capacity(trimmed.len());
    let mut prev_space = false;
    for ch in trimmed.chars() {
        if ch == ' ' || ch == '\t' {
            if !prev_space {
                out.push(' ');
                prev_space = true;
            }
        } else {
            out.push(ch);
            prev_space = false;
        }
    }
    out
}

// Url::path 已经转义。对端点逐段还原再编码，保留 %2F 与路径分隔符的区别；
// 对象名和查询参数始终按原始文本编码。
fn encode_endpoint_path(path: &str) -> Result<String, MailboxError> {
    let mut out = String::new();
    for segment in path.split('/').skip(1) {
        out.push('/');
        let mut bytes = Vec::with_capacity(segment.len());
        let mut rest = segment;
        while let Some((prefix, encoded)) = rest.split_once('%') {
            bytes.extend_from_slice(prefix.as_bytes());
            let value = encoded
                .get(..2)
                .and_then(|pair| u8::from_str_radix(pair, 16).ok())
                .ok_or_else(|| MailboxError::InvalidConfig("invalid endpoint path".into()))?;
            bytes.push(value);
            rest = &encoded[2..];
        }
        bytes.extend_from_slice(rest.as_bytes());
        out.push_str(&encode_bytes(&bytes, true));
    }
    Ok(out)
}

/// 按 AWS SigV4（RFC 3986 非保留集）编码路径或查询组件。
pub(crate) fn aws_uri_encode(input: &str, encode_slash: bool) -> String {
    encode_bytes(input.as_bytes(), encode_slash)
}

fn encode_bytes(input: &[u8], encode_slash: bool) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = String::with_capacity(input.len());
    for &b in input {
        let unreserved = b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~');
        if unreserved || (!encode_slash && b == b'/') {
            out.push(b as char);
        } else {
            out.push('%');
            out.push(HEX[(b >> 4) as usize] as char);
            out.push(HEX[(b & 0x0f) as usize] as char);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    #[test]
    fn request_status_and_timeout_contract() {
        assert_eq!(CONNECT_TIMEOUT.as_secs(), 10);
        assert_eq!(RequestClass::Small.timeout().as_secs(), 30);
        assert_eq!(RequestClass::Blob.timeout().as_secs(), 60);
        for code in [401, 403, 404] {
            assert!(
                map_s3_http_error(StatusCode::from_u16(code).unwrap()).is_fatal_circuit_breaker()
            );
        }
        for code in [429, 500, 503] {
            assert!(map_s3_http_error(StatusCode::from_u16(code).unwrap()).is_retryable());
        }
    }

    #[tokio::test]
    async fn direct_dns_results_are_filtered_without_rejecting_a_local_proxy() {
        let local = "127.0.0.1";
        for (target, expected) in [(local, 0), ("s3.example.com", 1)] {
            let addresses = EndpointResolver(target.to_owned())
                .resolve(local.parse().unwrap())
                .await
                .unwrap();
            assert_eq!(addresses.count(), expected);
        }
    }

    #[test]
    fn resolved_ip_allows_public_and_tun_fake_ip_while_blocking_private() {
        for allowed in [
            "1.1.1.1",
            "8.8.8.8",
            "198.18.2.20",
            "198.19.1.1",
            "::ffff:1.1.1.1",
            "::ffff:198.18.2.20",
            "2606:4700:4700::1111",
            "fc00::1",
            "fdfe:dcba:9876::1",
        ] {
            let ip: IpAddr = allowed.parse().unwrap();
            assert!(
                is_allowed_resolved_ip(ip),
                "expected allowed resolved IP: {allowed}"
            );
        }

        for blocked in [
            "127.0.0.1",
            "10.0.0.1",
            "172.16.0.1",
            "192.168.1.1",
            "169.254.169.254",
            "0.0.0.0",
            "224.0.0.1",
            "::1",
            "::",
            "fe80::1",
            "fd00::1",
            "::ffff:127.0.0.1",
            "::ffff:192.168.1.1",
        ] {
            let ip: IpAddr = blocked.parse().unwrap();
            assert!(
                !is_allowed_resolved_ip(ip),
                "expected blocked resolved IP: {blocked}"
            );
        }

        // 字面量 Fake-IP URL 仍必须被 config::validate_public_https_url 拒绝
        assert!(crate::config::validate_public_https_url("https://198.18.2.20").is_err());
    }

    #[test]
    fn list_combines_pages_and_stops_on_a_continuation_cycle() {
        let first = parse_list_objects_v2_xml(
            b"<ListBucketResult><IsTruncated>true</IsTruncated><NextContinuationToken>first</NextContinuationToken><Contents><Key>a</Key></Contents></ListBucketResult>"
        ).unwrap();
        let last = parse_list_objects_v2_xml(
            b"<ListBucketResult><IsTruncated>false</IsTruncated><Contents><Key>b</Key></Contents></ListBucketResult>"
        ).unwrap();
        let mut listing = Listing::default();
        assert_eq!(
            listing.append(first.clone()).unwrap().as_deref(),
            Some("first")
        );
        assert_eq!(listing.append(last).unwrap(), None);
        assert_eq!(listing.objects.len(), 2);
        assert_eq!(listing.objects[0].key, "a");
        assert_eq!(listing.objects[1].key, "b");
        let mut cycling = Listing::default();
        cycling.append(first.clone()).unwrap();
        assert!(matches!(cycling.append(first), Err(MailboxError::Xml(_))));
    }

    #[test]
    fn canonical_path_and_host_match_the_request_in_both_addressing_modes() {
        let mut config = MailboxConfig::custom_s3(
            "https://s3.example.com:8443/tenant%20A/子/",
            "auto",
            "bucket",
        );
        for (path_style, host, path) in [
            (true, "s3.example.com:8443", "/tenant%20A/%E5%AD%90/bucket"),
            (false, "bucket.s3.example.com:8443", "/tenant%20A/%E5%AD%90"),
        ] {
            config.path_style = path_style;
            let store =
                S3ObjectStore::new(&config, MailboxCredentials::new("id", "secret")).unwrap();
            let (url, header, canonical) = store.build_target(Some("a%20b/+x"), &[]).unwrap();
            assert_eq!(header, host);
            assert_eq!(canonical, format!("{path}/a%2520b/%2Bx"));
            assert_eq!(url.path(), canonical);
            let (url, _, canonical) = store
                .build_target(None, &[("prefix", "a/b"), ("continuation-token", "x/+&=")])
                .unwrap();
            assert_eq!(canonical, path);
            assert_eq!(
                url.query(),
                Some("continuation-token=x%2F%2B%26%3D&prefix=a%2Fb")
            );
            assert!(store.build_target(Some("a/../b"), &[]).is_err());
            for invalid in ["", "/", "/key", ".", ".."] {
                assert!(store.build_target(Some(invalid), &[]).is_err(), "{invalid}");
            }
        }
    }
}
