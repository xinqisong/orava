//! 真实 GitHub Releases (`xinqisong/orava`) 检查、`SHA256SUMS.txt` 校验、
//! 安全流式下载与静默升级。
//! - 检查链路走 `/releases/latest` 网页 302 跳转，彻底避开 GitHub API 匿名限流；
//! - 下载严格执行 HTTPS 白名单、最多 5 跳同域重定向、公网 DNS、128 MiB 上限、
//!   流式 SHA-256 与落盘二次复核；
//! - 自动下载安装仅对 Windows x64 正式构建（`!is_dev_build()`）开放。

use crate::settings_model::{
    APP_VERSION, ChecksumVerification, UpdateCheckState, UpdateInstallPhase,
};
use reqwest::{
    Client,
    dns::{Addrs, Name, Resolve, Resolving},
    redirect::Policy,
};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{
    fmt::Write as _,
    io::{BufWriter, Read, Write},
    net::ToSocketAddrs,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};
use url::Url;

const API_URL: &str = "https://api.github.com/repos/xinqisong/orava/releases/latest";
const LATEST_WEB_URL: &str = "https://github.com/xinqisong/orava/releases/latest";
const RELEASES_PREFIX: &str = "https://github.com/xinqisong/orava/releases/";
const RELEASE_TAG_PREFIX: &str = "https://github.com/xinqisong/orava/releases/tag/";
const SUMS_ASSET: &str = "SHA256SUMS.txt";
pub const MAX_INSTALLER_BYTES: u64 = 128 * 1024 * 1024;
const MAX_SUMS_BYTES: usize = 256 * 1024;
const ALLOWED_HOSTS: &[&str] = &[
    "github.com",
    "objects.githubusercontent.com",
    "release-assets.githubusercontent.com",
    "github-releases.githubusercontent.com",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DownloadProgress {
    pub phase: UpdateInstallPhase,
    pub downloaded_bytes: u64,
    pub total_bytes: Option<u64>,
}

/// 门控：仅 Windows x64 正式构建允许应用内下载并静默覆盖安装。
pub const fn can_auto_install_for(is_dev: bool) -> bool {
    orava_platform::updater::supported() && !is_dev
}

pub const fn can_auto_install_runtime() -> bool {
    can_auto_install_for(crate::is_dev_build())
}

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

pub(crate) fn allowed_asset_url(url: &Url) -> bool {
    url.scheme() == "https"
        && url.username().is_empty()
        && url.password().is_none()
        && url.port().is_none()
        && url.host_str().is_some_and(|h| ALLOWED_HOSTS.contains(&h))
}

pub(crate) fn redirect_ok(next: &Url, hops: usize) -> bool {
    hops <= 5 && allowed_asset_url(next)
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
            if follow_assets && redirect_ok(attempt.url(), attempt.previous().len()) {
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
    let (checksum_status, checksum_sha256) =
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
        tag_name: tag_name.clone(),
        release_url: format!("{RELEASE_TAG_PREFIX}{tag_name}"),
        release_notes,
        asset_name: Some(expected_installer),
        asset_size_bytes,
        checksum_status,
        checksum_sha256,
        can_auto_install: can_auto_install_runtime(),
        install_error: None,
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
        .and_then(|a| u32::try_from(a.size).ok())
        .filter(|&n| u64::from(n) <= MAX_INSTALLER_BYTES);
    (meta.body, size)
}

fn release_download_url(tag_name: &str, file_name: &str) -> Result<Url, String> {
    if parse_semver(tag_name).is_none()
        || file_name.is_empty()
        || file_name.contains(['/', '\\', ':', '?'])
        || file_name.contains("..")
    {
        return Err("远端下载路径无效".to_owned());
    }
    let raw = format!("{RELEASES_PREFIX}download/{tag_name}/{file_name}");
    let url = Url::parse(&raw).map_err(|_| "远端下载地址格式无效".to_owned())?;
    if !allowed_asset_url(&url) {
        return Err("远端下载地址不在安全白名单内".to_owned());
    }
    Ok(url)
}

async fn verify_release_sums(
    tag_name: &str,
    installer_name: &str,
) -> (ChecksumVerification, Option<String>) {
    let Ok(url) = release_download_url(tag_name, SUMS_ASSET) else {
        return (ChecksumVerification::Invalid, None);
    };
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
    let Some(data) = bounded_body(resp, MAX_SUMS_BYTES).await else {
        return (ChecksumVerification::Invalid, None);
    };
    verify_sums_bytes(&data, installer_name)
}

pub(crate) fn verify_sums_bytes(
    data: &[u8],
    installer_name: &str,
) -> (ChecksumVerification, Option<String>) {
    match parse_sha256sums(data, installer_name) {
        Ok(hash) => (ChecksumVerification::Verified, Some(hash)),
        Err(status) => (status, None),
    }
}

/// 纯函数：流式计算 SHA-256 并强制执行 128 MiB 上限与可选预期大小校验。
#[derive(Default)]
pub(crate) struct BoundedHasher {
    hash: Sha256,
    bytes: u64,
}

impl BoundedHasher {
    pub(crate) fn push(&mut self, data: &[u8], expected_limit: Option<u64>) -> Result<(), String> {
        let len = data.len() as u64;
        if len > MAX_INSTALLER_BYTES.saturating_sub(self.bytes) {
            return Err("安装包体积超过安全上限（128 MiB），已中止下载".to_owned());
        }
        self.bytes += len;
        if let Some(limit) = expected_limit
            && self.bytes > limit
        {
            return Err("安装包大小与校验清单不符，已删除临时文件".to_owned());
        }
        self.hash.update(data);
        Ok(())
    }

    #[cfg(test)]
    pub(crate) fn bytes(&self) -> u64 {
        self.bytes
    }

    pub(crate) fn verify(
        self,
        expected_size: Option<u64>,
        expected_sha256: &str,
    ) -> Result<u64, String> {
        if self.bytes == 0 {
            return Err("下载的安装包为空".to_owned());
        }
        if let Some(size) = expected_size
            && self.bytes != size
        {
            return Err("安装包下载不完整，大小与预期不一致".to_owned());
        }
        let mut actual = String::with_capacity(64);
        for b in self.hash.finalize() {
            write!(&mut actual, "{b:02x}").map_err(|_| "计算摘要失败".to_owned())?;
        }
        if !actual.eq_ignore_ascii_case(expected_sha256) {
            return Err("安装包 SHA-256 校验不匹配，已删除临时文件".to_owned());
        }
        Ok(self.bytes)
    }
}

/// 落盘后重新打开文件复核 SHA-256，防止写入缓冲或磁盘篡改。
pub(crate) fn verify_disk(
    path: &Path,
    expected_size: u64,
    expected_sha256: &str,
) -> Result<(), String> {
    let mut file =
        std::fs::File::open(path).map_err(|_| "无法重新打开已下载的安装包进行复核".to_owned())?;
    let mut hasher = BoundedHasher::default();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let count = file
            .read(&mut buf)
            .map_err(|_| "读取临时安装包复核摘要失败".to_owned())?;
        if count == 0 {
            hasher.verify(Some(expected_size), expected_sha256)?;
            return Ok(());
        }
        hasher.push(&buf[..count], Some(expected_size))?;
    }
}

/// 校验安装请求的版本、文件名和运行环境门控（纯函数，便于单测全覆盖）。
pub(crate) fn validate_install_request(
    tag_name: &str,
    expected_version: &str,
    asset_name: &str,
    current_version: &str,
    can_auto_install: bool,
) -> Result<(Url, Url), String> {
    if !can_auto_install {
        return Err("当前构建不支持应用内自动安装，请前往发布页手动下载".to_owned());
    }
    let Some(target_ver) = parse_semver(expected_version) else {
        return Err("目标版本号无效".to_owned());
    };
    let Some(cur_ver) = parse_semver(current_version) else {
        return Err("本地版本号无效".to_owned());
    };
    if target_ver <= cur_ver {
        return Err("当前版本已是最新，无需重复安装".to_owned());
    }
    if tag_name.strip_prefix('v').unwrap_or(tag_name) != expected_version {
        return Err("版本标签与目标版本号不匹配".to_owned());
    }
    let canonical_name = format!("Orava_{expected_version}_x64-setup.exe");
    if asset_name != canonical_name {
        return Err("安装包文件名与目标版本不匹配".to_owned());
    }
    let sums_url = release_download_url(tag_name, SUMS_ASSET)?;
    let installer_url = release_download_url(tag_name, &canonical_name)?;
    Ok((sums_url, installer_url))
}

/// 正式版下载、流式 + 落盘双重 SHA-256 校验，并调用 `orava_platform::updater::launch` 启动静默升级。
/// 任意步骤失败时自动清理临时安装包，调用方仅在返回 `Ok(())` 时触发应用优雅退出。
pub async fn download_and_install(
    tag_name: &str,
    expected_version: &str,
    asset_name: &str,
    expected_size: Option<u32>,
    dir: PathBuf,
    progress: impl Fn(DownloadProgress) + Send + Sync + 'static,
) -> Result<(), String> {
    let (sums_url, installer_url) = validate_install_request(
        tag_name,
        expected_version,
        asset_name,
        APP_VERSION,
        can_auto_install_runtime(),
    )?;

    let mut total_bytes = expected_size.map(u64::from);
    if total_bytes.is_some_and(|n| n == 0 || n > MAX_INSTALLER_BYTES) {
        return Err("远端安装包体积元数据无效".to_owned());
    }

    progress(DownloadProgress {
        phase: UpdateInstallPhase::Downloading,
        downloaded_bytes: 0,
        total_bytes,
    });

    let client = build_client_with_timeout(true, Duration::from_secs(180))?;

    // 1. 拉取并严格解析同源 SHA256SUMS.txt
    let sums_resp = client.get(sums_url).send().await.map_err(|err| {
        if err.is_timeout() {
            "下载 SHA256SUMS.txt 超时，请稍后重试".to_owned()
        } else {
            "无法下载 SHA256SUMS.txt，请检查网络连接".to_owned()
        }
    })?;
    if sums_resp.status().as_u16() != 200 {
        return Err(format!(
            "无法获取 SHA256SUMS.txt（HTTP {}）",
            sums_resp.status().as_u16()
        ));
    }
    let sums_bytes = bounded_body(sums_resp, MAX_SUMS_BYTES)
        .await
        .ok_or_else(|| "SHA256SUMS.txt 内容超限或读取失败".to_owned())?;
    let expected_sha256 = parse_sha256sums(&sums_bytes, asset_name)
        .map_err(|_| "SHA256SUMS.txt 中缺少有效安装包摘要".to_owned())?;

    // 2. 下载安装包并流式写盘 + 计算 SHA-256
    let mut response = client.get(installer_url).send().await.map_err(|err| {
        if err.is_timeout() {
            "下载安装包超时，请稍后重试".to_owned()
        } else {
            "无法下载安装包，请检查网络连接".to_owned()
        }
    })?;
    if response.status().as_u16() != 200 {
        return Err(format!(
            "下载安装包失败（HTTP {}）",
            response.status().as_u16()
        ));
    }
    if let Some(cl) = response.content_length() {
        if cl == 0 || cl > MAX_INSTALLER_BYTES {
            return Err("远端安装包体积超出安全上限（128 MiB）".to_owned());
        }
        if let Some(meta_size) = total_bytes
            && meta_size != cl
        {
            return Err("远端安装包长度与版本元数据不一致".to_owned());
        }
        total_bytes = Some(cl);
    }

    let (file, mut temp_path) = tokio::task::spawn_blocking(move || {
        std::fs::create_dir_all(&dir)?;
        tempfile::Builder::new()
            .prefix("Orava-")
            .suffix(".exe")
            .tempfile_in(dir)
    })
    .await
    .map_err(|_| "创建临时安装包任务失败".to_owned())?
    .map_err(|_| "无法创建临时安装包文件，请检查磁盘权限".to_owned())?
    .into_parts();

    // 使用专用阻塞写入任务接收数据块，不阻塞 Tokio worker，不额外引入 tokio fs 特性。
    let (chunk_tx, mut chunk_rx) = tokio::sync::mpsc::channel::<Vec<u8>>(4);
    let expected_sha_writer = expected_sha256.clone();
    let writer_handle = tokio::task::spawn_blocking(move || -> Result<u64, String> {
        let mut writer = BufWriter::new(file);
        let mut hasher = BoundedHasher::default();
        while let Some(chunk) = chunk_rx.blocking_recv() {
            hasher.push(&chunk, total_bytes)?;
            writer
                .write_all(&chunk)
                .map_err(|_| "写入临时安装包失败，请检查磁盘空间".to_owned())?;
        }
        writer
            .flush()
            .map_err(|_| "刷新临时安装包失败，请检查磁盘空间".to_owned())?;
        let inner = writer
            .into_inner()
            .map_err(|_| "刷新临时安装包失败".to_owned())?;
        let _ = inner.sync_all();
        drop(inner);
        hasher.verify(total_bytes, &expected_sha_writer)
    });

    let mut downloaded: u64 = 0;
    let mut last_report = Instant::now();
    let mut stream_err: Option<String> = None;
    while let Some(chunk) = match response.chunk().await {
        Ok(c) => c,
        Err(err) => {
            stream_err = Some(
                if err.is_timeout() {
                    "下载安装包超时，请稍后重试"
                } else {
                    "下载安装包中断，请检查网络后重试"
                }
                .to_owned(),
            );
            None
        }
    } {
        let len = chunk.len() as u64;
        if len > MAX_INSTALLER_BYTES.saturating_sub(downloaded) {
            stream_err = Some("安装包体积超过安全上限（128 MiB），已中止下载".to_owned());
            break;
        }
        downloaded += len;
        if chunk_tx.send(chunk.to_vec()).await.is_err() {
            break;
        }
        if last_report.elapsed() >= Duration::from_millis(100) {
            progress(DownloadProgress {
                phase: UpdateInstallPhase::Downloading,
                downloaded_bytes: downloaded,
                total_bytes,
            });
            last_report = Instant::now();
        }
    }
    drop(chunk_tx);

    let writer_result = writer_handle
        .await
        .map_err(|_| "临时安装包写入任务异常中止".to_owned())?;
    if let Some(err) = stream_err {
        return Err(err);
    }
    let verified_size = writer_result?;

    // 3. 落盘二次复核 SHA-256
    progress(DownloadProgress {
        phase: UpdateInstallPhase::Verifying,
        downloaded_bytes: verified_size,
        total_bytes: Some(verified_size),
    });
    let disk_path = temp_path.to_path_buf();
    let disk_sha = expected_sha256.clone();
    tokio::task::spawn_blocking(move || verify_disk(&disk_path, verified_size, &disk_sha))
        .await
        .map_err(|_| "安装包磁盘复核任务失败".to_owned())??;

    // 4. 启动独立静默安装辅助进程（等待本进程退出 → 再次校验 SHA-256 → /S 安装 → 重启 Orava.exe）
    progress(DownloadProgress {
        phase: UpdateInstallPhase::Installing,
        downloaded_bytes: verified_size,
        total_bytes: Some(verified_size),
    });
    let launch_path = temp_path.to_path_buf();
    let launch_sha = expected_sha256.clone();
    tokio::task::spawn_blocking(move || orava_platform::updater::launch(&launch_path, &launch_sha))
        .await
        .map_err(|_| "启动安装辅助进程任务失败".to_owned())?
        .map_err(|_| "无法启动静默更新安装程序".to_owned())?;

    // 仅在成功移交辅助进程后取消 TempPath 自动清理，此前任意错误均立刻删除临时文件。
    temp_path.disable_cleanup(true);
    Ok(())
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    const SHA_ABC: &str = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";

    #[test]
    fn review_asset_redirects_and_sum_manifest() {
        for host in ALLOWED_HOSTS {
            let url = Url::parse(&format!("https://{host}/path?token=1")).unwrap();
            assert!(allowed_asset_url(&url));
            assert!(redirect_ok(&url, 5));
            assert!(!redirect_ok(&url, 6));
        }
        for url in [
            "http://github.com/file",
            "https://github.com.evil.org/",
            "https://user@github.com/",
            "https://github.com:8080/",
            "https://198.18.0.1/",
            "https://127.0.0.1/",
        ] {
            let parsed = Url::parse(url).unwrap();
            assert!(!allowed_asset_url(&parsed));
            assert!(!redirect_ok(&parsed, 1));
        }
        for ip in ["198.18.0.0", "198.19.255.255", "::ffff:198.18.1.2"] {
            assert!(orava_mailbox::s3::is_allowed_resolved_ip(
                ip.parse().unwrap()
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

    #[test]
    fn parses_semver_and_sha256sums() {
        assert_eq!(parse_semver("v0.1.6"), Some([0, 1, 6]));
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
                Some("0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef".to_owned())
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

    #[test]
    fn auto_install_gating_and_request_validation() {
        assert!(!can_auto_install_for(true));
        assert!(!can_auto_install_runtime());
        assert_eq!(
            can_auto_install_for(false),
            orava_platform::updater::supported()
        );

        let (sums, inst) = validate_install_request(
            "v0.2.0",
            "0.2.0",
            "Orava_0.2.0_x64-setup.exe",
            "0.1.6",
            true,
        )
        .unwrap();
        assert_eq!(
            sums.as_str(),
            "https://github.com/xinqisong/orava/releases/download/v0.2.0/SHA256SUMS.txt"
        );
        assert_eq!(
            inst.as_str(),
            "https://github.com/xinqisong/orava/releases/download/v0.2.0/Orava_0.2.0_x64-setup.exe"
        );

        // 拒绝开发构建、同版本、降级、标签不一致和路径穿越文件名
        assert!(
            validate_install_request(
                "v0.2.0",
                "0.2.0",
                "Orava_0.2.0_x64-setup.exe",
                "0.1.6",
                false
            )
            .is_err()
        );
        assert!(
            validate_install_request(
                "v0.1.6",
                "0.1.6",
                "Orava_0.1.6_x64-setup.exe",
                "0.1.6",
                true
            )
            .is_err()
        );
        assert!(
            validate_install_request(
                "v0.1.5",
                "0.1.5",
                "Orava_0.1.5_x64-setup.exe",
                "0.1.6",
                true
            )
            .is_err()
        );
        assert!(
            validate_install_request(
                "v0.2.1",
                "0.2.0",
                "Orava_0.2.0_x64-setup.exe",
                "0.1.6",
                true
            )
            .is_err()
        );
        assert!(
            validate_install_request(
                "v0.2.0",
                "0.2.0",
                "../Orava_0.2.0_x64-setup.exe",
                "0.1.6",
                true
            )
            .is_err()
        );
    }

    #[test]
    fn streamed_and_disk_hash_enforce_bounds_and_exact_digest() {
        let mut ok = BoundedHasher::default();
        ok.push(b"a", Some(3)).unwrap();
        ok.push(b"bc", Some(3)).unwrap();
        assert_eq!(ok.bytes(), 3);
        assert_eq!(ok.verify(Some(3), SHA_ABC).unwrap(), 3);

        let mut bad = BoundedHasher::default();
        bad.push(b"abd", Some(3)).unwrap();
        assert!(bad.verify(Some(3), SHA_ABC).is_err());

        let mut over_limit = BoundedHasher::default();
        let chunk = vec![0u8; 1024 * 1024];
        for _ in 0..128 {
            over_limit.push(&chunk, None).unwrap();
        }
        assert!(over_limit.push(&[1], None).is_err());

        let file = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(file.path(), b"abc").unwrap();
        verify_disk(file.path(), 3, SHA_ABC).unwrap();
        std::fs::write(file.path(), b"abd").unwrap();
        assert!(verify_disk(file.path(), 3, SHA_ABC).is_err());
    }
}
