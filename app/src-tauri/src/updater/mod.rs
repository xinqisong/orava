//! 公开稳定版更新。下载地址仅保留在宿主，前端只能确认已检查过的版本。
mod download;
mod http;
#[cfg(test)]
mod tests;

use serde::{Deserialize, Serialize};
use specta::Type;
use url::Url;

pub use download::{UpdateProgress, install};

const CURRENT: &str = env!("CARGO_PKG_VERSION");
const RELEASES: &str = "https://github.com/xinqisong/orava/releases/";
const LIMIT: u32 = 128 * 1024 * 1024;
const SUMS: &str = "SHA256SUMS.txt";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Type)]
#[serde(rename_all = "snake_case")]
pub enum UpdateError {
    #[serde(rename = "update_not_found_or_private")]
    NotFoundOrPrivate,
    #[serde(rename = "update_rate_limited")]
    RateLimited,
    #[serde(rename = "update_network_error")]
    NetworkError,
    #[serde(rename = "update_timeout")]
    Timeout,
    #[serde(rename = "update_invalid_metadata")]
    InvalidMetadata,
    #[serde(rename = "update_asset_missing")]
    AssetMissing,
    #[serde(rename = "update_checksum_mismatch")]
    ChecksumMismatch,
    #[serde(rename = "update_busy")]
    Busy,
    #[serde(rename = "update_install_failed")]
    InstallFailed,
}
use UpdateError::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Type)]
#[serde(rename_all = "snake_case")]
pub enum UpdateStatus {
    UpToDate,
    Available,
    Error,
}

#[derive(Clone, Debug, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct UpdateCheckDto {
    pub status: UpdateStatus,
    current_version: String,
    pub latest_version: Option<String>,
    release_url: Option<String>,
    release_notes: Option<String>,
    asset_name: Option<String>,
    asset_size_bytes: Option<u32>,
    published_at: Option<String>,
    pub can_auto_install: bool,
    error_code: Option<UpdateError>,
}

impl UpdateCheckDto {
    pub fn error(code: UpdateError) -> Self {
        Self {
            status: UpdateStatus::Error,
            error_code: Some(code),
            ..Self::current()
        }
    }
    fn current() -> Self {
        Self {
            status: UpdateStatus::UpToDate,
            current_version: CURRENT.into(),
            latest_version: None,
            release_url: None,
            release_notes: None,
            asset_name: None,
            asset_size_bytes: None,
            published_at: None,
            can_auto_install: false,
            error_code: None,
        }
    }
}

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
    published_at: Option<String>,
    assets: Vec<Asset>,
}

#[derive(Clone)]
pub struct Checked {
    pub dto: UpdateCheckDto,
    package: Option<Package>,
}

#[derive(Clone)]
struct Package {
    sums: Url,
    installer: Url,
    size: u32,
    name: String,
}

fn version(tag: &str) -> Result<[u64; 3], UpdateError> {
    let mut parts = tag.strip_prefix('v').unwrap_or(tag).split('.');
    let mut result = [0; 3];
    for n in &mut result {
        let part = parts.next().ok_or(InvalidMetadata)?;
        if !part.bytes().all(|b| b.is_ascii_digit()) || (part.len() > 1 && part.starts_with('0')) {
            return Err(InvalidMetadata);
        }
        *n = part.parse().map_err(|_| InvalidMetadata)?;
    }
    if parts.next().is_some() {
        return Err(InvalidMetadata);
    }
    Ok(result)
}

pub fn release_tag(url: &str) -> Result<&str, UpdateError> {
    let tag = url
        .strip_prefix(RELEASES)
        .and_then(|s| s.strip_prefix("tag/"))
        .ok_or(InvalidMetadata)?;
    version(tag)?;
    Ok(tag)
}

impl Release {
    fn asset(&self, name: &str) -> Result<(Url, u64), UpdateError> {
        let mut found = self.assets.iter().filter(|a| a.name == name);
        let asset = found.next().ok_or(AssetMissing)?;
        let url = Url::parse(&asset.browser_download_url).map_err(|_| InvalidMetadata)?;
        if found.next().is_some()
            || asset.size == 0
            || !http::allowed(&url)
            || asset.browser_download_url != format!("{RELEASES}download/{}/{name}", self.tag_name)
        {
            return Err(InvalidMetadata);
        }
        Ok((url, asset.size))
    }

    fn check(self, current: &str, supported: bool) -> Result<Checked, UpdateError> {
        let mut dto = UpdateCheckDto::current();
        if self.draft || self.prerelease {
            return Ok(Checked { dto, package: None });
        }
        let latest = version(&self.tag_name)?;
        let number = self.tag_name.strip_prefix('v').unwrap_or(&self.tag_name);
        dto.latest_version = Some(number.to_owned());
        if latest <= version(current)? {
            return Ok(Checked { dto, package: None });
        }
        if release_tag(&self.html_url)? != self.tag_name {
            return Err(InvalidMetadata);
        }
        let package = if supported {
            let name = format!("Orava_{number}_x64-setup.exe");
            let (installer, size) = self.asset(&name)?;
            let (sums, _) = self.asset(SUMS)?;
            let size = u32::try_from(size)
                .ok()
                .filter(|s| *s <= LIMIT)
                .ok_or(InvalidMetadata)?;
            dto.asset_name = Some(name.clone());
            dto.asset_size_bytes = Some(size);
            Some(Package {
                installer,
                sums,
                name,
                size,
            })
        } else {
            None
        };
        dto.status = UpdateStatus::Available;
        dto.release_url = Some(self.html_url);
        dto.release_notes = self.body;
        dto.published_at = self.published_at;
        dto.can_auto_install = package.is_some();
        Ok(Checked { dto, package })
    }
}

pub fn can_auto_install_runtime() -> bool {
    // 开发构建与正式版必须隔离，禁止 Orava Dev 静默覆盖正式版安装目录。
    orava_platform::updater::supported() && !crate::is_dev_build()
}

pub async fn check() -> Result<Checked, UpdateError> {
    let bytes = http::metadata().await?;
    let release: Release = serde_json::from_slice(&bytes).map_err(|_| InvalidMetadata)?;
    release.check(CURRENT, can_auto_install_runtime())
}
