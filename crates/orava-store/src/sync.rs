//! 同步所需的持久化原语：操作日志（`oplog`）、版本向量、可信设备表、远端 Op 幂等事务与按需 Blob 写入。

use std::cmp::Ordering;
use std::collections::BTreeMap;
use std::path::Path;
use std::str::FromStr;

use orava_core::{
    ClipId, ClipSummary, ContentHash, DeviceId, Hlc, Kind, compare_lww, normalize_clip_board,
    normalize_clip_title,
};
use rusqlite::{Connection, OptionalExtension, Row, params};
use serde::{Deserialize, Serialize};

use crate::blobs;
use crate::error::StoreError;
use crate::{decode_meta_text, parse_clip_id, parse_hash, row_to_summary};

/// 单台设备的同步方向模式（见 sync-design.md §2.2）。
#[derive(Debug, Copy, Clone, Eq, PartialEq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum SyncMode {
    #[default]
    Both,
    Send,
    Recv,
    Off,
}

impl SyncMode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Both => "both",
            Self::Send => "send",
            Self::Recv => "recv",
            Self::Off => "off",
        }
    }

    pub const fn allows_send(self) -> bool {
        matches!(self, Self::Both | Self::Send)
    }

    pub const fn allows_recv(self) -> bool {
        matches!(self, Self::Both | Self::Recv)
    }
}

impl FromStr for SyncMode {
    type Err = StoreError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "both" => Ok(Self::Both),
            "send" => Ok(Self::Send),
            "recv" => Ok(Self::Recv),
            "off" => Ok(Self::Off),
            other => Err(StoreError::Corrupted(format!("unknown sync_mode: {other}"))),
        }
    }
}

/// 单台设备最多持久化的直连地址条数（自动探测与用户手填各自上限）。
const MAX_DEVICE_ADDRS: usize = 8;

/// 持久化在 `devices` 表中的设备记录。
#[derive(Debug, Clone, Eq, PartialEq, Serialize, Deserialize)]
pub struct DeviceRecord {
    pub device_id: DeviceId,
    pub name: String,
    pub platform: String,
    pub trusted: bool,
    pub sync_mode: SyncMode,
    pub added_by: Option<DeviceId>,
    /// Latest membership change (including removal), stored under the original column name.
    pub added_hlc: Option<Hlc>,
    pub last_seen_ms: Option<u64>,
    #[serde(default)]
    pub last_direct_addrs: Vec<String>,
    #[serde(default)]
    pub last_relay_url: Option<String>,
    #[serde(default)]
    pub manual_direct_addrs: Vec<String>,
}

/// `oplog` 表中的单条持久化操作日志。
#[derive(Debug, Clone, Eq, PartialEq)]
pub struct StoredOp {
    pub origin: DeviceId,
    pub seq: u64,
    pub hlc: Hlc,
    pub payload: Vec<u8>,
}

/// 远端同步到达的单个格式清单项（小内容内联，大内容仅带哈希等待按需拉取）。
#[derive(Debug, Clone, Eq, PartialEq)]
pub enum RemoteFormat {
    Inline {
        mime: String,
        bytes: Vec<u8>,
    },
    BlobRef {
        mime: String,
        hash: ContentHash,
        size: u64,
    },
}

/// 远端 Op 对本地数据库施加的领域变更，由 `Store::apply_remote_op` 在同一事务中连同 `oplog` 原子落库。
#[derive(Debug, Clone)]
pub enum RemoteOpMutation {
    ClipAdded {
        id: ClipId,
        content_hash: ContentHash,
        origin_device: DeviceId,
        created_hlc: Hlc,
        kind: Kind,
        preview_text: String,
        source_app: Option<String>,
        total_size: u64,
        formats: Vec<RemoteFormat>,
    },
    MetaSet {
        clip_id: ClipId,
        field: String,
        value: Vec<u8>,
        hlc: Hlc,
        device: DeviceId,
    },
    DeviceAdded {
        device: DeviceRecord,
    },
    DeviceRemoved {
        device_id: DeviceId,
    },
    /// 仅记录 `oplog` 推进版本向量，不直接修改 `devices` 表（用于 catchup 阶段延迟裁决自身吊销）。
    OplogOnly,
}

/// 远端 Op 应用结果。
#[derive(Debug, Clone)]
pub enum AppliedRemoteOp {
    AlreadyApplied,
    ClipInserted {
        summary: ClipSummary,
        missing_blobs: Vec<ContentHash>,
    },
    ClipMerged {
        summary: ClipSummary,
    },
    MetaApplied {
        clip_id: ClipId,
        field: String,
        won: bool,
    },
    DeviceAdded(DeviceId),
    DeviceRemoved(DeviceId),
}

pub(crate) fn append_encoded<T>(
    tx: &rusqlite::Transaction<'_>,
    origin: DeviceId,
    hlc: Hlc,
    encode: impl FnOnce(u64) -> Result<(Vec<u8>, T), StoreError>,
) -> Result<T, StoreError> {
    let max_seq: Option<i64> = tx.query_row(
        "SELECT MAX(seq) FROM oplog WHERE origin_device = ?1",
        params![origin.as_bytes().as_slice()],
        |row| row.get(0),
    )?;
    let next_seq = max_seq
        .unwrap_or(0)
        .checked_add(1)
        .ok_or_else(|| StoreError::Corrupted("oplog sequence exhausted".into()))?;
    let next_seq_u64 = u64::try_from(next_seq)
        .map_err(|_| StoreError::Corrupted("negative oplog sequence".into()))?;
    let (payload, result) = encode(next_seq_u64)?;
    tx.execute(
        "INSERT INTO oplog (origin_device, seq, hlc, op) VALUES (?1, ?2, ?3, ?4)",
        params![
            origin.as_bytes().as_slice(),
            next_seq,
            hlc.to_i64(),
            payload,
        ],
    )?;
    Ok(result)
}

/// 缺失附件按 `(sort_hlc DESC, hash ASC)` 翻页时的键集游标。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MissingBlobCursor {
    pub sort_hlc: Hlc,
    pub hash: ContentHash,
}

impl MissingBlobCursor {
    /// 判断下一条 `(sort_hlc, hash)` 是否严格沿 `(sort_hlc DESC, hash ASC)` 推进。
    pub fn precedes(self, sort_hlc: Hlc, hash: ContentHash) -> bool {
        sort_hlc < self.sort_hlc || (sort_hlc == self.sort_hlc && hash > self.hash)
    }
}

/// 单条待拉取缺失附件的排序元数据。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MissingBlobEntry {
    pub hash: ContentHash,
    pub size: u64,
    pub sort_hlc: Hlc,
}

pub(crate) struct RemoteOpApply {
    pub origin: DeviceId,
    pub seq: u64,
    pub hlc: Hlc,
    pub raw_op: Vec<u8>,
    pub mutation: RemoteOpMutation,
    pub local_sort_cap: Hlc,
}

pub(crate) fn exec_apply_remote_op(
    conn: &mut Connection,
    blobs_dir: &Path,
    apply: RemoteOpApply,
) -> Result<AppliedRemoteOp, StoreError> {
    let RemoteOpApply {
        origin,
        seq,
        hlc,
        raw_op,
        mutation,
        local_sort_cap,
    } = apply;
    let tx = conn.transaction()?;

    // 幂等检查：若 (origin, seq) 已存在直接跳过
    let exists: bool = tx
        .query_row(
            "SELECT 1 FROM oplog WHERE origin_device = ?1 AND seq = ?2",
            params![
                origin.as_bytes().as_slice(),
                i64::try_from(seq).unwrap_or(i64::MAX),
            ],
            |_| Ok(()),
        )
        .optional()?
        .is_some();
    if exists {
        return Ok(AppliedRemoteOp::AlreadyApplied);
    }

    tx.execute(
        "INSERT INTO oplog (origin_device, seq, hlc, op) VALUES (?1, ?2, ?3, ?4)",
        params![
            origin.as_bytes().as_slice(),
            i64::try_from(seq).unwrap_or(i64::MAX),
            hlc.to_i64(),
            raw_op,
        ],
    )?;

    let outcome = match mutation {
        RemoteOpMutation::ClipAdded {
            id,
            content_hash,
            origin_device,
            created_hlc,
            kind,
            preview_text,
            source_app,
            total_size,
            formats,
        } => {
            // 按 content_hash 查重（若同内容活跃记录已存在则合并并推进 sort_hlc）
            let existing: Option<ClipSummary> = tx
                .query_row(
                    "SELECT c.id, c.kind, c.preview_text, c.source_app, c.created_hlc, c.sort_hlc, c.total_size,
                            CASE WHEN pm.value = X'01' THEN 1 ELSE 0 END AS pinned, c.sensitive,
                            tm.value, bm.value
                     FROM classified_clips c
                     LEFT JOIN clip_meta pm ON pm.clip_id = c.id AND pm.field = 'pinned'
                     LEFT JOIN clip_meta dm ON dm.clip_id = c.id AND dm.field = 'deleted'
                     LEFT JOIN clip_meta tm ON tm.clip_id = c.id AND tm.field = 'title'
                     LEFT JOIN clip_meta bm ON bm.clip_id = c.id AND bm.field = 'board'
                     WHERE c.content_hash = ?1 AND (dm.value IS NULL OR dm.value != X'01')
                     ORDER BY c.sort_hlc DESC
                     LIMIT 1",
                    params![content_hash.as_bytes().as_slice()],
                    row_to_summary,
                )
                .optional()?;

            if let Some(mut summary) = existing {
                let incoming_sort = created_hlc.min(local_sort_cap);
                let new_sort = summary.sort_hlc.max(incoming_sort);
                if new_sort > summary.sort_hlc {
                    tx.execute(
                        "UPDATE clips SET sort_hlc = ?1 WHERE id = ?2",
                        params![new_sort.to_i64(), summary.id.as_bytes().as_slice()],
                    )?;
                    summary.sort_hlc = new_sort;
                }
                AppliedRemoteOp::ClipMerged { summary }
            } else {
                // 若此前已先到达过同一 clip_id 的 touched 元数据，sort_hlc 取较小上限后再取较大值
                let existing_touched: Option<i64> = tx
                    .query_row(
                        "SELECT hlc FROM clip_meta WHERE clip_id = ?1 AND field = 'touched'",
                        params![id.as_bytes().as_slice()],
                        |row| row.get(0),
                    )
                    .optional()?;
                let capped_created = created_hlc.min(local_sort_cap);
                let sort_hlc = existing_touched
                    .and_then(|raw| Hlc::from_i64(raw).ok())
                    .map_or(capped_created, |t| {
                        t.min(local_sort_cap).max(capped_created)
                    });

                tx.execute(
                    "INSERT OR IGNORE INTO clips (
                        id, content_hash, origin_device, created_hlc, kind,
                        preview_text, source_app, total_size, sort_hlc
                     ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                    params![
                        id.as_bytes().as_slice(),
                        content_hash.as_bytes().as_slice(),
                        origin_device.as_bytes().as_slice(),
                        created_hlc.to_i64(),
                        kind.as_str(),
                        preview_text,
                        source_app,
                        i64::try_from(total_size).unwrap_or(i64::MAX),
                        sort_hlc.to_i64(),
                    ],
                )?;

                let mut missing_blobs = Vec::new();
                for fmt in formats {
                    match fmt {
                        RemoteFormat::Inline { mime, bytes } => {
                            let size = i64::try_from(bytes.len()).unwrap_or(i64::MAX);
                            tx.execute(
                                "INSERT OR REPLACE INTO clip_formats (clip_id, mime, inline, blob_hash, size)
                                 VALUES (?1, ?2, ?3, NULL, ?4)",
                                params![id.as_bytes().as_slice(), mime, bytes, size],
                            )?;
                        }
                        RemoteFormat::BlobRef { mime, hash, size } => {
                            let present_on_disk = blobs::blob_file_path(blobs_dir, &hash).is_file();
                            let present_int = i64::from(present_on_disk);
                            tx.execute(
                                "INSERT INTO blobs (hash, size, present, refcount)
                                 VALUES (?1, ?2, ?3, 1)
                                 ON CONFLICT(hash) DO UPDATE SET
                                   present = MAX(present, excluded.present),
                                   refcount = refcount + 1",
                                params![
                                    hash.as_bytes().as_slice(),
                                    i64::try_from(size).unwrap_or(i64::MAX),
                                    present_int,
                                ],
                            )?;
                            tx.execute(
                                "INSERT OR REPLACE INTO clip_formats (clip_id, mime, inline, blob_hash, size)
                                 VALUES (?1, ?2, NULL, ?3, ?4)",
                                params![
                                    id.as_bytes().as_slice(),
                                    mime,
                                    hash.as_bytes().as_slice(),
                                    i64::try_from(size).unwrap_or(i64::MAX),
                                ],
                            )?;
                            if !present_on_disk {
                                missing_blobs.push(hash);
                            }
                        }
                    }
                }

                let pinned = tx
                    .query_row(
                        "SELECT value FROM clip_meta WHERE clip_id = ?1 AND field = 'pinned'",
                        params![id.as_bytes().as_slice()],
                        |row| row.get::<_, Vec<u8>>(0),
                    )
                    .optional()?
                    .is_some_and(|v| v.as_slice() == [1u8]);
                let title_raw = tx
                    .query_row(
                        "SELECT value FROM clip_meta WHERE clip_id = ?1 AND field = 'title'",
                        params![id.as_bytes().as_slice()],
                        |row| row.get::<_, Vec<u8>>(0),
                    )
                    .optional()?;
                let board_raw = tx
                    .query_row(
                        "SELECT value FROM clip_meta WHERE clip_id = ?1 AND field = 'board'",
                        params![id.as_bytes().as_slice()],
                        |row| row.get::<_, Vec<u8>>(0),
                    )
                    .optional()?;

                AppliedRemoteOp::ClipInserted {
                    summary: ClipSummary {
                        id,
                        kind,
                        preview_text,
                        source_app,
                        created_hlc,
                        sort_hlc,
                        total_size,
                        pinned,
                        title: decode_meta_text(title_raw, normalize_clip_title),
                        board: decode_meta_text(board_raw, normalize_clip_board),
                        sensitive: false,
                    },
                    missing_blobs,
                }
            }
        }
        RemoteOpMutation::MetaSet {
            clip_id,
            field,
            value,
            hlc: meta_hlc,
            device,
        } => {
            // 不要求 clips 行已存在：多设备并发同步时 MetaSet 可能先于 ClipAdded 到达，
            // 先写入 LWW 寄存器才能保证任意消息到达顺序下最终收敛一致。
            let won = apply_meta(
                &tx,
                clip_id,
                &field,
                &value,
                meta_hlc,
                device,
                local_sort_cap,
            )?;
            AppliedRemoteOp::MetaApplied {
                clip_id,
                field,
                won,
            }
        }
        RemoteOpMutation::DeviceAdded { mut device } => {
            device.added_hlc = Some(hlc);
            upsert_device_in_tx(&tx, &device, DeviceWrite::Remote)?;
            AppliedRemoteOp::DeviceAdded(device.device_id)
        }
        RemoteOpMutation::DeviceRemoved { device_id } => {
            if remove_membership(&tx, device_id, hlc)? {
                AppliedRemoteOp::DeviceRemoved(device_id)
            } else {
                AppliedRemoteOp::AlreadyApplied
            }
        }
        RemoteOpMutation::OplogOnly => AppliedRemoteOp::AlreadyApplied,
    };

    tx.commit()?;
    Ok(outcome)
}

pub(crate) fn apply_meta(
    tx: &rusqlite::Transaction<'_>,
    clip_id: ClipId,
    field: &str,
    value: &[u8],
    meta_hlc: Hlc,
    device: DeviceId,
    local_sort_cap: Hlc,
) -> Result<bool, StoreError> {
    let current: Option<(i64, Vec<u8>)> = tx
        .query_row(
            "SELECT hlc, device FROM clip_meta WHERE clip_id = ?1 AND field = ?2",
            params![clip_id.as_bytes().as_slice(), field],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;

    let won = match current {
        None => true,
        Some((cur_hlc_raw, cur_dev_raw)) => {
            let cur_hlc = Hlc::from_i64(cur_hlc_raw)
                .map_err(|e| StoreError::Corrupted(format!("invalid meta hlc: {e}")))?;
            let cur_dev = parse_device_id(&cur_dev_raw)?;
            compare_lww(meta_hlc, device, cur_hlc, cur_dev) == Ordering::Greater
        }
    };

    if won {
        tx.execute(
            "INSERT INTO clip_meta (clip_id, field, value, hlc, device)
                     VALUES (?1, ?2, ?3, ?4, ?5)
                     ON CONFLICT(clip_id, field) DO UPDATE SET
                       value = excluded.value,
                       hlc = excluded.hlc,
                       device = excluded.device",
            params![
                clip_id.as_bytes().as_slice(),
                field,
                value,
                meta_hlc.to_i64(),
                device.as_bytes().as_slice(),
            ],
        )?;

        if field == "touched" {
            let effective_touch = meta_hlc.min(local_sort_cap);
            tx.execute(
                "UPDATE clips SET sort_hlc = MAX(sort_hlc, ?1) WHERE id = ?2",
                params![effective_touch.to_i64(), clip_id.as_bytes().as_slice()],
            )?;
        }
    }

    Ok(won)
}

pub(crate) fn exec_put_blob(
    conn: &mut Connection,
    blobs_dir: &Path,
    hash: ContentHash,
    bytes: &[u8],
) -> Result<(), StoreError> {
    let actual = ContentHash::compute(bytes);
    if actual != hash {
        return Err(StoreError::Corrupted(format!(
            "blob hash mismatch: expected {hash}, got {actual}"
        )));
    }
    blobs::write_blob_atomic(blobs_dir, &hash, bytes)?;
    conn.execute(
        "INSERT INTO blobs (hash, size, present, refcount)
         VALUES (?1, ?2, 1, 0)
         ON CONFLICT(hash) DO UPDATE SET
           present = 1,
           size = excluded.size",
        params![
            hash.as_bytes().as_slice(),
            i64::try_from(bytes.len()).unwrap_or(i64::MAX),
        ],
    )?;
    Ok(())
}

pub(crate) fn exec_upsert_device(
    conn: &mut Connection,
    device: &DeviceRecord,
) -> Result<(), StoreError> {
    let tx = conn.transaction()?;
    upsert_device_in_tx(&tx, device, DeviceWrite::Local)?;
    tx.commit()?;
    Ok(())
}

enum DeviceWrite {
    Local,
    Remote,
}

fn upsert_device_in_tx(
    conn: &Connection,
    device: &DeviceRecord,
    source: DeviceWrite,
) -> Result<(), StoreError> {
    // 仅本地首次插入可带地址。已有行的空值也可能是本机主动清除的结果。
    // 远端成员变更不能覆盖本机选择的同步方向。
    let (last_direct_json, last_relay, manual_direct_json, mode_on_conflict) = match source {
        DeviceWrite::Local => (
            encode_addr_list(&device.last_direct_addrs)?,
            normalize_relay_url(device.last_relay_url.as_deref()),
            encode_addr_list(&device.manual_direct_addrs)?,
            Some(device.sync_mode.as_str()),
        ),
        DeviceWrite::Remote => ("[]".to_owned(), None, "[]".to_owned(), None),
    };

    conn.execute(
        "INSERT INTO devices (
            device_id, name, platform, trusted, sync_mode, added_by, added_hlc, last_seen,
            last_direct_addrs, last_relay_url, manual_direct_addrs
         )
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)
         ON CONFLICT(device_id) DO UPDATE SET
           name = excluded.name,
           platform = excluded.platform,
           trusted = excluded.trusted,
           sync_mode = CASE
             WHEN devices.added_hlc = excluded.added_hlc THEN devices.sync_mode
             WHEN devices.trusted = 0 THEN excluded.sync_mode
             ELSE COALESCE(?12, devices.sync_mode) END,
           added_by = COALESCE(excluded.added_by, devices.added_by),
           added_hlc = COALESCE(excluded.added_hlc, devices.added_hlc),
           last_seen = COALESCE(excluded.last_seen, devices.last_seen)
         WHERE devices.added_hlc IS NULL OR excluded.added_hlc > devices.added_hlc
            OR (excluded.added_hlc = devices.added_hlc AND devices.trusted = excluded.trusted)",
        params![
            device.device_id.as_bytes().as_slice(),
            device.name,
            device.platform,
            i64::from(device.trusted),
            device.sync_mode.as_str(),
            device.added_by.as_ref().map(|d| d.as_bytes().as_slice()),
            device.added_hlc.map(Hlc::to_i64),
            device
                .last_seen_ms
                .map(|ms| i64::try_from(ms).unwrap_or(i64::MAX)),
            last_direct_json,
            last_relay,
            manual_direct_json,
            mode_on_conflict,
        ],
    )?;
    Ok(())
}

pub(crate) fn exec_update_device_known_addrs(
    conn: &Connection,
    device_id: DeviceId,
    direct_addrs: &[String],
    relay_url: Option<&str>,
) -> Result<(), StoreError> {
    let direct_json = encode_addr_list(direct_addrs)?;
    let affected = match relay_url {
        Some(raw) => {
            let normalized = normalize_relay_url(Some(raw));
            conn.execute(
                "UPDATE devices SET last_direct_addrs = ?1, last_relay_url = ?2 WHERE device_id = ?3",
                params![direct_json, normalized, device_id.as_bytes().as_slice()],
            )?
        }
        None => conn.execute(
            "UPDATE devices SET last_direct_addrs = ?1 WHERE device_id = ?2",
            params![direct_json, device_id.as_bytes().as_slice()],
        )?,
    };
    if affected == 0 {
        return Err(StoreError::NotFound);
    }
    Ok(())
}

pub(crate) fn exec_set_device_manual_addrs(
    conn: &Connection,
    device_id: DeviceId,
    manual_addrs: &[String],
) -> Result<(), StoreError> {
    let manual_json = encode_addr_list(manual_addrs)?;
    let affected = conn.execute(
        "UPDATE devices SET manual_direct_addrs = ?1 WHERE device_id = ?2",
        params![manual_json, device_id.as_bytes().as_slice()],
    )?;
    if affected == 0 {
        return Err(StoreError::NotFound);
    }
    Ok(())
}

pub(crate) fn exec_set_device_sync_mode(
    conn: &Connection,
    id: DeviceId,
    mode: SyncMode,
) -> Result<(), StoreError> {
    let affected = conn.execute(
        "UPDATE devices SET sync_mode = ?1 WHERE device_id = ?2",
        params![mode.as_str(), id.as_bytes().as_slice()],
    )?;
    if affected == 0 {
        return Err(StoreError::NotFound);
    }
    Ok(())
}

// Keep a tombstone even when a third device forwards removal before addition.
// Equal timestamps resolve in favour of removal, independent of arrival order.
fn remove_membership(conn: &Connection, id: DeviceId, hlc: Hlc) -> Result<bool, StoreError> {
    Ok(conn.execute(
        "INSERT INTO devices (device_id, name, platform, trusted, sync_mode, added_hlc)
         VALUES (?1, '', '', 0, 'off', ?2)
         ON CONFLICT(device_id) DO UPDATE SET trusted = 0, sync_mode = 'off', added_hlc = ?2
         WHERE devices.added_hlc IS NULL OR devices.added_hlc <= ?2",
        params![id.as_bytes().as_slice(), hlc.to_i64()],
    )? > 0)
}

pub(crate) fn exec_remove_device(
    conn: &Connection,
    id: DeviceId,
    hlc: Option<Hlc>,
) -> Result<bool, StoreError> {
    if let Some(hlc) = hlc {
        return remove_membership(conn, id, hlc);
    }
    Ok(conn.execute(
        "UPDATE devices SET trusted = 0, sync_mode = 'off' WHERE device_id = ?1",
        params![id.as_bytes().as_slice()],
    )? > 0)
}

pub(crate) fn exec_touch_device_seen(
    conn: &Connection,
    id: DeviceId,
    now_ms: u64,
) -> Result<(), StoreError> {
    conn.execute(
        "UPDATE devices SET last_seen = ?1 WHERE device_id = ?2",
        params![
            i64::try_from(now_ms).unwrap_or(i64::MAX),
            id.as_bytes().as_slice(),
        ],
    )?;
    Ok(())
}

pub(crate) fn query_version_vector(
    conn: &Connection,
) -> Result<BTreeMap<DeviceId, u64>, StoreError> {
    let mut stmt =
        conn.prepare("SELECT origin_device, MAX(seq) FROM oplog GROUP BY origin_device")?;
    let rows = stmt.query_map([], |row| {
        Ok((row.get::<_, Vec<u8>>(0)?, row.get::<_, i64>(1)?))
    })?;
    let mut vv = BTreeMap::new();
    for entry in rows {
        let (dev_raw, seq_raw) = entry?;
        let dev = parse_device_id(&dev_raw)?;
        let seq = u64::try_from(seq_raw).unwrap_or(0);
        if seq > 0 {
            vv.insert(dev, seq);
        }
    }
    Ok(vv)
}

pub(crate) fn query_ops_since(
    conn: &Connection,
    vv: &BTreeMap<DeviceId, u64>,
    local_id: Option<DeviceId>,
    max_count: usize,
    max_bytes: usize,
) -> Result<Vec<StoredOp>, StoreError> {
    if max_count == 0 {
        return Ok(Vec::new());
    }
    // 先仅扫描 oplog 主键覆盖索引拿到来源设备集合，排除已被明确撤销（trusted = 0）的旧设备；
    // 本机 local_id 或无 devices 记录的孤立测试来源保留。
    let mut origin_stmt = conn.prepare(
        "SELECT o.origin_device
         FROM (SELECT DISTINCT origin_device FROM oplog) o
         LEFT JOIN devices d ON d.device_id = o.origin_device
         WHERE (?1 IS NOT NULL AND o.origin_device = ?1) OR COALESCE(d.trusted, 1) = 1
         ORDER BY o.origin_device ASC",
    )?;
    let local_param = local_id.as_ref().map(|id| id.as_bytes().as_slice());
    let origin_rows =
        origin_stmt.query_map(params![local_param], |row| row.get::<_, Vec<u8>>(0))?;
    let mut origins = Vec::new();
    for entry in origin_rows {
        origins.push(parse_device_id(&entry?)?);
    }

    // 对每个受信任来源直接走 (origin_device, seq) 主键索引定位 seq > peer_seq，避免全表扫描。
    let mut op_stmt = conn.prepare(
        "SELECT seq, hlc, op
         FROM oplog
         WHERE origin_device = ?1 AND seq > ?2
         ORDER BY seq ASC",
    )?;

    let mut out = Vec::new();
    let mut total_bytes = 0usize;
    for origin in origins {
        let peer_seq = vv.get(&origin).copied().unwrap_or(0);
        let peer_seq_i64 = i64::try_from(peer_seq).unwrap_or(i64::MAX);
        let rows =
            op_stmt.query_map(params![origin.as_bytes().as_slice(), peer_seq_i64], |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, Vec<u8>>(2)?,
                ))
            })?;
        for entry in rows {
            let (seq_raw, hlc_raw, payload) = entry?;
            let seq = u64::try_from(seq_raw).unwrap_or(0);
            let hlc = Hlc::from_i64(hlc_raw)
                .map_err(|e| StoreError::Corrupted(format!("invalid oplog hlc: {e}")))?;
            let next_bytes = total_bytes.saturating_add(payload.len());
            if !out.is_empty() && (out.len() >= max_count || next_bytes > max_bytes) {
                return Ok(out);
            }
            total_bytes = next_bytes;
            out.push(StoredOp {
                origin,
                seq,
                hlc,
                payload,
            });
            if out.len() >= max_count {
                return Ok(out);
            }
        }
    }
    Ok(out)
}

/// 仅查询单个来源设备在 `after_seq` 之后的操作日志，走 `(origin_device, seq)` 主键索引。
pub(crate) fn query_ops_since_origin(
    conn: &Connection,
    origin: DeviceId,
    after_seq: u64,
    max_count: usize,
    max_bytes: usize,
) -> Result<Vec<StoredOp>, StoreError> {
    if max_count == 0 {
        return Ok(Vec::new());
    }
    let mut stmt = conn.prepare(
        "SELECT seq, hlc, op
         FROM oplog
         WHERE origin_device = ?1 AND seq > ?2
         ORDER BY seq ASC",
    )?;
    let after_i64 = i64::try_from(after_seq).unwrap_or(i64::MAX);
    let rows = stmt.query_map(params![origin.as_bytes().as_slice(), after_i64], |row| {
        Ok((
            row.get::<_, i64>(0)?,
            row.get::<_, i64>(1)?,
            row.get::<_, Vec<u8>>(2)?,
        ))
    })?;

    let mut out = Vec::new();
    let mut total_bytes = 0usize;
    for entry in rows {
        let (seq_raw, hlc_raw, payload) = entry?;
        let seq = u64::try_from(seq_raw).unwrap_or(0);
        let hlc = Hlc::from_i64(hlc_raw)
            .map_err(|e| StoreError::Corrupted(format!("invalid oplog hlc: {e}")))?;
        let next_bytes = total_bytes.saturating_add(payload.len());
        if !out.is_empty() && (out.len() >= max_count || next_bytes > max_bytes) {
            return Ok(out);
        }
        total_bytes = next_bytes;
        out.push(StoredOp {
            origin,
            seq,
            hlc,
            payload,
        });
        if out.len() >= max_count {
            return Ok(out);
        }
    }
    Ok(out)
}

/// 统计单个来源设备在 `after_seq` 之后尚未投放的操作日志条数，走 `(origin_device, seq)` 主键索引。
pub(crate) fn query_count_ops_since_origin(
    conn: &Connection,
    origin: DeviceId,
    after_seq: u64,
) -> Result<u64, StoreError> {
    let after_i64 = i64::try_from(after_seq).unwrap_or(i64::MAX);
    let count: i64 = conn.query_row(
        "SELECT COUNT(*) FROM oplog WHERE origin_device = ?1 AND seq > ?2",
        params![origin.as_bytes().as_slice(), after_i64],
        |row| row.get(0),
    )?;
    Ok(u64::try_from(count).unwrap_or(0))
}

pub(crate) fn query_list_devices(conn: &Connection) -> Result<Vec<DeviceRecord>, StoreError> {
    let mut stmt = conn.prepare(
        "SELECT device_id, name, platform, trusted, sync_mode, added_by, added_hlc, last_seen,
                last_direct_addrs, last_relay_url, manual_direct_addrs
         FROM devices
         ORDER BY trusted DESC, last_seen DESC",
    )?;
    let rows = stmt.query_map([], row_to_device)?;
    let mut out = Vec::new();
    for item in rows {
        out.push(item?);
    }
    Ok(out)
}

pub(crate) fn query_get_device(
    conn: &Connection,
    id: DeviceId,
) -> Result<Option<DeviceRecord>, StoreError> {
    conn.query_row(
        "SELECT device_id, name, platform, trusted, sync_mode, added_by, added_hlc, last_seen,
                last_direct_addrs, last_relay_url, manual_direct_addrs
         FROM devices WHERE device_id = ?1",
        params![id.as_bytes().as_slice()],
        row_to_device,
    )
    .optional()
    .map_err(StoreError::Sqlite)
}

pub(crate) fn query_missing_blobs(
    conn: &Connection,
    after: Option<MissingBlobCursor>,
    limit: usize,
) -> Result<Vec<MissingBlobEntry>, StoreError> {
    let mut stmt = conn.prepare(
        "SELECT b.hash, b.size, MAX(c.sort_hlc) AS latest_sort_hlc
         FROM blobs b
         JOIN clip_formats f ON f.blob_hash = b.hash
         JOIN clips c ON c.id = f.clip_id
         LEFT JOIN clip_meta dm ON dm.clip_id = c.id AND dm.field = 'deleted'
         LEFT JOIN devices d ON d.device_id = c.origin_device
         WHERE b.present = 0
           AND b.refcount > 0
           AND (dm.value IS NULL OR dm.value != X'01')
           AND COALESCE(d.trusted, 1) = 1
         GROUP BY b.hash, b.size
         HAVING (?1 IS NULL)
             OR (MAX(c.sort_hlc) < ?1)
             OR (MAX(c.sort_hlc) = ?1 AND b.hash > ?2)
         ORDER BY latest_sort_hlc DESC, b.hash ASC
         LIMIT ?3",
    )?;
    let cursor_hlc = after.map(|cursor| cursor.sort_hlc.to_i64());
    let cursor_hash = after
        .as_ref()
        .map_or(&[][..], |cursor| cursor.hash.as_bytes().as_slice());
    let limit = i64::try_from(limit.max(1)).unwrap_or(64);
    let rows = stmt.query_map(params![cursor_hlc, cursor_hash, limit], |row| {
        Ok((
            row.get::<_, Vec<u8>>(0)?,
            row.get::<_, i64>(1)?,
            row.get::<_, i64>(2)?,
        ))
    })?;
    let mut out = Vec::new();
    for item in rows {
        let (raw, size, sort_raw) = item?;
        let hash = parse_hash(&raw)?;
        let sort_hlc = Hlc::from_i64(sort_raw)
            .map_err(|e| StoreError::Corrupted(format!("invalid clip sort_hlc: {e}")))?;
        out.push(MissingBlobEntry {
            hash,
            size: u64::try_from(size).unwrap_or(0),
            sort_hlc,
        });
    }
    Ok(out)
}

pub(crate) fn query_clip_ids_by_blob_hash(
    conn: &Connection,
    hash: ContentHash,
) -> Result<Vec<ClipId>, StoreError> {
    let mut stmt = conn.prepare(
        "SELECT DISTINCT f.clip_id
         FROM clip_formats f
         LEFT JOIN clip_meta dm ON dm.clip_id = f.clip_id AND dm.field = 'deleted'
         WHERE f.blob_hash = ?1 AND (dm.value IS NULL OR dm.value != X'01')",
    )?;
    let rows = stmt.query_map(params![hash.as_bytes().as_slice()], |row| {
        row.get::<_, Vec<u8>>(0)
    })?;
    let mut out = Vec::new();
    for item in rows {
        out.push(parse_clip_id(&item?)?);
    }
    Ok(out)
}

pub(crate) fn query_missing_blobs_for_clip(
    conn: &Connection,
    blobs_dir: &Path,
    id: ClipId,
) -> Result<Vec<ContentHash>, StoreError> {
    let mut stmt = conn.prepare(
        "SELECT DISTINCT f.blob_hash, COALESCE(b.present, 0)
         FROM clip_formats f
         LEFT JOIN blobs b ON b.hash = f.blob_hash
         WHERE f.clip_id = ?1 AND f.blob_hash IS NOT NULL",
    )?;
    let rows = stmt.query_map(params![id.as_bytes().as_slice()], |row| {
        Ok((row.get::<_, Vec<u8>>(0)?, row.get::<_, i64>(1)?))
    })?;
    let mut out = Vec::new();
    for item in rows {
        let (raw, present) = item?;
        let hash = parse_hash(&raw)?;
        if present == 0 || !blobs::blob_file_path(blobs_dir, &hash).is_file() {
            out.push(hash);
        }
    }
    Ok(out)
}

fn row_to_device(row: &Row<'_>) -> rusqlite::Result<DeviceRecord> {
    let id_raw: Vec<u8> = row.get(0)?;
    let name: Option<String> = row.get(1)?;
    let platform: Option<String> = row.get(2)?;
    let trusted: i64 = row.get(3)?;
    let sync_mode_str: Option<String> = row.get(4)?;
    let added_by_raw: Option<Vec<u8>> = row.get(5)?;
    let added_hlc_raw: Option<i64> = row.get(6)?;
    let last_seen_raw: Option<i64> = row.get(7)?;
    let last_direct_raw: Option<String> = row.get(8)?;
    let last_relay_raw: Option<String> = row.get(9)?;
    let manual_direct_raw: Option<String> = row.get(10)?;

    let device_id = parse_device_id(&id_raw).map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(0, rusqlite::types::Type::Blob, Box::new(e))
    })?;
    let sync_mode =
        SyncMode::from_str(sync_mode_str.as_deref().unwrap_or("both")).map_err(|e| {
            rusqlite::Error::FromSqlConversionFailure(4, rusqlite::types::Type::Text, Box::new(e))
        })?;
    let added_by = match added_by_raw {
        Some(raw) => Some(parse_device_id(&raw).map_err(|e| {
            rusqlite::Error::FromSqlConversionFailure(5, rusqlite::types::Type::Blob, Box::new(e))
        })?),
        None => None,
    };
    let added_hlc = match added_hlc_raw {
        Some(raw) => Some(Hlc::from_i64(raw).map_err(|e| {
            rusqlite::Error::FromSqlConversionFailure(
                6,
                rusqlite::types::Type::Integer,
                Box::new(e),
            )
        })?),
        None => None,
    };

    Ok(DeviceRecord {
        device_id,
        name: name.unwrap_or_default(),
        platform: platform.unwrap_or_default(),
        trusted: trusted != 0,
        sync_mode,
        added_by,
        added_hlc,
        last_seen_ms: last_seen_raw.and_then(|v| u64::try_from(v).ok()),
        last_direct_addrs: parse_addr_list(last_direct_raw.as_deref(), "last_direct_addrs"),
        last_relay_url: normalize_relay_url(last_relay_raw.as_deref()),
        manual_direct_addrs: parse_addr_list(manual_direct_raw.as_deref(), "manual_direct_addrs"),
    })
}

fn normalize_addr_list(addrs: &[String]) -> Vec<String> {
    let mut out = Vec::with_capacity(addrs.len().min(MAX_DEVICE_ADDRS));
    for raw in addrs {
        let trimmed = raw.trim();
        if trimmed.is_empty() || out.iter().any(|existing: &String| existing == trimmed) {
            continue;
        }
        out.push(trimmed.to_owned());
        if out.len() >= MAX_DEVICE_ADDRS {
            break;
        }
    }
    out
}

fn encode_addr_list(addrs: &[String]) -> Result<String, StoreError> {
    let normalized = normalize_addr_list(addrs);
    serde_json::to_string(&normalized)
        .map_err(|e| StoreError::Corrupted(format!("failed to encode device address list: {e}")))
}

fn parse_addr_list(raw: Option<&str>, column: &'static str) -> Vec<String> {
    let Some(text) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Vec::new();
    };
    match serde_json::from_str::<Vec<String>>(text) {
        Ok(list) => normalize_addr_list(&list),
        Err(err) => {
            tracing::warn!(
                column,
                error = %err,
                "failed to parse persisted device endpoint list; falling back to empty"
            );
            Vec::new()
        }
    }
}

fn normalize_relay_url(raw: Option<&str>) -> Option<String> {
    raw.map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

fn parse_device_id(raw: &[u8]) -> Result<DeviceId, StoreError> {
    let arr = <[u8; 32]>::try_from(raw)
        .map_err(|_| StoreError::Corrupted("invalid DeviceId byte length".to_owned()))?;
    Ok(DeviceId::from_bytes(arr))
}
