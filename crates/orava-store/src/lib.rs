//! Orava 存储与搜索层：SQLite（WAL 单写线程 + 4 连接读池）、内容寻址 Blob 目录、迁移与本地搜索。
//!
//! 依赖规则：
//! - 仅依赖 workspace 内的 `orava-core`。
//! - 直接对外提供具体的 [`Store`] 类型，不定义多余的存储/搜索端口 trait。
//! - 不包含平台条件编译或 `unsafe` 代码。

mod backup;
mod blobs;
mod error;
mod migrate;
mod preview_image;

pub use preview_image::ImagePreviewAccess;
mod pool;
mod search_candidate;
mod sync;

use std::collections::BTreeMap;
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};

use orava_core::{
    ClipId, ClipSummary, ContentHash, DeviceId, Format, Hlc, Kind, PreparedClip, RetentionPolicy,
    normalize_clip_board, normalize_clip_title,
};
use rusqlite::{Connection, OptionalExtension, Row, params};
use serde::{Deserialize, Serialize};
use tokio::sync::oneshot;

pub use backup::{
    BACKUP_MAX_DATA_BYTES, BACKUP_MAX_FORMAT_BYTES, BACKUP_MAX_ITEMS, BackupCounts, BackupEntry,
    BackupFormat, BackupScope, BackupSnapshot, backup_hash, valid_format,
};
pub use blobs::INLINE_THRESHOLD_BYTES;
pub use error::StoreError;
use pool::{DEFAULT_READ_POOL_SIZE, ReadPool};
pub use sync::{
    AppliedRemoteOp, DeviceRecord, MissingBlobCursor, MissingBlobEntry, RemoteFormat,
    RemoteOpMutation, StoredOp, SyncMode,
};

const MAX_PAGE_LIMIT: usize = 200;

/// 分页游标，与 `(sort_hlc DESC, id DESC)` 索引严格对齐。
#[derive(Debug, Clone, Copy, Eq, PartialEq, Serialize, Deserialize)]
pub struct PageCursor {
    pub sort_hlc: Hlc,
    pub id: ClipId,
}

/// 分页查询参数。
#[derive(Debug, Clone, Default)]
pub struct PageQuery {
    pub cursor: Option<PageCursor>,
    pub limit: usize,
    pub kind: Option<Kind>,
    pub pinned_only: bool,
}

/// 分页返回结果。
#[derive(Debug, Clone)]
pub struct Page<T> {
    pub items: Vec<T>,
    pub next_cursor: Option<PageCursor>,
}

/// 搜索查询参数（字节候选预过滤 + LIKE）。
#[derive(Debug, Clone)]
pub struct SearchQuery {
    pub query: String,
    pub kind: Option<Kind>,
    pub pinned_only: bool,
    pub limit: usize,
}

/// 插入结果：区分全新入库与按哈希去重后刷新排序时间。
#[derive(Debug, Clone)]
pub struct Inserted {
    pub summary: ClipSummary,
    pub deduped: bool,
}

/// 单个格式的存储元信息。
#[derive(Debug, Clone, Eq, PartialEq)]
pub struct FormatMeta {
    pub mime: String,
    pub size: u64,
    pub blob_hash: Option<ContentHash>,
}

/// 剪贴记录完整详情（摘要 + 全部格式字节 + 格式元信息）。
#[derive(Clone)]
pub struct ClipDetail {
    pub summary: ClipSummary,
    pub content_hash: ContentHash,
    pub formats: Vec<Format>,
    pub formats_meta: Vec<FormatMeta>,
}

impl fmt::Debug for ClipDetail {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ClipDetail")
            .field("summary", &self.summary)
            .field("content_hash", &self.content_hash)
            .field("formats", &self.formats)
            .finish()
    }
}

pub type ClipEncoder<T> =
    Box<dyn FnOnce(u64, &PreparedClip, &Inserted) -> Result<(Vec<u8>, T), StoreError> + Send>;
pub type OpEncoder<T> = Box<dyn FnOnce(u64) -> Result<(Vec<u8>, T), StoreError> + Send>;
type LocalWrite = Box<dyn FnOnce(&mut Connection, &Path) + Send>;

#[derive(Clone, Eq, PartialEq)]
pub enum LocalMeta {
    Pinned(bool),
    Deleted,
    Touched,
    Title(Option<String>),
    Board(Option<String>),
}

impl fmt::Debug for LocalMeta {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Pinned(p) => f.debug_tuple("Pinned").field(p).finish(),
            Self::Deleted => f.write_str("Deleted"),
            Self::Touched => f.write_str("Touched"),
            Self::Title(v) => f
                .debug_tuple("Title")
                .field(&v.as_ref().map(|s| s.chars().count()))
                .finish(),
            Self::Board(v) => f
                .debug_tuple("Board")
                .field(&v.as_ref().map(|s| s.chars().count()))
                .finish(),
        }
    }
}

fn encode_local_meta(change: &LocalMeta, hlc: Hlc) -> (&'static str, Vec<u8>) {
    match change {
        LocalMeta::Pinned(p) => ("pinned", vec![u8::from(*p)]),
        LocalMeta::Deleted => ("deleted", vec![1]),
        LocalMeta::Touched => ("touched", hlc.to_i64().to_be_bytes().to_vec()),
        LocalMeta::Title(raw) => (
            "title",
            normalize_clip_title(raw.as_deref())
                .map(String::into_bytes)
                .unwrap_or_default(),
        ),
        LocalMeta::Board(raw) => (
            "board",
            normalize_clip_board(raw.as_deref())
                .map(String::into_bytes)
                .unwrap_or_default(),
        ),
    }
}

enum WriteCmd {
    Local(LocalWrite),
    BackupRestore {
        entries: Vec<BackupEntry>,
        device: DeviceId,
        reply: oneshot::Sender<Result<BackupCounts, StoreError>>,
    },
    SetSensitive {
        id: ClipId,
        sensitive: bool,
        reply: oneshot::Sender<Result<(), StoreError>>,
    },
    Delete {
        id: ClipId,
        reply: oneshot::Sender<Result<(), StoreError>>,
    },
    Evict {
        policy: RetentionPolicy,
        now_ms: u64,
        reply: oneshot::Sender<Result<usize, StoreError>>,
    },
    ClearHistory {
        keep_pinned: bool,
        reply: oneshot::Sender<Result<usize, StoreError>>,
    },
    SetSetting {
        key: String,
        value: String,
        reply: oneshot::Sender<Result<(), StoreError>>,
    },
    SetSettingsPair {
        entries: [(String, String); 2],
        reply: oneshot::Sender<Result<(), StoreError>>,
    },
    ApplyRemoteOp {
        apply: sync::RemoteOpApply,
        reply: oneshot::Sender<Result<AppliedRemoteOp, StoreError>>,
    },
    ApplyTrustedRemoteOp {
        apply: sync::RemoteOpApply,
        reply: oneshot::Sender<Result<Option<AppliedRemoteOp>, StoreError>>,
    },
    PutBlob {
        hash: ContentHash,
        bytes: Vec<u8>,
        reply: oneshot::Sender<Result<(), StoreError>>,
    },
    UpsertDevice {
        device: DeviceRecord,
        reply: oneshot::Sender<Result<(), StoreError>>,
    },
    SetDeviceSyncMode {
        id: DeviceId,
        mode: SyncMode,
        reply: oneshot::Sender<Result<(), StoreError>>,
    },
    RemoveDevice {
        id: DeviceId,
        hlc: Option<Hlc>,
        reply: oneshot::Sender<Result<bool, StoreError>>,
    },
    TouchDeviceSeen {
        id: DeviceId,
        now_ms: u64,
        reply: oneshot::Sender<Result<(), StoreError>>,
    },
    UpdateDeviceKnownAddrs {
        device_id: DeviceId,
        direct_addrs: Vec<String>,
        relay_url: Option<String>,
        reply: oneshot::Sender<Result<(), StoreError>>,
    },
    SetDeviceManualAddrs {
        device_id: DeviceId,
        manual_addrs: Vec<String>,
        reply: oneshot::Sender<Result<(), StoreError>>,
    },
    Flush {
        reply: oneshot::Sender<Result<(), StoreError>>,
    },
}

struct StoreInner {
    db_path: PathBuf,
    blobs_dir: PathBuf,
    read_pool: Arc<ReadPool>,
    writer_tx: Mutex<Option<Sender<WriteCmd>>>,
    writer_thread: Mutex<Option<JoinHandle<()>>>,
}

impl Drop for StoreInner {
    fn drop(&mut self) {
        // 先关闭发送端通知写线程自然退出，再等待落盘结束
        if let Ok(mut tx) = self.writer_tx.lock() {
            tx.take();
        }
        if let Ok(mut handle) = self.writer_thread.lock()
            && let Some(jh) = handle.take()
        {
            let _ = jh.join();
        }
    }
}

/// Orava 本地存储句柄（内部为 `Arc`，可廉价克隆并在多任务间共享）。
#[derive(Clone)]
pub struct Store {
    inner: Arc<StoreInner>,
}

impl Store {
    /// Observe an existing profile without migration, writer, or creation of a database.
    /// SQLite continues to honor the live WAL; do not use immutable mode.
    pub fn open_read_only(dir: &Path) -> Result<Self, StoreError> {
        let db_path = dir.join("orava.db");
        let read_pool = Arc::new(ReadPool::open(&db_path, 1)?);
        Ok(Self {
            inner: Arc::new(StoreInner {
                db_path,
                blobs_dir: dir.join("blobs"),
                read_pool,
                writer_tx: Mutex::new(None),
                writer_thread: Mutex::new(None),
            }),
        })
    }

    /// Read copy formats only when the item is not currently marked sensitive.
    /// Selection and format reads share a database snapshot.
    pub async fn get_for_unmasked_copy(&self, id: ClipId) -> Result<ClipDetail, StoreError> {
        let pool = Arc::clone(&self.inner.read_pool);
        let blobs_dir = self.inner.blobs_dir.clone();
        spawn_read(move || {
            pool.with_conn(|conn| {
                let snapshot = conn.unchecked_transaction()?;
                let summary = query_get(
                    &snapshot,
                    &blobs_dir,
                    id,
                    DetailAccess::Preview {
                        show_sensitive: false,
                    },
                )?
                .summary;
                if summary.sensitive {
                    return Err(StoreError::SensitiveUnavailable);
                }
                let detail = query_get(&snapshot, &blobs_dir, id, DetailAccess::Full)?;
                snapshot.commit()?;
                Ok(detail)
            })
        })
        .await
    }

    /// 打开或初始化数据目录：建目录、启用 WAL、跑迁移、启动唯一写线程与读连接池。
    pub fn open(dir: &Path) -> Result<Self, StoreError> {
        fs::create_dir_all(dir)?;
        let blobs_dir = dir.join("blobs");
        fs::create_dir_all(&blobs_dir)?;
        let db_path = dir.join("orava.db");

        let mut write_conn = Connection::open(&db_path)?;
        write_conn.busy_timeout(std::time::Duration::from_millis(5_000))?;
        write_conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA synchronous = NORMAL;
             PRAGMA foreign_keys = ON;
             PRAGMA temp_store = MEMORY;",
        )?;
        migrate::run_migrations(&mut write_conn)?;

        let read_pool = Arc::new(ReadPool::open(&db_path, DEFAULT_READ_POOL_SIZE)?);
        let (tx, rx) = mpsc::channel::<WriteCmd>();
        let writer_blobs_dir = blobs_dir.clone();

        let writer_thread = thread::Builder::new()
            .name("orava-store-writer".to_owned())
            .spawn(move || run_writer_loop(write_conn, writer_blobs_dir, rx))
            .map_err(StoreError::Io)?;

        Ok(Self {
            inner: Arc::new(StoreInner {
                db_path,
                blobs_dir,
                read_pool,
                writer_tx: Mutex::new(Some(tx)),
                writer_thread: Mutex::new(Some(writer_thread)),
            }),
        })
    }

    /// 向单写线程投递 FIFO 同步屏障并尝试非阻塞 WAL 检查点，用于应用退出前确认在途写入落盘。
    pub async fn flush(&self) -> Result<(), StoreError> {
        self.send_write(|reply| WriteCmd::Flush { reply }).await
    }

    /// 插入一条预处理好的记录；若同哈希记录已存在，则刷新 `touched` 与 `sort_hlc` 使其置顶排前。
    pub async fn insert(&self, clip: PreparedClip) -> Result<Inserted, StoreError> {
        self.insert_local::<()>(clip, None)
            .await
            .map(|(inserted, _)| inserted)
    }

    // 只在单写线程中运行，确保返回值（包括编码时生成的信封）在提交前不可见。
    async fn local_transaction<T: Send + 'static>(
        &self,
        write: impl FnOnce(&rusqlite::Transaction<'_>, &Path) -> Result<T, StoreError> + Send + 'static,
    ) -> Result<T, StoreError> {
        self.send_write(|reply| {
            WriteCmd::Local(Box::new(move |conn, dir| {
                let result = (|| {
                    let tx = conn.transaction()?;
                    let value = write(&tx, dir)?;
                    tx.commit()?;
                    Ok(value)
                })();
                let _ = reply.send(result);
            }))
        })
        .await
    }

    /// 编码器收到事务实际分配的序号与去重结果。恢复记录保持本机私有。
    pub async fn insert_local<T: Send + 'static>(
        &self,
        clip: PreparedClip,
        encode: Option<ClipEncoder<T>>,
    ) -> Result<(Inserted, Option<T>), StoreError> {
        self.local_transaction(move |tx, dir| {
            let (inserted, won) = exec_insert(tx, dir, &clip)?;
            let op = if let Some(encode) = encode
                && won
                && (!inserted.deduped || !backup_local(tx, inserted.summary.id)?)
            {
                Some(sync::append_encoded(
                    tx,
                    clip.origin_device,
                    clip.created_hlc,
                    |seq| encode(seq, &clip, &inserted),
                )?)
            } else {
                None
            };
            Ok((inserted, op))
        })
        .await
    }

    /// 本地元数据（置顶、墓碑、备注名、自定义分组）共享远端 LWW 判定。返回是否胜出及实际追加的日志。
    pub async fn change_local_meta<T: Send + 'static>(
        &self,
        id: ClipId,
        change: LocalMeta,
        hlc: Hlc,
        device: DeviceId,
        encode: Option<OpEncoder<T>>,
    ) -> Result<(bool, Option<T>), StoreError> {
        self.local_transaction(move |tx, _| {
            let private = backup_local(tx, id)?;
            let (field, value) = encode_local_meta(&change, hlc);
            let won = sync::apply_meta(tx, id, field, &value, hlc, device, Hlc::MAX)?;
            let op = if let Some(encode) = encode
                && won
                && !private
            {
                Some(sync::append_encoded(tx, device, hlc, encode)?)
            } else {
                None
            };
            Ok((won, op))
        })
        .await
    }

    /// 游标分页读取剪贴记录摘要（按 `sort_hlc DESC, id DESC` 倒序）。
    pub async fn page(&self, q: PageQuery) -> Result<Page<ClipSummary>, StoreError> {
        self.page_for_preview(q, false).await
    }

    /// Explicit local display policy; does not affect sync, copy, or keyword matches.
    pub async fn page_for_preview(
        &self,
        q: PageQuery,
        show_sensitive: bool,
    ) -> Result<Page<ClipSummary>, StoreError> {
        let pool = Arc::clone(&self.inner.read_pool);
        spawn_read(move || pool.with_conn(|conn| query_page(conn, &q, show_sensitive))).await
    }

    /// 按关键词与可选类型/置顶条件搜索剪贴记录摘要。
    pub async fn search(&self, q: SearchQuery) -> Result<Vec<ClipSummary>, StoreError> {
        self.search_for_preview(q, false).await
    }

    /// Only the empty query (equivalent to paging) uses a sensitive preview policy.
    pub async fn search_for_preview(
        &self,
        q: SearchQuery,
        show_sensitive: bool,
    ) -> Result<Vec<ClipSummary>, StoreError> {
        let pool = Arc::clone(&self.inner.read_pool);
        spawn_read(move || pool.with_conn(|conn| query_search(conn, &q, show_sensitive))).await
    }

    /// 获取单条剪贴记录的完整格式内容（内联或从 Blob 目录读取）。
    pub async fn get(&self, id: ClipId) -> Result<ClipDetail, StoreError> {
        let pool = Arc::clone(&self.inner.read_pool);
        let blobs_dir = self.inner.blobs_dir.clone();
        spawn_read(move || {
            pool.with_conn(|conn| query_get(conn, &blobs_dir, id, DetailAccess::Full))
        })
        .await
    }

    /// Read only the ordinary display projection. A sensitive clip's formats are not loaded.
    pub async fn get_for_preview(&self, id: ClipId) -> Result<ClipDetail, StoreError> {
        self.get_for_preview_with_policy(id, false).await
    }

    /// When allowed, return the stored clipped preview, never marked full formats.
    pub async fn get_for_preview_with_policy(
        &self,
        id: ClipId,
        show_sensitive: bool,
    ) -> Result<ClipDetail, StoreError> {
        let pool = Arc::clone(&self.inner.read_pool);
        let blobs_dir = self.inner.blobs_dir.clone();
        spawn_read(move || {
            pool.with_conn(|conn| {
                let read = conn.unchecked_transaction()?;
                let detail = query_get(
                    &read,
                    &blobs_dir,
                    id,
                    DetailAccess::Preview { show_sensitive },
                )?;
                read.commit()?;
                Ok(detail)
            })
        })
        .await
    }

    /// Explicit, item-scoped reveal: only a currently masked clip's UTF-8 text.
    pub async fn reveal_sensitive(&self, id: ClipId) -> Result<String, StoreError> {
        let pool = Arc::clone(&self.inner.read_pool);
        let blobs_dir = self.inner.blobs_dir.clone();
        spawn_read(move || pool.with_conn(|conn| query_reveal_sensitive(conn, &blobs_dir, id)))
            .await
    }

    /// Change only local display metadata; do not produce a sync operation.
    pub async fn set_sensitive(&self, id: ClipId, sensitive: bool) -> Result<(), StoreError> {
        self.send_write(|reply| WriteCmd::SetSensitive {
            id,
            sensitive,
            reply,
        })
        .await
    }

    /// Browser-only image path lookup. Network blob reads intentionally use a different path.
    pub fn blob_path_for_preview(&self, hash: &ContentHash) -> Option<PathBuf> {
        let visible = self
            .inner
            .read_pool
            .with_conn(|conn| {
                conn.query_row(
                    "SELECT EXISTS(
                    SELECT 1 FROM clip_formats f JOIN clips c ON c.id = f.clip_id
                    WHERE f.blob_hash = ?1 AND lower(f.mime) LIKE 'image/%' AND c.sensitive = 0
                      AND NOT EXISTS (SELECT 1 FROM clip_meta dm WHERE dm.clip_id = c.id
                                      AND dm.field = 'deleted' AND dm.value = X'01')
                 ) AND NOT EXISTS (
                    SELECT 1 FROM clip_formats f JOIN clips c ON c.id = f.clip_id
                    WHERE f.blob_hash = ?1 AND c.sensitive = 1
                 )",
                    params![hash.as_bytes().as_slice()],
                    |row| row.get::<_, bool>(0),
                )
                .map_err(StoreError::from)
            })
            .ok()?;
        if !visible {
            return None;
        }
        self.blob_path(hash)
    }

    /// 永久删除单条记录并回收不再被引用的 Blob 文件。
    pub async fn delete(&self, id: ClipId) -> Result<(), StoreError> {
        self.send_write(|reply| WriteCmd::Delete { id, reply })
            .await
    }

    /// 置顶或取消置顶某条记录。
    pub async fn set_pinned(
        &self,
        id: ClipId,
        pinned: bool,
        hlc: Hlc,
        device: DeviceId,
    ) -> Result<(), StoreError> {
        self.change_local_meta::<()>(id, LocalMeta::Pinned(pinned), hlc, device, None)
            .await
            .map(|_| ())
    }

    /// 刷新某条记录的 `touched` 与 `sort_hlc`，使其在按时间倒序的历史流中浮回第 1 位。
    pub async fn touch_clip(
        &self,
        id: ClipId,
        hlc: Hlc,
        device: DeviceId,
    ) -> Result<bool, StoreError> {
        self.change_local_meta::<()>(id, LocalMeta::Touched, hlc, device, None)
            .await
            .map(|(won, _)| won)
    }

    /// 设置或清空剪贴记录备注名（规范化并截断至 40 字符，`None`/空白清空）。
    pub async fn set_title(
        &self,
        id: ClipId,
        title: Option<&str>,
        hlc: Hlc,
        device: DeviceId,
    ) -> Result<(), StoreError> {
        let normalized = normalize_clip_title(title);
        self.change_local_meta::<()>(id, LocalMeta::Title(normalized), hlc, device, None)
            .await
            .map(|_| ())
    }

    /// 设置或清空剪贴记录所属自定义分组（规范化并截断至 20 字符，`None`/空白清空）。
    pub async fn set_board(
        &self,
        id: ClipId,
        board: Option<&str>,
        hlc: Hlc,
        device: DeviceId,
    ) -> Result<(), StoreError> {
        let normalized = normalize_clip_board(board);
        self.change_local_meta::<()>(id, LocalMeta::Board(normalized), hlc, device, None)
            .await
            .map(|_| ())
    }

    /// 查询指定自定义分组下所有未删除的剪贴记录 ID。
    pub async fn clip_ids_in_board(&self, board: &str) -> Result<Vec<ClipId>, StoreError> {
        let Some(normalized) = normalize_clip_board(Some(board)) else {
            return Ok(Vec::new());
        };
        let pool = Arc::clone(&self.inner.read_pool);
        spawn_read(move || pool.with_conn(|conn| query_clip_ids_in_board(conn, &normalized))).await
    }

    /// 列出所有未删除剪贴记录中非空的自定义分组名称（去重并按字典序排序）。
    pub async fn list_boards(&self) -> Result<Vec<String>, StoreError> {
        let pool = Arc::clone(&self.inner.read_pool);
        spawn_read(move || pool.with_conn(query_list_boards)).await
    }

    /// 本地批量重命名分组（不写 `oplog`；需要同步时请调用 `SyncEngine::rename_board`）。
    pub async fn rename_board(
        &self,
        from: &str,
        to: &str,
        hlc: Hlc,
        device: DeviceId,
    ) -> Result<Vec<ClipId>, StoreError> {
        let Some(from_norm) = normalize_clip_board(Some(from)) else {
            return Ok(Vec::new());
        };
        let Some(to_norm) = normalize_clip_board(Some(to)) else {
            return Ok(Vec::new());
        };
        if from_norm == to_norm {
            return Ok(Vec::new());
        }
        self.local_transaction(move |tx, _| {
            let ids = query_clip_ids_in_board(tx, &from_norm)?;
            let mut updated = Vec::with_capacity(ids.len());
            for id in ids {
                if sync::apply_meta(tx, id, "board", to_norm.as_bytes(), hlc, device, Hlc::MAX)? {
                    updated.push(id);
                }
            }
            Ok(updated)
        })
        .await
    }

    /// 本地批量清空分组（只清空卡片 `board`，绝不删除卡片；需要同步时请调用 `SyncEngine::clear_board`）。
    pub async fn clear_board(
        &self,
        board: &str,
        hlc: Hlc,
        device: DeviceId,
    ) -> Result<Vec<ClipId>, StoreError> {
        let Some(board_norm) = normalize_clip_board(Some(board)) else {
            return Ok(Vec::new());
        };
        self.local_transaction(move |tx, _| {
            let ids = query_clip_ids_in_board(tx, &board_norm)?;
            let mut updated = Vec::with_capacity(ids.len());
            for id in ids {
                if sync::apply_meta(tx, id, "board", b"", hlc, device, Hlc::MAX)? {
                    updated.push(id);
                }
            }
            Ok(updated)
        })
        .await
    }

    /// 按保留策略淘汰超期或超量的非置顶记录，返回淘汰条数。
    pub async fn evict(&self, policy: &RetentionPolicy, now_ms: u64) -> Result<usize, StoreError> {
        if policy.max_items.is_none() && policy.max_age_ms.is_none() {
            return Ok(0);
        }
        let policy = *policy;
        self.send_write(|reply| WriteCmd::Evict {
            policy,
            now_ms,
            reply,
        })
        .await
    }

    /// 清空历史记录（`keep_pinned = true` 时保留置顶记录），返回删除条数。
    pub async fn clear_history(&self, keep_pinned: bool) -> Result<usize, StoreError> {
        self.send_write(|reply| WriteCmd::ClearHistory { keep_pinned, reply })
            .await
    }

    /// 读取数据库中当前最大的 HLC，用于应用重启后初始化本地时钟。
    pub async fn latest_hlc(&self) -> Result<Hlc, StoreError> {
        let pool = Arc::clone(&self.inner.read_pool);
        spawn_read(move || pool.with_conn(|conn| query_latest_hlc(conn, Hlc::MAX))).await
    }

    /// 启动时忽略超前过多的远端版本，仍保留范围内的最大时间。
    pub async fn latest_hlc_within_drift(&self, now_ms: u64) -> Result<Hlc, StoreError> {
        let limit = Hlc::new(
            now_ms.saturating_add(orava_core::DEFAULT_MAX_DRIFT_MS),
            orava_core::MAX_LOGICAL,
        )
        .unwrap_or(Hlc::MAX);
        let pool = Arc::clone(&self.inner.read_pool);
        spawn_read(move || pool.with_conn(|conn| query_latest_hlc(conn, limit))).await
    }

    /// 返回当前未删除记录总数。
    pub async fn count(&self) -> Result<u64, StoreError> {
        let pool = Arc::clone(&self.inner.read_pool);
        spawn_read(move || pool.with_conn(query_count)).await
    }

    /// 估算数据库文件与 Blob 目录占用的总磁盘字节数。
    pub async fn storage_bytes(&self) -> Result<u64, StoreError> {
        let db_path = self.inner.db_path.clone();
        let blobs_dir = self.inner.blobs_dir.clone();
        spawn_read(move || {
            let db_size = fs::metadata(&db_path).map(|m| m.len()).unwrap_or(0);
            let blobs_size = dir_size(&blobs_dir);
            Ok(db_size.saturating_add(blobs_size))
        })
        .await
    }

    /// 读取设置项。
    pub async fn get_setting(&self, key: &str) -> Result<Option<String>, StoreError> {
        let pool = Arc::clone(&self.inner.read_pool);
        let key = key.to_owned();
        spawn_read(move || {
            pool.with_conn(|conn| {
                conn.query_row(
                    "SELECT value FROM settings WHERE key = ?1",
                    params![key],
                    |row| row.get(0),
                )
                .optional()
                .map_err(StoreError::Sqlite)
            })
        })
        .await
    }

    /// 写入或更新设置项。
    pub async fn set_setting(
        &self,
        key: impl Into<String>,
        value: impl Into<String>,
    ) -> Result<(), StoreError> {
        let key = key.into();
        let value = value.into();
        self.send_write(|reply| WriteCmd::SetSetting { key, value, reply })
            .await
    }

    /// 在同一读快照中取两个关联设置，防止读到不同版本的指纹和进度。
    pub async fn get_settings_pair(
        &self,
        key1: &str,
        key2: &str,
    ) -> Result<(Option<String>, Option<String>), StoreError> {
        let pool = Arc::clone(&self.inner.read_pool);
        let keys = [key1.to_owned(), key2.to_owned()];
        spawn_read(move || {
            pool.with_conn(|conn| {
                conn.query_row(
                    "SELECT (SELECT value FROM settings WHERE key = ?1),
                            (SELECT value FROM settings WHERE key = ?2)",
                    keys,
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .map_err(StoreError::Sqlite)
            })
        })
        .await
    }

    /// 原子更新两个关联设置，任一失败均回滚。
    pub async fn set_settings_pair(
        &self,
        key1: &str,
        value1: &str,
        key2: &str,
        value2: &str,
    ) -> Result<(), StoreError> {
        let entries = [
            (key1.to_owned(), value1.to_owned()),
            (key2.to_owned(), value2.to_owned()),
        ];
        self.send_write(|reply| WriteCmd::SetSettingsPair { entries, reply })
            .await
    }

    /// 返回已落盘 Blob 的文件路径，供 `orava://blob/{hash}` 协议流式读取。
    pub fn blob_path(&self, hash: &ContentHash) -> Option<PathBuf> {
        let path = blobs::blob_file_path(&self.inner.blobs_dir, hash);
        path.is_file().then_some(path)
    }

    /// 读取已落盘的 Blob 字节内容（若尚未在磁盘上返回 `Ok(None)`）。
    pub async fn read_blob(&self, hash: ContentHash) -> Result<Option<Vec<u8>>, StoreError> {
        let blobs_dir = self.inner.blobs_dir.clone();
        spawn_read(move || {
            let path = blobs::blob_file_path(&blobs_dir, &hash);
            if !path.is_file() {
                return Ok(None);
            }
            blobs::read_blob(&blobs_dir, &hash).map(Some)
        })
        .await
    }

    /// 校验哈希并原子写入拉取到的远端 Blob，同时将 `blobs.present` 置为 1。
    pub async fn put_blob(&self, hash: ContentHash, bytes: Vec<u8>) -> Result<(), StoreError> {
        self.send_write(|reply| WriteCmd::PutBlob { hash, bytes, reply })
            .await
    }

    /// 查询尚未拉取（`present = 0` 且 `refcount > 0`，排除已删记录与已撤销设备孤儿图）的 Blob 列表，按最新记录优先。
    pub async fn missing_blobs(&self, limit: usize) -> Result<Vec<(ContentHash, u64)>, StoreError> {
        let rows = self.missing_blobs_after(None, limit).await?;
        Ok(rows
            .into_iter()
            .map(|entry| (entry.hash, entry.size))
            .collect())
    }

    /// 按 `(MAX(sort_hlc) DESC, hash ASC)` 翻页，最新截图优先且已完成项消失时不会跳过下一页。
    pub async fn missing_blobs_after(
        &self,
        after: Option<MissingBlobCursor>,
        limit: usize,
    ) -> Result<Vec<MissingBlobEntry>, StoreError> {
        let pool = Arc::clone(&self.inner.read_pool);
        spawn_read(move || pool.with_conn(|conn| sync::query_missing_blobs(conn, after, limit)))
            .await
    }

    /// 按 Blob 哈希查询引用该附件且未删除的剪贴记录 ID，用于在附件落盘后定向通知前端刷新。
    pub async fn clip_ids_by_blob_hash(
        &self,
        hash: ContentHash,
    ) -> Result<Vec<ClipId>, StoreError> {
        let pool = Arc::clone(&self.inner.read_pool);
        spawn_read(move || pool.with_conn(|conn| sync::query_clip_ids_by_blob_hash(conn, hash)))
            .await
    }

    /// 查询单条剪贴记录尚未落盘（`present = 0` 或磁盘文件缺失）的 Blob 哈希列表。
    pub async fn missing_blobs_for_clip(&self, id: ClipId) -> Result<Vec<ContentHash>, StoreError> {
        let pool = Arc::clone(&self.inner.read_pool);
        let blobs_dir = self.inner.blobs_dir.clone();
        spawn_read(move || {
            pool.with_conn(|conn| sync::query_missing_blobs_for_clip(conn, &blobs_dir, id))
        })
        .await
    }

    /// 追加一条本机产生的同步 Op 并分配单调递增的 `seq`。
    pub async fn append_local_op(
        &self,
        origin: DeviceId,
        hlc: Hlc,
        payload: Vec<u8>,
    ) -> Result<u64, StoreError> {
        self.append_encoded_op(origin, hlc, Box::new(move |seq| Ok((payload, seq))))
            .await
    }

    pub async fn append_encoded_op<T: Send + 'static>(
        &self,
        origin: DeviceId,
        hlc: Hlc,
        encode: OpEncoder<T>,
    ) -> Result<T, StoreError> {
        self.local_transaction(move |tx, _| sync::append_encoded(tx, origin, hlc, encode))
            .await
    }

    /// 在单个事务内幂等应用远端 Op（记录 `oplog` 并执行对应的数据变更）。
    /// 不传 `local_sort_cap` 时使用 `Hlc::MAX`（不做本地排序封顶）；同步引擎请使用 [`Self::apply_remote_op_capped`]。
    pub async fn apply_remote_op(
        &self,
        origin: DeviceId,
        seq: u64,
        hlc: Hlc,
        raw_op: Vec<u8>,
        mutation: RemoteOpMutation,
    ) -> Result<AppliedRemoteOp, StoreError> {
        self.apply_remote_op_capped(origin, seq, hlc, raw_op, mutation, Hlc::MAX)
            .await
    }

    /// 在单个事务内幂等应用远端 Op，并将本地派生排序列 `sort_hlc` 封顶在 `local_sort_cap` 内（防止快钟远端插队）。
    pub async fn apply_remote_op_capped(
        &self,
        origin: DeviceId,
        seq: u64,
        hlc: Hlc,
        raw_op: Vec<u8>,
        mutation: RemoteOpMutation,
        local_sort_cap: Hlc,
    ) -> Result<AppliedRemoteOp, StoreError> {
        let apply = sync::RemoteOpApply {
            origin,
            seq,
            hlc,
            raw_op,
            mutation,
            local_sort_cap,
        };
        self.send_write(|reply| WriteCmd::ApplyRemoteOp { apply, reply })
            .await
    }

    /// 仅允许直接来源（不经转发）使用。在同一写线程复查来源权限，撤销或关闭接收返回 None。
    pub async fn apply_trusted_remote_op_capped(
        &self,
        origin: DeviceId,
        seq: u64,
        hlc: Hlc,
        raw_op: Vec<u8>,
        mutation: RemoteOpMutation,
        local_sort_cap: Hlc,
    ) -> Result<Option<AppliedRemoteOp>, StoreError> {
        let apply = sync::RemoteOpApply {
            origin,
            seq,
            hlc,
            raw_op,
            mutation,
            local_sort_cap,
        };
        self.send_write(|reply| WriteCmd::ApplyTrustedRemoteOp { apply, reply })
            .await
    }

    /// 用户墓碑删除（写 `deleted = 1` 到 `clip_meta`，供同步广播删除；区别于本地淘汰）。
    pub async fn tombstone_delete(
        &self,
        id: ClipId,
        hlc: Hlc,
        device: DeviceId,
    ) -> Result<(), StoreError> {
        self.change_local_meta::<()>(id, LocalMeta::Deleted, hlc, device, None)
            .await
            .map(|_| ())
    }

    /// 计算当前数据库的版本向量（每个来源设备的最大 `seq`）。
    pub async fn version_vector(&self) -> Result<BTreeMap<DeviceId, u64>, StoreError> {
        let pool = Arc::clone(&self.inner.read_pool);
        spawn_read(move || pool.with_conn(sync::query_version_vector)).await
    }

    /// 按对端版本向量查询本机多出的 Op（自动排除已撤销设备名下 Op，受批大小与字节上限约束）。
    pub async fn ops_since(
        &self,
        vv: &BTreeMap<DeviceId, u64>,
        max_count: usize,
        max_bytes: usize,
    ) -> Result<Vec<StoredOp>, StoreError> {
        let pool = Arc::clone(&self.inner.read_pool);
        let vv = vv.clone();
        spawn_read(move || {
            pool.with_conn(|conn| sync::query_ops_since(conn, &vv, None, max_count, max_bytes))
        })
        .await
    }

    /// 面向同步发送的增量查询：仅包含本机 `local_id` 与未被撤销设备的 Op，并走 `(origin_device, seq)` 主键索引。
    pub async fn ops_since_trusted(
        &self,
        vv: &BTreeMap<DeviceId, u64>,
        local_id: DeviceId,
        max_count: usize,
        max_bytes: usize,
    ) -> Result<Vec<StoredOp>, StoreError> {
        let pool = Arc::clone(&self.inner.read_pool);
        let vv = vv.clone();
        spawn_read(move || {
            pool.with_conn(|conn| {
                sync::query_ops_since(conn, &vv, Some(local_id), max_count, max_bytes)
            })
        })
        .await
    }

    /// 面向离线信箱的单源增量查询：仅返回 `origin` 在 `after_seq` 之后的本机原创 Op。
    pub async fn ops_since_origin(
        &self,
        origin: DeviceId,
        after_seq: u64,
        max_count: usize,
        max_bytes: usize,
    ) -> Result<Vec<StoredOp>, StoreError> {
        let pool = Arc::clone(&self.inner.read_pool);
        spawn_read(move || {
            pool.with_conn(|conn| {
                sync::query_ops_since_origin(conn, origin, after_seq, max_count, max_bytes)
            })
        })
        .await
    }

    /// 统计单个来源设备在 `after_seq` 之后待投放的 Op 条数。
    pub async fn count_ops_since_origin(
        &self,
        origin: DeviceId,
        after_seq: u64,
    ) -> Result<u64, StoreError> {
        let pool = Arc::clone(&self.inner.read_pool);
        spawn_read(move || {
            pool.with_conn(|conn| sync::query_count_ops_since_origin(conn, origin, after_seq))
        })
        .await
    }

    /// 新增或更新设备记录。
    pub async fn upsert_device(&self, device: DeviceRecord) -> Result<(), StoreError> {
        self.send_write(|reply| WriteCmd::UpsertDevice { device, reply })
            .await
    }

    /// 列出所有设备记录（已信任设备排前）。
    pub async fn list_devices(&self) -> Result<Vec<DeviceRecord>, StoreError> {
        let pool = Arc::clone(&self.inner.read_pool);
        spawn_read(move || pool.with_conn(sync::query_list_devices)).await
    }

    /// 查询单台设备记录。
    pub async fn get_device(&self, id: DeviceId) -> Result<Option<DeviceRecord>, StoreError> {
        let pool = Arc::clone(&self.inner.read_pool);
        spawn_read(move || pool.with_conn(|conn| sync::query_get_device(conn, id))).await
    }

    /// 修改某台设备的同步方向模式。
    pub async fn set_device_sync_mode(
        &self,
        id: DeviceId,
        mode: SyncMode,
    ) -> Result<(), StoreError> {
        self.send_write(|reply| WriteCmd::SetDeviceSyncMode { id, mode, reply })
            .await
    }

    /// 撤销某台设备的信任并关闭其同步。
    pub async fn remove_device_at(&self, id: DeviceId, hlc: Hlc) -> Result<bool, StoreError> {
        self.send_write(|reply| WriteCmd::RemoveDevice {
            id,
            hlc: Some(hlc),
            reply,
        })
        .await
    }

    pub async fn remove_device(&self, id: DeviceId) -> Result<(), StoreError> {
        self.send_write(|reply| WriteCmd::RemoveDevice {
            id,
            hlc: None,
            reply,
        })
        .await
        .map(|_| ())
    }

    /// 更新设备最近在线时间。
    pub async fn touch_device_seen(&self, id: DeviceId, now_ms: u64) -> Result<(), StoreError> {
        self.send_write(|reply| WriteCmd::TouchDeviceSeen { id, now_ms, reply })
            .await
    }

    /// 持久化对端最近探测到的直连地址与中继 URL（`relay_url = None` 时保留原有中继 URL，传 `Some("")` 视为清除）。
    pub async fn update_device_known_addrs(
        &self,
        device_id: DeviceId,
        direct_addrs: Vec<String>,
        relay_url: Option<String>,
    ) -> Result<(), StoreError> {
        self.send_write(|reply| WriteCmd::UpdateDeviceKnownAddrs {
            device_id,
            direct_addrs,
            relay_url,
            reply,
        })
        .await
    }

    /// 设置用户为指定设备手填的固定直连地址（去重、去空白并最多保留 8 条）。
    pub async fn set_device_manual_addrs(
        &self,
        device_id: DeviceId,
        manual_addrs: Vec<String>,
    ) -> Result<(), StoreError> {
        self.send_write(|reply| WriteCmd::SetDeviceManualAddrs {
            device_id,
            manual_addrs,
            reply,
        })
        .await
    }

    async fn send_write<T>(
        &self,
        make_cmd: impl FnOnce(oneshot::Sender<Result<T, StoreError>>) -> WriteCmd,
    ) -> Result<T, StoreError> {
        let (reply_tx, reply_rx) = oneshot::channel();
        let cmd = make_cmd(reply_tx);
        {
            let guard = self
                .inner
                .writer_tx
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let tx = guard.as_ref().ok_or(StoreError::WriterClosed)?;
            tx.send(cmd).map_err(|_| StoreError::WriterClosed)?;
        }
        reply_rx.await.map_err(|_| StoreError::WriterClosed)?
    }
}

async fn spawn_read<T: Send + 'static>(
    f: impl FnOnce() -> Result<T, StoreError> + Send + 'static,
) -> Result<T, StoreError> {
    tokio::task::spawn_blocking(f)
        .await
        .map_err(|e| StoreError::TaskJoin(e.to_string()))?
}

fn run_writer_loop(mut conn: Connection, blobs_dir: PathBuf, rx: mpsc::Receiver<WriteCmd>) {
    while let Ok(cmd) = rx.recv() {
        match cmd {
            WriteCmd::BackupRestore {
                entries,
                device,
                reply,
            } => {
                let _ = reply.send(backup::write_restore(&mut conn, entries, device));
            }
            WriteCmd::SetSensitive {
                id,
                sensitive,
                reply,
            } => {
                let _ = reply.send(exec_set_sensitive(&conn, id, sensitive));
            }
            WriteCmd::Local(run) => run(&mut conn, &blobs_dir),
            WriteCmd::Delete { id, reply } => {
                let _ = reply.send(exec_delete_ids(&mut conn, &blobs_dir, &[id], true).map(|_| ()));
            }
            WriteCmd::Evict {
                policy,
                now_ms,
                reply,
            } => {
                let _ = reply.send(exec_evict(&mut conn, &blobs_dir, &policy, now_ms));
            }
            WriteCmd::ClearHistory { keep_pinned, reply } => {
                let _ = reply.send(exec_clear_history(&mut conn, &blobs_dir, keep_pinned));
            }
            WriteCmd::SetSetting { key, value, reply } => {
                let _ = reply.send(exec_set_setting(&conn, &key, &value));
            }
            WriteCmd::SetSettingsPair { entries, reply } => {
                let _ = reply.send((|| {
                    let tx = conn.transaction()?;
                    for (key, value) in &entries {
                        exec_set_setting(&tx, key, value)?;
                    }
                    tx.commit()?;
                    Ok(())
                })());
            }
            WriteCmd::ApplyRemoteOp { apply, reply } => {
                let _ = reply.send(sync::exec_apply_remote_op(&mut conn, &blobs_dir, apply));
            }
            WriteCmd::ApplyTrustedRemoteOp { apply, reply } => {
                let allowed = sync::query_get_device(&conn, apply.origin);
                let _ = reply.send(allowed.and_then(|peer| {
                    if !peer.is_some_and(|d| d.trusted && d.sync_mode.allows_recv()) {
                        return Ok(None);
                    }
                    sync::exec_apply_remote_op(&mut conn, &blobs_dir, apply).map(Some)
                }));
            }
            WriteCmd::PutBlob { hash, bytes, reply } => {
                let _ = reply.send(sync::exec_put_blob(&mut conn, &blobs_dir, hash, &bytes));
            }
            WriteCmd::UpsertDevice { device, reply } => {
                let _ = reply.send(sync::exec_upsert_device(&mut conn, &device));
            }
            WriteCmd::SetDeviceSyncMode { id, mode, reply } => {
                let _ = reply.send(sync::exec_set_device_sync_mode(&conn, id, mode));
            }
            WriteCmd::RemoveDevice { id, hlc, reply } => {
                let _ = reply.send(sync::exec_remove_device(&conn, id, hlc));
            }
            WriteCmd::TouchDeviceSeen { id, now_ms, reply } => {
                let _ = reply.send(sync::exec_touch_device_seen(&conn, id, now_ms));
            }
            WriteCmd::UpdateDeviceKnownAddrs {
                device_id,
                direct_addrs,
                relay_url,
                reply,
            } => {
                let _ = reply.send(sync::exec_update_device_known_addrs(
                    &conn,
                    device_id,
                    &direct_addrs,
                    relay_url.as_deref(),
                ));
            }
            WriteCmd::SetDeviceManualAddrs {
                device_id,
                manual_addrs,
                reply,
            } => {
                let _ = reply.send(sync::exec_set_device_manual_addrs(
                    &conn,
                    device_id,
                    &manual_addrs,
                ));
            }
            WriteCmd::Flush { reply } => {
                let result = conn
                    .execute_batch("PRAGMA wal_checkpoint(PASSIVE);")
                    .map_err(StoreError::from);
                let _ = reply.send(result);
            }
        }
    }
}

struct PreparedFormatPayload<'a> {
    mime: &'a str,
    inline: Option<&'a [u8]>,
    blob_hash: Option<ContentHash>,
    size: u64,
}

fn exec_insert(
    tx: &rusqlite::Transaction<'_>,
    blobs_dir: &Path,
    clip: &PreparedClip,
) -> Result<(Inserted, bool), StoreError> {
    // 1. 先检查是否已有同 content_hash 的活跃记录（去重时保留原始内容及同步头部）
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
            params![clip.content_hash.as_bytes().as_slice()],
            row_to_summary,
        )
        .optional()?;

    if let Some(mut summary) = existing {
        let new_sort_hlc = summary.sort_hlc.max(clip.created_hlc);
        let touched_bytes = clip.created_hlc.to_i64().to_be_bytes();
        let won = sync::apply_meta(
            tx,
            summary.id,
            "touched",
            &touched_bytes,
            clip.created_hlc,
            clip.origin_device,
            Hlc::MAX,
        )?;
        // 旧版没有代码识别；同一富文本哈希可能附带不同的纯文本，先核对预览。
        if won
            && matches!(summary.kind, Kind::Text | Kind::RichText)
            && clip.kind == Kind::Code
            && summary.preview_text == clip.preview_text
        {
            tx.execute(
                "UPDATE clips SET local_kind = ?1 WHERE id = ?2",
                params![clip.kind.as_str(), summary.id.as_bytes().as_slice()],
            )?;
            summary.kind = clip.kind;
        }

        if won {
            summary.sort_hlc = new_sort_hlc;
        }
        return Ok((
            Inserted {
                summary,
                deduped: true,
            },
            won,
        ));
    }

    // 2. 新记录：大于等于 64KB 的格式先原子落盘为 Blob（全程借用不克隆原始字节）
    let mut payloads = Vec::with_capacity(clip.formats.len());
    for fmt in &clip.formats {
        let size = fmt.bytes.len() as u64;
        if fmt.bytes.len() < INLINE_THRESHOLD_BYTES {
            payloads.push(PreparedFormatPayload {
                mime: fmt.mime.as_str(),
                inline: Some(fmt.bytes.as_slice()),
                blob_hash: None,
                size,
            });
        } else {
            let blob_hash = ContentHash::compute(&fmt.bytes);
            blobs::write_blob_atomic(blobs_dir, &blob_hash, &fmt.bytes)?;
            payloads.push(PreparedFormatPayload {
                mime: fmt.mime.as_str(),
                inline: None,
                blob_hash: Some(blob_hash),
                size,
            });
        }
    }

    tx.execute(
        "INSERT INTO clips (
            id, content_hash, origin_device, created_hlc, kind,
            preview_text, source_app, total_size, sort_hlc
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
        params![
            clip.id.as_bytes().as_slice(),
            clip.content_hash.as_bytes().as_slice(),
            clip.origin_device.as_bytes().as_slice(),
            clip.created_hlc.to_i64(),
            clip.kind.as_str(),
            clip.preview_text,
            clip.source_app,
            i64::try_from(clip.total_size).unwrap_or(i64::MAX),
            clip.created_hlc.to_i64(),
        ],
    )?;

    for payload in &payloads {
        if let Some(hash) = payload.blob_hash {
            tx.execute(
                "INSERT INTO blobs (hash, size, present, refcount)
                 VALUES (?1, ?2, 1, 1)
                 ON CONFLICT(hash) DO UPDATE SET
                   present = 1,
                   refcount = refcount + 1",
                params![
                    hash.as_bytes().as_slice(),
                    i64::try_from(payload.size).unwrap_or(i64::MAX),
                ],
            )?;
        }
        tx.execute(
            "INSERT OR REPLACE INTO clip_formats (clip_id, mime, inline, blob_hash, size)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![
                clip.id.as_bytes().as_slice(),
                payload.mime,
                payload.inline,
                payload.blob_hash.as_ref().map(|h| h.as_bytes().as_slice()),
                i64::try_from(payload.size).unwrap_or(i64::MAX),
            ],
        )?;
    }

    Ok((
        Inserted {
            summary: ClipSummary {
                id: clip.id,
                kind: clip.kind,
                preview_text: clip.preview_text.clone(),
                source_app: clip.source_app.clone(),
                created_hlc: clip.created_hlc,
                sort_hlc: clip.created_hlc,
                total_size: clip.total_size,
                pinned: false,
                title: None,
                board: None,
                sensitive: false,
            },
            deduped: false,
        },
        true,
    ))
}

fn exec_delete_ids(
    conn: &mut Connection,
    blobs_dir: &Path,
    ids: &[ClipId],
    require_found: bool,
) -> Result<usize, StoreError> {
    if ids.is_empty() {
        return Ok(0);
    }

    let mut unreferenced_blobs: Vec<ContentHash> = Vec::new();
    let mut deleted_count = 0usize;

    {
        let tx = conn.transaction()?;
        for id in ids {
            let mut stmt = tx.prepare(
                "SELECT blob_hash FROM clip_formats WHERE clip_id = ?1 AND blob_hash IS NOT NULL",
            )?;
            let blob_hashes: Vec<ContentHash> = stmt
                .query_map(params![id.as_bytes().as_slice()], |row| {
                    let raw: Vec<u8> = row.get(0)?;
                    Ok(raw)
                })?
                .filter_map(|r| r.ok())
                .filter_map(|raw| <[u8; 32]>::try_from(raw.as_slice()).ok())
                .map(ContentHash::from_bytes)
                .collect();
            drop(stmt);

            let affected = tx.execute(
                "DELETE FROM clips WHERE id = ?1",
                params![id.as_bytes().as_slice()],
            )?;
            if affected == 0 && require_found {
                return Err(StoreError::NotFound);
            }
            if affected > 0 {
                tx.execute(
                    "DELETE FROM clip_meta WHERE clip_id = ?1",
                    params![id.as_bytes().as_slice()],
                )?;
            }
            deleted_count += affected;

            for hash in blob_hashes {
                tx.execute(
                    "UPDATE blobs SET refcount = refcount - 1 WHERE hash = ?1",
                    params![hash.as_bytes().as_slice()],
                )?;
                let remaining: Option<i64> = tx
                    .query_row(
                        "SELECT refcount FROM blobs WHERE hash = ?1",
                        params![hash.as_bytes().as_slice()],
                        |row| row.get(0),
                    )
                    .optional()?;
                if remaining.is_some_and(|rc| rc <= 0) {
                    tx.execute(
                        "DELETE FROM blobs WHERE hash = ?1 AND refcount <= 0",
                        params![hash.as_bytes().as_slice()],
                    )?;
                    unreferenced_blobs.push(hash);
                }
            }
        }
        tx.commit()?;
    }

    for hash in unreferenced_blobs {
        blobs::remove_blob_if_exists(blobs_dir, &hash);
    }

    Ok(deleted_count)
}

fn backup_local(tx: &rusqlite::Transaction<'_>, id: ClipId) -> Result<bool, StoreError> {
    tx.query_row(
        "SELECT backup_local FROM clips WHERE id = ?1",
        params![id.as_bytes().as_slice()],
        |row| row.get(0),
    )
    .optional()?
    .ok_or(StoreError::NotFound)
}

fn exec_evict(
    conn: &mut Connection,
    blobs_dir: &Path,
    policy: &RetentionPolicy,
    now_ms: u64,
) -> Result<usize, StoreError> {
    // 与 select_evictions 一致：严格早于边界毫秒才过期，逻辑计数不影响年龄。
    let cutoff_ms = now_ms.saturating_sub(policy.max_age_ms.unwrap_or(u64::MAX));
    let cutoff = Hlc::new(cutoff_ms, 0).ok().map(Hlc::to_i64);
    let mut to_evict = Vec::new();
    const ELIGIBLE: &str = "SELECT c.id FROM clips c
        LEFT JOIN clip_meta pm ON pm.clip_id = c.id AND pm.field = 'pinned'
        LEFT JOIN clip_meta dm ON dm.clip_id = c.id AND dm.field = 'deleted'
        WHERE pm.value IS NOT X'01' AND dm.value IS NOT X'01'";
    let mut collect = |condition: &str, args: &[&dyn rusqlite::ToSql]| -> Result<(), StoreError> {
        let mut stmt = conn.prepare(&format!("{ELIGIBLE} {condition}"))?;
        let mut rows = stmt.query(args)?;
        while let Some(row) = rows.next()? {
            to_evict.push(parse_clip_id(&row.get::<_, Vec<u8>>(0)?)?);
        }
        Ok(())
    };
    if let Some(cutoff) = cutoff {
        if cutoff > 0 {
            collect("AND c.sort_hlc < ?1", &[&cutoff])?;
        }
        if let Some(limit) = policy.max_items.and_then(|n| i64::try_from(n).ok()) {
            collect(
                "AND c.sort_hlc >= ?1 ORDER BY c.sort_hlc DESC, c.id DESC LIMIT -1 OFFSET ?2",
                &[&cutoff, &limit],
            )?;
        }
    } else {
        // 边界已超过 HLC 可表示的最大时间。
        collect("", &[])?;
    }
    exec_delete_ids(conn, blobs_dir, &to_evict, false)
}

fn exec_clear_history(
    conn: &mut Connection,
    blobs_dir: &Path,
    keep_pinned: bool,
) -> Result<usize, StoreError> {
    let ids = {
        let sql = if keep_pinned {
            "SELECT c.id FROM clips c
             LEFT JOIN clip_meta pm ON pm.clip_id = c.id AND pm.field = 'pinned'
             WHERE pm.value IS NULL OR pm.value != X'01'"
        } else {
            "SELECT id FROM clips"
        };
        let mut stmt = conn.prepare(sql)?;
        let rows = stmt.query_map([], |row| row.get::<_, Vec<u8>>(0))?;
        let mut out = Vec::new();
        for raw in rows {
            out.push(parse_clip_id(&raw?)?);
        }
        out
    };

    exec_delete_ids(conn, blobs_dir, &ids, false)
}

fn exec_set_setting(conn: &Connection, key: &str, value: &str) -> Result<(), StoreError> {
    conn.execute(
        "INSERT INTO settings (key, value) VALUES (?1, ?2)
         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        params![key, value],
    )?;
    Ok(())
}

macro_rules! page_sql {
    ($cursor:literal) => {
        concat!(
            "SELECT c.id, c.kind,
                CASE WHEN c.sensitive = 0 OR (?6 AND c.kind != 'image') THEN c.preview_text ELSE '' END,
                CASE WHEN c.sensitive = 0 THEN c.source_app END, c.created_hlc, c.sort_hlc, c.total_size,
                CASE WHEN pm.value = X'01' THEN 1 ELSE 0 END AS pinned, c.sensitive,
                tm.value, bm.value
         FROM classified_clips c
         LEFT JOIN clip_meta pm ON pm.clip_id = c.id AND pm.field = 'pinned'
         LEFT JOIN clip_meta dm ON dm.clip_id = c.id AND dm.field = 'deleted'
         LEFT JOIN clip_meta tm ON tm.clip_id = c.id AND tm.field = 'title'
         LEFT JOIN clip_meta bm ON bm.clip_id = c.id AND bm.field = 'board'
         WHERE (dm.value IS NULL OR dm.value != X'01')
           AND (?1 IS NULL OR c.kind = ?1)
           AND (?2 = 0 OR pm.value = X'01')",
            $cursor,
            " ORDER BY c.sort_hlc DESC, c.id DESC LIMIT ?5"
        )
    };
}
const FIRST_PAGE_SQL: &str = page_sql!("");
const CURSOR_PAGE_SQL: &str = page_sql!(" AND (c.sort_hlc, c.id) < (?3, ?4)");

fn query_page(
    conn: &Connection,
    q: &PageQuery,
    show_sensitive: bool,
) -> Result<Page<ClipSummary>, StoreError> {
    let limit = q.limit.clamp(1, MAX_PAGE_LIMIT);
    let fetch_limit = i64::try_from(limit + 1).unwrap_or(201);
    let kind_str = q.kind.map(Kind::as_str);
    let pinned_flag = i64::from(q.pinned_only);

    let sql = if q.cursor.is_some() {
        CURSOR_PAGE_SQL
    } else {
        FIRST_PAGE_SQL
    };
    let mut stmt = conn.prepare(sql)?;
    let mut items: Vec<ClipSummary> = stmt
        .query_map(
            params![
                kind_str,
                pinned_flag,
                q.cursor.map(|c| c.sort_hlc.to_i64()),
                q.cursor.as_ref().map(|c| c.id.as_bytes().as_slice()),
                fetch_limit,
                show_sensitive
            ],
            row_to_summary,
        )?
        .collect::<Result<Vec<_>, _>>()?;

    let next_cursor = if items.len() > limit {
        items.truncate(limit);
        items.last().map(|last| PageCursor {
            sort_hlc: last.sort_hlc,
            id: last.id,
        })
    } else {
        None
    };

    Ok(Page { items, next_cursor })
}

fn query_search(
    conn: &Connection,
    q: &SearchQuery,
    show_sensitive: bool,
) -> Result<Vec<ClipSummary>, StoreError> {
    let limit = i64::try_from(q.limit.clamp(1, MAX_PAGE_LIMIT)).unwrap_or(50);
    let trimmed = q.query.trim();
    if trimmed.is_empty() {
        return query_page(
            conn,
            &PageQuery {
                cursor: None,
                limit: q.limit.clamp(1, MAX_PAGE_LIMIT),
                kind: q.kind,
                pinned_only: q.pinned_only,
            },
            show_sensitive,
        )
        .map(|p| p.items);
    }

    let pattern = format!("%{}%", escape_like(trimmed));
    let kind_str = q.kind.map(Kind::as_str);
    let join_pinned = if q.pinned_only {
        "JOIN clip_meta pm ON pm.clip_id = c.id AND pm.field = 'pinned' AND pm.value = X'01'"
    } else {
        "LEFT JOIN clip_meta pm ON pm.clip_id = c.id AND pm.field = 'pinned'"
    };
    let sql = format!(
        "SELECT c.id, c.kind, c.preview_text, c.source_app, c.created_hlc, c.sort_hlc, c.total_size,
                CASE WHEN pm.value = X'01' THEN 1 ELSE 0 END AS pinned, c.sensitive,
                tm.value, bm.value
         FROM classified_clips c
         {join_pinned}
         LEFT JOIN clip_meta dm ON dm.clip_id = c.id AND dm.field = 'deleted'
         LEFT JOIN clip_meta tm ON tm.clip_id = c.id AND tm.field = 'title'
         LEFT JOIN clip_meta bm ON bm.clip_id = c.id AND bm.field = 'board'
         WHERE c.sensitive = 0
           AND (?1 IS NULL OR c.kind = ?1)
           AND orava_search_candidate(c.preview_text, c.source_app, tm.value, bm.value, ?3)
           AND (dm.value IS NULL OR dm.value != X'01')
           AND (
                c.preview_text LIKE ?2 ESCAPE '\\'
             OR COALESCE(c.source_app, '') LIKE ?2 ESCAPE '\\'
             OR COALESCE(CAST(tm.value AS TEXT), '') LIKE ?2 ESCAPE '\\'
             OR COALESCE(CAST(bm.value AS TEXT), '') LIKE ?2 ESCAPE '\\'
           )
         ORDER BY c.sort_hlc DESC, c.id DESC
         LIMIT ?4"
    );

    let mut stmt = conn.prepare_cached(&sql)?;
    let items = stmt
        .query_map(params![kind_str, pattern, trimmed, limit], row_to_summary)?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(items)
}

fn exec_set_sensitive(conn: &Connection, id: ClipId, sensitive: bool) -> Result<(), StoreError> {
    let changed = conn.execute(
        "UPDATE clips SET sensitive = ?2 WHERE id = ?1
         AND NOT EXISTS (SELECT 1 FROM clip_meta m WHERE m.clip_id = ?1
                         AND m.field = 'deleted' AND m.value = X'01')
         AND (?2 = 0 OR (
            EXISTS (
               SELECT 1 FROM classified_clips c JOIN clip_formats f ON f.clip_id = c.id
               WHERE c.id = ?1 AND (
                 (c.kind IN ('text','code','link') AND lower(trim(f.mime)) = 'text/plain')
                 OR (c.kind = 'image' AND lower(trim(f.mime)) IN
                     ('image/png','image/jpeg','image/gif','image/webp','image/bmp'))
               )
             )
         ))",
        params![id.as_bytes().as_slice(), sensitive],
    )?;
    if changed == 0 {
        return Err(StoreError::SensitiveUnavailable);
    }
    Ok(())
}

fn query_reveal_sensitive(
    conn: &Connection,
    blobs_dir: &Path,
    id: ClipId,
) -> Result<String, StoreError> {
    let (inline, raw_hash) = conn
        .query_row(
            "SELECT f.inline, f.blob_hash FROM clips c JOIN clip_formats f ON f.clip_id = c.id
         WHERE c.id = ?1 AND c.sensitive = 1 AND lower(trim(f.mime)) = 'text/plain'
           AND NOT EXISTS (SELECT 1 FROM clip_meta m WHERE m.clip_id = c.id
                           AND m.field = 'deleted' AND m.value = X'01')
         ORDER BY f.mime LIMIT 1",
            params![id.as_bytes().as_slice()],
            |row| {
                Ok((
                    row.get::<_, Option<Vec<u8>>>(0)?,
                    row.get::<_, Option<Vec<u8>>>(1)?,
                ))
            },
        )
        .optional()?
        .ok_or(StoreError::SensitiveUnavailable)?;
    let bytes = match (inline, raw_hash) {
        (Some(bytes), _) => bytes,
        (None, Some(raw)) => blobs::read_blob(blobs_dir, &parse_hash(&raw)?)?,
        (None, None) => return Err(StoreError::SensitiveUnavailable),
    };
    String::from_utf8(bytes).map_err(|_| StoreError::SensitiveUnavailable)
}

#[derive(Clone, Copy)]
enum DetailAccess {
    Full,
    Preview { show_sensitive: bool },
}

fn query_get(
    conn: &Connection,
    blobs_dir: &Path,
    id: ClipId,
    access: DetailAccess,
) -> Result<ClipDetail, StoreError> {
    let full = matches!(access, DetailAccess::Full);
    let show_preview = full
        || matches!(
            access,
            DetailAccess::Preview {
                show_sensitive: true
            }
        );
    let (summary, hash_raw): (ClipSummary, Vec<u8>) = conn
        .query_row(
            "SELECT c.id, c.kind,
                    CASE WHEN c.sensitive = 0 OR ?3 OR (?2 AND c.kind != 'image') THEN c.preview_text ELSE '' END,
                    CASE WHEN c.sensitive = 0 OR ?3 THEN c.source_app END, c.created_hlc, c.sort_hlc, c.total_size,
                    CASE WHEN pm.value = X'01' THEN 1 ELSE 0 END AS pinned, c.sensitive,
                    tm.value, bm.value,
                    c.content_hash
             FROM classified_clips c
             LEFT JOIN clip_meta pm ON pm.clip_id = c.id AND pm.field = 'pinned'
             LEFT JOIN clip_meta dm ON dm.clip_id = c.id AND dm.field = 'deleted'
             LEFT JOIN clip_meta tm ON tm.clip_id = c.id AND tm.field = 'title'
             LEFT JOIN clip_meta bm ON bm.clip_id = c.id AND bm.field = 'board'
             WHERE c.id = ?1 AND (dm.value IS NULL OR dm.value != X'01')",
            params![id.as_bytes().as_slice(), show_preview, full],
            |row| Ok((row_to_summary(row)?, row.get(11)?)),
        )
        .optional()?
        .ok_or(StoreError::NotFound)?;

    let content_hash = parse_hash(&hash_raw)?;
    if !full && summary.sensitive {
        return Ok(ClipDetail {
            summary,
            content_hash,
            formats: Vec::new(),
            formats_meta: Vec::new(),
        });
    }

    let mut stmt = conn.prepare(
        "SELECT mime, inline, blob_hash, size FROM clip_formats WHERE clip_id = ?1 ORDER BY mime ASC",
    )?;
    let rows = stmt.query_map(params![id.as_bytes().as_slice()], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, Option<Vec<u8>>>(1)?,
            row.get::<_, Option<Vec<u8>>>(2)?,
            row.get::<_, i64>(3)?,
        ))
    })?;

    let mut formats = Vec::new();
    let mut formats_meta = Vec::new();
    for entry in rows {
        let (mime, inline, blob_hash_raw, size) = entry?;
        let blob_hash = match blob_hash_raw {
            Some(raw) => Some(parse_hash(&raw)?),
            None => None,
        };
        let bytes = match (inline, blob_hash) {
            (Some(data), _) => data,
            (None, Some(hash)) => blobs::read_blob(blobs_dir, &hash)?,
            (None, None) => Vec::new(),
        };
        formats_meta.push(FormatMeta {
            mime: mime.clone(),
            size: u64::try_from(size).unwrap_or(0),
            blob_hash,
        });
        formats.push(Format { mime, bytes });
    }

    Ok(ClipDetail {
        summary,
        content_hash,
        formats,
        formats_meta,
    })
}

fn query_latest_hlc(conn: &Connection, limit: Hlc) -> Result<Hlc, StoreError> {
    let cap = limit.to_i64();
    let max_sort: Option<i64> = conn.query_row(
        "SELECT MAX(sort_hlc) FROM clips WHERE sort_hlc <= ?1",
        [cap],
        |row| row.get(0),
    )?;
    let max_created: Option<i64> = conn.query_row(
        "SELECT MAX(created_hlc) FROM clips WHERE created_hlc <= ?1",
        [cap],
        |row| row.get(0),
    )?;
    let max_meta: Option<i64> = conn.query_row(
        "SELECT MAX(hlc) FROM clip_meta WHERE hlc <= ?1",
        [cap],
        |row| row.get(0),
    )?;
    let max_oplog: Option<i64> =
        conn.query_row("SELECT MAX(hlc) FROM oplog WHERE hlc <= ?1", [cap], |row| {
            row.get(0)
        })?;
    let max_raw = max_sort
        .unwrap_or(0)
        .max(max_created.unwrap_or(0))
        .max(max_meta.unwrap_or(0))
        .max(max_oplog.unwrap_or(0));
    Hlc::from_i64(max_raw).map_err(|e| StoreError::Corrupted(format!("invalid max hlc: {e}")))
}

fn query_count(conn: &Connection) -> Result<u64, StoreError> {
    let count: i64 = conn.query_row(
        "SELECT COUNT(*) FROM clips c
         LEFT JOIN clip_meta dm ON dm.clip_id = c.id AND dm.field = 'deleted'
         WHERE dm.value IS NULL OR dm.value != X'01'",
        [],
        |row| row.get(0),
    )?;
    Ok(u64::try_from(count).unwrap_or(0))
}

fn query_clip_ids_in_board(conn: &Connection, board: &str) -> Result<Vec<ClipId>, StoreError> {
    let mut stmt = conn.prepare(
        "SELECT c.id
         FROM clips c
         JOIN clip_meta bm ON bm.clip_id = c.id AND bm.field = 'board'
         LEFT JOIN clip_meta dm ON dm.clip_id = c.id AND dm.field = 'deleted'
         WHERE bm.value = ?1 AND (dm.value IS NULL OR dm.value != X'01')
         ORDER BY c.sort_hlc DESC, c.id DESC",
    )?;
    let rows = stmt.query_map(params![board.as_bytes()], |row| row.get::<_, Vec<u8>>(0))?;
    let mut ids = Vec::new();
    for raw in rows {
        ids.push(parse_clip_id(&raw?)?);
    }
    Ok(ids)
}

fn query_list_boards(conn: &Connection) -> Result<Vec<String>, StoreError> {
    let mut stmt = conn.prepare(
        "SELECT DISTINCT bm.value
         FROM clips c
         JOIN clip_meta bm ON bm.clip_id = c.id AND bm.field = 'board'
         LEFT JOIN clip_meta dm ON dm.clip_id = c.id AND dm.field = 'deleted'
         WHERE length(bm.value) > 0 AND (dm.value IS NULL OR dm.value != X'01')",
    )?;
    let rows = stmt.query_map([], |row| row.get::<_, Vec<u8>>(0))?;
    let mut boards = Vec::new();
    for raw in rows {
        if let Some(name) = decode_meta_text(Some(raw?), normalize_clip_board)
            && !boards.contains(&name)
        {
            boards.push(name);
        }
    }
    boards.sort();
    Ok(boards)
}

pub(crate) fn decode_meta_text(
    raw: Option<Vec<u8>>,
    normalizer: fn(Option<&str>) -> Option<String>,
) -> Option<String> {
    let bytes = raw?;
    if bytes.is_empty() {
        return None;
    }
    std::str::from_utf8(&bytes)
        .ok()
        .and_then(|s| normalizer(Some(s)))
}

fn row_to_summary(row: &Row<'_>) -> rusqlite::Result<ClipSummary> {
    let id_raw: Vec<u8> = row.get(0)?;
    let kind_str: String = row.get(1)?;
    let preview_text: String = row.get(2)?;
    let source_app: Option<String> = row.get(3)?;
    let created_raw: i64 = row.get(4)?;
    let sort_raw: i64 = row.get(5)?;
    let total_size: i64 = row.get(6)?;
    let pinned: i64 = row.get(7)?;
    let sensitive: bool = row.get(8)?;
    let title_raw: Option<Vec<u8>> = row.get(9)?;
    let board_raw: Option<Vec<u8>> = row.get(10)?;

    let id_bytes = <[u8; 16]>::try_from(id_raw.as_slice()).map_err(|_| {
        rusqlite::Error::FromSqlConversionFailure(
            0,
            rusqlite::types::Type::Blob,
            Box::new(StoreError::Corrupted("invalid ClipId length".to_owned())),
        )
    })?;
    let kind = Kind::from_str(&kind_str).map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(1, rusqlite::types::Type::Text, Box::new(e))
    })?;
    let created_hlc = Hlc::from_i64(created_raw).map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(4, rusqlite::types::Type::Integer, Box::new(e))
    })?;
    let sort_hlc = Hlc::from_i64(sort_raw).map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(5, rusqlite::types::Type::Integer, Box::new(e))
    })?;

    Ok(ClipSummary {
        id: ClipId::from_bytes(id_bytes),
        kind,
        preview_text,
        source_app,
        created_hlc,
        sort_hlc,
        total_size: u64::try_from(total_size).unwrap_or(0),
        pinned: pinned != 0,
        title: decode_meta_text(title_raw, normalize_clip_title),
        board: decode_meta_text(board_raw, normalize_clip_board),
        sensitive,
    })
}

pub(crate) fn parse_clip_id(raw: &[u8]) -> Result<ClipId, StoreError> {
    let arr = <[u8; 16]>::try_from(raw)
        .map_err(|_| StoreError::Corrupted("invalid ClipId byte length".to_owned()))?;
    Ok(ClipId::from_bytes(arr))
}

fn parse_hash(raw: &[u8]) -> Result<ContentHash, StoreError> {
    let arr = <[u8; 32]>::try_from(raw)
        .map_err(|_| StoreError::Corrupted("invalid ContentHash byte length".to_owned()))?;
    Ok(ContentHash::from_bytes(arr))
}

fn escape_like(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '\\' | '%' | '_' => {
                out.push('\\');
                out.push(ch);
            }
            _ => out.push(ch),
        }
    }
    out
}

fn dir_size(path: &Path) -> u64 {
    let Ok(entries) = fs::read_dir(path) else {
        return 0;
    };
    let mut total = 0u64;
    for entry in entries.flatten() {
        let p = entry.path();
        if p.is_dir() {
            total = total.saturating_add(dir_size(&p));
        } else if let Ok(meta) = entry.metadata() {
            total = total.saturating_add(meta.len());
        }
    }
    total
}

#[cfg(test)]
mod page_tests {
    use super::*;
    #[test]
    fn cursor_page_seeks_into_sort_index() -> Result<(), StoreError> {
        let mut conn = Connection::open_in_memory()?;
        migrate::run_migrations(&mut conn)?;
        let mut stmt = conn.prepare(&format!("EXPLAIN QUERY PLAN {CURSOR_PAGE_SQL}"))?;
        for (kind, pinned_only) in [
            (None::<&str>, false),
            (Some("text"), false),
            (None::<&str>, true),
            (Some("text"), true),
        ] {
            let plan = stmt
                .query_map(
                    params![kind, i64::from(pinned_only), 100, &[0u8; 16][..], 41, false],
                    |row| row.get::<_, String>(3),
                )?
                .collect::<Result<Vec<_>, _>>()?;
            assert!(
                plan.iter()
                    .any(|line| line.contains("SEARCH clips USING INDEX clips_sort")
                        && line.contains("sort_hlc")),
                "kind={kind:?}, pinned_only={pinned_only}: {plan:?}"
            );
        }
        Ok(())
    }
}
