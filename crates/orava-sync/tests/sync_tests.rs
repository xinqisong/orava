#![allow(clippy::unwrap_used)]

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use orava_core::{CaptureContext, CaptureOutcome, ContentHash, Format, HlcClock, RawClip, prepare};
use orava_store::{INLINE_THRESHOLD_BYTES, PageQuery, Store};
use orava_sync::{
    ApplyOutcome, DeviceIdentity, MemoryNetwork, MetaField, PairingInvite, SyncConfig, SyncEngine,
    SyncError, SyncEvent, Transport, compute_pairing_mac, random_challenge_nonce,
    verify_pairing_mac,
};
use proptest::prelude::*;
use tempfile::TempDir;

struct TestNode {
    _dir: TempDir,
    engine: SyncEngine,
    capture_ctx: Arc<Mutex<CaptureContext>>,
    transport: Arc<dyn Transport>,
}

impl TestNode {
    fn new(name: &str, net: &MemoryNetwork, config: SyncConfig) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path()).unwrap();
        let identity = DeviceIdentity::generate();
        let clock = Arc::new(Mutex::new(HlcClock::default()));
        let capture_ctx = Arc::new(Mutex::new(CaptureContext::new(identity.device_id())));
        let transport: Arc<dyn Transport> = net.register(identity.device_id(), store.clone());
        let engine = SyncEngine::new(identity, name, "test", store, clock, config);
        Self {
            _dir: dir,
            engine,
            capture_ctx,
            transport,
        }
    }

    async fn copy_text(&self, text: &str, now_ms: u64) -> Option<orava_core::ClipId> {
        let raw = RawClip {
            formats: vec![Format::text(text)],
            source_app: Some("TestApp".to_owned()),
            is_sensitive: false,
            captured_at_ms: now_ms,
        };
        let outcome = {
            let mut ctx = self.capture_ctx.lock().unwrap();
            prepare(raw, &mut ctx)
        };
        match outcome {
            CaptureOutcome::Skip(_) => None,
            CaptureOutcome::New(prepared) => {
                let inserted = self.engine.store().insert(prepared.clone()).await.unwrap();
                if inserted.deduped {
                    let touched = prepared.created_hlc.to_i64().to_be_bytes().to_vec();
                    self.engine
                        .record_local_meta(
                            inserted.summary.id,
                            MetaField::Touched,
                            touched,
                            prepared.created_hlc,
                        )
                        .await
                        .unwrap();
                } else {
                    self.engine.record_local_clip(&prepared).await.unwrap();
                }
                Some(inserted.summary.id)
            }
        }
    }

    async fn set_pinned(&self, id: orava_core::ClipId, pinned: bool, now_ms: u64) {
        let hlc = self.capture_ctx.lock().unwrap().clock.tick(now_ms).unwrap();
        self.engine
            .store()
            .set_pinned(id, pinned, hlc, self.engine.local_id())
            .await
            .unwrap();
        self.engine
            .record_local_meta(id, MetaField::Pinned, vec![u8::from(pinned)], hlc)
            .await
            .unwrap();
    }

    async fn delete_clip(&self, id: orava_core::ClipId, now_ms: u64) {
        let hlc = self.capture_ctx.lock().unwrap().clock.tick(now_ms).unwrap();
        self.engine
            .store()
            .tombstone_delete(id, hlc, self.engine.local_id())
            .await
            .unwrap();
        self.engine
            .record_local_meta(id, MetaField::Deleted, vec![1], hlc)
            .await
            .unwrap();
    }
}

async fn pair_bidirectional(a: &TestNode, b: &TestNode, now_ms: u64) {
    a.engine
        .record_device_added(b.engine.local_device_info(), now_ms)
        .await
        .unwrap();
    b.engine
        .record_device_added(a.engine.local_device_info(), now_ms + 1)
        .await
        .unwrap();
}

async fn sync_pair(a: &TestNode, b: &TestNode) {
    let b_engine = b.engine.clone();
    let b_tr = Arc::clone(&b.transport);
    let accept_handle = tokio::spawn(async move { b_engine.accept_once(b_tr).await });
    let res = a
        .engine
        .sync_once_with_peer(Arc::clone(&a.transport), b.engine.local_id())
        .await;
    if res.is_err() {
        accept_handle.abort();
    } else {
        let _ = accept_handle.await;
    }
}

#[test]
fn pairing_invite_token_and_hmac_verification() {
    let inviter = DeviceIdentity::generate();
    let joiner = DeviceIdentity::generate();
    let invite = PairingInvite::generate(
        inviter.device_id(),
        "Desktop",
        "windows",
        Some("https://relay.example".to_owned()),
        vec!["127.0.0.1:12345".to_owned()],
        10_000,
    );
    let token = invite.encode_token().unwrap();
    let decoded = PairingInvite::decode_token(&token).unwrap();
    assert_eq!(decoded, invite);
    assert!(!decoded.is_expired(10_000));
    assert!(decoded.is_expired(10_000 + 5 * 60 * 1_000 + 1));

    let nonce = random_challenge_nonce();
    let mac = compute_pairing_mac(&invite.secret, &nonce, joiner.device_id()).unwrap();
    assert!(verify_pairing_mac(
        &invite.secret,
        &nonce,
        joiner.device_id(),
        &mac
    ));
    // 错误密钥或篡改设备 ID 均验签失败
    assert!(!verify_pairing_mac(
        &invite.secret,
        &nonce,
        inviter.device_id(),
        &mac
    ));
}

#[tokio::test]
async fn out_of_order_ops_buffer_and_drain_without_vv_holes() {
    let net = MemoryNetwork::new();
    let a = TestNode::new("A", &net, SyncConfig::default());
    let b = TestNode::new("B", &net, SyncConfig::default());
    pair_bidirectional(&a, &b, 1_000).await;

    // A 连续产生 3 条本地 Op（seq 2, 3, 4，seq 1 是 DeviceAdded）
    a.copy_text("one", 2_000).await;
    a.copy_text("two", 3_000).await;
    a.copy_text("three", 4_000).await;

    let all_ops = a
        .engine
        .store()
        .ops_since(&BTreeMap::new(), 100, 1024 * 1024)
        .await
        .unwrap();
    assert_eq!(all_ops.len(), 4);
    let envs: Vec<_> = all_ops
        .iter()
        .map(|s| orava_sync::OpEnvelope::decode(&s.payload).unwrap())
        .collect();

    // 乱序投递到 B：先投递 seq=4、seq=3、seq=2，最后投递 seq=1
    assert_eq!(
        b.engine
            .apply_envelope(envs[3].clone(), 5_000)
            .await
            .unwrap(),
        ApplyOutcome::Buffered
    );
    assert_eq!(
        b.engine
            .apply_envelope(envs[2].clone(), 5_001)
            .await
            .unwrap(),
        ApplyOutcome::Buffered
    );
    assert_eq!(
        b.engine
            .apply_envelope(envs[1].clone(), 5_002)
            .await
            .unwrap(),
        ApplyOutcome::Buffered
    );
    // 此时 B 的版本向量中 A 仍未推进（没有空洞）
    assert_eq!(
        b.engine
            .store()
            .version_vector()
            .await
            .unwrap()
            .get(&a.engine.local_id()),
        None
    );

    // seq=1 到达后应连续排空 1 -> 2 -> 3 -> 4
    assert_eq!(
        b.engine
            .apply_envelope(envs[0].clone(), 5_003)
            .await
            .unwrap(),
        ApplyOutcome::Applied
    );
    assert_eq!(
        b.engine
            .store()
            .version_vector()
            .await
            .unwrap()
            .get(&a.engine.local_id()),
        Some(&4)
    );
    assert_eq!(b.engine.store().count().await.unwrap(), 3);
}

#[tokio::test]
async fn untrusted_ops_rejected_and_signed_member_op_propagates_trust_transitively() {
    // 显式覆盖 C.device_id < A.device_id（C 的 Op 在 catchup 中早于 A 签发的 DeviceAdded(C) 到达）
    // 与 A.device_id < C.device_id 两种顺序，确保不会出现顺序相关的偶发丢弃。
    for require_c_less_than_a in [true, false] {
        let net = MemoryNetwork::new();
        let (a, c) = loop {
            let n1 = TestNode::new("A", &net, SyncConfig::default());
            let n2 = TestNode::new("C", &net, SyncConfig::default());
            if (n2.engine.local_id() < n1.engine.local_id()) == require_c_less_than_a {
                break (n1, n2);
            }
        };
        let b = TestNode::new("B", &net, SyncConfig::default());

        // 初始只有 A <-> B 配对，B 不认识 C
        pair_bidirectional(&a, &b, 1_000).await;

        // C 直接尝试向 B 投递 Op 必须被拒绝
        c.copy_text("from C", 2_000).await;
        let c_ops = c
            .engine
            .store()
            .ops_since(&BTreeMap::new(), 10, 1024 * 1024)
            .await
            .unwrap();
        let c_env = orava_sync::OpEnvelope::decode(&c_ops[0].payload).unwrap();
        assert!(matches!(
            b.engine.apply_envelope(c_env, 2_500).await,
            Err(SyncError::UntrustedDevice(_))
        ));

        // A 与 C 配对并签发 DeviceAdded(C)
        pair_bidirectional(&a, &c, 3_000).await;
        // A <-> C 同步，然后 A <-> B 同步（B 从未直连过 C）
        sync_pair(&a, &c).await;
        sync_pair(&a, &b).await;

        // B 自动通过 A 的签名信任 C 并收到 C 的剪贴内容！
        assert!(
            b.engine
                .store()
                .get_device(c.engine.local_id())
                .await
                .unwrap()
                .is_some_and(|d| d.trusted)
        );
        let b_clips = b
            .engine
            .store()
            .page(PageQuery {
                limit: 10,
                ..PageQuery::default()
            })
            .await
            .unwrap();
        assert_eq!(b_clips.items.len(), 1);
        assert_eq!(b_clips.items[0].preview_text, "from C");
    }
}

#[tokio::test]
async fn large_blob_syncs_and_fetches_automatically_with_blake3_check() {
    let net = MemoryNetwork::new();
    let a = TestNode::new("A", &net, SyncConfig::default());
    let b = TestNode::new("B", &net, SyncConfig::default());
    pair_bidirectional(&a, &b, 1_000).await;

    let big_img = vec![0x5Au8; INLINE_THRESHOLD_BYTES + 2048];
    let expected_hash = ContentHash::compute(&big_img);
    let raw = RawClip {
        formats: vec![Format::new("image/png", big_img.clone())],
        source_app: Some("Snip".to_owned()),
        is_sensitive: false,
        captured_at_ms: 2_000,
    };
    let CaptureOutcome::New(prepared) = prepare(raw, &mut a.capture_ctx.lock().unwrap()) else {
        panic!("expected New");
    };
    a.engine.store().insert(prepared.clone()).await.unwrap();
    a.engine.record_local_clip(&prepared).await.unwrap();

    sync_pair(&a, &b).await;

    assert!(b.engine.store().missing_blobs(10).await.unwrap().is_empty());
    assert_eq!(
        b.engine.store().read_blob(expected_hash).await.unwrap(),
        Some(big_img)
    );
}

#[tokio::test]
async fn universal_clipboard_anti_loop_generates_zero_extra_ops() {
    let net = MemoryNetwork::new();
    let ucb_cfg = SyncConfig {
        enabled: true,
        universal_clipboard: true,
        universal_clipboard_window_ms: 60_000,
    };
    let a = TestNode::new("A", &net, ucb_cfg.clone());
    let b = TestNode::new("B", &net, ucb_cfg);
    pair_bidirectional(&a, &b, 1_000).await;
    sync_pair(&a, &b).await;

    let mut b_events = b.engine.subscribe_events();
    let b_seq_before = b
        .engine
        .store()
        .version_vector()
        .await
        .unwrap()
        .get(&b.engine.local_id())
        .copied()
        .unwrap_or(0);

    // 使用接近当前时间的时间戳，确保命中通用剪贴板 60 秒窗口
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64;
    a.copy_text("universal clipboard payload", now_ms).await;

    sync_pair(&a, &b).await;

    // B 收到 UniversalClipboardWrite 事件后，按规范先登记 EchoGuard 再写回系统剪贴板
    let mut got_ucb = false;
    while let Ok(ev) = b_events.try_recv() {
        if let SyncEvent::UniversalClipboardWrite {
            content_hash,
            formats,
        } = ev
        {
            got_ucb = true;
            {
                let mut ctx = b.capture_ctx.lock().unwrap();
                ctx.echo_guard.remember(content_hash, now_ms + 50);
            }
            // 模拟 B 的系统剪贴板监听器因写回而触发一次捕获
            let echo_raw = RawClip {
                formats,
                source_app: Some("orava.exe".to_owned()),
                is_sensitive: false,
                captured_at_ms: now_ms + 80,
            };
            let outcome = {
                let mut ctx = b.capture_ctx.lock().unwrap();
                prepare(echo_raw, &mut ctx)
            };
            assert!(matches!(
                outcome,
                CaptureOutcome::Skip(orava_core::SkipReason::Echo)
            ));
        }
    }
    assert!(got_ucb, "expected UniversalClipboardWrite event on B");

    // 断言 B 没有产生任何额外本地 Op（零回环）
    let b_seq_after = b
        .engine
        .store()
        .version_vector()
        .await
        .unwrap()
        .get(&b.engine.local_id())
        .copied()
        .unwrap_or(0);
    assert_eq!(b_seq_after, b_seq_before);
}

#[derive(Debug, Clone)]
enum SimAction {
    Copy { node: usize, text: String },
    TogglePin { node: usize, idx: usize },
    Delete { node: usize, idx: usize },
    TogglePartition { a: usize, b: usize, down: bool },
    Sync { a: usize, b: usize },
}

fn sim_action_strategy() -> impl Strategy<Value = SimAction> {
    prop_oneof![
        (0usize..3, "[a-z]{3,8}").prop_map(|(node, text)| SimAction::Copy { node, text }),
        (0usize..3, 0usize..6).prop_map(|(node, idx)| SimAction::TogglePin { node, idx }),
        (0usize..3, 0usize..6).prop_map(|(node, idx)| SimAction::Delete { node, idx }),
        (0usize..3, 0usize..3, any::<bool>()).prop_map(|(a, b, down)| SimAction::TogglePartition {
            a,
            b: if b == a { (a + 1) % 3 } else { b },
            down,
        }),
        (0usize..3, 0usize..3).prop_map(|(a, b)| SimAction::Sync {
            a,
            b: if b == a { (a + 1) % 3 } else { b },
        }),
    ]
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(24))]

    /// 核心收敛性属性测试：3 台设备在随机操作、随机网络分区与随机同步序列下，
    /// 网络恢复并全连通同步后，三台设备的版本向量、存活记录集合与置顶状态必须完全收敛一致。
    #[test]
    fn prop_three_devices_converge_after_random_partitions(
        actions in proptest::collection::vec(sim_action_strategy(), 4..28)
    ) {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();

        rt.block_on(async {
            let net = MemoryNetwork::new();
            let nodes = [
                TestNode::new("A", &net, SyncConfig::default()),
                TestNode::new("B", &net, SyncConfig::default()),
                TestNode::new("C", &net, SyncConfig::default()),
            ];

            // 建立初始全信任组（A-B, B-C）
            pair_bidirectional(&nodes[0], &nodes[1], 100).await;
            pair_bidirectional(&nodes[1], &nodes[2], 105).await;
            sync_pair(&nodes[0], &nodes[1]).await;
            sync_pair(&nodes[1], &nodes[2]).await;
            sync_pair(&nodes[0], &nodes[1]).await;

            let mut now_ms = 1_000u64;
            for action in actions {
                now_ms += 17;
                match action {
                    SimAction::Copy { node, text } => {
                        let _ = nodes[node].copy_text(&text, now_ms).await;
                    }
                    SimAction::TogglePin { node, idx } => {
                        let page = nodes[node]
                            .engine
                            .store()
                            .page(PageQuery { limit: 20, ..PageQuery::default() })
                            .await
                            .unwrap();
                        if !page.items.is_empty() {
                            let item = &page.items[idx % page.items.len()];
                            nodes[node].set_pinned(item.id, !item.pinned, now_ms).await;
                        }
                    }
                    SimAction::Delete { node, idx } => {
                        let page = nodes[node]
                            .engine
                            .store()
                            .page(PageQuery { limit: 20, ..PageQuery::default() })
                            .await
                            .unwrap();
                        if !page.items.is_empty() {
                            let item = &page.items[idx % page.items.len()];
                            nodes[node].delete_clip(item.id, now_ms).await;
                        }
                    }
                    SimAction::TogglePartition { a, b, down } => {
                        net.set_partition(
                            nodes[a].engine.local_id(),
                            nodes[b].engine.local_id(),
                            down,
                        );
                    }
                    SimAction::Sync { a, b } => {
                        sync_pair(&nodes[a], &nodes[b]).await;
                    }
                }
            }

            // 解除全部网络分区并做两轮传递同步（A-B, B-C, A-B）
            net.heal_all();
            sync_pair(&nodes[0], &nodes[1]).await;
            sync_pair(&nodes[1], &nodes[2]).await;
            sync_pair(&nodes[0], &nodes[1]).await;
            sync_pair(&nodes[1], &nodes[2]).await;

            // 断言 1：三台设备的版本向量完全一致
            let vv0 = nodes[0].engine.store().version_vector().await.unwrap();
            let vv1 = nodes[1].engine.store().version_vector().await.unwrap();
            let vv2 = nodes[2].engine.store().version_vector().await.unwrap();
            assert_eq!(vv0, vv1);
            assert_eq!(vv1, vv2);

            // 断言 2：三台设备的存活剪贴内容集合与置顶状态完全一致
            let snapshot = |idx: usize| {
                let store = nodes[idx].engine.store().clone();
                async move {
                    let page = store
                        .page(PageQuery { limit: 200, ..PageQuery::default() })
                        .await
                        .unwrap();
                    let mut map: BTreeMap<String, bool> = BTreeMap::new();
                    for item in page.items {
                        map.insert(item.preview_text, item.pinned);
                    }
                    map
                }
            };
            let s0 = snapshot(0).await;
            let s1 = snapshot(1).await;
            let s2 = snapshot(2).await;
            assert_eq!(s0, s1);
            assert_eq!(s1, s2);
        });
    }
}
