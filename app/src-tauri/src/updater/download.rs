use super::{Checked, LIMIT, UpdateError, UpdateError::*, http};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::{
    io::Read,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};
use tokio::io::AsyncWriteExt;

#[derive(Clone, Copy, Serialize, specta::Type)]
#[serde(rename_all = "snake_case")]
pub enum UpdatePhase {
    Downloading,
    Verifying,
    Installing,
}

#[derive(Clone, Copy, Serialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct UpdateProgress {
    phase: UpdatePhase,
    downloaded_bytes: u32,
    total_bytes: u32,
}

pub(super) fn checksum(data: &[u8], name: &str) -> Result<String, UpdateError> {
    let text = std::str::from_utf8(data).map_err(|_| InvalidMetadata)?;
    let mut found = None;
    for line in text.lines().filter(|l| !l.is_empty()) {
        let (hash, rest) = line.split_at_checked(64).ok_or(InvalidMetadata)?;
        if !hash.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(InvalidMetadata);
        }
        let file = rest
            .strip_prefix("  ")
            .or_else(|| rest.strip_prefix(" *"))
            .ok_or(InvalidMetadata)?;
        if file == name && found.replace(hash.to_ascii_lowercase()).is_some() {
            return Err(InvalidMetadata);
        }
    }
    found.ok_or(AssetMissing)
}

#[derive(Default)]
pub(super) struct BoundedHasher {
    hash: Sha256,
    bytes: u32,
}
impl BoundedHasher {
    pub(super) fn push(&mut self, data: &[u8], expected: u32) -> Result<(), UpdateError> {
        if data.len() > (LIMIT - self.bytes) as usize {
            return Err(InvalidMetadata);
        }
        self.bytes += data.len() as u32;
        if self.bytes > expected {
            return Err(ChecksumMismatch);
        }
        self.hash.update(data);
        Ok(())
    }

    pub(super) fn verify(self, size: u32, hash: &str) -> Result<(), UpdateError> {
        use std::fmt::Write;
        let mut actual = String::with_capacity(64);
        for b in self.hash.finalize() {
            write!(&mut actual, "{b:02x}").map_err(|_| InstallFailed)?;
        }
        if self.bytes != size || actual != hash {
            return Err(ChecksumMismatch);
        }
        Ok(())
    }
}

pub(super) fn verify_disk(path: &Path, size: u32, hash: &str) -> Result<(), UpdateError> {
    let mut file = std::fs::File::open(path).map_err(|error| {
        tracing::warn!(kind = ?error.kind(), "could not reopen downloaded installer");
        InstallFailed
    })?;
    let mut hasher = BoundedHasher::default();
    let mut buf = [0; 64 * 1024];
    loop {
        let count = file.read(&mut buf).map_err(|error| {
            tracing::warn!(kind = ?error.kind(), "could not read downloaded installer");
            InstallFailed
        })?;
        if count == 0 {
            return hasher.verify(size, hash);
        }
        hasher.push(&buf[..count], size)?;
    }
}

pub async fn install(
    checked: &Checked,
    expected: &str,
    dir: PathBuf,
    progress: impl Fn(UpdateProgress),
) -> Result<(), UpdateError> {
    if checked.dto.latest_version.as_deref() != Some(expected)
        || super::version(expected)? <= super::version(super::CURRENT)?
    {
        return Err(InvalidMetadata);
    }
    let package = checked.package.as_ref().ok_or(InstallFailed)?;
    let size = package.size;
    let report = |phase, downloaded_bytes| {
        progress(UpdateProgress {
            phase,
            downloaded_bytes,
            total_bytes: size,
        })
    };
    report(UpdatePhase::Downloading, 0);
    let client = http::client(true)?;
    let sums = http::asset(&client, package.sums.clone()).await?;
    let hash = checksum(&http::limited(sums, 256 * 1024).await?, &package.name)?;
    let mut response = http::asset(&client, package.installer.clone()).await?;
    let (file, mut path) = tokio::task::spawn_blocking(move || {
        std::fs::create_dir_all(&dir)?;
        tempfile::Builder::new()
            .prefix("Orava-")
            .suffix(".exe")
            .tempfile_in(dir)
    })
    .await
    .map_err(|error| {
        tracing::warn!(%error, "temporary installer task failed");
        InstallFailed
    })?
    .map_err(|error| {
        tracing::warn!(kind = ?error.kind(), "could not create temporary installer file");
        InstallFailed
    })?
    .into_parts();
    let mut output = tokio::fs::File::from_std(file);
    let mut hasher = BoundedHasher::default();
    let mut last = Instant::now();
    while let Some(chunk) = response.chunk().await.map_err(http::network)? {
        hasher.push(&chunk, size)?;
        output.write_all(&chunk).await.map_err(|error| {
            tracing::warn!(kind = ?error.kind(), "could not write installer chunk");
            InstallFailed
        })?;
        if last.elapsed() >= Duration::from_millis(100) {
            report(UpdatePhase::Downloading, hasher.bytes);
            last = Instant::now();
        }
    }
    output.flush().await.map_err(|error| {
        tracing::warn!(kind = ?error.kind(), "could not flush downloaded installer");
        InstallFailed
    })?;
    drop(output);
    report(UpdatePhase::Verifying, hasher.bytes);
    hasher.verify(size, &hash)?;
    let disk_path = path.to_path_buf();
    let disk_hash = hash.clone();
    tokio::task::spawn_blocking(move || verify_disk(&disk_path, size, &disk_hash))
        .await
        .map_err(|error| {
            tracing::warn!(%error, "disk verification task failed");
            InstallFailed
        })??;
    report(UpdatePhase::Installing, size);
    let launch_path = path.to_path_buf();
    let launch_hash = hash.clone();
    tokio::task::spawn_blocking(move || {
        orava_platform::updater::launch(&launch_path, &launch_hash)
    })
    .await
    .map_err(|error| {
        tracing::warn!(%error, "installer launch task failed");
        InstallFailed
    })?
    .map_err(|error| {
        tracing::warn!(kind = ?error.kind(), "could not launch detached updater");
        InstallFailed
    })?;
    // 成功交给辅助进程后才转移清理责任，之前任意错误均由 TempPath 立即清理。
    path.disable_cleanup(true);
    Ok(())
}
