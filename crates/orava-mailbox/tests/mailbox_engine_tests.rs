#![allow(clippy::unwrap_used)]
//! 离线加密信箱端到端同步与弱网/故障注入集成测试（基于内存 `FakeObjectStore`）。

use std::collections::{BTreeMap, VecDeque};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use orava_core::{ClipId, ContentHash, DeviceId, Format, Hlc, HlcClock, Kind, PreparedClip};
use orava_mailbox::{
    BACKOFF_SCHEDULE_SECS, BoxFuture, MailboxConfig, MailboxEngine, MailboxError,
    MailboxObjectStore, MailboxRunState, ObjectMeta, RequestClass, SETTING_PUSHED_SEQ,
};
use orava_store::{DeviceRecord, PageQuery, Store, SyncMode};
use orava_sync::{DeviceIdentity, GroupKey, MemoryNetwork, SyncConfig, SyncEngine, Transport};
use tempfile::tempdir;
use tokio::sync::Notify;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum FaultOp {
    Put,
    Get,
    Head,
    Delete,
    List,
}

#[derive(Clone)]
struct FaultRule {
    op: FaultOp,
    key_contains: String,
    make_error: fn() -> MailboxError,
}

#[derive(Default)]
struct FakeState {
    objects: BTreeMap<String, Vec<u8>>,
    faults: VecDeque<FaultRule>,
    call_count: usize,
    put_block: Option<(Arc<Notify>, Arc<Notify>)>,
}

#[derive(Clone, Default)]
struct FakeObjectStore {
    state: Arc<Mutex<FakeState>>,
    total_calls: Arc<AtomicUsize>,
}

impl FakeObjectStore {
    fn inject_once(&self, op: FaultOp, key_contains: &str, make_error: fn() -> MailboxError) {
        let mut s = self.state.lock().unwrap();
        s.faults.push_back(FaultRule {
            op,
            key_contains: key_contains.to_owned(),
            make_error,
        });
    }

    fn take_fault(&self, op: FaultOp, key: &str) -> Result<(), MailboxError> {
        self.total_calls.fetch_add(1, Ordering::SeqCst);
        let mut s = self.state.lock().unwrap();
        s.call_count += 1;
        if let Some(pos) = s
            .faults
            .iter()
            .position(|r| r.op == op && key.contains(&r.key_contains))
        {
            let rule = s.faults.remove(pos).unwrap();
            return Err((rule.make_error)());
        }
        Ok(())
    }

    fn keys(&self) -> Vec<String> {
        self.state.lock().unwrap().objects.keys().cloned().collect()
    }

    fn calls(&self) -> usize {
        self.total_calls.load(Ordering::SeqCst)
    }

    fn block_next_put(&self) -> (Arc<Notify>, Arc<Notify>) {
        let entered = Arc::new(Notify::new());
        let release = Arc::new(Notify::new());
        self.state.lock().unwrap().put_block = Some((Arc::clone(&entered), Arc::clone(&release)));
        (entered, release)
    }
}

impl MailboxObjectStore for FakeObjectStore {
    fn put_object<'a>(
        &'a self,
        key: &'a str,
        bytes: Vec<u8>,
        _class: RequestClass,
    ) -> BoxFuture<'a, Result<(), MailboxError>> {
        Box::pin(async move {
            let block = self.state.lock().unwrap().put_block.take();
            if let Some((entered, release)) = block {
                entered.notify_one();
                release.notified().await;
            }
            self.take_fault(FaultOp::Put, key)?;
            self.state
                .lock()
                .unwrap()
                .objects
                .insert(key.to_owned(), bytes);
            Ok(())
        })
    }

    fn get_object<'a>(
        &'a self,
        key: &'a str,
        _class: RequestClass,
    ) -> BoxFuture<'a, Result<Option<Vec<u8>>, MailboxError>> {
        Box::pin(async move {
            self.take_fault(FaultOp::Get, key)?;
            Ok(self.state.lock().unwrap().objects.get(key).cloned())
        })
    }

    fn head_object<'a>(
        &'a self,
        key: &'a str,
        _class: RequestClass,
    ) -> BoxFuture<'a, Result<Option<ObjectMeta>, MailboxError>> {
        Box::pin(async move {
            self.take_fault(FaultOp::Head, key)?;
            let meta = self
                .state
                .lock()
                .unwrap()
                .objects
                .get(key)
                .map(|b| ObjectMeta {
                    key: key.to_owned(),
                    size: u64::try_from(b.len()).unwrap_or(0),
                    last_modified_ms: None,
                });
            Ok(meta)
        })
    }

    fn delete_object<'a>(&'a self, key: &'a str) -> BoxFuture<'a, Result<(), MailboxError>> {
        Box::pin(async move {
            self.take_fault(FaultOp::Delete, key)?;
            self.state.lock().unwrap().objects.remove(key);
            Ok(())
        })
    }

    fn list_prefix<'a>(
        &'a self,
        prefix: &'a str,
    ) -> BoxFuture<'a, Result<Vec<ObjectMeta>, MailboxError>> {
        Box::pin(async move {
            self.take_fault(FaultOp::List, prefix)?;
            let items = self
                .state
                .lock()
                .unwrap()
                .objects
                .iter()
                .filter(|(k, _)| k.starts_with(prefix))
                .map(|(k, v)| ObjectMeta {
                    key: k.clone(),
                    size: u64::try_from(v.len()).unwrap_or(0),
                    last_modified_ms: None,
                })
                .collect();
            Ok(items)
        })
    }
}

struct TestNode {
    _dir: tempfile::TempDir,
    identity: DeviceIdentity,
    store: Store,
    clock: Arc<Mutex<HlcClock>>,
    sync: SyncEngine,
}

impl TestNode {
    fn new(name: &str) -> Self {
        let dir = tempdir().unwrap();
        let store = Store::open(dir.path()).unwrap();
        let identity = DeviceIdentity::generate();
        let clock = Arc::new(Mutex::new(HlcClock::default()));
        let sync = SyncEngine::new(
            identity.clone(),
            name,
            "windows",
            store.clone(),
            Arc::clone(&clock),
            SyncConfig::default(),
        );
        Self {
            _dir: dir,
            identity,
            store,
            clock,
            sync,
        }
    }

    fn device_id(&self) -> DeviceId {
        self.identity.device_id()
    }

    async fn trust_peer(&self, peer: &TestNode, mode: SyncMode) {
        self.store
            .upsert_device(DeviceRecord {
                device_id: peer.device_id(),
                name: peer.sync.local_device_info().name,
                platform: "windows".to_owned(),
                trusted: true,
                sync_mode: mode,
                added_by: Some(self.device_id()),
                added_hlc: Some(Hlc::new(1_000, 0).unwrap()),
                last_seen_ms: None,
                last_direct_addrs: Vec::new(),
                last_relay_url: None,
                manual_direct_addrs: Vec::new(),
            })
            .await
            .unwrap();
    }

    async fn record_text(&self, text: &str, now_ms: u64) -> ClipId {
        let hlc = self.clock.lock().unwrap().tick(now_ms).unwrap();
        let bytes = text.as_bytes().to_vec();
        let hash = ContentHash::compute(&bytes);
        let id = ClipId::new_v7(now_ms);
        let clip = PreparedClip {
            id,
            content_hash: hash,
            origin_device: self.device_id(),
            created_hlc: hlc,
            kind: Kind::Text,
            preview_text: text.to_owned(),
            source_app: Some("notepad.exe".to_owned()),
            total_size: u64::try_from(bytes.len()).unwrap_or(0),
            formats: vec![Format::new("text/plain", bytes)],
        };
        let _inserted = self.store.insert(clip.clone()).await.unwrap();
        self.sync.record_local_clip(&clip).await.unwrap();
        id
    }

    async fn record_image(&self, png_bytes: Vec<u8>, now_ms: u64) -> (ClipId, ContentHash) {
        let hlc = self.clock.lock().unwrap().tick(now_ms).unwrap();
        let hash = ContentHash::compute(&png_bytes);
        let id = ClipId::new_v7(now_ms);
        let clip = PreparedClip {
            id,
            content_hash: hash,
            origin_device: self.device_id(),
            created_hlc: hlc,
            kind: Kind::Image,
            preview_text: String::new(),
            source_app: Some("snip.exe".to_owned()),
            total_size: u64::try_from(png_bytes.len()).unwrap_or(0),
            formats: vec![Format::new("image/png", png_bytes)],
        };
        let _inserted = self.store.insert(clip.clone()).await.unwrap();
        self.sync.record_local_clip(&clip).await.unwrap();
        (id, hash)
    }

    fn mailbox(
        &self,
        cfg: MailboxConfig,
        group_key: &GroupKey,
        cloud: Arc<FakeObjectStore>,
    ) -> MailboxEngine {
        MailboxEngine::new(
            self.device_id(),
            self.store.clone(),
            Arc::clone(&self.clock),
            cfg,
            group_key,
            cloud,
        )
        .unwrap()
    }
}

fn default_test_config() -> MailboxConfig {
    MailboxConfig::cloudflare_r2("0123456789abcdef0123456789abcdef", "orava-test-bucket")
}

#[tokio::test]
async fn test_connection_probe_creates_verifies_and_cleans_up() {
    let node = TestNode::new("dev-a");
    let cloud = Arc::new(FakeObjectStore::default());
    let group_key = GroupKey::generate();
    let mailbox = node.mailbox(default_test_config(), &group_key, Arc::clone(&cloud));

    let latency_ms = mailbox.test_connection().await.unwrap();
    assert!(latency_ms < 5_000);
    // 探针测试后必须已删除，云端零残留
    assert!(cloud.keys().is_empty());

    // 注入 403 -> 返回 AuthFailed 且不可通过
    cloud.inject_once(FaultOp::Put, "/probes/", || MailboxError::AuthFailed);
    assert!(matches!(
        mailbox.test_connection().await,
        Err(MailboxError::AuthFailed)
    ));
}

#[tokio::test]
async fn two_devices_offline_sync_then_p2p_has_zero_duplicates() {
    let dev_a = TestNode::new("company-pc");
    let dev_b = TestNode::new("home-laptop");
    dev_a.trust_peer(&dev_b, SyncMode::Both).await;
    dev_b.trust_peer(&dev_a, SyncMode::Both).await;

    let cloud = Arc::new(FakeObjectStore::default());
    let group_key = GroupKey::generate();
    let cfg = default_test_config();
    let mb_a = dev_a.mailbox(cfg.clone(), &group_key, Arc::clone(&cloud));
    let mb_b = dev_b.mailbox(cfg, &group_key, Arc::clone(&cloud));

    // A 离线复制文字 + 大于 64KB 的图片（触发 Blob 存储）
    dev_a.record_text("hello from office", 10_000).await;
    let img_bytes = vec![0x89u8; 80 * 1024];
    let (img_clip_id, img_hash) = dev_a.record_image(img_bytes.clone(), 11_000).await;

    let push = mb_a.push_pending(12_000).await.unwrap();
    assert_eq!(push.pushed_ops, 2);
    assert_eq!(push.uploaded_blobs, 1);
    assert_eq!(push.deferred_blobs, 0);

    // 验证云端没有明文剪贴板内容，也没有明文 content_hash
    for (k, v) in &cloud.state.lock().unwrap().objects {
        assert!(!k.contains(&img_hash.to_hex()));
        assert!(!v.windows(17).any(|w| w == b"hello from office"));
    }

    // B 回家开机后从信箱拉取
    let pull = mb_b.pull_remote(20_000).await.unwrap();
    assert_eq!(pull.pulled_ops, 2);
    assert_eq!(pull.downloaded_blobs, 1);

    let b_clips = dev_b
        .store
        .page(PageQuery {
            limit: 20,
            ..PageQuery::default()
        })
        .await
        .unwrap();
    assert_eq!(b_clips.items.len(), 2);
    assert!(
        b_clips
            .items
            .iter()
            .any(|c| c.preview_text == "hello from office")
    );
    let b_img = dev_b.store.get(img_clip_id).await.unwrap();
    assert_eq!(b_img.formats[0].bytes, img_bytes);

    // 两台设备随后连上 P2P（共享同一 Store 和版本向量），验证零重复
    let net = MemoryNetwork::new();
    let t_a = net.register(dev_a.device_id(), dev_a.store.clone());
    let t_b = net.register(dev_b.device_id(), dev_b.store.clone());
    let sync_b_handle = dev_b.sync.clone();
    let tb_clone = Arc::clone(&t_b);
    let server = tokio::spawn(async move {
        let session = tb_clone.accept().await.unwrap();
        let _ = sync_b_handle.handle_session(session, tb_clone, false).await;
    });
    let applied_p2p = dev_a
        .sync
        .sync_once_with_peer(t_a, dev_b.device_id())
        .await
        .unwrap();
    assert_eq!(applied_p2p, 0);
    server.abort();

    let b_clips_after_p2p = dev_b
        .store
        .page(PageQuery {
            limit: 20,
            ..PageQuery::default()
        })
        .await
        .unwrap();
    assert_eq!(b_clips_after_p2p.items.len(), 2);
}

#[tokio::test]
async fn strict_three_step_atomicity_never_advances_cursor_on_partial_failure() {
    let dev_a = TestNode::new("dev-a");
    let cloud = Arc::new(FakeObjectStore::default());
    let group_key = GroupKey::generate();
    let mb_a = dev_a.mailbox(default_test_config(), &group_key, Arc::clone(&cloud));

    dev_a.record_image(vec![0x5Au8; 70 * 1024], 10_000).await;

    // 故障 1：Blob 上传成功，但 Ops 批次 PUT 失败 -> 游标绝不推进，Head 不更新
    cloud.inject_once(FaultOp::Put, "/ops/", || MailboxError::ServerError(503));
    assert!(matches!(
        mb_a.push_pending(11_000).await,
        Err(MailboxError::ServerError(503))
    ));
    assert_eq!(
        dev_a.store.get_setting(SETTING_PUSHED_SEQ).await.unwrap(),
        None
    );
    assert_eq!(mb_a.status(11_000).await.unwrap().pending_ops_count, 1);

    // 故障 2：Ops 批次 PUT 成功，但 Head PUT 失败 -> 游标依然绝不推进
    cloud.inject_once(FaultOp::Put, "/heads/", || MailboxError::Timeout);
    assert!(matches!(
        mb_a.push_pending(12_000).await,
        Err(MailboxError::Timeout)
    ));
    assert_eq!(
        dev_a.store.get_setting(SETTING_PUSHED_SEQ).await.unwrap(),
        None
    );
    assert_eq!(mb_a.status(12_000).await.unwrap().pending_ops_count, 1);

    // 恢复后重试：3 步全部成功，游标推进到 1，待上传归零
    let summary = mb_a.push_pending(13_000).await.unwrap();
    assert_eq!(summary.pushed_ops, 1);
    assert_eq!(
        dev_a
            .store
            .get_setting(SETTING_PUSHED_SEQ)
            .await
            .unwrap()
            .as_deref(),
        Some("1")
    );
    assert_eq!(mb_a.status(13_000).await.unwrap().pending_ops_count, 0);
}

#[tokio::test]
async fn large_image_timeout_or_oversize_does_not_block_text_delivery() {
    let dev_a = TestNode::new("dev-a");
    let dev_b = TestNode::new("dev-b");
    dev_a.trust_peer(&dev_b, SyncMode::Both).await;
    dev_b.trust_peer(&dev_a, SyncMode::Both).await;

    let cloud = Arc::new(FakeObjectStore::default());
    let group_key = GroupKey::generate();

    // 场景 1：图片上传超时，但文字和图片元数据 ops 照常成功推送，游标推进
    let mut cfg_timeout = default_test_config();
    cfg_timeout.auto_fetch_blob_max_bytes = 256 * 1024;
    let mb_a = dev_a.mailbox(cfg_timeout.clone(), &group_key, Arc::clone(&cloud));
    let mb_b = dev_b.mailbox(cfg_timeout, &group_key, Arc::clone(&cloud));

    dev_a.record_text("urgent text", 10_000).await;
    let img_bytes = vec![0xABu8; 90 * 1024];
    let (_clip_id, img_hash) = dev_a.record_image(img_bytes.clone(), 11_000).await;

    cloud.inject_once(FaultOp::Put, "/blobs/", || MailboxError::Timeout);
    let pushed = mb_a.push_pending(12_000).await.unwrap();
    assert_eq!(pushed.pushed_ops, 2);
    assert_eq!(pushed.uploaded_blobs, 0);
    assert_eq!(pushed.deferred_blobs, 1);
    assert_eq!(mb_a.status(12_000).await.unwrap().pending_ops_count, 0);

    // B 拉取：立刻拿到文字，图片标记为缺失 (present=0)
    let pulled = mb_b.pull_remote(15_000).await.unwrap();
    assert_eq!(pulled.pulled_ops, 2);
    assert_eq!(pulled.downloaded_blobs, 0);
    let missing = dev_b.store.missing_blobs(10).await.unwrap();
    assert_eq!(missing.len(), 1);
    assert_eq!(missing[0].0, img_hash);

    // 后续网络好转：A 按需补传该图片，B 通过 fetch_blob_by_hash 补拉成功
    assert!(mb_a.upload_blob_by_hash(img_hash).await.unwrap());
    assert!(mb_b.fetch_blob_by_hash(img_hash).await.unwrap());
    assert!(dev_b.store.missing_blobs(10).await.unwrap().is_empty());
    assert_eq!(
        dev_b.store.read_blob(img_hash).await.unwrap().unwrap(),
        img_bytes
    );

    // 场景 2：单张图片超过 auto_fetch_blob_max_bytes 上限，同样跳过上传而不阻塞文字
    let mut cfg_small_cap = default_test_config();
    cfg_small_cap.auto_fetch_blob_max_bytes = 70 * 1024;
    let mb_a_cap = dev_a.mailbox(cfg_small_cap, &group_key, Arc::clone(&cloud));
    dev_a.record_text("after oversize", 20_000).await;
    dev_a.record_image(vec![0xCDu8; 100 * 1024], 21_000).await;
    let pushed2 = mb_a_cap.push_pending(22_000).await.unwrap();
    assert_eq!(pushed2.pushed_ops, 2);
    assert_eq!(pushed2.uploaded_blobs, 0);
    assert_eq!(pushed2.deferred_blobs, 1);
}

#[tokio::test]
async fn interrupted_multi_batch_pull_resumes_cleanly_without_duplicates() {
    let dev_a = TestNode::new("dev-a");
    let dev_b = TestNode::new("dev-b");
    dev_a.trust_peer(&dev_b, SyncMode::Both).await;
    dev_b.trust_peer(&dev_a, SyncMode::Both).await;

    let cloud = Arc::new(FakeObjectStore::default());
    let group_key = GroupKey::generate();
    let cfg = default_test_config();
    let mb_a = dev_a.mailbox(cfg.clone(), &group_key, Arc::clone(&cloud));
    let mb_b = dev_b.mailbox(cfg, &group_key, Arc::clone(&cloud));

    // 生成 130 条记录，按 MAX_OPS_BATCH_COUNT=64 自动拆为 3 批（1-64, 65-128, 129-130）
    for i in 1..=130_u64 {
        dev_a
            .record_text(&format!("batch-item-{i:03}"), 10_000 + i)
            .await;
    }
    let pushed = mb_a.push_pending(20_000).await.unwrap();
    assert_eq!(pushed.pushed_ops, 130);

    // 注入第 2 批拉取中途断网
    cloud.inject_once(FaultOp::Get, "000000000065-000000000128.bin", || {
        MailboxError::NetworkTransient("connection reset".into())
    });
    assert!(matches!(
        mb_b.pull_remote(21_000).await,
        Err(MailboxError::NetworkTransient(_))
    ));
    // 第 1 批（64 条）已落库推进版本向量
    assert_eq!(
        dev_b
            .store
            .version_vector()
            .await
            .unwrap()
            .get(&dev_a.device_id()),
        Some(&64)
    );
    assert_eq!(dev_b.store.count().await.unwrap(), 64);

    // 网络恢复后断点续拉：只补拉剩余 66 条，最终总数 130，零重复
    let resumed = mb_b.pull_remote(22_000).await.unwrap();
    assert_eq!(resumed.pulled_ops, 66);
    assert_eq!(dev_b.store.count().await.unwrap(), 130);
    assert_eq!(
        dev_b
            .store
            .version_vector()
            .await
            .unwrap()
            .get(&dev_a.device_id()),
        Some(&130)
    );
}

#[tokio::test]
async fn circuit_breaker_stops_auto_retry_and_transient_errors_follow_backoff_schedule() {
    let dev_a = TestNode::new("dev-a");
    let dev_b = TestNode::new("dev-b");
    dev_a.trust_peer(&dev_b, SyncMode::Both).await;
    dev_b.trust_peer(&dev_a, SyncMode::Both).await;

    let cloud = Arc::new(FakeObjectStore::default());
    let group_key = GroupKey::generate();
    let mb_a = dev_a.mailbox(default_test_config(), &group_key, Arc::clone(&cloud));
    dev_a.record_text("backoff-test", 1_000).await;

    // 1. 临时错误严格遵循 15s → 45s → 120s → 300s → 900s 退避阶梯
    let mut now = 100_000u64;
    for (idx, &expected_secs) in BACKOFF_SCHEDULE_SECS.iter().enumerate() {
        let err_fn: fn() -> MailboxError = match idx % 3 {
            0 => || MailboxError::ServerError(500),
            1 => || MailboxError::Timeout,
            _ => || MailboxError::RateLimited,
        };
        cloud.inject_once(FaultOp::Get, "/heads/", err_fn);
        let res = mb_a.sync_auto(now).await;
        assert!(res.is_err());

        let status = mb_a.status(now).await.unwrap();
        assert_eq!(status.state, MailboxRunState::Backoff);
        assert!(!status.circuit_broken);
        assert_eq!(status.next_retry_ms, Some(now + expected_secs * 1_000));

        // 退避窗口内调用 sync_auto 绝不发起网络请求
        let calls_before = cloud.calls();
        assert_eq!(mb_a.sync_auto(now + 1_000).await.unwrap(), None);
        assert_eq!(cloud.calls(), calls_before);

        now += expected_secs * 1_000;
    }

    // 超出阶梯上限后封顶在 900s（15 分钟）
    cloud.inject_once(FaultOp::Get, "/heads/", || MailboxError::ServerError(502));
    assert!(mb_a.sync_auto(now).await.is_err());
    assert_eq!(
        mb_a.backoff_snapshot().next_retry_ms,
        Some(now + 900 * 1_000)
    );

    // 手动重置退避后立即允许同步
    mb_a.reset_backoff();
    assert_eq!(mb_a.backoff_snapshot().next_retry_ms, None);

    // 2. 硬错误 403 立即触发熔断，后续 sync_auto 永不发起请求直到测通或重置
    cloud.inject_once(FaultOp::Get, "/heads/", || MailboxError::AuthFailed);
    assert!(matches!(
        mb_a.sync_auto(now + 1_000).await,
        Err(MailboxError::AuthFailed)
    ));
    let broken_status = mb_a.status(now + 1_000).await.unwrap();
    assert!(broken_status.circuit_broken);
    assert_eq!(broken_status.state, MailboxRunState::CircuitBroken);
    assert_eq!(
        broken_status.last_error_code.as_deref(),
        Some("mailbox_auth_failed")
    );

    let calls_before = cloud.calls();
    // 即使过了很久也不会自动重试
    assert_eq!(mb_a.sync_auto(now + 10_000_000).await.unwrap(), None);
    assert_eq!(cloud.calls(), calls_before);

    // test_connection 通过后自动解除熔断
    mb_a.test_connection().await.unwrap();
    assert!(!mb_a.backoff_snapshot().circuit_broken);

    // 3. 404 BucketNotFound 同样立即熔断
    cloud.inject_once(FaultOp::Get, "/heads/", || MailboxError::BucketNotFound);
    assert!(matches!(
        mb_a.sync_auto(now + 2_000).await,
        Err(MailboxError::BucketNotFound)
    ));
    assert!(mb_a.backoff_snapshot().circuit_broken);
    mb_a.reset_circuit_breaker();

    // 4. 先由 A 成功推送，再用错误 GroupKey 构造的 B 模拟解密失败（篡改组密钥）-> CryptoMismatch 熔断
    mb_a.push_pending(now + 3_000).await.unwrap();
    // 篡改云端 A 的 head 密文模拟错误密钥场景
    {
        let mut s = cloud.state.lock().unwrap();
        for (k, v) in s.objects.iter_mut() {
            if k.contains("/heads/") {
                let last = v.len() - 1;
                v[last] ^= 0xFF;
            }
        }
    }
    let mb_b = dev_b.mailbox(default_test_config(), &group_key, Arc::clone(&cloud));
    assert!(matches!(
        mb_b.sync_auto(now + 4_000).await,
        Err(MailboxError::CryptoMismatch)
    ));
    assert!(mb_b.backoff_snapshot().circuit_broken);
    assert_eq!(
        mb_b.backoff_snapshot().last_error_code,
        Some("mailbox_group_key_mismatch")
    );
}

#[tokio::test]
async fn single_flight_prevents_concurrent_upload_storms() {
    let dev_a = TestNode::new("dev-a");
    let cloud = Arc::new(FakeObjectStore::default());
    let group_key = GroupKey::generate();
    let mb_a = dev_a.mailbox(default_test_config(), &group_key, Arc::clone(&cloud));

    dev_a.record_text("single-flight-clip", 1_000).await;
    let (entered, release) = cloud.block_next_put();

    let mb1 = mb_a.clone();
    let task1 = tokio::spawn(async move { mb1.sync_auto(2_000).await });
    entered.notified().await;

    // 第一路正在上传时，状态为 Syncing，第二路并发 sync_auto 直接跳过
    assert_eq!(
        mb_a.status(2_000).await.unwrap().state,
        MailboxRunState::Syncing
    );
    let skipped = mb_a.sync_auto(2_000).await.unwrap();
    assert_eq!(skipped, None);

    release.notify_one();
    let res1 = task1.await.unwrap().unwrap().unwrap();
    assert_eq!(res1.pushed_ops, 1);
    assert_eq!(
        mb_a.status(2_000).await.unwrap().state,
        MailboxRunState::Idle
    );
}

#[tokio::test]
async fn prune_expired_only_deletes_local_old_batches_never_other_devices_or_local_db() {
    let dev_a = TestNode::new("dev-a");
    let dev_b = TestNode::new("dev-b");
    dev_a.trust_peer(&dev_b, SyncMode::Both).await;
    dev_b.trust_peer(&dev_a, SyncMode::Both).await;

    let cloud = Arc::new(FakeObjectStore::default());
    let group_key = GroupKey::generate();
    let mut cfg = default_test_config();
    cfg.retention_days = 30;
    let mb_a = dev_a.mailbox(cfg.clone(), &group_key, Arc::clone(&cloud));
    let mb_b = dev_b.mailbox(cfg, &group_key, Arc::clone(&cloud));

    const DAY_MS: u64 = 86_400_000;
    let t0 = 1_700_000_000_000u64;

    // Day 0：A 与 B 各自推送一批旧记录
    dev_a.record_text("a-old-batch", t0).await;
    mb_a.push_pending(t0).await.unwrap();
    dev_b.record_text("b-old-batch", t0).await;
    mb_b.push_pending(t0).await.unwrap();

    // Day 20：A 推送一批新记录
    dev_a.record_text("a-fresh-batch", t0 + 20 * DAY_MS).await;
    mb_a.push_pending(t0 + 20 * DAY_MS).await.unwrap();

    // Day 35：A 执行 30 天过期清理
    let pruned = mb_a.prune_expired(t0 + 35 * DAY_MS).await.unwrap();
    assert_eq!(pruned, 1);

    let keys = cloud.keys();
    let a_hex = dev_a.device_id().to_hex();
    let b_hex = dev_b.device_id().to_hex();
    // A 的第 1 批（seq 1-1）已删除，A 的第 2 批（seq 2-2）仍保留
    assert!(
        !keys
            .iter()
            .any(|k| k.contains(&format!("/ops/{a_hex}/000000000001-000000000001.bin")))
    );
    assert!(
        keys.iter()
            .any(|k| k.contains(&format!("/ops/{a_hex}/000000000002-000000000002.bin")))
    );
    // B 的云端旧批次完好无损
    assert!(
        keys.iter()
            .any(|k| k.contains(&format!("/ops/{b_hex}/000000000001-000000000001.bin")))
    );
    // A 本机 SQLite 两条历史记录均完好无损
    assert_eq!(dev_a.store.count().await.unwrap(), 2);
}

#[tokio::test]
async fn untrusted_and_send_only_peers_are_skipped_on_pull() {
    let dev_a = TestNode::new("dev-a");
    let dev_b = TestNode::new("dev-b");
    let dev_c = TestNode::new("dev-c");

    // B 仅将 A 设为 Send（不允许接收），且未信任 C
    dev_b.trust_peer(&dev_a, SyncMode::Send).await;

    let cloud = Arc::new(FakeObjectStore::default());
    let group_key = GroupKey::generate();
    let cfg = default_test_config();
    let mb_a = dev_a.mailbox(cfg.clone(), &group_key, Arc::clone(&cloud));
    let mb_b = dev_b.mailbox(cfg.clone(), &group_key, Arc::clone(&cloud));
    let mb_c = dev_c.mailbox(cfg, &group_key, Arc::clone(&cloud));

    dev_a.record_text("from-a", 10_000).await;
    mb_a.push_pending(10_000).await.unwrap();
    dev_c.record_text("from-untrusted-c", 11_000).await;
    mb_c.push_pending(11_000).await.unwrap();

    let pulled = mb_b.pull_remote(12_000).await.unwrap();
    assert_eq!(pulled.pulled_ops, 0);
    assert_eq!(dev_b.store.count().await.unwrap(), 0);
}

#[tokio::test]
async fn changing_target_bucket_resets_pushed_cursor_automatically() {
    let dev_a = TestNode::new("dev-a");
    let cloud1 = Arc::new(FakeObjectStore::default());
    let cloud2 = Arc::new(FakeObjectStore::default());
    let group_key = GroupKey::generate();

    let cfg1 = MailboxConfig::cloudflare_r2("0123456789abcdef0123456789abcdef", "bucket-one");
    let cfg2 = MailboxConfig::cloudflare_r2("0123456789abcdef0123456789abcdef", "bucket-two");

    let mb1 = dev_a.mailbox(cfg1, &group_key, Arc::clone(&cloud1));
    dev_a.record_text("first-bucket-clip", 10_000).await;
    assert_eq!(mb1.push_pending(11_000).await.unwrap().pushed_ops, 1);
    assert_eq!(mb1.status(11_000).await.unwrap().pending_ops_count, 0);

    // 切换到新 Bucket 后，目标指纹变化，待投放计数自动重置为 1 并重推到新 Bucket
    let mb2 = dev_a.mailbox(cfg2, &group_key, Arc::clone(&cloud2));
    assert_eq!(mb2.status(12_000).await.unwrap().pending_ops_count, 1);
    assert_eq!(mb2.push_pending(12_000).await.unwrap().pushed_ops, 1);
    assert!(!cloud2.keys().is_empty());
}
