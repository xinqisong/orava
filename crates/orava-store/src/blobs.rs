//! 内容寻址的 Blob 目录管理（`<data_dir>/blobs/ab/cd/<hash>`）。
//!
//! 写入采用同目录临时文件 + 原子重命名，避免崩溃留下半写文件。

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use orava_core::ContentHash;

use crate::error::StoreError;

/// 小于该阈值的内容内联保存在 `clip_formats.inline`，否则落盘为 Blob（64 KiB）。
pub const INLINE_THRESHOLD_BYTES: usize = 64 * 1024;

static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

/// 计算给定哈希对应的 Blob 文件路径：`blobs/<hex[0..2]>/<hex[2..4]>/<hex>`。
pub fn blob_file_path(blobs_root: &Path, hash: &ContentHash) -> PathBuf {
    let hex = hash.to_hex();
    blobs_root.join(&hex[0..2]).join(&hex[2..4]).join(&hex)
}

/// 若磁盘上尚未存在该 Blob，则以临时文件 + 原子重命名写入。
pub fn write_blob_atomic(
    blobs_root: &Path,
    hash: &ContentHash,
    bytes: &[u8],
) -> Result<PathBuf, StoreError> {
    let dest = blob_file_path(blobs_root, hash);
    if dest.exists() {
        return Ok(dest);
    }

    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent)?;
    }

    let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp_name = format!(".{}.{}.tmp", hash.to_hex(), seq);
    let tmp_path = dest
        .parent()
        .map_or_else(|| blobs_root.join(&tmp_name), |p| p.join(&tmp_name));

    let mut file = fs::File::create(&tmp_path)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    drop(file);

    // 并发写同一哈希时若目标已存在（如 Windows 上 rename 覆盖行为差异），清理临时文件即可
    if let Err(err) = fs::rename(&tmp_path, &dest) {
        let _ = fs::remove_file(&tmp_path);
        if !dest.exists() {
            return Err(StoreError::Io(err));
        }
    }

    Ok(dest)
}

/// 读取已落盘的 Blob 字节内容。
pub fn read_blob(blobs_root: &Path, hash: &ContentHash) -> Result<Vec<u8>, StoreError> {
    let path = blob_file_path(blobs_root, hash);
    Ok(fs::read(path)?)
}

/// 删除引用计数归零的 Blob 文件（文件已不存在时不报错）。
pub fn remove_blob_if_exists(blobs_root: &Path, hash: &ContentHash) {
    let path = blob_file_path(blobs_root, hash);
    if let Err(err) = fs::remove_file(&path)
        && err.kind() != std::io::ErrorKind::NotFound
    {
        tracing::warn!(hash = %hash, error = %err, "failed to remove unreferenced blob file");
    }
}
