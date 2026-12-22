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
const RELEASES_PREFIX: &str = "https://github.com/xinqisong/orava/releases/";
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
    browser_download_url: String,
}

#[derive(Deserialize)]
struct Release {
    tag_name: String,
    draft: bool,
    prerelease: bool,
    html_url: String,
    body: Option<String>,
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

fn build_client(follow_assets: bool) -> Result<Client, String> {
    #[allow(deprecated)]
    if rustls::crypto::CryptoProvider::get_default().is_none() {
        let _ = rustls::crypto::ring::default_provider().install_default();
    }
    Client::builder()
        .https_only(true)
        .dns_resolver(PublicResolver)
        .user_agent(format!("Orava/{APP_VERSION}"))
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(20))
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
    let response = match client
        .get(API_URL)
        .header(reqwest::header::ACCEPT, "application/vnd.github+json")
        .send()
        .await
    {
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
    if code != 200 {
        return UpdateCheckState::Error(format!("GitHub 返回异常状态码 HTTP {code}"));
    }

    let bytes = match bounded_body(response, 1024 * 1024).await {
        Some(b) => b,
        _ => return UpdateCheckState::Error("版本信息无效或响应过大".to_owned()),
    };

    let release: Release = match serde_json::from_slice(&bytes) {
        Ok(r) => r,
        Err(_) => return UpdateCheckState::Error("版本信息 JSON 解析失败".to_owned()),
    };

    if release.draft || release.prerelease {
        return UpdateCheckState::UpToDate {
            latest_version: None,
            checksum_status: ChecksumVerification::SkippedUpToDate,
        };
    }

    let Some(latest_ver) = parse_semver(&release.tag_name) else {
        return UpdateCheckState::Error("远端版本号格式无效".to_owned());
    };
    let Some(current_ver) = parse_semver(APP_VERSION) else {
        return UpdateCheckState::Error("本地版本号格式无效".to_owned());
    };

    let latest_num = release
        .tag_name
        .strip_prefix('v')
        .unwrap_or(&release.tag_name)
        .to_owned();
    let expected_installer = format!("Orava_{latest_num}_x64-setup.exe");

    // 校验 SHA256SUMS.txt 资产清单（即便当前已是最新版，也顺便展示清单可用状态）
    let (checksum_status, checksum_prefix) =
        verify_release_sums(&release, &expected_installer).await;

    if latest_ver <= current_ver {
        return UpdateCheckState::UpToDate {
            latest_version: Some(latest_num),
            checksum_status,
        };
    }

    let installer_asset = release.assets.iter().find(|a| a.name == expected_installer);
    UpdateCheckState::Available {
        latest_version: latest_num,
        release_url: if release.html_url.starts_with(RELEASES_PREFIX) {
            release.html_url
        } else {
            format!("{RELEASES_PREFIX}tag/{}", release.tag_name)
        },
        release_notes: release.body,
        asset_name: installer_asset.map(|a| a.name.clone()),
        asset_size_bytes: installer_asset.and_then(|a| u32::try_from(a.size).ok()),
        checksum_status,
        checksum_sha256_prefix: checksum_prefix,
    }
}

async fn verify_release_sums(
    release: &Release,
    installer_name: &str,
) -> (ChecksumVerification, Option<String>) {
    let Some(sums_asset) = release.assets.iter().find(|a| a.name == SUMS_ASSET) else {
        return (ChecksumVerification::Missing, None);
    };
    let Ok(url) = Url::parse(&sums_asset.browser_download_url) else {
        return (ChecksumVerification::Invalid, None);
    };
    if !allowed_asset_url(&url)
        || url.as_str()
            != format!(
                "{RELEASES_PREFIX}download/{}/{SUMS_ASSET}",
                release.tag_name
            )
        || sums_asset.size > 256 * 1024
        || release
            .assets
            .iter()
            .filter(|a| a.name == SUMS_ASSET)
            .count()
            != 1
        || release
            .assets
            .iter()
            .filter(|a| a.name == installer_name)
            .count()
            != 1
    {
        return (ChecksumVerification::Invalid, None);
    }
    let Ok(client) = build_client(true) else {
        return (ChecksumVerification::Invalid, None);
    };
    let Ok(resp) = client.get(url).send().await else {
        return (ChecksumVerification::Invalid, None);
    };
    if resp.status().as_u16() != 200 {
        return (ChecksumVerification::Invalid, None);
    }
    let Some(data) = bounded_body(resp, 256 * 1024).await else {
        return (ChecksumVerification::Invalid, None);
    };
    if data.len() as u64 != sums_asset.size {
        return (ChecksumVerification::Invalid, None);
    }
    match parse_sha256sums(&data, installer_name) {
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
    }
}
