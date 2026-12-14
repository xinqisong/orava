//! Explicit data-only backups. Selection/export reads a consistent local snapshot;
//! restoration uses the same writer transaction without adding sync operations.
use std::collections::HashSet;
use std::fs::File;
use std::io::Read;
use std::path::Path;
use std::sync::Arc;

use orava_core::{
    CaptureContext, CaptureOutcome, ClipId, ContentHash, DeviceId, Format, Hlc, RawClip, prepare,
};
use rusqlite::{Connection, params};

use crate::{Store, StoreError, WriteCmd, blobs, parse_hash, spawn_read};

pub const BACKUP_MAX_ITEMS: usize = 10_000;
pub const BACKUP_MAX_FORMAT_BYTES: usize = 16 * 1024 * 1024;
pub const BACKUP_MAX_DATA_BYTES: usize = 64 * 1024 * 1024;

#[derive(Clone, Copy, Eq, PartialEq)]
pub enum BackupScope {
    All,
    Pinned,
}

#[derive(Clone, Copy, Eq, PartialEq)]
pub enum BackupFormat {
    Text,
    Png,
}

/// No Debug: contains raw clipboard bytes. No source paths, IDs, keys, or settings.
pub struct BackupEntry {
    pub captured_ms: u64,
    pub pinned: bool,
    pub format: BackupFormat,
    pub data: Vec<u8>,
}

#[derive(Default)]
pub struct BackupCounts {
    pub proposed: u32,
    pub duplicates: u32,
}

pub struct BackupSnapshot {
    pub entries: Vec<BackupEntry>,
    pub excluded: u32,
}

impl Store {
    pub async fn backup_snapshot(&self, scope: BackupScope) -> Result<BackupSnapshot, StoreError> {
        self.backup_snapshot_excluding_apps(scope, Vec::new()).await
    }

    pub async fn backup_snapshot_excluding_apps(
        &self,
        scope: BackupScope,
        ignored_apps: Vec<String>,
    ) -> Result<BackupSnapshot, StoreError> {
        let pool = Arc::clone(&self.inner.read_pool);
        let dir = self.inner.blobs_dir.clone();
        spawn_read(move || {
            pool.with_conn(|conn| {
                let tx = conn.unchecked_transaction()?;
                let snapshot = read_snapshot(&tx, &dir, scope, &ignored_apps)?;
                tx.commit()?;
                Ok(snapshot)
            })
        })
        .await
    }

    pub async fn backup_preview_counts(
        &self,
        hashes: Vec<ContentHash>,
    ) -> Result<BackupCounts, StoreError> {
        let pool = Arc::clone(&self.inner.read_pool);
        spawn_read(move || {
            pool.with_conn(|conn| {
                let tx = conn.unchecked_transaction()?;
                let count = tally(&tx, hashes)?;
                tx.commit()?;
                Ok(count)
            })
        })
        .await
    }

    /// Re-evaluate duplicates in the write transaction; the real count can change since preview.
    pub async fn backup_restore(
        &self,
        entries: Vec<BackupEntry>,
        device: DeviceId,
    ) -> Result<BackupCounts, StoreError> {
        self.send_write(|reply| WriteCmd::BackupRestore {
            entries,
            device,
            reply,
        })
        .await
    }

    pub async fn is_local_restore(&self, id: ClipId) -> Result<bool, StoreError> {
        let pool = Arc::clone(&self.inner.read_pool);
        spawn_read(move || {
            pool.with_conn(|conn| {
                conn.query_row(
                    "SELECT EXISTS(SELECT 1 FROM clips WHERE id = ?1 AND backup_local = 1)",
                    params![id.as_bytes().as_slice()],
                    |row| row.get(0),
                )
                .map_err(StoreError::from)
            })
        })
        .await
    }
}

const ACTIVE: &str = "NOT EXISTS (SELECT 1 FROM clip_meta dm WHERE dm.clip_id = c.id AND dm.field = 'deleted' AND dm.value = X'01')";

fn read_snapshot(
    conn: &Connection,
    dir: &Path,
    scope: BackupScope,
    ignored_apps: &[String],
) -> Result<BackupSnapshot, StoreError> {
    let where_clause = format!(
        "FROM classified_clips c
        LEFT JOIN clip_meta pin ON pin.clip_id = c.id AND pin.field = 'pinned'
        WHERE {ACTIVE} AND (NOT ?1 OR pin.value = X'01')"
    );
    let pinned = scope == BackupScope::Pinned;
    let total: u32 = conn.query_row(
        &format!("SELECT COUNT(*) {where_clause}"),
        [pinned],
        |row| row.get(0),
    )?;
    let format_clause = "((c.kind = 'image' AND lower(trim(f.mime)) = 'image/png')
                      OR (c.kind IN ('text','code','link','color','rich_text') AND lower(trim(f.mime)) = 'text/plain'))";
    let sql = format!(
        "SELECT c.created_hlc, pin.value = X'01', c.kind, f.inline, f.blob_hash, f.size, c.source_app
        FROM classified_clips c
        LEFT JOIN clip_meta pin ON pin.clip_id = c.id AND pin.field = 'pinned'
        JOIN clip_formats f ON f.clip_id = c.id AND f.mime = (
            SELECT MIN(f.mime) FROM clip_formats f WHERE f.clip_id = c.id AND {format_clause}
        )
        WHERE {ACTIVE} AND (NOT ?1 OR pin.value = X'01') AND c.sensitive = 0
        ORDER BY c.sort_hlc DESC, c.id DESC"
    );
    let mut select = conn.prepare(&sql)?;
    let mut rows = select.query([pinned])?;
    let mut entries = Vec::new();
    let mut bytes_used = 0_usize;
    while let Some(row) = rows.next()? {
        let source: Option<String> = row.get(6)?;
        if source
            .as_deref()
            .is_some_and(|app| orava_core::source_is_ignored(app, ignored_apps))
        {
            continue;
        }
        let raw_hlc: i64 = row.get(0)?;
        let captured_ms = Hlc::from_i64(raw_hlc)
            .map_err(|_| StoreError::BackupInvalid)?
            .physical_ms();
        let pinned: Option<bool> = row.get(1)?;
        let kind: String = row.get(2)?;
        let size: i64 = row.get(5)?;
        let size = usize::try_from(size).map_err(|_| StoreError::BackupInvalid)?;
        if size == 0 {
            continue;
        }
        if size > BACKUP_MAX_FORMAT_BYTES
            || entries.len() >= BACKUP_MAX_ITEMS
            || bytes_used.saturating_add(size) > BACKUP_MAX_DATA_BYTES
        {
            return Err(StoreError::BackupTooLarge);
        }
        let inline: Option<Vec<u8>> = row.get(3)?;
        let blob: Option<Vec<u8>> = row.get(4)?;
        let data = match (inline, blob) {
            (Some(data), None) => data,
            (None, Some(hash)) => {
                let path = blobs::blob_file_path(dir, &parse_hash(&hash)?);
                let mut data = Vec::new();
                let file = match File::open(path) {
                    Ok(file) => file,
                    Err(err) if err.kind() == std::io::ErrorKind::NotFound => continue,
                    Err(err) => return Err(err.into()),
                };
                file.take(size as u64 + 1).read_to_end(&mut data)?;
                data
            }
            _ => return Err(StoreError::BackupInvalid),
        };
        if data.len() != size {
            return Err(StoreError::BackupInvalid);
        }
        let format = if kind == "image" {
            BackupFormat::Png
        } else {
            BackupFormat::Text
        };
        if !valid_format(format, &data) {
            continue;
        }
        bytes_used += data.len();
        entries.push(BackupEntry {
            captured_ms,
            pinned: pinned.unwrap_or(false),
            format,
            data,
        });
    }
    let excluded = total.saturating_sub(entries.len() as u32);
    Ok(BackupSnapshot { entries, excluded })
}

pub fn valid_format(format: BackupFormat, bytes: &[u8]) -> bool {
    if bytes.is_empty() || bytes.len() > BACKUP_MAX_FORMAT_BYTES {
        return false;
    }
    match format {
        BackupFormat::Text => {
            std::str::from_utf8(bytes).is_ok_and(|s| !s.trim().is_empty()) && !bytes.contains(&0)
        }
        BackupFormat::Png => valid_png(bytes),
    }
}

fn valid_png(mut bytes: &[u8]) -> bool {
    let Some(chunks) = bytes.strip_prefix(b"\x89PNG\r\n\x1a\n") else {
        return false;
    };
    bytes = chunks;
    let mut first = true;
    let mut data = false;
    let mut data_ended = false;
    while let Some((length, remainder)) = bytes.split_first_chunk::<4>() {
        let length = u32::from_be_bytes(*length) as usize;
        let Some((kind, remainder)) = remainder.split_first_chunk::<4>() else {
            return false;
        };
        let Some((body, remainder)) = remainder.split_at_checked(length) else {
            return false;
        };
        let Some((_crc, rest)) = remainder.split_first_chunk::<4>() else {
            return false;
        };
        bytes = rest;
        if first {
            if kind != b"IHDR" || body.len() != 13 {
                return false;
            }
            let w = u32::from_be_bytes([body[0], body[1], body[2], body[3]]);
            let h = u32::from_be_bytes([body[4], body[5], body[6], body[7]]);
            let allowed_depth = match body[9] {
                0 => matches!(body[8], 1 | 2 | 4 | 8 | 16),
                2 | 4 | 6 => matches!(body[8], 8 | 16),
                3 => matches!(body[8], 1 | 2 | 4 | 8),
                _ => false,
            };
            if w == 0
                || h == 0
                || u64::from(w) * u64::from(h) > 16_777_216
                || !allowed_depth
                || body[10] != 0
                || body[11] != 0
                || body[12] > 1
            {
                return false;
            }
            first = false;
        } else {
            match kind {
                b"IDAT" if !data_ended => data |= !body.is_empty(),
                b"IEND" => return data && length == 0 && bytes.is_empty(),
                b"PLTE" | b"tRNS" | b"gAMA" | b"cHRM" | b"sRGB" | b"pHYs" | b"bKGD" | b"sBIT" => {
                    // Allow bounded common color/metadata; no compressed text, ICC profiles or animation chunks.
                    if length > 768 {
                        return false;
                    }
                    data_ended |= data;
                }
                _ => return false,
            }
        }
    }
    false
}

fn prepare_entry(
    entry: BackupEntry,
    device: DeviceId,
) -> Result<(orava_core::PreparedClip, bool), StoreError> {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0);
    if !valid_format(entry.format, &entry.data)
        || Hlc::new(entry.captured_ms, 0).is_err()
        || entry.captured_ms > now.saturating_add(7 * 24 * 60 * 60 * 1_000)
    {
        return Err(StoreError::BackupInvalid);
    }
    let mime = match entry.format {
        BackupFormat::Text => "text/plain",
        BackupFormat::Png => "image/png",
    };
    let raw = RawClip {
        formats: vec![Format::new(mime, entry.data)],
        source_app: None,
        is_sensitive: false,
        captured_at_ms: entry.captured_ms,
    };
    let CaptureOutcome::New(prepared) = prepare(raw, &mut CaptureContext::new(device)) else {
        return Err(StoreError::BackupInvalid);
    };
    Ok((prepared, entry.pinned))
}

/// Computes the same canonical hash as the write path and clipboard ingestion.
pub fn backup_hash(entry: &BackupEntry) -> Result<ContentHash, StoreError> {
    let copy = BackupEntry {
        pinned: entry.pinned,
        captured_ms: entry.captured_ms,
        format: entry.format,
        data: entry.data.clone(),
    };
    prepare_entry(copy, DeviceId::from_bytes([0; 32])).map(|(p, _)| p.content_hash)
}

fn have_active(conn: &Connection, hash: ContentHash) -> Result<bool, StoreError> {
    let sql =
        format!("SELECT EXISTS(SELECT 1 FROM clips c WHERE c.content_hash = ?1 AND {ACTIVE})");
    Ok(conn.query_row(&sql, [hash.as_bytes().as_slice()], |row| row.get(0))?)
}

fn tally(conn: &Connection, hashes: Vec<ContentHash>) -> Result<BackupCounts, StoreError> {
    let mut seen = HashSet::new();
    let mut counts = BackupCounts::default();
    for hash in hashes {
        if !seen.insert(hash) || have_active(conn, hash)? {
            counts.duplicates += 1;
        } else {
            counts.proposed += 1;
        }
    }
    Ok(counts)
}

pub(crate) fn write_restore(
    conn: &mut Connection,
    mut entries: Vec<BackupEntry>,
    device: DeviceId,
) -> Result<BackupCounts, StoreError> {
    if entries.len() > BACKUP_MAX_ITEMS
        || entries.iter().map(|e| e.data.len()).sum::<usize>() > BACKUP_MAX_DATA_BYTES
    {
        return Err(StoreError::BackupTooLarge);
    }
    let tx = conn.transaction()?;
    let mut result = BackupCounts::default();
    // For duplicates within the same archive, preserve the pinned representation.
    // Existing local records still win regardless of the archive pin.
    entries.sort_by_key(|entry| !entry.pinned);
    for entry in entries {
        let (p, pin) = prepare_entry(entry, device)?;
        if have_active(&tx, p.content_hash)? {
            result.duplicates += 1;
            continue;
        }
        let id = p.id.as_bytes().as_slice();
        tx.execute("INSERT INTO clips (id, content_hash, origin_device, created_hlc, kind, preview_text, total_size, sort_hlc, backup_local)
                    VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?4, 1)",
            params![id, p.content_hash.as_bytes().as_slice(), device.as_bytes().as_slice(),
                p.created_hlc.to_i64(), p.kind.as_str(), p.preview_text, p.total_size as i64])?;
        // The capped portable payload is written inline so DB rollback includes the bytes.
        // Ordinary image/clipboard readers support inline payloads and don't need a path.
        for f in p.formats {
            tx.execute(
                "INSERT INTO clip_formats (clip_id, mime, inline, size) VALUES (?1, ?2, ?3, ?4)",
                params![id, f.mime, f.bytes, f.bytes.len() as i64],
            )?;
        }
        if pin {
            tx.execute("INSERT INTO clip_meta (clip_id, field, value, hlc, device) VALUES (?1, 'pinned', X'01', ?2, ?3)",
                params![id, p.created_hlc.to_i64(), device.as_bytes().as_slice()])?;
        }
        result.proposed += 1;
    }
    tx.commit()?;
    Ok(result)
}
