//! 离线加密信箱同步引擎（`MailboxEngine`）：
//! - 连接探针测试（`PUT → GET → 校验 → DELETE`）
//! - 严格 3 步原子投放（缺失小图 Blobs → 加密 Ops 批次 → 加密 Head）与持久化游标推进
//! - 大图解耦：大图片超限/超时绝不阻塞纯文字与元数据投放，按需回退补拉（`fetch_blob_by_hash`）
//! - 远端多设备拉取与 `Store::apply_remote_op_capped` 原子收敛（与 P2P 共享版本向量和去重）
//! - 单飞互斥、指数退避（`15s → 45s → 2m → 5m → 15m`）、硬错误熔断与本机云端过期清理

use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::Instant;

use orava_core::{ContentHash, DeviceId, Hlc, HlcClock};
use orava_store::{DeviceRecord, RemoteFormat, RemoteOpMutation, Store, SyncMode};
use orava_sync::{
    FormatManifest, GroupKey, MAX_OPS_BATCH_BYTES, MAX_OPS_BATCH_COUNT, Op, OpEnvelope,
    verify_device_added, verify_device_removed,
};
use serde::{Deserialize, Serialize};

use crate::config::MailboxConfig;
use crate::crypto::MailboxCrypto;
use crate::error::MailboxError;
use crate::s3::{MailboxObjectStore, RequestClass};

/// SQLite `settings` 表中记录本机已投放最大 `seq` 的键名。
pub const SETTING_PUSHED_SEQ: &str = "mailbox_pushed_seq_v1";
/// SQLite `settings` 表中记录当前信箱目标指纹的键名（换 Bucket/Prefix/GroupKey 时归零游标）。
pub const SETTING_TARGET_FINGERPRINT: &str = "mailbox_target_fp_v1";
/// 临时网络错误/超时/5xx/429 指数退避阶梯（秒）：15s → 45s → 2m → 5m → 15m。
pub const BACKOFF_SCHEDULE_SECS: &[u64] = &[15, 45, 120, 300, 900];
/// Head JSON 协议版本号。
const HEAD_VERSION: u8 = 1;
/// 单轮自动拉取缺失 Blob 的最大数量，防止单次轮询长时间占满网络。
const AUTO_PULL_MISSING_BLOB_LIMIT: usize = 64;

/// 云端 `heads/{device_id}.json.enc` 解密后的索引结构。
#[derive(Debug, Clone, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeviceHead {
    pub version: u8,
    pub device_id: String,
    pub latest_seq: u64,
    pub min_retained_seq: u64,
    pub updated_at_ms: u64,
    #[serde(default)]
    pub batches: Vec<BatchEntry>,
}

/// 单个云端加密 `ops` 批次元数据。
#[derive(Debug, Clone, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BatchEntry {
    pub seq_from: u64,
    pub seq_to: u64,
    pub created_at_ms: u64,
    pub size_bytes: u64,
}

/// 信箱状态机运行态。
#[derive(Debug, Copy, Clone, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MailboxRunState {
    Idle,
    Syncing,
    Backoff,
    CircuitBroken,
}

/// 指数退避与熔断状态机。
#[derive(Debug, Clone, Default, Eq, PartialEq)]
pub struct BackoffState {
    pub consecutive_failures: u32,
    pub next_retry_ms: Option<u64>,
    pub circuit_broken: bool,
    pub last_error_code: Option<&'static str>,
    pub last_sync_ms: Option<u64>,
    pub last_push_ms: Option<u64>,
    pub last_pull_ms: Option<u64>,
}

impl BackoffState {
    /// 同步成功：清空退避计数、熔断与错误码，更新成功时间。
    pub fn record_success(&mut self, now_ms: u64, pushed: bool, pulled: bool) {
        self.consecutive_failures = 0;
        self.next_retry_ms = None;
        self.circuit_broken = false;
        self.last_error_code = None;
        self.last_sync_ms = Some(now_ms);
        if pushed {
            self.last_push_ms = Some(now_ms);
        }
        if pulled {
            self.last_pull_ms = Some(now_ms);
        }
    }

    /// 记录一次失败：硬错误立即熔断，临时错误按 `15s → 45s → 2m → 5m → 15m` 推进退避。
    pub fn record_error(&mut self, err: &MailboxError, now_ms: u64) {
        self.last_error_code = Some(err.error_code());
        if err.is_fatal_circuit_breaker() {
            self.circuit_broken = true;
            self.next_retry_ms = None;
            return;
        }
        if err.is_retryable() {
            let idx = (self.consecutive_failures as usize)
                .min(BACKOFF_SCHEDULE_SECS.len().saturating_sub(1));
            let delay_ms = BACKOFF_SCHEDULE_SECS[idx].saturating_mul(1_000);
            self.consecutive_failures = self.consecutive_failures.saturating_add(1);
            self.next_retry_ms = Some(now_ms.saturating_add(delay_ms));
        }
    }

    /// 判断当前时刻是否允许自动后台同步。
    pub fn should_auto_run(&self, now_ms: u64) -> bool {
        if self.circuit_broken {
            return false;
        }
        match self.next_retry_ms {
            Some(next) => now_ms >= next,
            None => true,
        }
    }

    /// 重置临时退避计时（手动「立即同步」/ 系统唤醒时调用，保留硬错误熔断直到修复）。
    pub fn reset_backoff(&mut self) {
        self.consecutive_failures = 0;
        self.next_retry_ms = None;
    }

    /// 彻底重置退避与熔断（用户修改配置或连接测试通过后调用）。
    pub fn reset_all(&mut self) {
        self.consecutive_failures = 0;
        self.next_retry_ms = None;
        self.circuit_broken = false;
        self.last_error_code = None;
    }
}

/// 面向宿主与设置页观测的信箱状态快照。
#[derive(Debug, Clone, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MailboxStatus {
    pub state: MailboxRunState,
    pub pending_ops_count: u64,
    pub pushed_seq: u64,
    pub last_sync_ms: Option<u64>,
    pub last_push_ms: Option<u64>,
    pub last_pull_ms: Option<u64>,
    pub last_error_code: Option<String>,
    pub next_retry_ms: Option<u64>,
    pub circuit_broken: bool,
}

/// 单次同步执行摘要。
#[derive(Debug, Clone, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MailboxSyncSummary {
    pub pushed_ops: u64,
    pub pulled_ops: u64,
    pub uploaded_blobs: u64,
    pub downloaded_blobs: u64,
    pub deferred_blobs: u64,
    pub pruned_batches: u64,
}

impl MailboxSyncSummary {
    fn merge(&mut self, other: &Self) {
        self.pushed_ops = self.pushed_ops.saturating_add(other.pushed_ops);
        self.pulled_ops = self.pulled_ops.saturating_add(other.pulled_ops);
        self.uploaded_blobs = self.uploaded_blobs.saturating_add(other.uploaded_blobs);
        self.downloaded_blobs = self.downloaded_blobs.saturating_add(other.downloaded_blobs);
        self.deferred_blobs = self.deferred_blobs.saturating_add(other.deferred_blobs);
        self.pruned_batches = self.pruned_batches.saturating_add(other.pruned_batches);
    }
}

/// 离线加密信箱同步引擎（可安全在多任务间共享）。
#[derive(Clone)]
pub struct MailboxEngine {
    inner: Arc<EngineInner>,
}

struct EngineInner {
    local_id: DeviceId,
    store: Store,
    clock: Arc<Mutex<HlcClock>>,
    config: MailboxConfig,
    crypto: MailboxCrypto,
    object_store: Arc<dyn MailboxObjectStore>,
    prefix: String,
    target_fingerprint: String,
    single_flight: tokio::sync::Mutex<()>,
    backoff: RwLock<BackoffState>,
    syncing: AtomicBool,
}

struct SyncingGuard<'a> {
    flag: &'a AtomicBool,
}

impl Drop for SyncingGuard<'_> {
    fn drop(&mut self) {
        self.flag.store(false, Ordering::Release);
    }
}

impl MailboxEngine {
    /// 构造离线加密信箱引擎，立即校验配置并由 `GroupKey` 派生子密钥。
    pub fn new(
        local_id: DeviceId,
        store: Store,
        clock: Arc<Mutex<HlcClock>>,
        config: MailboxConfig,
        group_key: &GroupKey,
        object_store: Arc<dyn MailboxObjectStore>,
    ) -> Result<Self, MailboxError> {
        config.validate()?;
        let crypto = MailboxCrypto::from_group_key(group_key)?;
        let prefix = config.normalized_prefix()?;
        let target_fingerprint = config.target_fingerprint(crypto.group_id(), local_id)?;

        Ok(Self {
            inner: Arc::new(EngineInner {
                local_id,
                store,
                clock,
                config,
                crypto,
                object_store,
                prefix,
                target_fingerprint,
                single_flight: tokio::sync::Mutex::new(()),
                backoff: RwLock::new(BackoffState::default()),
                syncing: AtomicBool::new(false),
            }),
        })
    }

    pub fn crypto(&self) -> &MailboxCrypto {
        &self.inner.crypto
    }

    pub fn config(&self) -> &MailboxConfig {
        &self.inner.config
    }

    pub fn backoff_snapshot(&self) -> BackoffState {
        self.inner
            .backoff
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// 重置临时退避（系统唤醒或手动触发同步时调用）。
    pub fn reset_backoff(&self) {
        self.inner
            .backoff
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .reset_backoff();
    }

    /// 重置全部状态（包含硬错误熔断，配置修正或测通后调用）。
    pub fn reset_circuit_breaker(&self) {
        self.inner
            .backoff
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .reset_all();
    }

    /// 返回当前信箱状态与本机待投放 Op 条数。
    pub async fn status(&self, now_ms: u64) -> Result<MailboxStatus, MailboxError> {
        let pushed_seq = self.load_pushed_seq().await?;
        let pending_ops_count = self
            .inner
            .store
            .count_ops_since_origin(self.inner.local_id, pushed_seq)
            .await?;
        let backoff = self.backoff_snapshot();
        let state = if backoff.circuit_broken {
            MailboxRunState::CircuitBroken
        } else if self.inner.syncing.load(Ordering::Acquire) {
            MailboxRunState::Syncing
        } else if backoff.next_retry_ms.is_some_and(|t| now_ms < t) {
            MailboxRunState::Backoff
        } else {
            MailboxRunState::Idle
        };

        Ok(MailboxStatus {
            state,
            pending_ops_count,
            pushed_seq,
            last_sync_ms: backoff.last_sync_ms,
            last_push_ms: backoff.last_push_ms,
            last_pull_ms: backoff.last_pull_ms,
            last_error_code: backoff.last_error_code.map(str::to_owned),
            next_retry_ms: backoff.next_retry_ms,
            circuit_broken: backoff.circuit_broken,
        })
    }

    /// 完整连接探针测试：写入随机加密探针 → 读回解密比对 → 删除探针 → 返回耗时毫秒数。
    pub async fn test_connection(&self) -> Result<u64, MailboxError> {
        let started = Instant::now();
        let probe_id = self.inner.crypto.random_hex(16)?;
        let probe_plain = self.inner.crypto.random_hex(32)?;
        let key = self.probe_object_key(&probe_id);
        let aad = self.inner.crypto.probe_aad(&probe_id);
        let sealed = self.inner.crypto.seal_ops(probe_plain.as_bytes(), &aad)?;

        self.inner
            .object_store
            .put_object(&key, sealed, RequestClass::Small)
            .await?;

        let read_result = self
            .inner
            .object_store
            .get_object(&key, RequestClass::Small)
            .await;

        let verify_result = match read_result {
            Ok(Some(cipher)) => match self.inner.crypto.open_ops(&cipher, &aad) {
                Ok(plain) if plain == probe_plain.as_bytes() => Ok(()),
                Ok(_) => Err(MailboxError::CryptoMismatch),
                Err(err) => Err(err),
            },
            Ok(None) => Err(MailboxError::NetworkTransient(
                "probe object missing immediately after PUT".into(),
            )),
            Err(err) => Err(err),
        };

        // 无论校验是否通过都尽力清理探针对象；若校验已通过但删除失败，也要向上报告权限缺失。
        let delete_result = self.inner.object_store.delete_object(&key).await;
        if let Err(err) = verify_result {
            if let Err(del_err) = delete_result {
                tracing::warn!(error = %del_err, "failed to clean up mailbox test probe");
            }
            return Err(err);
        }
        delete_result?;

        self.reset_circuit_breaker();
        let elapsed_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
        Ok(elapsed_ms)
    }

    /// 后台自动同步入口：遵守硬错误熔断、指数退避与单飞互斥；若处于退避/熔断/运行中则返回 `Ok(None)`。
    pub async fn sync_auto(&self, now_ms: u64) -> Result<Option<MailboxSyncSummary>, MailboxError> {
        if !self.backoff_snapshot().should_auto_run(now_ms) {
            return Ok(None);
        }
        let Ok(_flight) = self.inner.single_flight.try_lock() else {
            return Ok(None);
        };
        let _guard = self.enter_syncing();
        match self.run_push_and_pull(now_ms).await {
            Ok(summary) => {
                self.inner
                    .backoff
                    .write()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .record_success(now_ms, summary.pushed_ops > 0, summary.pulled_ops > 0);
                Ok(Some(summary))
            }
            Err(err) => {
                self.inner
                    .backoff
                    .write()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .record_error(&err, now_ms);
                Err(err)
            }
        }
    }

    /// 手动「立即同步」入口：清零临时退避并等待单飞锁，执行一次完整推送与拉取。
    pub async fn sync_now(&self, now_ms: u64) -> Result<MailboxSyncSummary, MailboxError> {
        self.reset_backoff();
        let _flight = self.inner.single_flight.lock().await;
        let _guard = self.enter_syncing();
        match self.run_push_and_pull(now_ms).await {
            Ok(summary) => {
                self.inner
                    .backoff
                    .write()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .record_success(now_ms, summary.pushed_ops > 0, summary.pulled_ops > 0);
                Ok(summary)
            }
            Err(err) => {
                self.inner
                    .backoff
                    .write()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .record_error(&err, now_ms);
                Err(err)
            }
        }
    }

    /// 仅推送本机新增 `oplog`：严格执行 ① 缺失小图 Blobs → ② 加密 Ops 批次 → ③ 加密 Head → 推进游标。
    pub async fn push_pending(&self, now_ms: u64) -> Result<MailboxSyncSummary, MailboxError> {
        let _flight = self.inner.single_flight.lock().await;
        let _guard = self.enter_syncing();
        match self.push_pending_unlocked(now_ms).await {
            Ok(summary) => {
                self.inner
                    .backoff
                    .write()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .record_success(now_ms, summary.pushed_ops > 0, false);
                Ok(summary)
            }
            Err(err) => {
                self.inner
                    .backoff
                    .write()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .record_error(&err, now_ms);
                Err(err)
            }
        }
    }

    /// 仅拉取远端受信任对端的加密 `ops` 与缺失小图 Blobs。
    pub async fn pull_remote(&self, now_ms: u64) -> Result<MailboxSyncSummary, MailboxError> {
        let _flight = self.inner.single_flight.lock().await;
        let _guard = self.enter_syncing();
        match self.pull_remote_unlocked(now_ms).await {
            Ok(summary) => {
                self.inner
                    .backoff
                    .write()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .record_success(now_ms, false, summary.pulled_ops > 0);
                Ok(summary)
            }
            Err(err) => {
                self.inner
                    .backoff
                    .write()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .record_error(&err, now_ms);
                Err(err)
            }
        }
    }

    /// 按需将本地单个已落盘 Blob 加密上传到云端（已存在则跳过），供大图延迟补传使用。
    pub async fn upload_blob_by_hash(&self, hash: ContentHash) -> Result<bool, MailboxError> {
        self.upload_blob_if_missing(hash).await
    }

    /// 按需从云端信箱补拉单张缺失图片（P2P 不可达时由宿主回退调用）。
    ///
    /// 返回 `Ok(true)` 表示已成功落盘或本地已有，`Ok(false)` 表示云端尚无此 Blob。
    pub async fn fetch_blob_by_hash(&self, hash: ContentHash) -> Result<bool, MailboxError> {
        if self.inner.store.read_blob(hash).await?.is_some() {
            return Ok(true);
        }
        let blob_key = self.inner.crypto.blob_key(hash);
        let obj_key = self.blob_object_key(&blob_key);
        let aad = self.inner.crypto.blob_aad(&blob_key);

        let Some(cipher) = self
            .inner
            .object_store
            .get_object(&obj_key, RequestClass::Blob)
            .await?
        else {
            return Ok(false);
        };
        let plain = self.inner.crypto.open_blob(&cipher, &aad)?;
        if ContentHash::compute(&plain) != hash {
            return Err(MailboxError::CryptoMismatch);
        }
        self.inner.store.put_blob(hash, plain).await?;
        Ok(true)
    }

    /// 清理本设备在云端超过 `retention_days` 的旧 `ops` 批次，并更新本机 Head 安全下界。
    ///
    /// 绝不删除其他设备的云端文件，也绝不删除本机 SQLite 历史。
    pub async fn prune_expired(&self, now_ms: u64) -> Result<u64, MailboxError> {
        let _flight = self.inner.single_flight.lock().await;
        self.prune_expired_unlocked(now_ms).await
    }

    async fn run_push_and_pull(&self, now_ms: u64) -> Result<MailboxSyncSummary, MailboxError> {
        let mut total = self.push_pending_unlocked(now_ms).await?;
        let pulled = self.pull_remote_unlocked(now_ms).await?;
        total.merge(&pulled);
        Ok(total)
    }

    async fn push_pending_unlocked(&self, now_ms: u64) -> Result<MailboxSyncSummary, MailboxError> {
        let mut summary = MailboxSyncSummary::default();
        let mut pushed_seq = self.load_pushed_seq().await?;

        let first_batch = self
            .inner
            .store
            .ops_since_origin(
                self.inner.local_id,
                pushed_seq,
                MAX_OPS_BATCH_COUNT,
                MAX_OPS_BATCH_BYTES,
            )
            .await?;
        if first_batch.is_empty() {
            return Ok(summary);
        }

        // 先加载本机云端 Head（不存在视为空；若解密失败说明组密钥不匹配，立刻熔断）
        let mut head = self
            .fetch_device_head(self.inner.local_id)
            .await?
            .unwrap_or_else(|| DeviceHead {
                version: HEAD_VERSION,
                device_id: self.inner.local_id.to_hex(),
                latest_seq: 0,
                min_retained_seq: 1,
                updated_at_ms: now_ms,
                batches: Vec::new(),
            });

        let mut next_batch = first_batch;
        while !next_batch.is_empty() {
            let mut envelopes = Vec::with_capacity(next_batch.len());
            let mut referenced_blobs: Vec<(ContentHash, u64)> = Vec::new();
            let mut seen_blobs = BTreeSet::new();

            for stored in &next_batch {
                let env = OpEnvelope::decode(&stored.payload)?;
                if let Op::ClipAdded { formats, .. } = &env.op {
                    for fmt in formats {
                        if let FormatManifest::Blob { hash, size, .. } = fmt
                            && seen_blobs.insert(*hash)
                        {
                            referenced_blobs.push((*hash, *size));
                        }
                    }
                }
                envelopes.push(env);
            }

            let seq_from = next_batch[0].seq;
            let seq_to = next_batch[next_batch.len() - 1].seq;

            // ① 上传本批引用且体积 ≤ auto_fetch_blob_max_bytes 的缺失 Blobs（大图失败/超限解耦不阻断 ops）
            for (hash, size) in referenced_blobs {
                let limit = self.inner.config.auto_fetch_blob_max_bytes;
                if limit == 0 || size > limit {
                    summary.deferred_blobs = summary.deferred_blobs.saturating_add(1);
                    continue;
                }
                match self.upload_blob_if_missing(hash).await {
                    Ok(true) => {
                        summary.uploaded_blobs = summary.uploaded_blobs.saturating_add(1);
                    }
                    Ok(false) => {}
                    Err(err) if err.is_fatal_circuit_breaker() => return Err(err),
                    Err(err) => {
                        tracing::warn!(
                            blob_hash = %hash,
                            error_code = err.error_code(),
                            "deferring mailbox blob upload so text ops are not blocked"
                        );
                        summary.deferred_blobs = summary.deferred_blobs.saturating_add(1);
                    }
                }
            }

            // ② 上传加密 ops 批次
            let plain_batch = postcard::to_allocvec(&envelopes)
                .map_err(|e| MailboxError::Codec(e.to_string()))?;
            let ops_key = self.ops_object_key(self.inner.local_id, seq_from, seq_to);
            let ops_aad = self
                .inner
                .crypto
                .ops_aad(self.inner.local_id, seq_from, seq_to);
            let sealed_ops = self.inner.crypto.seal_ops(&plain_batch, &ops_aad)?;
            let sealed_len = u64::try_from(sealed_ops.len()).unwrap_or(u64::MAX);
            self.inner
                .object_store
                .put_object(&ops_key, sealed_ops, RequestClass::Small)
                .await?;

            // ③ 更新并上传加密 head
            let mut next_head = head.clone();
            next_head.latest_seq = next_head.latest_seq.max(seq_to);
            next_head.updated_at_ms = now_ms;
            if next_head.min_retained_seq == 0 {
                next_head.min_retained_seq = seq_from;
            }
            next_head
                .batches
                .retain(|b| !(b.seq_from == seq_from && b.seq_to == seq_to));
            next_head.batches.push(BatchEntry {
                seq_from,
                seq_to,
                created_at_ms: now_ms,
                size_bytes: sealed_len,
            });
            next_head.batches.sort_by_key(|b| (b.seq_from, b.seq_to));

            self.put_device_head(&next_head).await?;
            head = next_head;

            // 3 步全部成功后才持久化推进游标
            self.save_pushed_seq(seq_to).await?;
            pushed_seq = seq_to;
            summary.pushed_ops = summary
                .pushed_ops
                .saturating_add(u64::try_from(next_batch.len()).unwrap_or(0));

            next_batch = self
                .inner
                .store
                .ops_since_origin(
                    self.inner.local_id,
                    pushed_seq,
                    MAX_OPS_BATCH_COUNT,
                    MAX_OPS_BATCH_BYTES,
                )
                .await?;
        }

        Ok(summary)
    }

    async fn pull_remote_unlocked(&self, now_ms: u64) -> Result<MailboxSyncSummary, MailboxError> {
        let mut summary = MailboxSyncSummary::default();
        let heads_prefix = self.heads_prefix();
        let head_objects = self.inner.object_store.list_prefix(&heads_prefix).await?;

        let devices: BTreeMap<DeviceId, DeviceRecord> = self
            .inner
            .store
            .list_devices()
            .await?
            .into_iter()
            .map(|d| (d.device_id, d))
            .collect();

        let mut vv = self.inner.store.version_vector().await?;

        for obj in head_objects {
            let Some(peer_id) = parse_head_device_id(&obj.key, &heads_prefix) else {
                continue;
            };
            if peer_id == self.inner.local_id {
                continue;
            }
            let Some(dev) = devices.get(&peer_id) else {
                continue;
            };
            if !dev.trusted || !dev.sync_mode.allows_recv() {
                continue;
            }

            let Some(head) = self.fetch_device_head(peer_id).await? else {
                continue;
            };
            if head.device_id != peer_id.to_hex() {
                return Err(MailboxError::CryptoMismatch);
            }

            let mut local_seq = vv.get(&peer_id).copied().unwrap_or(0);
            if head.latest_seq <= local_seq {
                continue;
            }

            let batches = self.resolve_peer_batches(peer_id, &head, local_seq).await?;
            for (seq_from, seq_to) in batches {
                if seq_to <= local_seq {
                    continue;
                }
                let ops_key = self.ops_object_key(peer_id, seq_from, seq_to);
                let ops_aad = self.inner.crypto.ops_aad(peer_id, seq_from, seq_to);
                let Some(cipher) = self
                    .inner
                    .object_store
                    .get_object(&ops_key, RequestClass::Small)
                    .await?
                else {
                    // 批次可能已被对端过期清理或尚未可见，跳过后由下轮对齐
                    tracing::warn!(seq_from, seq_to, "remote mailbox ops batch missing");
                    continue;
                };
                let plain = self.inner.crypto.open_ops(&cipher, &ops_aad)?;
                let envelopes: Vec<OpEnvelope> =
                    postcard::from_bytes(&plain).map_err(|e| MailboxError::Codec(e.to_string()))?;

                let mut applied_in_batch = 0u64;
                for env in envelopes {
                    if env.origin != peer_id || env.seq < seq_from || env.seq > seq_to {
                        return Err(MailboxError::CryptoMismatch);
                    }
                    if env.seq <= local_seq {
                        continue;
                    }
                    self.apply_remote_envelope(peer_id, &env, now_ms).await?;
                    local_seq = env.seq;
                    vv.insert(peer_id, local_seq);
                    applied_in_batch = applied_in_batch.saturating_add(1);
                }

                if applied_in_batch > 0 {
                    summary.pulled_ops = summary.pulled_ops.saturating_add(applied_in_batch);
                    let _ = self.inner.store.touch_device_seen(peer_id, now_ms).await;
                }
            }
        }

        // 自动补拉体积 ≤ auto_fetch_blob_max_bytes 的缺失图片
        let limit = self.inner.config.auto_fetch_blob_max_bytes;
        if limit > 0 {
            let missing = self
                .inner
                .store
                .missing_blobs(AUTO_PULL_MISSING_BLOB_LIMIT)
                .await?;
            for (hash, size) in missing {
                if size > limit {
                    summary.deferred_blobs = summary.deferred_blobs.saturating_add(1);
                    continue;
                }
                match self.fetch_blob_by_hash(hash).await {
                    Ok(true) => {
                        summary.downloaded_blobs = summary.downloaded_blobs.saturating_add(1);
                    }
                    Ok(false) => {
                        summary.deferred_blobs = summary.deferred_blobs.saturating_add(1);
                    }
                    Err(err) if err.is_fatal_circuit_breaker() => return Err(err),
                    Err(err) => {
                        tracing::warn!(
                            blob_hash = %hash,
                            error_code = err.error_code(),
                            "failed to auto-fetch missing blob from mailbox; will retry later"
                        );
                        summary.deferred_blobs = summary.deferred_blobs.saturating_add(1);
                    }
                }
            }
        }

        Ok(summary)
    }

    async fn prune_expired_unlocked(&self, now_ms: u64) -> Result<u64, MailboxError> {
        let Some(mut head) = self.fetch_device_head(self.inner.local_id).await? else {
            return Ok(0);
        };
        let retention_ms = u64::from(self.inner.config.retention_days).saturating_mul(86_400_000);

        let mut expired = Vec::new();
        let mut retained = Vec::new();
        for batch in head.batches {
            if now_ms.saturating_sub(batch.created_at_ms) > retention_ms {
                expired.push(batch);
            } else {
                retained.push(batch);
            }
        }
        if expired.is_empty() {
            return Ok(0);
        }

        let mut deleted_count = 0u64;
        for batch in expired {
            let key = self.ops_object_key(self.inner.local_id, batch.seq_from, batch.seq_to);
            self.inner.object_store.delete_object(&key).await?;
            deleted_count = deleted_count.saturating_add(1);
        }

        retained.sort_by_key(|b| (b.seq_from, b.seq_to));
        head.min_retained_seq = retained
            .first()
            .map(|b| b.seq_from)
            .unwrap_or_else(|| head.latest_seq.saturating_add(1));
        head.batches = retained;
        head.updated_at_ms = now_ms;
        self.put_device_head(&head).await?;

        Ok(deleted_count)
    }

    async fn upload_blob_if_missing(&self, hash: ContentHash) -> Result<bool, MailboxError> {
        let Some(plain) = self.inner.store.read_blob(hash).await? else {
            return Ok(false);
        };
        let blob_key = self.inner.crypto.blob_key(hash);
        let obj_key = self.blob_object_key(&blob_key);
        if self
            .inner
            .object_store
            .head_object(&obj_key, RequestClass::Small)
            .await?
            .is_some()
        {
            return Ok(false);
        }
        let aad = self.inner.crypto.blob_aad(&blob_key);
        let sealed = self.inner.crypto.seal_blob(&plain, &aad)?;
        self.inner
            .object_store
            .put_object(&obj_key, sealed, RequestClass::Blob)
            .await?;
        Ok(true)
    }

    async fn resolve_peer_batches(
        &self,
        peer_id: DeviceId,
        head: &DeviceHead,
        local_seq: u64,
    ) -> Result<Vec<(u64, u64)>, MailboxError> {
        let head_max = head.batches.iter().map(|b| b.seq_to).max().unwrap_or(0);
        if !head.batches.is_empty() && head_max >= head.latest_seq {
            let mut list: Vec<(u64, u64)> = head
                .batches
                .iter()
                .filter(|b| b.seq_to > local_seq)
                .map(|b| (b.seq_from, b.seq_to))
                .collect();
            list.sort();
            return Ok(list);
        }

        // 若 head.batches 不完整，回退列举该设备的 ops 目录并解析文件名序号区间
        let ops_prefix = self.ops_device_prefix(peer_id);
        let objs = self.inner.object_store.list_prefix(&ops_prefix).await?;
        let mut list = Vec::new();
        for obj in objs {
            if let Some((from, to)) = parse_ops_seq_range(&obj.key, &ops_prefix)
                && to > local_seq
            {
                list.push((from, to));
            }
        }
        list.sort();
        Ok(list)
    }

    async fn apply_remote_envelope(
        &self,
        peer_id: DeviceId,
        env: &OpEnvelope,
        now_ms: u64,
    ) -> Result<(), MailboxError> {
        let raw_bytes = env.encode()?;
        let mutation = match &env.op {
            Op::ClipAdded {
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
                let remote_formats = formats
                    .iter()
                    .map(|f| match f {
                        FormatManifest::Inline { mime, bytes } => RemoteFormat::Inline {
                            mime: mime.clone(),
                            bytes: bytes.clone(),
                        },
                        FormatManifest::Blob { mime, hash, size } => RemoteFormat::BlobRef {
                            mime: mime.clone(),
                            hash: *hash,
                            size: *size,
                        },
                    })
                    .collect();
                RemoteOpMutation::ClipAdded {
                    id: *id,
                    content_hash: *content_hash,
                    origin_device: *origin_device,
                    created_hlc: *created_hlc,
                    kind: *kind,
                    preview_text: preview_text.clone(),
                    source_app: source_app.clone(),
                    total_size: *total_size,
                    formats: remote_formats,
                }
            }
            Op::MetaSet {
                clip_id,
                field,
                value,
            } => RemoteOpMutation::MetaSet {
                clip_id: *clip_id,
                field: field.as_str().to_owned(),
                value: value.clone(),
                hlc: env.hlc,
                device: env.origin,
            },
            Op::DeviceAdded {
                device,
                signer,
                signature,
            } => {
                if *signer != peer_id || !verify_device_added(*signer, device, env.hlc, signature) {
                    return Err(MailboxError::CryptoMismatch);
                }
                RemoteOpMutation::DeviceAdded {
                    device: DeviceRecord {
                        device_id: device.device_id,
                        name: device.name.clone(),
                        platform: device.platform.clone(),
                        trusted: true,
                        sync_mode: SyncMode::Both,
                        added_by: Some(*signer),
                        added_hlc: Some(env.hlc),
                        last_seen_ms: Some(now_ms),
                        last_direct_addrs: Vec::new(),
                        last_relay_url: None,
                        manual_direct_addrs: Vec::new(),
                    },
                }
            }
            Op::DeviceRemoved {
                device_id,
                signer,
                signature,
            } => {
                if *signer != peer_id
                    || !verify_device_removed(*signer, *device_id, env.hlc, signature)
                {
                    return Err(MailboxError::CryptoMismatch);
                }
                let target = if *device_id == self.inner.local_id {
                    *signer
                } else {
                    *device_id
                };
                RemoteOpMutation::DeviceRemoved { device_id: target }
            }
        };

        let local_sort_cap = Hlc::new(
            now_ms.min(orava_core::MAX_PHYSICAL_MS),
            orava_core::MAX_LOGICAL,
        )
        .unwrap_or(Hlc::MAX);

        let _applied = self
            .inner
            .store
            .apply_remote_op_capped(
                env.origin,
                env.seq,
                env.hlc,
                raw_bytes,
                mutation,
                local_sort_cap,
            )
            .await?;

        let mut clock = self
            .inner
            .clock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let _ = clock.observe(env.hlc, now_ms);

        Ok(())
    }

    async fn fetch_device_head(
        &self,
        device_id: DeviceId,
    ) -> Result<Option<DeviceHead>, MailboxError> {
        let key = self.head_object_key(device_id);
        let aad = self.inner.crypto.head_aad(device_id);
        let Some(cipher) = self
            .inner
            .object_store
            .get_object(&key, RequestClass::Small)
            .await?
        else {
            return Ok(None);
        };
        let plain = self.inner.crypto.open_ops(&cipher, &aad)?;
        let head: DeviceHead =
            serde_json::from_slice(&plain).map_err(|e| MailboxError::Codec(e.to_string()))?;
        if head.version != HEAD_VERSION {
            return Err(MailboxError::Codec(format!(
                "unsupported mailbox head version {}",
                head.version
            )));
        }
        Ok(Some(head))
    }

    async fn put_device_head(&self, head: &DeviceHead) -> Result<(), MailboxError> {
        let key = self.head_object_key(self.inner.local_id);
        let aad = self.inner.crypto.head_aad(self.inner.local_id);
        let plain = serde_json::to_vec(head).map_err(|e| MailboxError::Codec(e.to_string()))?;
        let sealed = self.inner.crypto.seal_ops(&plain, &aad)?;
        self.inner
            .object_store
            .put_object(&key, sealed, RequestClass::Small)
            .await
    }

    async fn load_pushed_seq(&self) -> Result<u64, MailboxError> {
        let saved_fp = self
            .inner
            .store
            .get_setting(SETTING_TARGET_FINGERPRINT)
            .await?;
        if saved_fp.as_deref() != Some(self.inner.target_fingerprint.as_str()) {
            return Ok(0);
        }
        let raw = self.inner.store.get_setting(SETTING_PUSHED_SEQ).await?;
        Ok(raw.and_then(|s| s.parse::<u64>().ok()).unwrap_or(0))
    }

    async fn save_pushed_seq(&self, seq: u64) -> Result<(), MailboxError> {
        self.inner
            .store
            .set_setting(
                SETTING_TARGET_FINGERPRINT,
                self.inner.target_fingerprint.clone(),
            )
            .await?;
        self.inner
            .store
            .set_setting(SETTING_PUSHED_SEQ, seq.to_string())
            .await?;
        Ok(())
    }

    fn enter_syncing(&self) -> SyncingGuard<'_> {
        self.inner.syncing.store(true, Ordering::Release);
        SyncingGuard {
            flag: &self.inner.syncing,
        }
    }

    fn heads_prefix(&self) -> String {
        format!(
            "{}{}/heads/",
            self.inner.prefix,
            self.inner.crypto.group_id()
        )
    }

    fn head_object_key(&self, device_id: DeviceId) -> String {
        format!(
            "{}{}/heads/{}.json.enc",
            self.inner.prefix,
            self.inner.crypto.group_id(),
            device_id.to_hex()
        )
    }

    fn ops_device_prefix(&self, device_id: DeviceId) -> String {
        format!(
            "{}{}/ops/{}/",
            self.inner.prefix,
            self.inner.crypto.group_id(),
            device_id.to_hex()
        )
    }

    fn ops_object_key(&self, device_id: DeviceId, seq_from: u64, seq_to: u64) -> String {
        format!(
            "{}{}/ops/{}/{seq_from:012}-{seq_to:012}.bin",
            self.inner.prefix,
            self.inner.crypto.group_id(),
            device_id.to_hex()
        )
    }

    fn blob_object_key(&self, blob_key: &str) -> String {
        format!(
            "{}{}/blobs/{blob_key}.bin",
            self.inner.prefix,
            self.inner.crypto.group_id()
        )
    }

    fn probe_object_key(&self, probe_id: &str) -> String {
        format!(
            "{}{}/probes/{probe_id}.bin",
            self.inner.prefix,
            self.inner.crypto.group_id()
        )
    }
}

fn parse_head_device_id(key: &str, heads_prefix: &str) -> Option<DeviceId> {
    let rest = key.strip_prefix(heads_prefix)?;
    let hex = rest.strip_suffix(".json.enc")?;
    DeviceId::from_hex(hex)
}

fn parse_ops_seq_range(key: &str, ops_prefix: &str) -> Option<(u64, u64)> {
    let rest = key.strip_prefix(ops_prefix)?;
    let stem = rest.strip_suffix(".bin")?;
    let (from_s, to_s) = stem.split_once('-')?;
    let from = from_s.parse::<u64>().ok()?;
    let to = to_s.parse::<u64>().ok()?;
    (from > 0 && to >= from).then_some((from, to))
}
