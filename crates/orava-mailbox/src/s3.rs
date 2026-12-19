//! 对象存储抽象（`MailboxObjectStore`）与纯 Rust AWS SigV4 / S3 兼容客户端实现（`S3ObjectStore`）。
//!
//! 预留清晰端口 trait，首版实现标准 S3 / Cloudflare R2，后续扩展 WebDAV 仅需新增 trait 实现。

use std::future::Future;
use std::pin::Pin;
use std::time::Duration;

use chrono::{DateTime, Utc};
use hmac::{Hmac, KeyInit, Mac};
use quick_xml::Reader;
use quick_xml::events::Event;
use reqwest::header::{
    AUTHORIZATION, CONTENT_LENGTH, CONTENT_TYPE, HOST, HeaderMap, HeaderName, HeaderValue,
};
use reqwest::{Client, Method, StatusCode};
use sha2::{Digest, Sha256};
use url::Url;

use crate::config::{MailboxConfig, MailboxCredentials};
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
#[derive(Debug, Clone, Eq, PartialEq)]
pub struct SigV4Output {
    pub amz_date: String,
    pub payload_hash: String,
    pub canonical_request: String,
    pub string_to_sign: String,
    pub signature: String,
    pub authorization: String,
    pub signed_headers: String,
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
    let mut encoded_query: Vec<(String, String)> = query_params
        .iter()
        .map(|(k, v)| (aws_uri_encode(k, true), aws_uri_encode(v, true)))
        .collect();
    encoded_query.sort();
    let canonical_query = encoded_query
        .iter()
        .map(|(k, v)| format!("{k}={v}"))
        .collect::<Vec<_>>()
        .join("&");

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

    let mut k_secret = Vec::with_capacity(4 + credentials.secret_access_key().len());
    k_secret.extend_from_slice(b"AWS4");
    k_secret.extend_from_slice(credentials.secret_access_key().as_bytes());
    let k_date = hmac_sha256(&k_secret, date_stamp.as_bytes())?;
    let k_region = hmac_sha256(&k_date, region.as_bytes())?;
    let k_service = hmac_sha256(&k_region, service.as_bytes())?;
    let k_signing = hmac_sha256(&k_service, b"aws4_request")?;
    let sig_bytes = hmac_sha256(&k_signing, string_to_sign.as_bytes())?;
    let signature = encode_hex(&sig_bytes);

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
        let endpoint = config.resolved_endpoint()?;
        let region = config.effective_region()?;

        // 复用 workspace 已有的 ring 密码提供者（避免引入 aws-lc-sys / cmake 构建依赖）。
        #[allow(deprecated)]
        let _ = rustls::crypto::ring::default_provider().install_default();

        // 禁用 HTTP 重定向，防止服务端重定向到非公网地址或把 SigV4 Authorization 转发给第三方。
        let client = Client::builder()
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
            bucket: config.bucket.trim().to_owned(),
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
        if !self.path_style {
            let base_host = url
                .host_str()
                .ok_or_else(|| MailboxError::InvalidConfig("endpoint missing host".into()))?;
            let virtual_host = format!("{}.{base_host}", self.bucket);
            url.set_host(Some(&virtual_host))
                .map_err(|_| MailboxError::InvalidConfig("invalid virtual-host bucket".into()))?;
        }

        let base_path = self.endpoint.path().trim_end_matches('/');
        let mut canonical_uri = String::new();
        if !base_path.is_empty() && base_path != "/" {
            for seg in base_path.trim_start_matches('/').split('/') {
                canonical_uri.push('/');
                canonical_uri.push_str(&aws_uri_encode(seg, true));
            }
        }
        if self.path_style {
            canonical_uri.push('/');
            canonical_uri.push_str(&aws_uri_encode(&self.bucket, true));
        }
        if let Some(k) = key {
            let clean = k.trim_start_matches('/');
            if !clean.is_empty() {
                canonical_uri.push('/');
                canonical_uri.push_str(&aws_uri_encode(clean, false));
            }
        }
        if canonical_uri.is_empty() {
            canonical_uri.push('/');
        }
        url.set_path(&canonical_uri);

        if !query.is_empty() {
            let mut encoded_query: Vec<(String, String)> = query
                .iter()
                .map(|(k, v)| (aws_uri_encode(k, true), aws_uri_encode(v, true)))
                .collect();
            encoded_query.sort();
            let q = encoded_query
                .iter()
                .map(|(k, v)| format!("{k}={v}"))
                .collect::<Vec<_>>()
                .join("&");
            url.set_query(Some(&q));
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
        headers.insert(
            AUTHORIZATION,
            HeaderValue::from_str(&signed.authorization)
                .map_err(|_| MailboxError::Codec("invalid authorization header".into()))?,
        );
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
            let body = resp.bytes().await.unwrap_or_default();
            Err(map_s3_http_error(status, &body, true))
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
                let bytes = resp.bytes().await.map_err(map_reqwest_error)?;
                return Ok(Some(bytes.to_vec()));
            }
            let body = resp.bytes().await.unwrap_or_default();
            if status == StatusCode::NOT_FOUND {
                if is_no_such_bucket(&body) {
                    return Err(MailboxError::BucketNotFound);
                }
                return Ok(None);
            }
            Err(map_s3_http_error(status, &body, false))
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
            if status == StatusCode::NOT_FOUND {
                return Ok(None);
            }
            Err(map_s3_http_error(status, &[], false))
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
            let body = resp.bytes().await.unwrap_or_default();
            if status == StatusCode::NOT_FOUND {
                if is_no_such_bucket(&body) {
                    return Err(MailboxError::BucketNotFound);
                }
                return Ok(());
            }
            Err(map_s3_http_error(status, &body, false))
        })
    }

    fn list_prefix<'a>(
        &'a self,
        prefix: &'a str,
    ) -> BoxFuture<'a, Result<Vec<ObjectMeta>, MailboxError>> {
        Box::pin(async move {
            let mut all = Vec::new();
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
                let body = resp.bytes().await.map_err(map_reqwest_error)?;
                if !status.is_success() {
                    return Err(map_s3_http_error(status, &body, true));
                }
                let page = parse_list_objects_v2_xml(&body)?;
                all.extend(page.objects);
                if page.is_truncated {
                    let Some(next) = page.next_continuation_token else {
                        break;
                    };
                    continuation = Some(next);
                } else {
                    break;
                }
            }

            Ok(all)
        })
    }
}

/// 解析 S3 `ListObjectsV2` XML 响应体（支持 `<Contents>`、`<IsTruncated>`、`<NextContinuationToken>`）。
pub fn parse_list_objects_v2_xml(xml: &[u8]) -> Result<ListObjectsPage, MailboxError> {
    let xml_str = std::str::from_utf8(xml)
        .map_err(|err| MailboxError::Xml(format!("invalid UTF-8 in XML: {err}")))?;
    let mut reader = Reader::from_str(xml_str);
    reader.config_mut().trim_text(false);

    let mut path: Vec<String> = Vec::new();
    let mut objects = Vec::new();
    let mut is_truncated = false;
    let mut next_continuation_token: Option<String> = None;

    let mut cur_key = String::new();
    let mut cur_size: u64 = 0;
    let mut cur_last_modified: Option<u64> = None;
    let mut text_acc = String::new();

    loop {
        match reader.read_event() {
            Ok(Event::Start(e)) => {
                let name = e.local_name().as_ref().to_owned();
                if name == "Contents" {
                    cur_key.clear();
                    cur_size = 0;
                    cur_last_modified = None;
                }
                path.push(name);
                text_acc.clear();
            }
            Ok(Event::Text(e)) => {
                text_acc.push_str(e.as_ref());
            }
            Ok(Event::GeneralRef(e)) => {
                if let Some(resolved) = quick_xml::escape::resolve_xml_entity(e.as_ref()) {
                    text_acc.push_str(resolved);
                } else if let Ok(Some(ch)) = e.resolve_char_ref() {
                    text_acc.push(ch);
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
                        cur_size = text_acc.trim().parse::<u64>().unwrap_or(0);
                    }
                    (Some("Contents"), "LastModified") => {
                        cur_last_modified = DateTime::parse_from_rfc3339(text_acc.trim())
                            .ok()
                            .and_then(|dt| u64::try_from(dt.timestamp_millis()).ok());
                    }
                    (_, "Contents") => {
                        if !cur_key.is_empty() {
                            objects.push(ObjectMeta {
                                key: std::mem::take(&mut cur_key),
                                size: cur_size,
                                last_modified_ms: cur_last_modified.take(),
                            });
                        }
                    }
                    (Some("ListBucketResult"), "IsTruncated") => {
                        is_truncated = text_acc.trim().eq_ignore_ascii_case("true");
                    }
                    (Some("ListBucketResult"), "NextContinuationToken") => {
                        let tok = text_acc.trim();
                        if !tok.is_empty() {
                            next_continuation_token = Some(tok.to_owned());
                        }
                    }
                    _ => {}
                }
                path.pop();
                text_acc.clear();
            }
            Ok(Event::Eof) => break,
            Ok(_) => {}
            Err(err) => return Err(MailboxError::Xml(err.to_string())),
        }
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

fn is_no_such_bucket(body: &[u8]) -> bool {
    parse_s3_error_code(body).is_some_and(|code| code == "NoSuchBucket")
}

fn map_s3_http_error(status: StatusCode, body: &[u8], not_found_is_bucket: bool) -> MailboxError {
    match status {
        StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => MailboxError::AuthFailed,
        StatusCode::NOT_FOUND => {
            if not_found_is_bucket || is_no_such_bucket(body) {
                MailboxError::BucketNotFound
            } else {
                MailboxError::NetworkTransient("unexpected 404 from object store".into())
            }
        }
        StatusCode::TOO_MANY_REQUESTS => MailboxError::RateLimited,
        s if s.is_server_error() => MailboxError::ServerError(s.as_u16()),
        s => MailboxError::NetworkTransient(format!("object store HTTP {}", s.as_u16())),
    }
}

fn map_reqwest_error(err: reqwest::Error) -> MailboxError {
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

fn hmac_sha256(key: &[u8], msg: &[u8]) -> Result<[u8; 32], MailboxError> {
    let mut mac =
        <HmacSha256 as KeyInit>::new_from_slice(key).map_err(|_| MailboxError::CryptoMismatch)?;
    mac.update(msg);
    let bytes = mac.finalize().into_bytes();
    <[u8; 32]>::try_from(bytes.as_slice()).map_err(|_| MailboxError::CryptoMismatch)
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

/// 按 AWS SigV4（RFC 3986 非保留集）编码路径或查询组件。
pub(crate) fn aws_uri_encode(input: &str, encode_slash: bool) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = String::with_capacity(input.len());
    for &b in input.as_bytes() {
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
