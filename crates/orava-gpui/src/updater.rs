//! 真实 GitHub Releases (`xinqisong/orava`) 检查与 `SHA256SUMS.txt` 校验状态检查。
//! GPUI 实验版绝不静默覆盖正式版安装目录，仅展示检查结果与校验状态。

use crate::settings_model::{APP_VERSION, ChecksumVerification, UpdateCheckState};
use reqwest::{
    Client,
    dns::{Addrs, Name, Resolve, Resolving},
    redirect::Policy,
};
use serde::Deserialize;
use std::{net::ToSocketAddrs, time::Duration};
use url::Url;

const API_URL: &str = "https://api.github.com/repos/xinqisong/orava/releases/latest";
const LATEST_WEB_URL: &str = "https://github.com/xinqisong/orava/releases/latest";
const RELEASES_PREFIX: &str = "https://github.com/xinqisong/orava/releases/";
const RELEASE_TAG_PREFIX: &str = "https://github.com/xinqisong/orava/releases/tag/";
const SUMS_ASSET: &str = "SHA256SUMS.txt";
const ALLOWED_HOSTS: &[&str] = &[
    "github.com",
    "objects.githubusercontent.com",
    "release-assets.githubusercontent.com",
    "github-releases.githubusercontent.com",
];

#[derive(Deserialize)]
struct Asset {
    name: String,
    size: u64,
}

#[derive(Deserialize)]
struct ReleaseMeta {
    tag_name: Option<String>,
    body: Option<String>,
    #[serde(default)]
    assets: Vec<Asset>,
}

struct PublicResolver;

impl Resolve for PublicResolver {
    fn resolve(&self, name: Name) -> Resolving {
        Box::pin(async move {
            let host = name.as_str().trim_end_matches('.').to_ascii_lowercase();
            let direct = host == "api.github.com" || ALLOWED_HOSTS.contains(&host.as_str());
            let addresses: Vec<_> =
                tokio::task::spawn_blocking(move || (name.as_str(), 0).to_socket_addrs())
                    .await??
                    .collect();
            let allowed: Vec<_> = addresses
                .into_iter()
                .filter(|a| !direct || orava_mailbox::s3::is_allowed_resolved_ip(a.ip()))
                .collect();
            Ok(Box::new(allowed.into_iter()) as Addrs)
        })
    }
}

fn allowed_asset_url(url: &Url) -> bool {
    url.scheme() == "https"
        && url.username().is_empty()
        && url.password().is_none()
        && url.port().is_none()
        && url.host_str().is_some_and(|h| ALLOWED_HOSTS.contains(&h))
}

fn build_client_with_timeout(follow_assets: bool, timeout: Duration) -> Result<Client, String> {
    #[allow(deprecated)]
    if rustls::crypto::CryptoProvider::get_default().is_none() {
        let _ = rustls::crypto::ring::default_provider().install_default();
    }
    Client::builder()
        .https_only(true)
        .dns_resolver(PublicResolver)
        .user_agent(format!("Orava/{APP_VERSION}"))
        .connect_timeout(Duration::from_secs(10).min(timeout))
        .timeout(timeout)
        .redirect(Policy::custom(move |attempt| {
            if follow_assets && attempt.previous().len() <= 5 && allowed_asset_url(attempt.url()) {
                attempt.follow()
            } else {
                attempt.stop()
            }
        }))
        .build()
        .map_err(|_| "无法初始化网络客户端，请检查系统网络或代理设置".to_owned())
}

fn build_client(follow_assets: bool) -> Result<Client, String> {
    build_client_with_timeout(follow_assets, Duration::from_secs(20))
}

/// 纯函数：严格校验 `releases/latest` 的 302 `Location` 仅指向本仓库的 `releases/tag/<tag>`，拒绝非法域名/协议/路径/大小写与空白。
pub(crate) fn parse_latest_redirect_tag(location: &str) -> Option<String> {
    if !location.starts_with(RELEASE_TAG_PREFIX) {
        return None;
    }
    let url = Url::parse(location).ok()?;
    if url.scheme() != "https"
        || url.host_str() != Some("github.com")
        || !url.username().is_empty()
        || url.password().is_some()
        || url.port().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return None;
    }
    let tag = location.strip_prefix(RELEASE_TAG_PREFIX)?;
    if tag.is_empty()
        || tag.contains(['/', '\\', '?', '#'])
        || tag
            .chars()
            .any(|c| c.is_whitespace() || c.is_control() || c.is_ascii_uppercase())
    {
        return None;
    }
    Some(tag.to_owned())
}

pub fn parse_semver(tag: &str) -> Option<[u64; 3]> {
    let mut parts = tag.strip_prefix('v').unwrap_or(tag).split('.');
    let mut out = [0u64; 3];
    for slot in &mut out {
        let part = parts.next()?;
        if part.is_empty()
            || !part.bytes().all(|b| b.is_ascii_digit())
            || (part.len() > 1 && part.starts_with('0'))
        {
            return None;
        }
        *slot = part.parse().ok()?;
    }
    parts.next().is_none().then_some(out)
}

pub fn parse_sha256sums(data: &[u8], target_name: &str) -> Result<String, ChecksumVerification> {
    let text = std::str::from_utf8(data).map_err(|_| ChecksumVerification::Invalid)?;
    let mut names = std::collections::HashSet::new();
    let mut found = None;
    for line in text.lines().filter(|l| !l.trim().is_empty()) {
        let (hash, rest) = line
            .split_at_checked(64)
            .ok_or(ChecksumVerification::Invalid)?;
        if !hash.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(ChecksumVerification::Invalid);
        }
        let file = rest
            .strip_prefix("  ")
            .or_else(|| rest.strip_prefix(" *"))
            .ok_or(ChecksumVerification::Invalid)?;
        if file.is_empty()
            || file.trim() != file
            || matches!(file, "." | "..")
            || file.contains(['/', '\\', ':'])
            || file.chars().any(char::is_control)
            || !names.insert(file.to_ascii_lowercase())
        {
            return Err(ChecksumVerification::Invalid);
        }
        if file == target_name {
            found = Some(hash.to_ascii_lowercase());
        }
    }
    found.ok_or(ChecksumVerification::Missing)
}

async fn bounded_body(mut response: reqwest::Response, limit: usize) -> Option<Vec<u8>> {
    if response.content_length().is_some_and(|n| n > limit as u64) {
        return None;
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.ok()? {
        if chunk.len() > limit - bytes.len() {
            return None;
        }
        bytes.extend_from_slice(&chunk);
    }
    Some(bytes)
}

pub async fn check_for_updates() -> UpdateCheckState {
    let client = match build_client(false) {
        Ok(c) => c,
        Err(msg) => return UpdateCheckState::Error(msg),
    };
    let response = match client.get(LATEST_WEB_URL).send().await {
        Ok(r) => r,
        Err(err) => {
            let msg = if err.is_timeout() {
                "连接 GitHub 超时，请稍后重试"
            } else {
                "无法连接 GitHub，请检查网络或系统代理"
            };
            return UpdateCheckState::Error(msg.to_owned());
        }
    };

    let code = response.status().as_u16();
    if code == 404 {
        return UpdateCheckState::Error(
            "没找到公开版本。仓库可能是私有的，或还没有发布正式版。".to_owned(),
        );
    }
    if code == 403 || code == 429 {
        return UpdateCheckState::Error("GitHub 暂时限制了请求次数，请稍后重试。".to_owned());
    }
    if !matches!(code, 301 | 302 | 303 | 307 | 308) {
        return UpdateCheckState::Error(format!("GitHub 返回异常状态码 HTTP {code}"));
    }

    let Some(location) = response
        .headers()
        .get(reqwest::header::LOCATION)
        .and_then(|v| v.to_str().ok())
    else {
        return UpdateCheckState::Error("GitHub 未返回版本跳转地址".to_owned());
    };
    let Some(tag_name) = parse_latest_redirect_tag(location) else {
        return UpdateCheckState::Error("远端版本跳转地址无效".to_owned());
    };

    let Some(latest_ver) = parse_semver(&tag_name) else {
        return UpdateCheckState::Error("远端版本号格式无效".to_owned());
    };
    let Some(current_ver) = parse_semver(APP_VERSION) else {
        return UpdateCheckState::Error("本地版本号格式无效".to_owned());
    };

    let latest_num = tag_name.strip_prefix('v').unwrap_or(&tag_name).to_owned();
    let expected_installer = format!("Orava_{latest_num}_x64-setup.exe");

    // 直接走 github.com 下载链路校验 SHA256SUMS.txt，彻底避开 api.github.com 匿名限流
    let (checksum_status, checksum_prefix) =
        verify_release_sums(&tag_name, &expected_installer).await;

    if latest_ver <= current_ver {
        return UpdateCheckState::UpToDate {
            latest_version: Some(latest_num),
            checksum_status,
        };
    }

    // 发现新版本后，可选短超时调用 API 补充更新说明与安装包大小；限流或失败静默降级
    let (release_notes, asset_size_bytes) =
        fetch_optional_release_meta(&tag_name, &expected_installer).await;

    UpdateCheckState::Available {
        latest_version: latest_num,
        release_url: format!("{RELEASE_TAG_PREFIX}{tag_name}"),
        release_notes,
        asset_name: Some(expected_installer),
        asset_size_bytes,
        checksum_status,
        checksum_sha256_prefix: checksum_prefix,
    }
}

async fn fetch_optional_release_meta(
    tag_name: &str,
    installer_name: &str,
) -> (Option<String>, Option<u32>) {
    let Ok(client) = build_client_with_timeout(false, Duration::from_secs(5)) else {
        return (None, None);
    };
    let Ok(resp) = client
        .get(API_URL)
        .header(reqwest::header::ACCEPT, "application/vnd.github+json")
        .send()
        .await
    else {
        return (None, None);
    };
    if resp.status().as_u16() != 200 {
        return (None, None);
    }
    let Some(bytes) = bounded_body(resp, 1024 * 1024).await else {
        return (None, None);
    };
    let Ok(meta) = serde_json::from_slice::<ReleaseMeta>(&bytes) else {
        return (None, None);
    };
    if meta.tag_name.as_deref() != Some(tag_name) {
        return (None, None);
    }
    let size = meta
        .assets
        .iter()
        .find(|a| a.name == installer_name)
        .and_then(|a| u32::try_from(a.size).ok());
    (meta.body, size)
}

async fn verify_release_sums(
    tag_name: &str,
    installer_name: &str,
) -> (ChecksumVerification, Option<String>) {
    let sums_url = format!("{RELEASES_PREFIX}download/{tag_name}/{SUMS_ASSET}");
    let Ok(url) = Url::parse(&sums_url) else {
        return (ChecksumVerification::Invalid, None);
    };
    if !allowed_asset_url(&url) {
        return (ChecksumVerification::Invalid, None);
    }
    let Ok(client) = build_client(true) else {
        return (ChecksumVerification::Invalid, None);
    };
    let Ok(resp) = client.get(url).send().await else {
        return (ChecksumVerification::Invalid, None);
    };
    match resp.status().as_u16() {
        200 => {}
        404 => return (ChecksumVerification::Missing, None),
        _ => return (ChecksumVerification::Invalid, None),
    }
    let Some(data) = bounded_body(resp, 256 * 1024).await else {
        return (ChecksumVerification::Invalid, None);
    };
    verify_sums_bytes(&data, installer_name)
}

pub(crate) fn verify_sums_bytes(
    data: &[u8],
    installer_name: &str,
) -> (ChecksumVerification, Option<String>) {
    match parse_sha256sums(data, installer_name) {
        Ok(hash) => (
            ChecksumVerification::Verified,
            Some(hash.chars().take(16).collect()),
        ),
        Err(status) => (status, None),
    }
}

#[cfg(test)]
mod tests {

    #[test]
    fn review_asset_redirects_and_sum_manifest() {
        for url in [
            "http://github.com/file",
            "https://github.com.evil.org/",
            "https://user@github.com/",
            "https://github.com:8080/",
            "https://198.18.0.1/",
            "https://127.0.0.1/",
        ] {
            assert!(!allowed_asset_url(
                &Url::parse(url).unwrap_or_else(|e| panic!("{e}"))
            ));
        }
        for ip in ["198.18.0.0", "198.19.255.255", "::ffff:198.18.1.2"] {
            assert!(orava_mailbox::s3::is_allowed_resolved_ip(
                ip.parse().unwrap_or_else(|e| panic!("{e}"))
            ));
        }
        let hash = "a".repeat(64);
        for invalid in ["", "../foo", "foo ", "foo/bar", "foo\\bar"] {
            let sums = format!("{hash}  file.exe\n{hash}  {invalid}\n");
            assert_eq!(
                parse_sha256sums(sums.as_bytes(), "file.exe"),
                Err(ChecksumVerification::Invalid)
            );
        }
    }
    use super::*;

    #[test]
    fn parses_semver_and_sha256sums() {
        assert_eq!(parse_semver("v0.1.5"), Some([0, 1, 5]));
        assert_eq!(parse_semver("0.2.0"), Some([0, 2, 0]));
        assert_eq!(parse_semver("v0.01.5"), None);
        let sums = b"0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef  Orava_0.2.0_x64-setup.exe\n";
        assert!(parse_sha256sums(sums, "Orava_0.2.0_x64-setup.exe").is_ok());
        assert_eq!(
            parse_sha256sums(sums, "other.exe"),
            Err(ChecksumVerification::Missing)
        );
        assert_eq!(
            verify_sums_bytes(sums, "Orava_0.2.0_x64-setup.exe"),
            (
                ChecksumVerification::Verified,
                Some("0123456789abcdef".to_owned())
            )
        );
        assert_eq!(
            verify_sums_bytes(sums, "other.exe"),
            (ChecksumVerification::Missing, None)
        );
    }

    #[test]
    fn parses_latest_redirect_tag_strictly() {
        assert_eq!(
            parse_latest_redirect_tag("https://github.com/xinqisong/orava/releases/tag/v0.2.1"),
            Some("v0.2.1".to_owned())
        );
        for invalid in [
            "http://github.com/xinqisong/orava/releases/tag/v0.2.1",
            "https://github.com.evil.org/xinqisong/orava/releases/tag/v0.2.1",
            "https://github.com/other/orava/releases/tag/v0.2.1",
            "https://github.com/xinqisong/orava/releases/tag/",
            "https://github.com/xinqisong/orava/releases/tag/v0.2.1/extra",
            "https://github.com/xinqisong/orava/releases/tag/v0.2.1?foo=bar",
            "https://github.com/xinqisong/orava/releases/tag/v0.2.1#frag",
            "https://github.com/xinqisong/orava/releases/tag/V0.2.1",
            "https://github.com/xinqisong/orava/releases/tag/v0.2.1 ",
            "https://github.com/xinqisong/orava/releases/latest",
        ] {
            assert_eq!(
                parse_latest_redirect_tag(invalid),
                None,
                "expected rejection for {invalid}"
            );
        }
    }
}
