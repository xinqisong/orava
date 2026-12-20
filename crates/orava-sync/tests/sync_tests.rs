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
        let capture_ctx = Arc::new(Mutex::new(
            CaptureContext::new(identity.device_id()).with_clock(Arc::clone(&clock)),
        ));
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
                let commit = self.engine.insert_clip(prepared).await.unwrap();
                Some(commit.inserted.summary.id)
            }
        }
    }

    async fn set_pinned(&self, id: orava_core::ClipId, pinned: bool, now_ms: u64) {
        self.engine
            .change_meta(id, orava_store::LocalMeta::Pinned(pinned), now_ms)
            .await
            .unwrap();
    }

    async fn delete_clip(&self, id: orava_core::ClipId, now_ms: u64) {
        self.engine
            .change_meta(id, orava_store::LocalMeta::Deleted, now_ms)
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
        ..SyncConfig::default()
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
            ..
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

async fn qa_has_text(node: &TestNode, text: &str) -> bool {
    node.engine
        .store()
        .page(PageQuery {
            limit: 20,
            ..PageQuery::default()
        })
        .await
        .unwrap()
        .items
        .iter()
        .any(|entry| entry.preview_text == text)
}

#[tokio::test]
async fn qa_direction_and_repeated_version_vector_sync() {
    use orava_store::SyncMode;
    let net = MemoryNetwork::new();
    let a = TestNode::new("A", &net, SyncConfig::default());
    let b = TestNode::new("B", &net, SyncConfig::default());
    pair_bidirectional(&a, &b, 1_000).await;
    sync_pair(&a, &b).await;
    a.engine
        .store()
        .set_device_sync_mode(b.engine.local_id(), SyncMode::Send)
        .await
        .unwrap();
    b.engine
        .store()
        .set_device_sync_mode(a.engine.local_id(), SyncMode::Recv)
        .await
        .unwrap();
    a.copy_text("qa-direction-a", 2_000).await.unwrap();
    b.copy_text("qa-direction-b", 2_001).await.unwrap();
    sync_pair(&a, &b).await;
    assert!(qa_has_text(&b, "qa-direction-a").await);
    assert!(!qa_has_text(&a, "qa-direction-b").await);
    a.engine
        .store()
        .set_device_sync_mode(b.engine.local_id(), SyncMode::Both)
        .await
        .unwrap();
    b.engine
        .store()
        .set_device_sync_mode(a.engine.local_id(), SyncMode::Both)
        .await
        .unwrap();
    sync_pair(&a, &b).await;
    assert!(qa_has_text(&a, "qa-direction-b").await);
    let before = a.engine.store().version_vector().await.unwrap();
    sync_pair(&a, &b).await;
    assert_eq!(a.engine.store().version_vector().await.unwrap(), before);
    assert_eq!(b.engine.store().version_vector().await.unwrap(), before);
}

#[tokio::test]
async fn qa_unreachable_then_reconnect_catches_up_both_directions() {
    use orava_sync::PeerConnectionState;
    let net = MemoryNetwork::new();
    let a = TestNode::new("A", &net, SyncConfig::default());
    let b = TestNode::new("B", &net, SyncConfig::default());
    pair_bidirectional(&a, &b, 1_000).await;
    sync_pair(&a, &b).await;
    net.set_partition(a.engine.local_id(), b.engine.local_id(), true);
    a.copy_text("qa-offline-a", 2_000).await.unwrap();
    b.copy_text("qa-offline-b", 2_001).await.unwrap();
    let err = a
        .engine
        .sync_once_with_peer(Arc::clone(&a.transport), b.engine.local_id())
        .await
        .unwrap_err();
    assert!(matches!(err, SyncError::Transport(_)));
    assert_eq!(
        a.engine.peer_states().get(&b.engine.local_id()),
        Some(&PeerConnectionState::Backoff)
    );
    assert!(!qa_has_text(&a, "qa-offline-b").await);
    assert!(!qa_has_text(&b, "qa-offline-a").await);
    net.set_partition(a.engine.local_id(), b.engine.local_id(), false);
    sync_pair(&a, &b).await;
    assert!(qa_has_text(&a, "qa-offline-b").await);
    assert!(qa_has_text(&b, "qa-offline-a").await);
}

#[tokio::test]
async fn qa_disabled_sync_keeps_local_changes_private_and_resumes_remote_catchup() {
    use orava_sync::PeerConnectionState;
    use std::time::Duration;
    let net = MemoryNetwork::new();
    let a = TestNode::new("A", &net, SyncConfig::default());
    let b = TestNode::new("B", &net, SyncConfig::default());
    pair_bidirectional(&a, &b, 1_000).await;

    let a_session = a.transport.connect(b.engine.local_id()).await.unwrap();
    let b_session = b.transport.accept().await.unwrap();
    let a_live = {
        let e = a.engine.clone();
        let t = Arc::clone(&a.transport);
        tokio::spawn(async move { e.handle_session(a_session, t, true).await })
    };
    let b_live = {
        let e = b.engine.clone();
        let t = Arc::clone(&b.transport);
        tokio::spawn(async move { e.handle_session(b_session, t, false).await })
    };
    tokio::time::timeout(Duration::from_secs(3), async {
        while a.engine.peer_states().get(&b.engine.local_id()) != Some(&PeerConnectionState::Live)
            || b.engine.peer_states().get(&a.engine.local_id()) != Some(&PeerConnectionState::Live)
        {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();

    let stale = a.engine.sync_permit().unwrap();
    a.engine.set_config(SyncConfig {
        enabled: false,
        ..a.engine.config()
    });
    assert!(!stale.is_current());
    assert!(matches!(
        tokio::time::timeout(Duration::from_secs(3), a_live)
            .await
            .unwrap()
            .unwrap(),
        Err(SyncError::Paused)
    ));
    let _ = tokio::time::timeout(Duration::from_secs(3), b_live)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        a.engine.peer_states().get(&b.engine.local_id()),
        Some(&PeerConnectionState::Idle)
    );
    assert!(matches!(
        a.engine
            .sync_once_with_peer(Arc::clone(&a.transport), b.engine.local_id())
            .await,
        Err(SyncError::Paused)
    ));
    assert!(matches!(
        a.engine.accept_once(Arc::clone(&a.transport)).await,
        Err(SyncError::Paused)
    ));

    let before = a.engine.store().version_vector().await.unwrap();
    a.copy_text("qa-local-during-pause", 2_000).await.unwrap();
    assert_eq!(before, a.engine.store().version_vector().await.unwrap());
    b.copy_text("qa-b-while-a-paused", 2_010).await.unwrap();
    assert!(qa_has_text(&a, "qa-local-during-pause").await);
    assert!(!qa_has_text(&b, "qa-local-during-pause").await);
    assert!(!qa_has_text(&a, "qa-b-while-a-paused").await);

    a.engine.set_config(SyncConfig {
        enabled: true,
        ..a.engine.config()
    });
    assert!(matches!(
        stale.run(std::future::ready(())).await,
        Err(SyncError::Paused)
    ));
    sync_pair(&a, &b).await;
    assert!(!qa_has_text(&b, "qa-local-during-pause").await);
    assert!(qa_has_text(&a, "qa-b-while-a-paused").await);
}

#[tokio::test]
async fn qa_pause_cancels_mid_handshake_and_rejects_stale_session() {
    use orava_sync::PeerConnectionState;
    use std::time::Duration;
    let net = MemoryNetwork::new();
    let a = TestNode::new("A", &net, SyncConfig::default());
    let b = TestNode::new("B", &net, SyncConfig::default());
    pair_bidirectional(&a, &b, 1_000).await;
    let pending = {
        let e = a.engine.clone();
        let t = Arc::clone(&a.transport);
        let peer = b.engine.local_id();
        tokio::spawn(async move { e.sync_once_with_peer(t, peer).await })
    };
    tokio::time::timeout(Duration::from_secs(3), async {
        while a.engine.peer_states().get(&b.engine.local_id())
            != Some(&PeerConnectionState::Handshaking)
        {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    a.engine.set_config(SyncConfig {
        enabled: false,
        ..a.engine.config()
    });
    a.engine.set_config(SyncConfig {
        enabled: true,
        ..a.engine.config()
    });
    assert!(matches!(
        tokio::time::timeout(Duration::from_secs(3), pending)
            .await
            .unwrap()
            .unwrap(),
        Err(SyncError::Paused)
    ));
    let mut old = b.transport.accept().await.unwrap();
    let next = old.recv().await.unwrap();
    assert!(matches!(
        next,
        None | Some(orava_sync::SyncMsg::Hello { .. })
    ));
    assert!(
        old.recv().await.unwrap().is_none(),
        "old session must not send clipboard payload"
    );
    drop(old);
    a.copy_text("qa-after-handshake-resume", 3_000)
        .await
        .unwrap();
    sync_pair(&a, &b).await;
    assert!(qa_has_text(&b, "qa-after-handshake-resume").await);
}

#[tokio::test]
async fn qa_chain_three_nodes_converge_without_direct_a_to_c_and_delete_same_id() {
    let net = MemoryNetwork::new();
    let a = TestNode::new("A", &net, SyncConfig::default());
    let b = TestNode::new("B", &net, SyncConfig::default());
    let c = TestNode::new("C", &net, SyncConfig::default());
    pair_bidirectional(&a, &b, 1_000).await;
    pair_bidirectional(&b, &c, 1_100).await;
    net.set_partition(a.engine.local_id(), c.engine.local_id(), true);
    net.set_partition(b.engine.local_id(), c.engine.local_id(), true);
    let shared = a.copy_text("qa-only-a", 2_000).await.unwrap();
    b.copy_text("qa-only-b", 2_100).await.unwrap();
    c.copy_text("qa-only-c", 2_200).await.unwrap();
    sync_pair(&a, &b).await;
    assert!(!qa_has_text(&c, "qa-only-a").await);
    assert!(!qa_has_text(&a, "qa-only-c").await);

    net.set_partition(b.engine.local_id(), c.engine.local_id(), false);
    for _ in 0..3 {
        sync_pair(&b, &c).await;
        sync_pair(&a, &b).await;
    }
    for n in [&a, &b, &c] {
        for text in ["qa-only-a", "qa-only-b", "qa-only-c"] {
            assert!(
                qa_has_text(n, text).await,
                "{text} missing on {}",
                n.engine.local_device_info().name
            );
        }
    }
    let vv = b.engine.store().version_vector().await.unwrap();
    assert_eq!(a.engine.store().version_vector().await.unwrap(), vv);
    assert_eq!(c.engine.store().version_vector().await.unwrap(), vv);

    // 同一 ID 的两个隔离端分别置顶、删除。恢复链路后墓碑不因置顶而复活。
    net.set_partition(b.engine.local_id(), c.engine.local_id(), true);
    a.set_pinned(shared, true, 4_000).await;
    c.delete_clip(shared, 4_000).await;
    sync_pair(&a, &b).await;
    net.set_partition(b.engine.local_id(), c.engine.local_id(), false);
    for _ in 0..2 {
        sync_pair(&b, &c).await;
        sync_pair(&a, &b).await;
    }
    for n in [&a, &b, &c] {
        assert!(!qa_has_text(n, "qa-only-a").await);
        assert!(qa_has_text(n, "qa-only-b").await);
        assert!(qa_has_text(n, "qa-only-c").await);
    }
}

#[tokio::test]
async fn qa_exchange_status_requires_ack_and_survives_failed_attempt() {
    use orava_sync::SyncMsg;
    let net = MemoryNetwork::new();
    let a = TestNode::new("A", &net, SyncConfig::default());
    let b = TestNode::new("B", &net, SyncConfig::default());
    let peer = b.engine.local_id();
    pair_bidirectional(&a, &b, 1_000).await;
    assert_eq!(a.engine.peer_exchange(peer), (None, false));

    let t = Arc::clone(&b.transport);
    let bad_peer = async move {
        let mut session = t.accept().await.unwrap();
        let hello = session.recv().await.unwrap().unwrap();
        session.send(hello).await.unwrap();
        loop {
            match session.recv().await.unwrap() {
                Some(SyncMsg::Ops {
                    has_more: false, ..
                }) => break,
                Some(SyncMsg::Ops { .. }) => {}
                other => panic!("unexpected frame {other:?}"),
            }
        }
        session
            .send(SyncMsg::Ops {
                ops: vec![],
                has_more: false,
            })
            .await
            .unwrap();
        assert!(matches!(
            session.recv().await.unwrap(),
            Some(SyncMsg::Ack { .. })
        ));
        session.send(SyncMsg::Ping).await.unwrap();
    };
    let (result, ()) = tokio::join!(
        a.engine.sync_once_with_peer(Arc::clone(&a.transport), peer),
        bad_peer,
    );
    assert!(matches!(result, Err(SyncError::Codec(_))));
    assert_eq!(a.engine.peer_exchange(peer), (None, true));

    sync_pair(&a, &b).await;
    let first_success = a.engine.peer_exchange(peer);
    assert!(first_success.0.is_some());
    assert!(!first_success.1);
    net.set_partition(a.engine.local_id(), peer, true);
    assert!(
        a.engine
            .sync_once_with_peer(Arc::clone(&a.transport), peer)
            .await
            .is_err()
    );
    assert_eq!(a.engine.peer_exchange(peer), (first_success.0, true));
}

#[tokio::test]
async fn qa_reconnect_ack_cannot_be_overwritten_by_older_failed_dial() {
    use orava_core::DeviceId;
    use orava_sync::{BoxFuture, PeerConnectionState, Session, TransportError};
    use std::time::Duration;
    use tokio::sync::Notify;

    struct DelayedFailure {
        id: DeviceId,
        started: Notify,
        release: Notify,
    }
    impl Transport for DelayedFailure {
        fn local_id(&self) -> DeviceId {
            self.id
        }
        fn connect(&self, _: DeviceId) -> BoxFuture<'_, Result<Box<dyn Session>, TransportError>> {
            Box::pin(async {
                self.started.notify_one();
                self.release.notified().await;
                Err(TransportError::Closed)
            })
        }
        fn accept(&self) -> BoxFuture<'_, Result<Box<dyn Session>, TransportError>> {
            Box::pin(async { Err(TransportError::Closed) })
        }
        fn fetch_blob(
            &self,
            _: DeviceId,
            _: ContentHash,
        ) -> BoxFuture<'_, Result<Vec<u8>, TransportError>> {
            Box::pin(async { Err(TransportError::Closed) })
        }
    }

    tokio::time::timeout(Duration::from_secs(4), async {
        let net = MemoryNetwork::new();
        let a = TestNode::new("A", &net, SyncConfig::default());
        let b = TestNode::new("B", &net, SyncConfig::default());
        let peer = b.engine.local_id();
        pair_bidirectional(&a, &b, 1_000).await;

        net.set_partition(a.engine.local_id(), peer, true);
        assert!(
            a.engine
                .sync_once_with_peer(a.transport.clone(), peer)
                .await
                .is_err()
        );
        assert_eq!(a.engine.peer_exchange(peer), (None, true));
        assert_eq!(
            a.engine.peer_states().get(&peer),
            Some(&PeerConnectionState::Backoff)
        );
        b.copy_text("reconnect-status-ack", 2_000).await.unwrap();

        let delayed = Arc::new(DelayedFailure {
            id: a.engine.local_id(),
            started: Notify::new(),
            release: Notify::new(),
        });
        let old_engine = a.engine.clone();
        let old_transport: Arc<dyn Transport> = delayed.clone();
        let old =
            tokio::spawn(async move { old_engine.sync_once_with_peer(old_transport, peer).await });
        delayed.started.notified().await;

        net.set_partition(a.engine.local_id(), peer, false);
        let a_engine = a.engine.clone();
        let a_transport = a.transport.clone();
        let live_a = tokio::spawn(async move {
            let session = a_transport.accept().await.unwrap();
            a_engine.handle_session(session, a_transport, false).await
        });
        let b_engine = b.engine.clone();
        let b_transport = b.transport.clone();
        let local = a.engine.local_id();
        let live_b = tokio::spawn(async move {
            let session = b_transport.connect(local).await.unwrap();
            b_engine.handle_session(session, b_transport, true).await
        });
        while a.engine.peer_states().get(&peer) != Some(&PeerConnectionState::Live) {
            tokio::task::yield_now().await;
        }
        assert!(qa_has_text(&a, "reconnect-status-ack").await);
        let confirmed = a.engine.peer_exchange(peer);
        assert!(confirmed.0.is_some());
        assert!(!confirmed.1);

        delayed.release.notify_one();
        assert!(old.await.unwrap().is_err()); // The individual command truthfully failed.
        assert_eq!(a.engine.peer_exchange(peer), confirmed); // But no stale failure banner.
        assert_eq!(
            a.engine.peer_states().get(&peer),
            Some(&PeerConnectionState::Live)
        );

        // A separate, genuinely newer manual failure is still recorded, without demoting
        // the functioning incoming connection, and without forgetting the previous ACK.
        net.set_partition(local, peer, true);
        assert!(
            a.engine
                .sync_once_with_peer(a.transport.clone(), peer)
                .await
                .is_err()
        );
        assert_eq!(a.engine.peer_exchange(peer), (confirmed.0, true));
        assert_eq!(
            a.engine.peer_states().get(&peer),
            Some(&PeerConnectionState::Live)
        );
        net.set_partition(local, peer, false);
        sync_pair(&a, &b).await;
        let recovered = a.engine.peer_exchange(peer);
        assert!(recovered.0 >= confirmed.0);
        assert!(!recovered.1);
        assert_eq!(
            a.engine.peer_states().get(&peer),
            Some(&PeerConnectionState::Live)
        );
        live_a.abort();
        live_b.abort();
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn restored_clip_never_records_future_pin_touch_or_delete() {
    let fixture = tempfile::tempdir().unwrap();
    let local = DeviceIdentity::generate();
    let store = Store::open(fixture.path()).unwrap();
    let engine = SyncEngine::new(
        local,
        "test",
        "test",
        store.clone(),
        Arc::new(Mutex::new(HlcClock::default())),
        SyncConfig::default(),
    );
    store
        .backup_restore(
            vec![orava_store::BackupEntry {
                captured_ms: 1000,
                pinned: false,
                format: orava_store::BackupFormat::Text,
                data: b"fixture replay only".to_vec(),
            }],
            engine.local_id(),
        )
        .await
        .unwrap();
    let id = store
        .page(PageQuery {
            limit: 10,
            ..PageQuery::default()
        })
        .await
        .unwrap()
        .items[0]
        .id;
    let hlc = orava_core::Hlc::new(2000, 0).unwrap();
    for field in [MetaField::Pinned, MetaField::Touched, MetaField::Deleted] {
        assert!(
            engine
                .record_local_meta(id, field, vec![1], hlc)
                .await
                .unwrap()
                .is_none()
        );
    }
    assert!(store.version_vector().await.unwrap().is_empty());
}

#[tokio::test]
async fn manual_record_exchange_returns_before_slow_image_and_fetches_it_once() {
    use orava_core::DeviceId;
    use orava_sync::{BoxFuture, Session, TransportError};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;
    use tokio::sync::Notify;

    struct GatedImage {
        inner: Arc<dyn Transport>,
        started: Notify,
        released: Notify,
        calls: AtomicUsize,
    }

    impl Transport for GatedImage {
        fn local_id(&self) -> DeviceId {
            self.inner.local_id()
        }
        fn connect(
            &self,
            peer: DeviceId,
        ) -> BoxFuture<'_, Result<Box<dyn Session>, TransportError>> {
            self.inner.connect(peer)
        }
        fn accept(&self) -> BoxFuture<'_, Result<Box<dyn Session>, TransportError>> {
            self.inner.accept()
        }
        fn fetch_blob(
            &self,
            peer: DeviceId,
            hash: ContentHash,
        ) -> BoxFuture<'_, Result<Vec<u8>, TransportError>> {
            Box::pin(async move {
                self.calls.fetch_add(1, Ordering::Relaxed);
                self.started.notify_one();
                self.released.notified().await;
                self.inner.fetch_blob(peer, hash).await
            })
        }
    }

    tokio::time::timeout(Duration::from_secs(8), async {
        let net = MemoryNetwork::new();
        let sender = TestNode::new("Sender", &net, SyncConfig::default());
        let receiver = TestNode::new("Receiver", &net, SyncConfig::default());
        pair_bidirectional(&sender, &receiver, 1_000).await;
        let data = vec![0x5Au8; INLINE_THRESHOLD_BYTES + 2048];
        let hash = ContentHash::compute(&data);
        let raw = RawClip {
            formats: vec![Format::new("image/png", data.clone())],
            source_app: Some("Fixture".to_owned()),
            is_sensitive: false,
            captured_at_ms: 2_000,
        };
        let CaptureOutcome::New(prepared) = prepare(raw, &mut sender.capture_ctx.lock().unwrap())
        else {
            panic!("expected New");
        };
        sender
            .engine
            .store()
            .insert(prepared.clone())
            .await
            .unwrap();
        sender.engine.record_local_clip(&prepared).await.unwrap();

        let transport = Arc::new(GatedImage {
            inner: receiver.transport.clone(),
            started: Notify::new(),
            released: Notify::new(),
            calls: AtomicUsize::new(0),
        });
        let peer = sender.engine.local_id();
        for _ in 0..2 {
            let result = tokio::join!(
                receiver
                    .engine
                    .sync_records_with_peer(transport.clone(), peer),
                sender.engine.accept_once(sender.transport.clone())
            );
            result.0.unwrap();
            result.1.unwrap();
            let (last, failed) = receiver.engine.peer_exchange(peer);
            assert!(last.is_some() && !failed);
            assert!(
                receiver
                    .engine
                    .store()
                    .read_blob(hash)
                    .await
                    .unwrap()
                    .is_none()
            );
        }
        transport.started.notified().await;
        assert_eq!(transport.calls.load(Ordering::Relaxed), 1);
        transport.released.notify_one();
        loop {
            if let Some(actual) = receiver.engine.store().read_blob(hash).await.unwrap() {
                assert_eq!(actual, data);
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn qa_device_pause_during_catchup_skips_pending_ops_and_preserves_pairing() {
    use orava_store::SyncMode;
    use orava_sync::{OpEnvelope, SYNC_PROTO_VERSION, SyncMsg, VersionVector};
    tokio::time::timeout(std::time::Duration::from_secs(4), async {
        let net = MemoryNetwork::new();
        let a = TestNode::new("A", &net, SyncConfig::default());
        let b = TestNode::new("B", &net, SyncConfig::default());
        let peer = b.engine.local_id();
        pair_bidirectional(&a, &b, 1000).await;
        sync_pair(&a, &b).await;
        let before = a.engine.store().version_vector().await.unwrap();
        b.copy_text("paused-in-flight-test", 2000).await.unwrap();
        let entries = b
            .engine
            .store()
            .ops_since(&before, 32, 65536)
            .await
            .unwrap();
        let ops: Vec<_> = entries
            .iter()
            .map(|op| OpEnvelope::decode(&op.payload).unwrap())
            .collect();
        assert_eq!(ops.len(), 1);
        let e = a.engine.clone();
        let transport = a.transport.clone();
        let pending = tokio::spawn(async move { e.sync_once_with_peer(transport, peer).await });
        let mut wire = b.transport.accept().await.unwrap();
        assert!(matches!(
            wire.recv().await.unwrap(),
            Some(SyncMsg::Hello { .. })
        ));
        let vv = VersionVector::from_map(before.clone());
        wire.send(SyncMsg::Hello {
            device_id: peer,
            proto_ver: SYNC_PROTO_VERSION,
            vv: vv.clone(),
            device_name: "B".into(),
            platform: "test".into(),
        })
        .await
        .unwrap();
        assert!(matches!(
            wire.recv().await.unwrap(),
            Some(SyncMsg::Ops {
                has_more: false,
                ..
            })
        ));
        a.engine
            .store()
            .set_device_sync_mode(peer, SyncMode::Off)
            .await
            .unwrap();
        wire.send(SyncMsg::Ops {
            ops,
            has_more: false,
        })
        .await
        .unwrap();
        assert!(matches!(
            wire.recv().await.unwrap(),
            Some(SyncMsg::Ack { .. })
        ));
        wire.send(SyncMsg::Ack { vv: vv.clone() }).await.unwrap();
        pending.await.unwrap().unwrap();
        assert!(!qa_has_text(&a, "paused-in-flight-test").await);
        assert_eq!(a.engine.store().version_vector().await.unwrap(), before);
        let paired = a.engine.store().get_device(peer).await.unwrap().unwrap();
        assert!(paired.trusted);
        a.engine
            .store()
            .set_device_sync_mode(peer, SyncMode::Both)
            .await
            .unwrap();
        sync_pair(&a, &b).await;
        assert!(qa_has_text(&a, "paused-in-flight-test").await);
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn qa_ready_incoming_inline_clip_notifies_settings_without_claiming_a_later_exchange() {
    let net = MemoryNetwork::new();
    let a = TestNode::new("test source", &net, SyncConfig::default());
    let b = TestNode::new("test receiver", &net, SyncConfig::default());
    pair_bidirectional(&a, &b, 1000).await;
    let ae = a.engine.clone();
    let be = b.engine.clone();
    let at = a.transport.clone();
    let bt = b.transport.clone();
    let aid = a.engine.local_id();
    let bid = b.engine.local_id();
    let left = tokio::spawn(async move {
        let s = at.connect(bid).await.unwrap();
        ae.handle_session(s, at, true).await
    });
    let right = tokio::spawn(async move {
        let s = bt.accept().await.unwrap();
        be.handle_session(s, bt, false).await
    });
    tokio::time::timeout(std::time::Duration::from_secs(3), async {
        loop {
            if b.engine.peer_states().get(&aid) == Some(&orava_sync::PeerConnectionState::Live) {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    let baseline_ack = b.engine.peer_exchange(aid);
    assert!(baseline_ack.0.is_some());
    assert_eq!(b.engine.peer_last_received(aid), None);
    let mut activity = b.engine.subscribe_receive_activity();
    let clip = a
        .copy_text("synthetic-inline-test-activity", 2000)
        .await
        .unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(3), activity.changed())
        .await
        .unwrap()
        .unwrap();
    assert!(qa_has_text(&b, "synthetic-inline-test-activity").await);
    assert!(b.engine.peer_last_received(aid).is_some());
    assert_eq!(b.engine.peer_exchange(aid), baseline_ack);
    let marked = b.engine.peer_last_received(aid);
    a.set_pinned(clip, true, 2100).await;
    assert!(
        tokio::time::timeout(std::time::Duration::from_millis(100), activity.changed())
            .await
            .is_err()
    );
    assert_eq!(b.engine.peer_last_received(aid), marked);
    assert_eq!(
        b.engine.peer_states().get(&aid),
        Some(&orava_sync::PeerConnectionState::Live)
    );
    left.abort();
    right.abort();
}

#[tokio::test]
async fn independent_per_peer_dialers_do_not_block_each_other() {
    use orava_store::SyncMode;
    use orava_sync::PeerConnectionState;
    use std::time::{Duration, Instant};

    tokio::time::timeout(Duration::from_secs(8), async {
        let net = MemoryNetwork::new();
        let local = TestNode::new("Local", &net, SyncConfig::default());
        let peer_a = TestNode::new("PeerA", &net, SyncConfig::default());
        let peer_b = TestNode::new("PeerB", &net, SyncConfig::default());
        let local_id = local.engine.local_id();
        let a_id = peer_a.engine.local_id();
        let b_id = peer_b.engine.local_id();

        pair_bidirectional(&local, &peer_a, 1_000).await;
        pair_bidirectional(&local, &peer_b, 1_010).await;

        local
            .copy_text("fast-sync-for-peer-b", 2_000)
            .await
            .unwrap();

        // Peer A 拨号故意卡住 5 秒；Peer B 仅被动 accept，保证必须由 Local 独立拨号打通
        net.set_connect_delay(local_id, a_id, Some(Duration::from_secs(5)));

        let b_accept = {
            let eng = peer_b.engine.clone();
            let tr = Arc::clone(&peer_b.transport);
            tokio::spawn(async move {
                while let Ok(session) = tr.accept().await {
                    let e = eng.clone();
                    let t = Arc::clone(&tr);
                    tokio::spawn(async move {
                        let _ = e.handle_session(session, t, false).await;
                    });
                }
            })
        };

        let permit = local.engine.sync_permit().unwrap();
        let started = Instant::now();
        let local_handles = local
            .engine
            .clone()
            .spawn_background(Arc::clone(&local.transport), permit);

        tokio::time::timeout(Duration::from_millis(500), async {
            while local.engine.peer_states().get(&b_id) != Some(&PeerConnectionState::Live)
                || !qa_has_text(&peer_b, "fast-sync-for-peer-b").await
            {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("Peer B must connect, handshake, and sync within 500ms while Peer A stalls");

        assert!(started.elapsed() < Duration::from_millis(500));
        assert_eq!(
            local.engine.peer_states().get(&a_id),
            Some(&PeerConnectionState::Connecting)
        );
        assert_eq!(local.engine.peer_next_retry_ms(b_id), None);

        // 验证独立退避记录 next_retry_ms 与单设备唤醒 reconnect_peer 立即清零重连
        net.set_connect_delay(local_id, a_id, None);
        net.set_partition(local_id, a_id, true);
        // 切 Off 再切回 Both 让 Peer A 的卡死拨号立刻重启并进入快速失败退避
        local
            .engine
            .store()
            .set_device_sync_mode(a_id, SyncMode::Off)
            .await
            .unwrap();
        local.engine.notify_peer_discovered();
        tokio::time::sleep(Duration::from_millis(30)).await;
        local
            .engine
            .store()
            .set_device_sync_mode(a_id, SyncMode::Both)
            .await
            .unwrap();
        local.engine.reconnect_peer(a_id);

        tokio::time::timeout(Duration::from_secs(2), async {
            while local.engine.peer_states().get(&a_id) != Some(&PeerConnectionState::Backoff)
                || local.engine.peer_next_retry_ms(a_id).is_none()
            {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        // Peer A 退避期间 Peer B 始终保持在线不受影响
        assert_eq!(
            local.engine.peer_states().get(&b_id),
            Some(&PeerConnectionState::Live)
        );

        let a_accept = {
            let eng = peer_a.engine.clone();
            let tr = Arc::clone(&peer_a.transport);
            tokio::spawn(async move {
                while let Ok(session) = tr.accept().await {
                    let e = eng.clone();
                    let t = Arc::clone(&tr);
                    tokio::spawn(async move {
                        let _ = e.handle_session(session, t, false).await;
                    });
                }
            })
        };

        net.set_partition(local_id, a_id, false);
        let wake_start = Instant::now();
        local.engine.reconnect_peer(a_id);
        tokio::time::timeout(Duration::from_millis(400), async {
            while local.engine.peer_states().get(&a_id) != Some(&PeerConnectionState::Live)
                || !qa_has_text(&peer_a, "fast-sync-for-peer-b").await
            {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("reconnect_peer must reset backoff and reconnect immediately");
        assert!(wake_start.elapsed() < Duration::from_millis(400));
        assert_eq!(local.engine.peer_next_retry_ms(a_id), None);

        for h in local_handles {
            h.abort();
        }
        a_accept.abort();
        b_accept.abort();
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn keepalive_timeout_evicts_stale_session_and_triggers_reconnect() {
    use orava_core::DeviceId;
    use orava_sync::{BoxFuture, PeerConnectionState, Session, SyncMsg, TransportError};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    struct SwallowPingSession {
        inner: Box<dyn Session>,
    }

    impl Session for SwallowPingSession {
        fn peer_id(&self) -> DeviceId {
            self.inner.peer_id()
        }
        fn send(&mut self, msg: SyncMsg) -> BoxFuture<'_, Result<(), TransportError>> {
            if matches!(msg, SyncMsg::Ping) {
                return Box::pin(async { Ok(()) });
            }
            self.inner.send(msg)
        }
        fn recv(&mut self) -> BoxFuture<'_, Result<Option<SyncMsg>, TransportError>> {
            self.inner.recv()
        }
    }

    struct FirstSessionSwallowsPingTransport {
        inner: Arc<dyn Transport>,
        connect_attempts: Arc<AtomicUsize>,
    }

    impl Transport for FirstSessionSwallowsPingTransport {
        fn local_id(&self) -> DeviceId {
            self.inner.local_id()
        }
        fn connect(
            &self,
            peer: DeviceId,
        ) -> BoxFuture<'_, Result<Box<dyn Session>, TransportError>> {
            Box::pin(async move {
                let attempt = self.connect_attempts.fetch_add(1, Ordering::SeqCst) + 1;
                let session = self.inner.connect(peer).await?;
                if attempt == 1 {
                    Ok(Box::new(SwallowPingSession { inner: session }) as Box<dyn Session>)
                } else {
                    Ok(session)
                }
            })
        }
        fn accept(&self) -> BoxFuture<'_, Result<Box<dyn Session>, TransportError>> {
            self.inner.accept()
        }
        fn fetch_blob(
            &self,
            peer: DeviceId,
            hash: ContentHash,
        ) -> BoxFuture<'_, Result<Vec<u8>, TransportError>> {
            self.inner.fetch_blob(peer, hash)
        }
    }

    tokio::time::timeout(Duration::from_secs(5), async {
        let net = MemoryNetwork::new();
        let a = TestNode::new("A", &net, SyncConfig::default());
        let b = TestNode::new("B", &net, SyncConfig::default());
        let b_id = b.engine.local_id();
        pair_bidirectional(&a, &b, 1_000).await;

        // 缩短测试心跳间隔与超时窗口（生产默认仍严格为 30s / 10s）
        a.engine
            .set_keepalive_timings(Duration::from_millis(60), Duration::from_millis(120));

        let connect_attempts = Arc::new(AtomicUsize::new(0));
        let wrapped_a: Arc<dyn Transport> = Arc::new(FirstSessionSwallowsPingTransport {
            inner: Arc::clone(&a.transport),
            connect_attempts: Arc::clone(&connect_attempts),
        });

        let b_accept = {
            let eng = b.engine.clone();
            let tr = Arc::clone(&b.transport);
            tokio::spawn(async move {
                while let Ok(session) = tr.accept().await {
                    let e = eng.clone();
                    let t = Arc::clone(&tr);
                    tokio::spawn(async move {
                        let _ = e.handle_session(session, t, false).await;
                    });
                }
            })
        };

        let permit = a.engine.sync_permit().unwrap();
        let a_handles = a.engine.clone().spawn_background(wrapped_a, permit);

        // 1. 首次建连进入 Live，此时尚未收到 Pong
        while a.engine.peer_states().get(&b_id) != Some(&PeerConnectionState::Live) {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(connect_attempts.load(Ordering::SeqCst), 1);
        assert_eq!(a.engine.peer_rtt_ms(b_id), None);

        // 2. 假死会话吞掉 Ping 不回 Pong -> 超时踢除、记录 keepalive_timeout 诊断并立即重连恢复
        tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                let reconnected = connect_attempts.load(Ordering::SeqCst) >= 2;
                let diagnosed = a.engine.has_peer_diagnostic(b_id, "keepalive_timeout");
                let live = a.engine.peer_states().get(&b_id) == Some(&PeerConnectionState::Live);
                let has_rtt = a.engine.peer_rtt_ms(b_id).is_some();
                if reconnected && diagnosed && live && has_rtt {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(15)).await;
            }
        })
        .await
        .expect(
            "keepalive timeout must evict stale session, log diagnostic, and recover via reconnect",
        );

        // 3. 验证重连后的新会话可正常实时同步
        a.copy_text("recovered-after-keepalive-timeout", 2_000)
            .await
            .unwrap();
        tokio::time::timeout(Duration::from_secs(1), async {
            while !qa_has_text(&b, "recovered-after-keepalive-timeout").await {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();

        for h in a_handles {
            h.abort();
        }
        b_accept.abort();
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn simultaneous_connect_converges_to_single_live_session() {
    use orava_core::DeviceId;
    use orava_sync::{BoxFuture, PeerConnectionState, Session, SyncMsg, TransportError};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;
    use tokio::sync::Barrier;

    struct CountingRecvSession {
        inner: Box<dyn Session>,
        push_recv_count: Arc<AtomicUsize>,
    }

    impl Session for CountingRecvSession {
        fn peer_id(&self) -> DeviceId {
            self.inner.peer_id()
        }
        fn send(&mut self, msg: SyncMsg) -> BoxFuture<'_, Result<(), TransportError>> {
            self.inner.send(msg)
        }
        fn recv(&mut self) -> BoxFuture<'_, Result<Option<SyncMsg>, TransportError>> {
            Box::pin(async move {
                let msg = self.inner.recv().await?;
                if matches!(msg, Some(SyncMsg::Push { .. })) {
                    self.push_recv_count.fetch_add(1, Ordering::SeqCst);
                }
                Ok(msg)
            })
        }
    }

    tokio::time::timeout(Duration::from_secs(5), async {
        let net = MemoryNetwork::new();
        let n1 = TestNode::new("N1", &net, SyncConfig::default());
        let n2 = TestNode::new("N2", &net, SyncConfig::default());
        let (low, high) = if n1.engine.local_id() < n2.engine.local_id() {
            (n1, n2)
        } else {
            (n2, n1)
        };
        let low_id = low.engine.local_id();
        let high_id = high.engine.local_id();
        assert!(low_id < high_id);
        pair_bidirectional(&low, &high, 1_000).await;

        let low_push_recvs = Arc::new(AtomicUsize::new(0));
        let high_push_recvs = Arc::new(AtomicUsize::new(0));

        // 双方并发互相 connect + accept（模拟同时上线双端互拨）
        let barrier = Arc::new(Barrier::new(2));
        let low_dial = {
            let b = Arc::clone(&barrier);
            let tr = Arc::clone(&low.transport);
            tokio::spawn(async move {
                b.wait().await;
                tr.connect(high_id).await.unwrap()
            })
        };
        let high_dial = {
            let b = Arc::clone(&barrier);
            let tr = Arc::clone(&high.transport);
            tokio::spawn(async move {
                b.wait().await;
                tr.connect(low_id).await.unwrap()
            })
        };
        let (low_out_raw, high_out_raw) = tokio::join!(low_dial, high_dial);
        let low_out_session: Box<dyn Session> = Box::new(CountingRecvSession {
            inner: low_out_raw.unwrap(),
            push_recv_count: Arc::clone(&low_push_recvs),
        });
        let high_out_session: Box<dyn Session> = Box::new(CountingRecvSession {
            inner: high_out_raw.unwrap(),
            push_recv_count: Arc::clone(&high_push_recvs),
        });
        let low_in_session: Box<dyn Session> = Box::new(CountingRecvSession {
            inner: low.transport.accept().await.unwrap(),
            push_recv_count: Arc::clone(&low_push_recvs),
        });
        let high_in_session: Box<dyn Session> = Box::new(CountingRecvSession {
            inner: high.transport.accept().await.unwrap(),
            push_recv_count: Arc::clone(&high_push_recvs),
        });

        let low_out_task = {
            let e = low.engine.clone();
            let t = Arc::clone(&low.transport);
            tokio::spawn(async move { e.handle_session(low_out_session, t, true).await })
        };
        let low_in_task = {
            let e = low.engine.clone();
            let t = Arc::clone(&low.transport);
            tokio::spawn(async move { e.handle_session(low_in_session, t, false).await })
        };
        let high_out_task = {
            let e = high.engine.clone();
            let t = Arc::clone(&high.transport);
            tokio::spawn(async move { e.handle_session(high_out_session, t, true).await })
        };
        let high_in_task = {
            let e = high.engine.clone();
            let t = Arc::clone(&high.transport);
            tokio::spawn(async move { e.handle_session(high_in_session, t, false).await })
        };

        // 败者会话（low 的入站、high 的出站）必须干净退出返回 Ok(())
        assert!(low_in_task.await.unwrap().is_ok());
        assert!(high_out_task.await.unwrap().is_ok());

        // 赢家会话（low 的出站、high 的入站）稳定收敛为唯一主会话
        while low.engine.active_live_session_summary(high_id) != (1, Some(true))
            || high.engine.active_live_session_summary(low_id) != (1, Some(false))
        {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(
            low.engine.peer_states().get(&high_id),
            Some(&PeerConnectionState::Live)
        );
        assert_eq!(
            high.engine.peer_states().get(&low_id),
            Some(&PeerConnectionState::Live)
        );
        // 绝无 exchange_failed 误报
        assert!(!low.engine.peer_exchange(high_id).1);
        assert!(!high.engine.peer_exchange(low_id).1);
        assert!(!low.engine.has_peer_diagnostic(high_id, "exchange_failed"));
        assert!(!high.engine.has_peer_diagnostic(low_id, "exchange_failed"));

        // 后续双向 Push 各自严格单次送达
        low.copy_text("single-push-from-low", 2_000).await.unwrap();
        while !qa_has_text(&high, "single-push-from-low").await {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        tokio::time::sleep(Duration::from_millis(80)).await;
        assert_eq!(high_push_recvs.load(Ordering::SeqCst), 1);

        high.copy_text("single-push-from-high", 2_100)
            .await
            .unwrap();
        while !qa_has_text(&low, "single-push-from-high").await {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        tokio::time::sleep(Duration::from_millis(80)).await;
        assert_eq!(low_push_recvs.load(Ordering::SeqCst), 1);

        low_out_task.abort();
        high_in_task.abort();
    })
    .await
    .unwrap();
}

mod live_regressions {
    use super::*;
    use orava_store::SyncMode;
    use orava_sync::{SYNC_PROTO_VERSION, Session, SyncMsg, VersionVector};
    use std::time::Duration;
    use tokio::time::timeout;

    async fn paired() -> (TestNode, TestNode) {
        let net = MemoryNetwork::new();
        let a = TestNode::new("a", &net, SyncConfig::default());
        let b = TestNode::new("b", &net, SyncConfig::default());
        pair_bidirectional(&a, &b, 1000).await;
        sync_pair(&a, &b).await;
        (a, b)
    }

    async fn incoming(
        a: &TestNode,
        b: &TestNode,
    ) -> (
        Box<dyn Session>,
        tokio::task::JoinHandle<Result<(), SyncError>>,
    ) {
        let wire = b.transport.connect(a.engine.local_id()).await.unwrap();
        let session = a.transport.accept().await.unwrap();
        let engine = a.engine.clone();
        let transport = a.transport.clone();
        let task =
            tokio::spawn(async move { engine.handle_session(session, transport, false).await });
        (wire, task)
    }

    async fn handshake(wire: &mut dyn Session, b: &TestNode) -> VersionVector {
        let vv = VersionVector::from_map(b.engine.store().version_vector().await.unwrap());
        wire.send(SyncMsg::Hello {
            device_id: b.engine.local_id(),
            proto_ver: SYNC_PROTO_VERSION,
            vv: vv.clone(),
            device_name: "b".into(),
            platform: "test".into(),
        })
        .await
        .unwrap();
        assert!(matches!(
            wire.recv().await.unwrap(),
            Some(SyncMsg::Hello { .. })
        ));
        wire.send(SyncMsg::Ops {
            ops: vec![],
            has_more: false,
        })
        .await
        .unwrap();
        assert!(matches!(
            wire.recv().await.unwrap(),
            Some(SyncMsg::Ops { .. })
        ));
        assert!(matches!(
            wire.recv().await.unwrap(),
            Some(SyncMsg::Ack { .. })
        ));
        vv
    }

    #[tokio::test]
    async fn committed_during_final_ack_reaches_live_peer() {
        let (a, b) = paired().await;
        let (mut wire, task) = incoming(&a, &b).await;
        let vv = handshake(&mut *wire, &b).await;
        // 对端已收完差量，尚未发回最后一个 Ack。
        let id = a.copy_text("during ack", 5000).await.unwrap();
        wire.send(SyncMsg::Ack { vv: vv.clone() }).await.unwrap();
        let msg = timeout(Duration::from_secs(2), wire.recv())
            .await
            .unwrap()
            .unwrap();
        assert!(
            matches!(msg,Some(SyncMsg::Push{op}) if matches!(op.op,orava_sync::Op::ClipAdded{id:received,..} if received==id))
        );
        drop(wire);
        timeout(Duration::from_secs(2), task)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
    }

    #[tokio::test]
    async fn lagged_live_broadcast_recovers_all_ops_after_final_ack() {
        let (a, b) = paired().await;
        let (mut wire, task) = incoming(&a, &b).await;
        let vv = handshake(&mut *wire, &b).await;

        // 在对端发回最终 Ack 前提交超过 broadcast 容量(256) 的本地记录，制造 RecvError::Lagged。
        let total = 270usize;
        let mut expected_ids = Vec::with_capacity(total);
        for i in 0..total {
            let id = a
                .copy_text(&format!("lagged-{i}"), 6_000 + i as u64)
                .await
                .unwrap();
            expected_ids.push(id);
        }

        wire.send(SyncMsg::Ack { vv: vv.clone() }).await.unwrap();

        let a_id = a.engine.local_id();
        let mut received_seqs = std::collections::BTreeSet::new();
        let mut received_ids = std::collections::HashSet::new();
        while received_ids.len() < total {
            let msg = timeout(Duration::from_secs(5), wire.recv())
                .await
                .unwrap()
                .unwrap()
                .expect("live session closed before delivering lagged ops");
            match msg {
                SyncMsg::Ops { ops, has_more } => {
                    for op in ops {
                        if op.origin == a_id {
                            received_seqs.insert(op.seq);
                            if let orava_sync::Op::ClipAdded { id, .. } = op.op {
                                received_ids.insert(id);
                            }
                        }
                    }
                    if !has_more {
                        let mut ack_entries = vv.entries.clone();
                        if let Some(&max_seq) = received_seqs.iter().next_back() {
                            ack_entries.insert(a_id, max_seq);
                        }
                        wire.send(SyncMsg::Ack {
                            vv: VersionVector {
                                entries: ack_entries,
                            },
                        })
                        .await
                        .unwrap();
                    }
                }
                SyncMsg::Push { op } if op.origin == a_id => {
                    received_seqs.insert(op.seq);
                    if let orava_sync::Op::ClipAdded { id, .. } = op.op {
                        received_ids.insert(id);
                    }
                }
                _ => {}
            }
        }
        for id in expected_ids {
            assert!(received_ids.contains(&id), "missing lagged clip {id}");
        }
        drop(wire);
        timeout(Duration::from_secs(2), task)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
    }

    #[tokio::test]
    async fn re_pair_advances_past_persisted_removal_after_clock_rollback() {
        let (a, b) = paired().await;
        let peer = b.engine.local_id();
        let ahead = orava_core::Hlc::new(8_000_000_000_000, 42).unwrap();
        assert!(
            a.engine
                .store()
                .remove_device_at(peer, ahead)
                .await
                .unwrap()
        );
        let add = a
            .engine
            .record_device_added(b.engine.local_device_info(), 100)
            .await
            .unwrap();
        let device = a.engine.store().get_device(peer).await.unwrap().unwrap();
        assert!(add.hlc > ahead);
        assert_eq!(device.added_hlc, Some(add.hlc));
        assert!(device.trusted);
        assert_eq!(device.sync_mode, SyncMode::Both);
    }

    #[tokio::test]
    async fn stalled_final_ack_leaves_catching_up() {
        use orava_sync::{PeerConnectionState, TransportError};
        let (a, b) = paired().await;
        a.engine.set_handshake_timeout(Duration::from_millis(400));
        let (mut wire, task) = incoming(&a, &b).await;
        handshake(&mut *wire, &b).await;
        let peer = b.engine.local_id();
        assert_eq!(
            a.engine.peer_states()[&peer],
            PeerConnectionState::CatchingUp
        );
        let result = timeout(Duration::from_secs(2), task)
            .await
            .unwrap()
            .unwrap();
        assert!(
            matches!(result, Err(SyncError::Transport(TransportError::Io(s))) if s == "catchup handshake timed out")
        );
        assert_eq!(a.engine.peer_states()[&peer], PeerConnectionState::Backoff);
    }

    #[tokio::test]
    async fn removal_and_repair_survive_history_online_and_offline() {
        use orava_sync::PeerConnectionState;
        for (online, send_only) in [(false, false), (true, false), (true, true)] {
            let net = MemoryNetwork::new();
            let a = TestNode::new("a", &net, SyncConfig::default());
            let b = TestNode::new("b", &net, SyncConfig::default());
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_millis() as u64;
            pair_bidirectional(&a, &b, now).await;
            let aid = a.engine.local_id();
            let bid = b.engine.local_id();
            let mut tasks = Vec::new();
            if send_only {
                sync_pair(&a, &b).await;
                b.engine
                    .store()
                    .set_device_sync_mode(aid, SyncMode::Send)
                    .await
                    .unwrap();
                a.copy_text("skipped before removal", now + 500).await;
            }
            if online {
                let (session, task) = incoming(&a, &b).await;
                tasks.push(task);
                let engine = b.engine.clone();
                let tr = b.transport.clone();
                tasks.push(tokio::spawn(async move {
                    engine.handle_session(session, tr, true).await
                }));
                timeout(Duration::from_secs(3), async {
                    while a.engine.peer_states().get(&bid) != Some(&PeerConnectionState::Live)
                        || b.engine.peer_states().get(&aid) != Some(&PeerConnectionState::Live)
                    {
                        tokio::time::sleep(Duration::from_millis(5)).await;
                    }
                })
                .await
                .unwrap();
            }
            let removal = a
                .engine
                .record_device_removed(bid, now + 10000)
                .await
                .unwrap();
            for task in tasks {
                let _ = timeout(Duration::from_secs(2), task)
                    .await
                    .unwrap()
                    .unwrap();
            }
            assert!(!qa_has_text(&b, "skipped before removal").await);
            let peer = b.engine.store().get_device(aid).await.unwrap().unwrap();
            assert_eq!(peer.trusted, !online);
            if online {
                assert_eq!(peer.sync_mode, SyncMode::Off);
                assert_eq!(peer.added_hlc, Some(removal.hlc));
                assert!(
                    b.engine
                        .store()
                        .get_device(bid)
                        .await
                        .unwrap()
                        .unwrap()
                        .trusted
                );
            } else {
                assert!(
                    !b.engine
                        .store()
                        .version_vector()
                        .await
                        .unwrap()
                        .contains_key(&aid)
                );
            }
            pair_bidirectional(&a, &b, now + 20000).await;
            sync_pair(&a, &b).await;
            for (node, other) in [(&a, bid), (&b, aid)] {
                for id in [node.engine.local_id(), other] {
                    let device = node.engine.store().get_device(id).await.unwrap().unwrap();
                    assert!(device.trusted);
                    assert_eq!(device.sync_mode, SyncMode::Both);
                }
            }
            assert_eq!(
                a.engine.store().version_vector().await.unwrap(),
                b.engine.store().version_vector().await.unwrap()
            );
            a.copy_text("a after repair", now + 30000).await;
            b.copy_text("b after repair", now + 31000).await;
            sync_pair(&a, &b).await;
            assert!(qa_has_text(&a, "b after repair").await);
            assert!(qa_has_text(&b, "a after repair").await);
        }
    }

    #[tokio::test]
    async fn regression_off_rejects_inbound_before_hello() {
        let (a, b) = paired().await;
        a.engine
            .store()
            .set_device_sync_mode(b.engine.local_id(), SyncMode::Off)
            .await
            .unwrap();
        let (_wire, task) = incoming(&a, &b).await;
        assert!(
            timeout(Duration::from_secs(1), task)
                .await
                .unwrap()
                .unwrap()
                .is_err()
        );
    }

    #[tokio::test]
    async fn regression_removed_before_final_ack_cannot_enter_live() {
        let (a, b) = paired().await;
        let (mut wire, task) = incoming(&a, &b).await;
        let vv = handshake(&mut *wire, &b).await;
        a.engine
            .record_device_removed(b.engine.local_id(), 2000)
            .await
            .unwrap();
        let _ = wire.send(SyncMsg::Ack { vv }).await;
        timeout(Duration::from_secs(1), task)
            .await
            .unwrap()
            .unwrap()
            .unwrap_err();
        assert_eq!(
            a.engine.active_live_session_summary(b.engine.local_id()).0,
            0
        );
    }

    #[tokio::test]
    async fn regression_live_ack_and_empty_ops_quiesce() {
        let (a, b) = paired().await;
        let (mut wire, task) = incoming(&a, &b).await;
        let vv = handshake(&mut *wire, &b).await;
        wire.send(SyncMsg::Ack { vv: vv.clone() }).await.unwrap();
        wire.send(SyncMsg::Ack { vv: vv.clone() }).await.unwrap();
        wire.send(SyncMsg::Ops {
            ops: vec![],
            has_more: false,
        })
        .await
        .unwrap();
        wire.send(SyncMsg::Ping).await.unwrap();
        assert_eq!(
            timeout(Duration::from_secs(1), wire.recv())
                .await
                .unwrap()
                .unwrap(),
            Some(SyncMsg::Pong)
        );
        task.abort();
    }

    #[tokio::test]
    async fn regression_blob_queue_advances_past_slow_failed_page_once() {
        use orava_core::DeviceId;
        use orava_sync::{BoxFuture, TransportError};
        use std::sync::atomic::{AtomicUsize, Ordering};

        struct PartialSource {
            inner: Arc<dyn Transport>,
            calls: AtomicUsize,
        }
        impl Transport for PartialSource {
            fn local_id(&self) -> DeviceId {
                self.inner.local_id()
            }
            fn connect(
                &self,
                peer: DeviceId,
            ) -> BoxFuture<'_, Result<Box<dyn Session>, TransportError>> {
                self.inner.connect(peer)
            }
            fn accept(&self) -> BoxFuture<'_, Result<Box<dyn Session>, TransportError>> {
                self.inner.accept()
            }
            fn fetch_blob(
                &self,
                peer: DeviceId,
                hash: ContentHash,
            ) -> BoxFuture<'_, Result<Vec<u8>, TransportError>> {
                Box::pin(async move {
                    if self.calls.fetch_add(1, Ordering::Relaxed) < 32 {
                        tokio::time::sleep(Duration::from_millis(2)).await;
                        return Err(TransportError::BlobNotFound);
                    }
                    self.inner.fetch_blob(peer, hash).await
                })
            }
        }
        let (a, b) = paired().await;
        for i in 0..67 {
            let raw = RawClip {
                formats: vec![Format::new(
                    "image/png",
                    vec![i; INLINE_THRESHOLD_BYTES + 1],
                )],
                source_app: None,
                is_sensitive: false,
                captured_at_ms: 3000 + u64::from(i),
            };
            let CaptureOutcome::New(clip) = prepare(raw, &mut b.capture_ctx.lock().unwrap()) else {
                panic!("expected image")
            };
            b.engine.store().insert(clip.clone()).await.unwrap();
            b.engine.record_local_clip(&clip).await.unwrap();
        }
        let partial = Arc::new(PartialSource {
            inner: a.transport.clone(),
            calls: AtomicUsize::new(0),
        });
        let (recv, send) = tokio::join!(
            a.engine
                .sync_records_with_peer(partial.clone(), b.engine.local_id()),
            b.engine.accept_once(b.transport.clone())
        );
        assert_eq!(recv.unwrap(), 67);
        send.unwrap();
        timeout(Duration::from_secs(4), async {
            while a.engine.store().missing_blobs(100).await.unwrap().len() > 32 {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .unwrap();
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(partial.calls.load(Ordering::Relaxed), 67);
        assert_eq!(a.engine.store().missing_blobs(100).await.unwrap().len(), 32);
    }

    #[tokio::test]
    async fn regression_crossed_ping_and_push_do_not_replace_pong() {
        let (a, b) = paired().await;
        a.engine
            .set_keepalive_timings(Duration::from_millis(30), Duration::from_millis(100));
        let (mut wire, task) = incoming(&a, &b).await;
        let vv = handshake(&mut *wire, &b).await;
        wire.send(SyncMsg::Ack { vv: vv.clone() }).await.unwrap();
        assert_eq!(
            timeout(Duration::from_secs(1), wire.recv())
                .await
                .unwrap()
                .unwrap(),
            Some(SyncMsg::Ping)
        );
        wire.send(SyncMsg::Ping).await.unwrap();
        assert_eq!(wire.recv().await.unwrap(), Some(SyncMsg::Pong));
        wire.send(SyncMsg::Pong).await.unwrap();
        assert_eq!(wire.recv().await.unwrap(), Some(SyncMsg::Ping));
        assert!(a.engine.peer_rtt_ms(b.engine.local_id()).is_some());
        let op = b
            .engine
            .store()
            .ops_since(&BTreeMap::new(), 1, 65536)
            .await
            .unwrap();
        let op = orava_sync::OpEnvelope::decode(&op[0].payload).unwrap();
        for _ in 0..30 {
            if wire.send(SyncMsg::Push { op: op.clone() }).await.is_err() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(
            a.engine
                .has_peer_diagnostic(b.engine.local_id(), "keepalive_timeout")
        );
        assert!(task.await.unwrap().is_err());
    }
}

#[tokio::test]
async fn slow_blob_fetch_does_not_block_control_stream_or_keepalive() {
    use orava_sync::{PeerConnectionState, SYNC_PROTO_VERSION, SyncMsg, VersionVector};
    use std::time::{Duration, Instant};

    tokio::time::timeout(Duration::from_secs(8), async {
        let net = MemoryNetwork::new();
        let sender = TestNode::new("Sender", &net, SyncConfig::default());
        let receiver = TestNode::new("Receiver", &net, SyncConfig::default());
        let sender_id = sender.engine.local_id();
        let receiver_id = receiver.engine.local_id();
        pair_bidirectional(&sender, &receiver, 1_000).await;

        // 先完成基线同步（把 DeviceAdded 等元数据对齐）
        sync_pair(&sender, &receiver).await;

        // Mock Transport 的 fetch_blob 故意 sleep 1.5 秒
        net.set_fetch_blob_delay(receiver_id, sender_id, Some(Duration::from_millis(1_500)));

        // 建立直连会话：receiver 跑完整 handle_session，sender 端手工驱动协议帧精确测量延迟
        let mut sender_wire = sender.transport.connect(receiver_id).await.unwrap();
        let recv_session = receiver.transport.accept().await.unwrap();
        let recv_task = {
            let e = receiver.engine.clone();
            let t = Arc::clone(&receiver.transport);
            tokio::spawn(async move { e.handle_session(recv_session, t, false).await })
        };

        // 握手进入 Live
        let baseline_vv =
            VersionVector::from_map(sender.engine.store().version_vector().await.unwrap());
        sender_wire
            .send(SyncMsg::Hello {
                device_id: sender_id,
                proto_ver: SYNC_PROTO_VERSION,
                vv: baseline_vv.clone(),
                device_name: "Sender".into(),
                platform: "test".into(),
            })
            .await
            .unwrap();
        assert!(matches!(
            sender_wire.recv().await.unwrap(),
            Some(SyncMsg::Hello { .. })
        ));
        sender_wire
            .send(SyncMsg::Ops {
                ops: Vec::new(),
                has_more: false,
            })
            .await
            .unwrap();
        assert!(matches!(
            sender_wire.recv().await.unwrap(),
            Some(SyncMsg::Ops {
                has_more: false,
                ..
            })
        ));
        sender_wire
            .send(SyncMsg::Ack {
                vv: baseline_vv.clone(),
            })
            .await
            .unwrap();
        assert!(matches!(
            sender_wire.recv().await.unwrap(),
            Some(SyncMsg::Ack { .. })
        ));

        while receiver.engine.peer_states().get(&sender_id) != Some(&PeerConnectionState::Live) {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }

        // 在 sender 本地构造两张大图与一条纯文本（仅生成 OpEnvelope，经手工 wire 发送）
        let img1_bytes = vec![0xA1u8; INLINE_THRESHOLD_BYTES + 4096];
        let img1_hash = ContentHash::compute(&img1_bytes);
        let CaptureOutcome::New(img1_prep) = prepare(
            RawClip {
                formats: vec![Format::new("image/png", img1_bytes.clone())],
                source_app: Some("Snap1".into()),
                is_sensitive: false,
                captured_at_ms: 3_000,
            },
            &mut sender.capture_ctx.lock().unwrap(),
        ) else {
            panic!("expected New for img1");
        };
        sender
            .engine
            .store()
            .insert(img1_prep.clone())
            .await
            .unwrap();
        let img1_env = sender.engine.record_local_clip(&img1_prep).await.unwrap();

        let CaptureOutcome::New(text_prep) = prepare(
            RawClip {
                formats: vec![Format::text("fast-text-behind-slow-blob")],
                source_app: Some("Notes".into()),
                is_sensitive: false,
                captured_at_ms: 3_010,
            },
            &mut sender.capture_ctx.lock().unwrap(),
        ) else {
            panic!("expected New for text");
        };
        sender
            .engine
            .store()
            .insert(text_prep.clone())
            .await
            .unwrap();
        let text_env = sender.engine.record_local_clip(&text_prep).await.unwrap();

        let img2_bytes = vec![0xB2u8; INLINE_THRESHOLD_BYTES + 4096];
        let img2_hash = ContentHash::compute(&img2_bytes);
        let CaptureOutcome::New(img2_prep) = prepare(
            RawClip {
                formats: vec![Format::new("image/png", img2_bytes.clone())],
                source_app: Some("Snap2".into()),
                is_sensitive: false,
                captured_at_ms: 3_020,
            },
            &mut sender.capture_ctx.lock().unwrap(),
        ) else {
            panic!("expected New for img2");
        };
        sender
            .engine
            .store()
            .insert(img2_prep.clone())
            .await
            .unwrap();
        let img2_env = sender.engine.record_local_clip(&img2_prep).await.unwrap();

        // 连续发送：大图 Push -> 纯文本 Push -> Ping
        let t0 = Instant::now();
        sender_wire
            .send(SyncMsg::Push { op: img1_env })
            .await
            .unwrap();
        sender_wire
            .send(SyncMsg::Push { op: text_env })
            .await
            .unwrap();
        sender_wire.send(SyncMsg::Ping).await.unwrap();

        // 等待 Pong，验证控制流绝未被 1.5s fetch_blob 阻塞
        tokio::time::timeout(Duration::from_millis(200), async {
            loop {
                match sender_wire.recv().await.unwrap() {
                    Some(SyncMsg::Pong) => break,
                    Some(SyncMsg::Ping) => {
                        sender_wire.send(SyncMsg::Pong).await.unwrap();
                    }
                    other => panic!("unexpected wire frame while waiting Pong: {other:?}"),
                }
            }
        })
        .await
        .expect("text Push and Ping/Pong must complete within 200ms even with 1.5s slow blob");

        assert!(t0.elapsed() < Duration::from_millis(200));
        assert!(qa_has_text(&receiver, "fast-text-behind-slow-blob").await);
        // 此时第一张大图仍在后台下载中，尚未落盘
        assert!(
            receiver
                .engine
                .store()
                .read_blob(img1_hash)
                .await
                .unwrap()
                .is_none()
        );

        // 第一张大图仍在拉取时再推第二张大图，验证 queue_missing_blobs 的 pending_rerun 不会漏图
        sender_wire
            .send(SyncMsg::Push { op: img2_env })
            .await
            .unwrap();

        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let got1 = receiver.engine.store().read_blob(img1_hash).await.unwrap();
                let got2 = receiver.engine.store().read_blob(img2_hash).await.unwrap();
                if got1.as_deref() == Some(img1_bytes.as_slice())
                    && got2.as_deref() == Some(img2_bytes.as_slice())
                {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
        })
        .await
        .expect("both background blob fetches (including pending_rerun) must complete");

        recv_task.abort();
    })
    .await
    .unwrap();
}

fn sample_large_png(seed: u8, len: usize) -> Vec<u8> {
    let mut bytes = vec![0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a];
    bytes.resize(len.max(INLINE_THRESHOLD_BYTES + 1024), seed);
    bytes
}

async fn copy_large_image(node: &TestNode, png: Vec<u8>, now_ms: u64) -> orava_core::ClipId {
    let raw = RawClip {
        formats: vec![Format::new("image/png", png)],
        source_app: Some("ScreenCapture".to_owned()),
        is_sensitive: false,
        captured_at_ms: now_ms,
    };
    let outcome = {
        let mut ctx = node.capture_ctx.lock().unwrap();
        prepare(raw, &mut ctx)
    };
    let CaptureOutcome::New(prepared) = outcome else {
        panic!("expected new image clip");
    };
    let commit = node.engine.insert_clip(prepared).await.unwrap();
    commit.inserted.summary.id
}

#[tokio::test]
async fn blob_arrived_event_emitted_after_put_blob_and_resolves_clip_id() {
    let net = MemoryNetwork::new();
    let a = TestNode::new("A", &net, SyncConfig::default());
    let b = TestNode::new("B", &net, SyncConfig::default());
    pair_bidirectional(&a, &b, 1_000).await;

    let png = sample_large_png(0xAB, 96 * 1024);
    let expected_hash = ContentHash::compute(&png);
    let clip_id = copy_large_image(&a, png, 2_000).await;

    let mut events = b.engine.subscribe_events();
    sync_pair(&a, &b).await;

    let mut saw_blob_arrived = false;
    while let Ok(ev) = events.try_recv() {
        if let SyncEvent::BlobArrived { hash } = ev
            && hash == expected_hash
        {
            saw_blob_arrived = true;
            break;
        }
    }
    assert!(saw_blob_arrived, "expected SyncEvent::BlobArrived");
    assert_eq!(
        b.engine
            .store()
            .clip_ids_by_blob_hash(expected_hash)
            .await
            .unwrap(),
        vec![clip_id]
    );
    assert!(
        b.engine
            .store()
            .missing_blobs_for_clip(clip_id)
            .await
            .unwrap()
            .is_empty()
    );
}

struct FlakyBlobTransport {
    inner: Arc<dyn Transport>,
    fail_times: std::sync::atomic::AtomicUsize,
    delay: std::time::Duration,
    fetch_calls: Arc<std::sync::atomic::AtomicUsize>,
}

impl Transport for FlakyBlobTransport {
    fn local_id(&self) -> orava_core::DeviceId {
        self.inner.local_id()
    }

    fn connect(
        &self,
        peer: orava_core::DeviceId,
    ) -> orava_sync::BoxFuture<'_, Result<Box<dyn orava_sync::Session>, orava_sync::TransportError>>
    {
        self.inner.connect(peer)
    }

    fn accept(
        &self,
    ) -> orava_sync::BoxFuture<'_, Result<Box<dyn orava_sync::Session>, orava_sync::TransportError>>
    {
        self.inner.accept()
    }

    fn fetch_blob(
        &self,
        peer: orava_core::DeviceId,
        hash: ContentHash,
    ) -> orava_sync::BoxFuture<'_, Result<Vec<u8>, orava_sync::TransportError>> {
        self.fetch_calls
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let remaining = self.fail_times.load(std::sync::atomic::Ordering::SeqCst);
        if remaining > 0
            && self
                .fail_times
                .compare_exchange(
                    remaining,
                    remaining - 1,
                    std::sync::atomic::Ordering::SeqCst,
                    std::sync::atomic::Ordering::SeqCst,
                )
                .is_ok()
        {
            return Box::pin(async {
                Err(orava_sync::TransportError::Io(
                    "transient blob fetch failure".to_owned(),
                ))
            });
        }
        let inner = Arc::clone(&self.inner);
        let delay = self.delay;
        Box::pin(async move {
            if !delay.is_zero() {
                tokio::time::sleep(delay).await;
            }
            inner.fetch_blob(peer, hash).await
        })
    }
}

#[tokio::test]
async fn blob_fetch_retries_with_backoff_after_transient_failure() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    const {
        assert!(
            orava_sync::AUTO_FETCH_BLOB_MAX_BYTES >= 16 * 1024 * 1024,
            "auto fetch limit must be at least 16 MiB"
        );
    }

    let net = MemoryNetwork::new();
    let a = TestNode::new("A", &net, SyncConfig::default());
    let b = TestNode::new("B", &net, SyncConfig::default());
    pair_bidirectional(&a, &b, 1_000).await;

    b.engine.set_blob_retry_backoff(vec![
        Duration::from_millis(15),
        Duration::from_millis(25),
        Duration::from_millis(40),
    ]);

    let png = sample_large_png(0xCD, 80 * 1024);
    let expected_hash = ContentHash::compute(&png);
    let clip_id = copy_large_image(&a, png, 2_000).await;

    let fetch_calls = Arc::new(AtomicUsize::new(0));
    let flaky_b_transport: Arc<dyn Transport> = Arc::new(FlakyBlobTransport {
        inner: Arc::clone(&b.transport),
        fail_times: AtomicUsize::new(2),
        delay: Duration::ZERO,
        fetch_calls: Arc::clone(&fetch_calls),
    });

    let mut events = b.engine.subscribe_events();
    let a_engine = a.engine.clone();
    let a_tr = Arc::clone(&a.transport);
    let accept_task = tokio::spawn(async move { a_engine.accept_once(a_tr).await });

    b.engine
        .sync_records_with_peer(Arc::clone(&flaky_b_transport), a.engine.local_id())
        .await
        .unwrap();
    accept_task.await.unwrap().unwrap();

    // 等待后台退避重试最终拉取成功并广播 BlobArrived
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            match events.recv().await {
                Ok(SyncEvent::BlobArrived { hash }) if hash == expected_hash => break,
                Ok(_) => {}
                Err(err) => panic!("event channel closed: {err}"),
            }
        }
    })
    .await
    .unwrap();

    assert_eq!(fetch_calls.load(Ordering::SeqCst), 3);
    assert!(
        b.engine
            .store()
            .missing_blobs_for_clip(clip_id)
            .await
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn on_demand_fetch_clip_missing_blobs_coalesces_concurrent_requests() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    let net = MemoryNetwork::new();
    let a = TestNode::new("A", &net, SyncConfig::default());
    let b = TestNode::new("B", &net, SyncConfig::default());
    pair_bidirectional(&a, &b, 1_000).await;

    let a_id = a.engine.local_id();
    let a_tr = Arc::clone(&a.transport);
    let b_tr = Arc::clone(&b.transport);
    let a_engine = a.engine.clone();
    let b_engine = b.engine.clone();
    let a_live = tokio::spawn(async move {
        let session = a_tr.accept().await.unwrap();
        let _ = a_engine.handle_session(session, a_tr, false).await;
    });
    let b_live = tokio::spawn(async move {
        let session = b_tr.connect(a_id).await.unwrap();
        let _ = b_engine.handle_session(session, b_tr, true).await;
    });

    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if b.engine.peer_states().get(&a_id) == Some(&orava_sync::PeerConnectionState::Live) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();

    let on_demand_png = sample_large_png(0x5A, 100 * 1024);
    let on_demand_hash = ContentHash::compute(&on_demand_png);
    a.engine
        .store()
        .put_blob(on_demand_hash, on_demand_png.clone())
        .await
        .unwrap();
    let on_demand_clip_id = orava_core::ClipId::new_v7(3_000);
    let hlc = orava_core::Hlc::new(3_000, 0).unwrap();
    b.engine
        .store()
        .apply_remote_op(
            a.engine.local_id(),
            999,
            hlc,
            b"manual_clip".to_vec(),
            orava_store::RemoteOpMutation::ClipAdded {
                id: on_demand_clip_id,
                content_hash: on_demand_hash,
                origin_device: a.engine.local_id(),
                created_hlc: hlc,
                kind: orava_core::Kind::Image,
                preview_text: String::new(),
                source_app: None,
                total_size: on_demand_png.len() as u64,
                formats: vec![orava_store::RemoteFormat::BlobRef {
                    mime: "image/png".to_owned(),
                    hash: on_demand_hash,
                    size: on_demand_png.len() as u64,
                }],
            },
        )
        .await
        .unwrap();

    let fetch_calls = Arc::new(AtomicUsize::new(0));
    let counting_transport: Arc<dyn Transport> = Arc::new(FlakyBlobTransport {
        inner: Arc::clone(&b.transport),
        fail_times: AtomicUsize::new(0),
        delay: Duration::from_millis(40),
        fetch_calls: Arc::clone(&fetch_calls),
    });

    let (r1, r2, r3, r4) = tokio::join!(
        b.engine.fetch_clip_missing_blobs(
            Arc::clone(&counting_transport),
            on_demand_clip_id,
            Duration::from_secs(5),
        ),
        b.engine.fetch_clip_missing_blobs(
            Arc::clone(&counting_transport),
            on_demand_clip_id,
            Duration::from_secs(5),
        ),
        b.engine.fetch_clip_missing_blobs(
            Arc::clone(&counting_transport),
            on_demand_clip_id,
            Duration::from_secs(5),
        ),
        b.engine.fetch_clip_missing_blobs(
            Arc::clone(&counting_transport),
            on_demand_clip_id,
            Duration::from_secs(5),
        ),
    );
    assert!(r1.unwrap());
    assert!(r2.unwrap());
    assert!(r3.unwrap());
    assert!(r4.unwrap());
    assert_eq!(fetch_calls.load(Ordering::SeqCst), 1);
    assert!(
        b.engine
            .store()
            .missing_blobs_for_clip(on_demand_clip_id)
            .await
            .unwrap()
            .is_empty()
    );

    a_live.abort();
    b_live.abort();
}

#[tokio::test]
async fn universal_clipboard_emits_after_blob_arrives_and_skips_when_expired() {
    use std::time::{SystemTime, UNIX_EPOCH};

    let now_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64;

    let net = MemoryNetwork::new();
    let a = TestNode::new("A", &net, SyncConfig::default());
    let b = TestNode::new(
        "B",
        &net,
        SyncConfig {
            enabled: true,
            universal_clipboard: true,
            universal_clipboard_window_ms: 30_000,
            ..SyncConfig::default()
        },
    );
    pair_bidirectional(&a, &b, now_ms.saturating_sub(150_000)).await;

    // 1. 超时过期的大图（先于当前时刻产生，避免 HLC 单调时钟覆盖旧时间戳）：
    //    Blob 会正常落盘并广播 BlobArrived，但绝不写回系统剪贴板
    let stale_png = sample_large_png(0x88, 88 * 1024);
    let stale_hash = ContentHash::compute(&stale_png);
    let stale_ts = now_ms.saturating_sub(120_000);
    copy_large_image(&a, stale_png, stale_ts).await;

    let mut events_stale = b.engine.subscribe_events();
    sync_pair(&a, &b).await;

    let mut saw_blob = false;
    let mut saw_universal = false;
    while let Ok(ev) = events_stale.try_recv() {
        match ev {
            SyncEvent::BlobArrived { hash } if hash == stale_hash => saw_blob = true,
            SyncEvent::UniversalClipboardWrite { content_hash, .. }
                if content_hash == stale_hash =>
            {
                saw_universal = true;
            }
            _ => {}
        }
    }
    assert!(
        saw_blob,
        "stale blob should still download and emit BlobArrived"
    );
    assert!(
        !saw_universal,
        "expired >64KB image must not emit UniversalClipboardWrite"
    );

    // 2. 近期 >64KB 图片：Blob 落盘后应补发 UniversalClipboardWrite
    let fresh_png = sample_large_png(0x77, 88 * 1024);
    let fresh_hash = ContentHash::compute(&fresh_png);
    copy_large_image(&a, fresh_png.clone(), now_ms).await;

    let mut events = b.engine.subscribe_events();
    sync_pair(&a, &b).await;

    let mut fresh_written = false;
    while let Ok(ev) = events.try_recv() {
        if let SyncEvent::UniversalClipboardWrite {
            content_hash,
            formats,
            ..
        } = ev
            && content_hash == fresh_hash
        {
            assert_eq!(formats.len(), 1);
            assert_eq!(formats[0].mime, "image/png");
            assert_eq!(formats[0].bytes, fresh_png);
            fresh_written = true;
            break;
        }
    }
    assert!(
        fresh_written,
        "expected UniversalClipboardWrite after fresh >64KB image blob arrived"
    );
}

#[tokio::test]
async fn offline_removal_and_repair_survive_clock_skew_during_catchup() {
    let net = MemoryNetwork::new();
    let a = TestNode::new("a", &net, SyncConfig::default());
    let b = TestNode::new("b", &net, SyncConfig::default());
    let base = 1_700_000_000_000u64;
    pair_bidirectional(&a, &b, base).await;
    sync_pair(&a, &b).await;

    let aid = a.engine.local_id();
    let bid = b.engine.local_id();

    // A 在较快时钟下离线删除 B
    let removal = a
        .engine
        .record_device_removed(bid, base + 20_000)
        .await
        .unwrap();
    // 随后双方立即重新配对：A 签发更新的 DeviceAdded(B)，而 B 的本地时钟比 A 慢 15 秒
    let readd_a = a
        .engine
        .record_device_added(b.engine.local_device_info(), base + 21_000)
        .await
        .unwrap();
    b.engine
        .record_device_added(a.engine.local_device_info(), base + 5_000)
        .await
        .unwrap();

    // 建连 catchup 重放 A 的历史 DeviceRemoved(B) + DeviceAdded(B)
    sync_pair(&a, &b).await;

    // B 必须保持对 A 的信任，不因时钟偏慢被历史 DeviceRemoved(B) 误杀，且版本向量推进无空洞
    let a_on_b = b.engine.store().get_device(aid).await.unwrap().unwrap();
    assert!(a_on_b.trusted, "re-paired inviter must remain trusted");
    assert_eq!(a_on_b.sync_mode, orava_store::SyncMode::Both);
    let b_vv = b.engine.store().version_vector().await.unwrap();
    assert!(
        b_vv.get(&aid).copied().unwrap_or(0) >= readd_a.seq,
        "version vector must advance past both removal ({}) and re-add ({})",
        removal.seq,
        readd_a.seq
    );

    // 重配对后的新剪贴板内容可正常同步
    a.copy_text("after-clock-skew-repair", base + 25_000).await;
    sync_pair(&a, &b).await;
    let texts = b
        .engine
        .store()
        .page(PageQuery::default())
        .await
        .unwrap()
        .items
        .into_iter()
        .map(|i| i.preview_text)
        .collect::<Vec<_>>();
    assert!(texts.iter().any(|t| t == "after-clock-skew-repair"));
}

#[tokio::test]
async fn offline_removal_without_repair_still_revokes_signer_after_catchup() {
    use orava_sync::{SYNC_PROTO_VERSION, SyncMsg, VersionVector};
    use std::time::Duration;
    use tokio::time::timeout;

    let net = MemoryNetwork::new();
    let a = TestNode::new("a", &net, SyncConfig::default());
    let b = TestNode::new("b", &net, SyncConfig::default());
    let base = 1_700_000_100_000u64;
    pair_bidirectional(&a, &b, base).await;
    sync_pair(&a, &b).await;

    let aid = a.engine.local_id();
    let bid = b.engine.local_id();

    // A 离线删除 B 且未重新配对
    let removal = a
        .engine
        .record_device_removed(bid, base + 5_000)
        .await
        .unwrap();

    // 通过底层会话向 B 的 catchup 投递该条历史 DeviceRemoved(B)（不含后续 DeviceAdded(B)）
    let mut wire = a.transport.connect(bid).await.unwrap();
    let b_engine = b.engine.clone();
    let b_transport = b.transport.clone();
    let accept_task = tokio::spawn(async move { b_engine.accept_once(b_transport).await });

    let a_vv = VersionVector::from_map(a.engine.store().version_vector().await.unwrap());
    wire.send(SyncMsg::Hello {
        device_id: aid,
        proto_ver: SYNC_PROTO_VERSION,
        vv: a_vv.clone(),
        device_name: "a".into(),
        platform: "test".into(),
    })
    .await
    .unwrap();
    assert!(matches!(
        wire.recv().await.unwrap(),
        Some(SyncMsg::Hello { .. })
    ));
    wire.send(SyncMsg::Ops {
        ops: vec![removal],
        has_more: false,
    })
    .await
    .unwrap();
    assert!(matches!(
        wire.recv().await.unwrap(),
        Some(SyncMsg::Ops { .. })
    ));
    assert!(matches!(
        wire.recv().await.unwrap(),
        Some(SyncMsg::Ack { .. })
    ));
    wire.send(SyncMsg::Ack { vv: a_vv }).await.unwrap();
    let _ = timeout(Duration::from_secs(2), accept_task).await.unwrap();

    // Catchup 结束后，未被 DeviceAdded(B) 抵消的离线删除必须生效，把 A 标为不可信
    let a_on_b = b.engine.store().get_device(aid).await.unwrap().unwrap();
    assert!(
        !a_on_b.trusted,
        "unpaired offline removal must revoke signer"
    );
    assert_eq!(a_on_b.sync_mode, orava_store::SyncMode::Off);
    // B 自己的行（如果存在）绝不能被标为不可信
    assert!(
        b.engine
            .store()
            .get_device(bid)
            .await
            .unwrap()
            .is_none_or(|d| d.trusted)
    );
}

#[tokio::test]
async fn auto_fetch_blob_limit_zero_skips_background_and_raising_limit_triggers_immediate_catchup()
{
    let net = MemoryNetwork::new();
    let a = TestNode::new("A", &net, SyncConfig::default());
    let b = TestNode::new(
        "B",
        &net,
        SyncConfig {
            auto_fetch_blob_max_bytes: 0,
            ..SyncConfig::default()
        },
    );
    pair_bidirectional(&a, &b, 1_000).await;

    let a_permit = a.engine.sync_permit().unwrap();
    let b_permit = b.engine.sync_permit().unwrap();
    let a_handles = a
        .engine
        .clone()
        .spawn_background(a.transport.clone(), a_permit);
    let b_handles = b
        .engine
        .clone()
        .spawn_background(b.transport.clone(), b_permit.clone());

    // 等待双方建立 Live 会话
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(3);
    loop {
        if b.engine.peer_states().get(&a.engine.local_id())
            == Some(&orava_sync::PeerConnectionState::Live)
        {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "peers did not reach Live state"
        );
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }

    // A 复制一张大图（96 KiB，落盘为 Blob）
    let png = sample_large_png(0x55, 96 * 1024);
    let blob_hash = ContentHash::compute(&png);
    copy_large_image(&a, png.clone(), 5_000).await;

    // 等待 B 收到元数据记录
    let meta_deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(3);
    loop {
        if b.engine.store().count().await.unwrap() > 0 {
            break;
        }
        assert!(
            tokio::time::Instant::now() < meta_deadline,
            "B did not receive clip metadata"
        );
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }

    // 稍作等待确认 auto_fetch_blob_max_bytes = 0 时不会后台拉取 Blob
    tokio::time::sleep(std::time::Duration::from_millis(120)).await;
    assert!(
        b.engine
            .store()
            .read_blob(blob_hash)
            .await
            .unwrap()
            .is_none(),
        "background blob fetch must be skipped when auto_fetch_blob_max_bytes == 0"
    );

    // 调高上限至 16 MiB：不重建传输（permit 仍然有效）且立刻触发后台补拉
    let mut updated = b.engine.config();
    updated.auto_fetch_blob_max_bytes = 16 * 1024 * 1024;
    b.engine.set_config(updated);
    assert!(
        b_permit.is_current(),
        "changing auto_fetch_blob_max_bytes must not restart transport"
    );

    let blob_deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(3);
    loop {
        if let Some(fetched) = b.engine.store().read_blob(blob_hash).await.unwrap() {
            assert_eq!(fetched, png);
            break;
        }
        assert!(
            tokio::time::Instant::now() < blob_deadline,
            "raising auto_fetch_blob_max_bytes should trigger immediate background blob catchup"
        );
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }

    for h in a_handles.into_iter().chain(b_handles) {
        h.abort();
    }
}

#[tokio::test]
async fn universal_clipboard_window_ms_uses_configured_value_not_hardcoded_default() {
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64;

    let net = MemoryNetwork::new();
    let a = TestNode::new("A", &net, SyncConfig::default());
    let b = TestNode::new(
        "B",
        &net,
        SyncConfig {
            enabled: true,
            universal_clipboard: true,
            universal_clipboard_window_ms: 15_000,
            ..SyncConfig::default()
        },
    );
    pair_bidirectional(&a, &b, now_ms.saturating_sub(120_000)).await;

    let mut b_events = b.engine.subscribe_events();
    let b_permit = b.engine.sync_permit().unwrap();

    // 20 秒前的内容：在默认 30 秒内，但超出已配置的 15 秒时间窗，绝不应自动写回
    a.copy_text("aged-20s", now_ms.saturating_sub(20_000)).await;
    sync_pair(&a, &b).await;

    let mut saw_write = false;
    while let Ok(ev) = b_events.try_recv() {
        if matches!(ev, SyncEvent::UniversalClipboardWrite { .. }) {
            saw_write = true;
        }
    }
    assert!(
        !saw_write,
        "20s-old clip must not trigger universal clipboard when window is 15s"
    );

    // 改为 60 秒时间窗（不重启传输），45 秒前的内容超出默认 30 秒但在 60 秒内，必须触发自动写回
    let mut next_cfg = b.engine.config();
    next_cfg.universal_clipboard_window_ms = 60_000;
    b.engine.set_config(next_cfg);
    assert!(
        b_permit.is_current(),
        "changing universal_clipboard_window_ms must not restart transport"
    );

    let _ = b_events.try_recv();
    a.copy_text("aged-45s", now_ms.saturating_sub(45_000)).await;
    sync_pair(&a, &b).await;

    let mut saw_45s_write = false;
    while let Ok(ev) = b_events.try_recv() {
        if matches!(ev, SyncEvent::UniversalClipboardWrite { .. }) {
            saw_45s_write = true;
        }
    }
    assert!(
        saw_45s_write,
        "45s-old clip must trigger universal clipboard when window is 60s"
    );
}

#[tokio::test]
async fn catchup_filters_revoked_device_ops_while_keeping_removal_and_trusted_ops() {
    use orava_sync::{Op, SYNC_PROTO_VERSION, SyncMsg, VersionVector};

    let net = MemoryNetwork::new();
    let a = TestNode::new("A", &net, SyncConfig::default());
    let b = TestNode::new("B", &net, SyncConfig::default());
    let c = TestNode::new("C", &net, SyncConfig::default());

    pair_bidirectional(&a, &b, 1_000).await;
    pair_bidirectional(&a, &c, 1_100).await;
    sync_pair(&a, &b).await;

    // C 产生一批历史剪贴板 Op 并同步到 A
    for i in 0..40u64 {
        c.copy_text(&format!("revoked-c-clip-{i}"), 2_000 + i).await;
    }
    sync_pair(&c, &a).await;

    // A 撤销 C（签发 DeviceRemoved(C)），并在撤销后产生新记录
    let c_id = c.engine.local_id();
    let a_id = a.engine.local_id();
    a.engine.record_device_removed(c_id, 5_000).await.unwrap();
    a.copy_text("trusted-a-after-revoke", 5_100).await;

    // B 与 A 握手（B 尚未同步过 C 的任何 Op）：直接检查线路上收到的所有 OpEnvelope
    let b_vv = VersionVector::from_map(b.engine.store().version_vector().await.unwrap());
    let a_engine = a.engine.clone();
    let a_transport = Arc::clone(&a.transport);
    let accept_task = tokio::spawn(async move { a_engine.accept_once(a_transport).await });

    let mut wire = b.transport.connect(a_id).await.unwrap();
    wire.send(SyncMsg::Hello {
        device_id: b.engine.local_id(),
        proto_ver: SYNC_PROTO_VERSION,
        vv: b_vv.clone(),
        device_name: "B".into(),
        platform: "test".into(),
    })
    .await
    .unwrap();
    assert!(matches!(
        wire.recv().await.unwrap(),
        Some(SyncMsg::Hello { .. })
    ));
    wire.send(SyncMsg::Ops {
        ops: Vec::new(),
        has_more: false,
    })
    .await
    .unwrap();

    let mut received_ops = Vec::new();
    loop {
        match wire.recv().await.unwrap() {
            Some(SyncMsg::Ops { ops, has_more }) => {
                received_ops.extend(ops);
                if !has_more {
                    break;
                }
            }
            other => panic!("expected Ops, got {other:?}"),
        }
    }
    wire.send(SyncMsg::Ack { vv: b_vv }).await.unwrap();
    assert!(matches!(
        wire.recv().await.unwrap(),
        Some(SyncMsg::Ack { .. })
    ));
    accept_task.await.unwrap().unwrap();

    // 断言：已撤销设备 C 名下的历史 Op 一条都不应发送
    assert!(
        received_ops.iter().all(|env| env.origin != c_id),
        "revoked device C's historical ops must not be sent during catchup"
    );
    // 断言：A 签发的 DeviceRemoved(C) 与受信任设备 A 的新剪贴板 Op 正常发送
    assert!(
        received_ops.iter().any(|env| {
            env.origin == a_id
                && matches!(env.op, Op::DeviceRemoved { device_id, .. } if device_id == c_id)
        }),
        "DeviceRemoved(C) signed by trusted A must still be sent"
    );
    assert!(
        received_ops.iter().any(|env| {
            env.origin == a_id
                && matches!(&env.op, Op::ClipAdded { preview_text, .. } if preview_text == "trusted-a-after-revoke")
        }),
        "trusted device A's new clip op must still be sent"
    );
}

#[tokio::test]
async fn catchup_handshake_times_out_on_hang_but_completes_slow_multi_batch_transfer() {
    use orava_core::DeviceId;
    use orava_sync::{
        BoxFuture, MAX_OPS_BATCH_COUNT, PeerConnectionState, Session, SyncMsg, TransportError,
    };
    use std::time::Duration;

    struct SlowSession {
        inner: Box<dyn Session>,
        delay: Duration,
    }

    impl Session for SlowSession {
        fn peer_id(&self) -> DeviceId {
            self.inner.peer_id()
        }

        fn send(&mut self, msg: SyncMsg) -> BoxFuture<'_, Result<(), TransportError>> {
            let delay = self.delay;
            Box::pin(async move {
                tokio::time::sleep(delay).await;
                self.inner.send(msg).await
            })
        }

        fn recv(&mut self) -> BoxFuture<'_, Result<Option<SyncMsg>, TransportError>> {
            let delay = self.delay;
            Box::pin(async move {
                tokio::time::sleep(delay).await;
                self.inner.recv().await
            })
        }
    }

    struct HangingSession {
        peer: DeviceId,
    }

    impl Session for HangingSession {
        fn peer_id(&self) -> DeviceId {
            self.peer
        }

        fn send(&mut self, _msg: SyncMsg) -> BoxFuture<'_, Result<(), TransportError>> {
            Box::pin(async { Ok(()) })
        }

        fn recv(&mut self) -> BoxFuture<'_, Result<Option<SyncMsg>, TransportError>> {
            Box::pin(async { std::future::pending().await })
        }
    }

    let net = MemoryNetwork::new();
    let a = TestNode::new("A", &net, SyncConfig::default());
    let b = TestNode::new("B", &net, SyncConfig::default());
    pair_bidirectional(&a, &b, 1_000).await;

    // ① 挂起对端仍在单步 handshake_timeout 内超时返回 "catchup handshake timed out"
    b.engine.set_handshake_timeout(Duration::from_millis(120));
    let start = tokio::time::Instant::now();
    let err = b
        .engine
        .handle_session(
            Box::new(HangingSession {
                peer: a.engine.local_id(),
            }),
            Arc::clone(&b.transport),
            true,
        )
        .await
        .unwrap_err();
    assert!(
        err.to_string().contains("catchup handshake timed out"),
        "expected handshake timeout error, got: {err}"
    );
    assert!(
        start.elapsed() < Duration::from_secs(2),
        "hanging peer must time out within handshake_timeout, elapsed={:?}",
        start.elapsed()
    );

    // ② 慢速但持续按批传输多批 Ops（总耗时超过单次 handshake_timeout，每步小于 handshake_timeout）
    let total_clips = MAX_OPS_BATCH_COUNT * 3 + 10; // 至少 4 批 Ops
    for i in 0..total_clips {
        a.copy_text(&format!("batch-clip-{i}"), 2_000 + i as u64)
            .await;
    }

    let step_timeout = Duration::from_millis(220);
    let step_delay = Duration::from_millis(45);
    a.engine.set_handshake_timeout(step_timeout);
    b.engine.set_handshake_timeout(step_timeout);

    let a_id = a.engine.local_id();
    let a_tr = Arc::clone(&a.transport);
    let b_tr = Arc::clone(&b.transport);
    let a_engine = a.engine.clone();
    let b_engine = b.engine.clone();

    let slow_start = tokio::time::Instant::now();
    let a_live = tokio::spawn(async move {
        let raw = a_tr.accept().await.unwrap();
        let slow: Box<dyn Session> = Box::new(SlowSession {
            inner: raw,
            delay: step_delay,
        });
        let _ = a_engine.handle_session(slow, a_tr, false).await;
    });
    let b_live = tokio::spawn(async move {
        let raw = b_tr.connect(a_id).await.unwrap();
        let slow: Box<dyn Session> = Box::new(SlowSession {
            inner: raw,
            delay: step_delay,
        });
        let _ = b_engine.handle_session(slow, b_tr, true).await;
    });

    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if b.engine.peer_states().get(&a_id) == Some(&PeerConnectionState::Live) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
    })
    .await
    .unwrap();

    // 验证总耗时确实超过了单次 handshake_timeout，但因为按批持续收发而成功进入 Live
    assert!(
        slow_start.elapsed() > step_timeout,
        "multi-batch slow transfer should exceed a single step_timeout ({step_timeout:?}), elapsed={:?}",
        slow_start.elapsed()
    );
    assert_eq!(b.engine.store().count().await.unwrap(), total_clips as u64);

    a_live.abort();
    b_live.abort();
}

#[tokio::test]
async fn future_clock_skew_caps_sort_hlc_and_blocks_false_universal_clipboard() {
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64;

    let net = MemoryNetwork::new();
    let fast_a = TestNode::new("FastA", &net, SyncConfig::default());
    let local_b = TestNode::new(
        "LocalB",
        &net,
        SyncConfig {
            enabled: true,
            universal_clipboard: true,
            universal_clipboard_window_ms: 30_000,
            ..SyncConfig::default()
        },
    );
    pair_bidirectional(&fast_a, &local_b, now_ms.saturating_sub(10_000)).await;

    // 先在 B 本地写入一条用于测试 ClipMerged 的已有记录
    local_b.copy_text("shared-merge-text", now_ms - 5_000).await;

    // FastA 时钟超前 150 秒产生两条记录：一条新记录 + 一条同内容合并记录
    let future_ts = now_ms + 150_000;
    fast_a.copy_text("future-clip-from-fast-a", future_ts).await;
    fast_a
        .copy_text("shared-merge-text", future_ts + 1_000)
        .await;

    let mut b_events = local_b.engine.subscribe_events();
    sync_pair(&fast_a, &local_b).await;

    // ② 超前 150 秒的远端记录不应误触发 30 秒窗口的通用剪贴板
    let mut saw_universal = false;
    while let Ok(ev) = b_events.try_recv() {
        if matches!(ev, SyncEvent::UniversalClipboardWrite { .. }) {
            saw_universal = true;
        }
    }
    assert!(
        !saw_universal,
        "remote clip 150s in the future must not trigger 30s universal clipboard"
    );

    // ① 随后本机 B 正常插入一条新记录（时间略晚于 sync 完成时刻），必须稳稳排在最前面
    let local_after_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64
        + 10;
    local_b.copy_text("local-newest-clip", local_after_ms).await;

    let page = local_b
        .engine
        .store()
        .page(PageQuery {
            limit: 10,
            ..PageQuery::default()
        })
        .await
        .unwrap();
    assert_eq!(page.items.len(), 3);
    assert_eq!(
        page.items[0].preview_text, "local-newest-clip",
        "local clip inserted after skewed remote clips must rank first"
    );

    // 验证远端记录的 created_hlc 保留原始值，但 sort_hlc 已被封顶不晚于本机新记录
    let future_item = page
        .items
        .iter()
        .find(|i| i.preview_text == "future-clip-from-fast-a")
        .unwrap();
    assert_eq!(future_item.created_hlc.physical_ms(), future_ts);
    assert!(future_item.sort_hlc < page.items[0].sort_hlc);

    let merged_item = page
        .items
        .iter()
        .find(|i| i.preview_text == "shared-merge-text")
        .unwrap();
    assert!(merged_item.sort_hlc < page.items[0].sort_hlc);
}

#[tokio::test]
async fn missing_blob_fetch_excludes_orphans_orders_newest_first_and_skips_not_found_retry() {
    use orava_core::DeviceId;
    use orava_sync::{BoxFuture, Session, TransportError};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    struct RecordingBlobTransport {
        inner: Arc<dyn Transport>,
        recorded: Arc<Mutex<Vec<ContentHash>>>,
        not_found_hash: ContentHash,
        flaky_hash: ContentHash,
        flaky_failures_left: AtomicUsize,
    }

    impl Transport for RecordingBlobTransport {
        fn local_id(&self) -> DeviceId {
            self.inner.local_id()
        }

        fn connect(
            &self,
            peer: DeviceId,
        ) -> BoxFuture<'_, Result<Box<dyn Session>, TransportError>> {
            self.inner.connect(peer)
        }

        fn accept(&self) -> BoxFuture<'_, Result<Box<dyn Session>, TransportError>> {
            self.inner.accept()
        }

        fn fetch_blob(
            &self,
            peer: DeviceId,
            hash: ContentHash,
        ) -> BoxFuture<'_, Result<Vec<u8>, TransportError>> {
            self.recorded.lock().unwrap().push(hash);
            if hash == self.not_found_hash {
                return Box::pin(async { Err(TransportError::BlobNotFound) });
            }
            if hash == self.flaky_hash
                && self
                    .flaky_failures_left
                    .try_update(Ordering::SeqCst, Ordering::SeqCst, |v| v.checked_sub(1))
                    .is_ok()
            {
                return Box::pin(async { Err(TransportError::Io("transient timeout".to_owned())) });
            }
            self.inner.fetch_blob(peer, hash)
        }
    }

    let net = MemoryNetwork::new();
    let a = TestNode::new("A", &net, SyncConfig::default());
    let b = TestNode::new("B", &net, SyncConfig::default());
    let revoked_c = TestNode::new("RevokedC", &net, SyncConfig::default());
    pair_bidirectional(&a, &b, 1_000).await;
    pair_bidirectional(&revoked_c, &b, 1_100).await;

    let a_id = a.engine.local_id();
    let c_id = revoked_c.engine.local_id();

    let mk_blob = |seed: u8| {
        let bytes = sample_large_png(seed, 72 * 1024);
        let hash = ContentHash::compute(&bytes);
        (bytes, hash)
    };
    let (old_bytes, old_hash) = mk_blob(0x11);
    let (mid_bytes, mid_hash) = mk_blob(0x22);
    let (new_bytes, new_hash) = mk_blob(0x33);
    let (_deleted_bytes, deleted_hash) = mk_blob(0x44);
    let (_revoked_bytes, revoked_hash) = mk_blob(0x55);
    let (_missing_on_peer_bytes, not_found_hash) = mk_blob(0x66);

    // 在 A 端准备好可提供的 3 个正常 Blob（old/mid/new），不包含 not_found_hash
    for (bytes, hash) in [
        (&old_bytes, old_hash),
        (&mid_bytes, mid_hash),
        (&new_bytes, new_hash),
    ] {
        a.engine
            .store()
            .put_blob(hash, bytes.clone())
            .await
            .unwrap();
    }

    let insert_missing_on_b =
        |store: Store, origin: DeviceId, seq: u64, ts: u64, hash: ContentHash| async move {
            let clip_id = orava_core::ClipId::new_v7(ts);
            let hlc = orava_core::Hlc::new(ts, 0).unwrap();
            store
                .apply_remote_op(
                    origin,
                    seq,
                    hlc,
                    format!("clip-{seq}").into_bytes(),
                    orava_store::RemoteOpMutation::ClipAdded {
                        id: clip_id,
                        content_hash: hash,
                        origin_device: origin,
                        created_hlc: hlc,
                        kind: orava_core::Kind::Image,
                        preview_text: String::new(),
                        source_app: None,
                        total_size: 72 * 1024,
                        formats: vec![orava_store::RemoteFormat::BlobRef {
                            mime: "image/png".to_owned(),
                            hash,
                            size: 72 * 1024,
                        }],
                    },
                )
                .await
                .unwrap();
            clip_id
        };

    let b_store = b.engine.store().clone();
    insert_missing_on_b(b_store.clone(), a_id, 10, 10_000, old_hash).await;
    insert_missing_on_b(b_store.clone(), a_id, 11, 20_000, mid_hash).await;
    insert_missing_on_b(b_store.clone(), a_id, 12, 30_000, new_hash).await;
    let deleted_clip = insert_missing_on_b(b_store.clone(), a_id, 13, 40_000, deleted_hash).await;
    insert_missing_on_b(b_store.clone(), c_id, 10, 50_000, revoked_hash).await;
    insert_missing_on_b(b_store.clone(), a_id, 14, 15_000, not_found_hash).await;

    // 墓碑删除 deleted_clip，并撤销 revoked_c
    b_store
        .tombstone_delete(deleted_clip, orava_core::Hlc::new(41_000, 0).unwrap(), a_id)
        .await
        .unwrap();
    b.engine.record_device_removed(c_id, 55_000).await.unwrap();

    // 验证 Store 查询顺序：排除 deleted_hash 与 revoked_hash，严格按 sort_hlc DESC 排序
    let queued: Vec<ContentHash> = b_store
        .missing_blobs(20)
        .await
        .unwrap()
        .into_iter()
        .map(|(h, _)| h)
        .collect();
    assert_eq!(queued, vec![new_hash, mid_hash, not_found_hash, old_hash]);

    // 场景 A：仅存在 BlobNotFound 时，不触发后台退避重试（仅请求 1 次且不记录 attachment_failed）
    b.engine
        .set_blob_retry_backoff(vec![Duration::from_millis(20), Duration::from_millis(20)]);
    let recorded = Arc::new(Mutex::new(Vec::new()));
    let recording_tr: Arc<dyn Transport> = Arc::new(RecordingBlobTransport {
        inner: Arc::clone(&b.transport),
        recorded: Arc::clone(&recorded),
        not_found_hash,
        flaky_hash: mid_hash,
        flaky_failures_left: AtomicUsize::new(1),
    });

    let a_engine = a.engine.clone();
    let a_tr = Arc::clone(&a.transport);
    let accept_task = tokio::spawn(async move { a_engine.accept_once(a_tr).await });
    b.engine
        .sync_records_with_peer(Arc::clone(&recording_tr), a_id)
        .await
        .unwrap();
    accept_task.await.unwrap().unwrap();

    // 等待临时出错的 mid_hash 重试拉取成功
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if b_store.read_blob(mid_hash).await.unwrap().is_some()
                && b_store.read_blob(new_hash).await.unwrap().is_some()
                && b_store.read_blob(old_hash).await.unwrap().is_some()
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
    })
    .await
    .unwrap();

    let calls = recorded.lock().unwrap().clone();
    // 首轮必须按 sort_hlc DESC 顺序发起拉取，且绝不拉取已删记录与已删设备的孤儿图
    assert_eq!(&calls[..4], &[new_hash, mid_hash, not_found_hash, old_hash]);
    assert!(!calls.contains(&deleted_hash));
    assert!(!calls.contains(&revoked_hash));

    // 再单独验证只有 BlobNotFound（无临时网络错）时不会触发退避重试
    let calls_before_only_nf = calls.len();
    let a_engine2 = a.engine.clone();
    let a_tr2 = Arc::clone(&a.transport);
    let accept_task2 = tokio::spawn(async move { a_engine2.accept_once(a_tr2).await });
    b.engine
        .sync_records_with_peer(Arc::clone(&recording_tr), a_id)
        .await
        .unwrap();
    accept_task2.await.unwrap().unwrap();
    tokio::time::sleep(Duration::from_millis(120)).await;
    let calls_after = recorded.lock().unwrap().clone();
    assert_eq!(
        calls_after.len(),
        calls_before_only_nf + 1,
        "BlobNotFound alone must be attempted once and must not trigger backoff retries"
    );
    assert_eq!(calls_after.last().copied(), Some(not_found_hash));
}

#[tokio::test]
async fn oversized_single_op_over_batch_limit_syncs_without_stalling() {
    use orava_sync::MAX_OPS_BATCH_BYTES;

    let net = MemoryNetwork::new();
    let a = TestNode::new("A", &net, SyncConfig::default());
    let b = TestNode::new("B", &net, SyncConfig::default());
    pair_bidirectional(&a, &b, 1_000).await;

    // 构造一条编码后超过 128 KiB（MAX_OPS_BATCH_BYTES）的单条文本 Op，夹在正常记录中间
    let oversized_text = "x".repeat(MAX_OPS_BATCH_BYTES + 32 * 1024);
    a.copy_text("before-oversized", 2_000).await;
    a.copy_text(&oversized_text, 2_001).await;
    a.copy_text("after-oversized", 2_002).await;

    sync_pair(&a, &b).await;

    assert_eq!(b.engine.store().count().await.unwrap(), 3);
    let page = b
        .engine
        .store()
        .page(PageQuery {
            limit: 10,
            ..PageQuery::default()
        })
        .await
        .unwrap();
    let previews: Vec<&str> = page
        .items
        .iter()
        .map(|item| item.preview_text.as_str())
        .collect();
    assert!(previews.contains(&"before-oversized"));
    assert!(previews.contains(&"after-oversized"));
    assert!(
        page.items
            .iter()
            .any(|item| item.total_size as usize >= oversized_text.len())
    );
}

#[tokio::test]
async fn future_clock_skew_caps_touched_meta_and_blocks_pending_universal_blob() {
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64;

    let net = MemoryNetwork::new();
    let fast_a = TestNode::new("FastA", &net, SyncConfig::default());
    let local_b = TestNode::new(
        "LocalB",
        &net,
        SyncConfig {
            enabled: true,
            universal_clipboard: true,
            universal_clipboard_window_ms: 30_000,
            ..SyncConfig::default()
        },
    );
    pair_bidirectional(&fast_a, &local_b, now_ms.saturating_sub(20_000)).await;

    // 1. 先在正常时间下同步一条记录，再让 FastA 用超前 180 秒时钟重复复制触发 MetaSet(touched)
    let clip_id = fast_a
        .copy_text("touch-target", now_ms - 10_000)
        .await
        .unwrap();
    sync_pair(&fast_a, &local_b).await;

    let future_ts = now_ms + 180_000;
    fast_a.copy_text("touch-target", future_ts).await;

    // 2. 同时让 FastA 产生一条超前 180 秒时钟的大图（走 pending_universal 路径）
    let img_bytes = sample_large_png(0x7A, 72 * 1024);
    let raw_img = RawClip {
        formats: vec![Format::new("image/png", img_bytes)],
        source_app: Some("TestApp".to_owned()),
        is_sensitive: false,
        captured_at_ms: future_ts + 500,
    };
    let prepared_img = {
        let mut ctx = fast_a.capture_ctx.lock().unwrap();
        match prepare(raw_img, &mut ctx) {
            CaptureOutcome::New(p) => p,
            CaptureOutcome::Skip(reason) => panic!("unexpected skip: {reason:?}"),
        }
    };
    let inserted_img = fast_a
        .engine
        .store()
        .insert(prepared_img.clone())
        .await
        .unwrap();
    assert!(!inserted_img.deduped);
    fast_a
        .engine
        .record_local_clip(&prepared_img)
        .await
        .unwrap();

    let mut b_events = local_b.engine.subscribe_events();
    sync_pair(&fast_a, &local_b).await;

    // 超前时钟图片拉完 Blob 后不应走 pending_universal 误写回通用剪贴板
    let mut saw_universal = false;
    while let Ok(ev) = b_events.try_recv() {
        if matches!(ev, SyncEvent::UniversalClipboardWrite { .. }) {
            saw_universal = true;
        }
    }
    assert!(
        !saw_universal,
        "future-skewed image blob must not trigger pending_universal write"
    );

    // 本机随后插入一条新记录，必须排在被超前 touched 顶过的记录之前
    let local_after_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64
        + 10;
    local_b.copy_text("local-after-touch", local_after_ms).await;

    let page = local_b
        .engine
        .store()
        .page(PageQuery {
            limit: 10,
            ..PageQuery::default()
        })
        .await
        .unwrap();
    assert_eq!(page.items[0].preview_text, "local-after-touch");
    let touched_item = page.items.iter().find(|item| item.id == clip_id).unwrap();
    assert!(
        touched_item.sort_hlc < page.items[0].sort_hlc,
        "future MetaSet(touched) must be capped to local time on sort_hlc"
    );

    // 验证 oplog 中 FastA 的 MetaSet(touched) 保留原始超前 HLC，未被篡改
    let ops = local_b
        .engine
        .store()
        .ops_since(&BTreeMap::new(), 64, 1024 * 1024)
        .await
        .unwrap();
    assert!(
        ops.iter()
            .any(|op| op.origin == fast_a.engine.local_id() && op.hlc.physical_ms() == future_ts),
        "raw oplog.hlc for future MetaSet(touched) must remain uncapped"
    );
}

#[tokio::test]
async fn missing_blob_multi_page_pagination_and_not_found_fallback_to_other_peer() {
    use orava_core::DeviceId;

    let net = MemoryNetwork::new();
    let a = TestNode::new("A", &net, SyncConfig::default());
    let b = TestNode::new("B", &net, SyncConfig::default());
    let c = TestNode::new("C", &net, SyncConfig::default());
    pair_bidirectional(&a, &b, 1_000).await;
    pair_bidirectional(&c, &b, 1_100).await;

    let a_id = a.engine.local_id();
    let c_id = c.engine.local_id();
    let b_store = b.engine.store().clone();

    // 构造 38 个缺失 Blob（超过 PAGE_SIZE = 32），其中 37 个在 A 上存在，1 个仅在 C 上存在（A 返回 BlobNotFound）
    let mut a_hashes = Vec::new();
    let mut only_on_c_hash = None;
    for i in 0..38_u64 {
        let bytes = sample_large_png((i % 250) as u8, 66 * 1024 + (i as usize) * 17);
        let hash = ContentHash::compute(&bytes);
        let ts = 10_000 + (i / 3) * 1_000; // 每 3 条共用同一 sort_hlc，测试 tie 翻页
        let hlc = orava_core::Hlc::new(ts, 0).unwrap();
        let clip_id = orava_core::ClipId::new_v7(ts + i);
        let origin: DeviceId = if i == 19 { c_id } else { a_id };
        if i == 19 {
            c.engine.store().put_blob(hash, bytes).await.unwrap();
            only_on_c_hash = Some(hash);
        } else {
            a.engine.store().put_blob(hash, bytes).await.unwrap();
            a_hashes.push(hash);
        }
        b_store
            .apply_remote_op(
                origin,
                100 + i,
                hlc,
                format!("mp-{i}").into_bytes(),
                orava_store::RemoteOpMutation::ClipAdded {
                    id: clip_id,
                    content_hash: hash,
                    origin_device: origin,
                    created_hlc: hlc,
                    kind: orava_core::Kind::Image,
                    preview_text: String::new(),
                    source_app: None,
                    total_size: 70 * 1024,
                    formats: vec![orava_store::RemoteFormat::BlobRef {
                        mime: "image/png".to_owned(),
                        hash,
                        size: 70 * 1024,
                    }],
                },
            )
            .await
            .unwrap();
    }
    let only_on_c_hash = only_on_c_hash.unwrap();

    // 1. 先从 A 同步：跨越 32 条页边界把 A 上 37 个 Blob 全部拉完，only_on_c_hash 遇 BlobNotFound 跳过不报错
    sync_pair(&b, &a).await;
    for hash in &a_hashes {
        assert!(
            b_store.read_blob(*hash).await.unwrap().is_some(),
            "all 37 blobs present on A across multiple pages must be fetched"
        );
    }
    assert!(
        b_store.read_blob(only_on_c_hash).await.unwrap().is_none(),
        "blob missing on A must remain pending locally"
    );

    // 2. 再向拥有该 Blob 的在线对端 C 同步：仍可正常拉取落盘
    sync_pair(&b, &c).await;
    assert!(
        b_store.read_blob(only_on_c_hash).await.unwrap().is_some(),
        "blob that returned BlobNotFound on A must still be fetched from online peer C"
    );
    assert!(
        b_store.missing_blobs(64).await.unwrap().is_empty(),
        "no missing blobs should remain after fetching from both peers"
    );
}

#[tokio::test]
async fn remote_pin_advances_local_capture_and_same_ms_edits() {
    let net = MemoryNetwork::new();
    let a = TestNode::new("slow", &net, SyncConfig::default());
    let b = TestNode::new("fast", &net, SyncConfig::default());
    pair_bidirectional(&a, &b, 100).await;
    let send = async |from: &TestNode, to: &TestNode, now: u64| {
        let origin = from.engine.local_id();
        let after = to
            .engine
            .store()
            .version_vector()
            .await
            .unwrap()
            .get(&origin)
            .copied()
            .unwrap_or_default();
        for row in from
            .engine
            .store()
            .ops_since_origin(origin, after, 32, 1 << 20)
            .await
            .unwrap()
        {
            to.engine
                .apply_envelope(orava_sync::OpEnvelope::decode(&row.payload).unwrap(), now)
                .await
                .unwrap();
        }
    };
    let id = a.copy_text("skew", 1000).await.unwrap();
    send(&a, &b, 6000).await;
    b.set_pinned(id, true, 6000).await;
    send(&b, &a, 1000).await;
    assert!(a.engine.store().get(id).await.unwrap().summary.pinned);
    for pin in [false, true, false] {
        a.set_pinned(id, pin, 1000).await;
        send(&a, &b, 6000).await;
        let latest_a_op = a
            .engine
            .store()
            .ops_since_origin(a.engine.local_id(), 0, 32, 1 << 20)
            .await
            .unwrap()
            .pop()
            .unwrap();
        let latest_env = orava_sync::OpEnvelope::decode(&latest_a_op.payload).unwrap();
        for node in [&a, &b] {
            assert_eq!(
                node.engine.store().get(id).await.unwrap().summary.pinned,
                pin
            );
            // 校验双端 clip_meta 寄存器版本完全等于 (latest_env.hlc, a)：同版本写入必须判负。
            let (won, _) = node
                .engine
                .store()
                .change_local_meta::<()>(
                    id,
                    orava_store::LocalMeta::Pinned(!pin),
                    latest_env.hlc,
                    a.engine.local_id(),
                    None,
                )
                .await
                .unwrap();
            assert!(!won, "both nodes must hold identical clip_meta LWW version");
        }
    }
    let captured = a.copy_text("after remote", 1000).await.unwrap();
    let created = a
        .engine
        .store()
        .get(captured)
        .await
        .unwrap()
        .summary
        .created_hlc;
    assert_eq!(created.physical_ms(), 6000);
    assert!(created.logical() > 3);
    b.set_pinned(id, true, 100_000).await;
    send(&b, &a, 1000).await;
    assert_eq!(
        a.capture_ctx.lock().unwrap().clock.lock().unwrap().last(),
        created
    );
}

#[tokio::test]
async fn disabled_sync_change_meta_updates_local_without_oplog() {
    let net = MemoryNetwork::new();
    let a = TestNode::new("a", &net, SyncConfig::default());
    let id = a.copy_text("will pin offline", 1_000).await.unwrap();
    let vv_before = a.engine.store().version_vector().await.unwrap();

    a.engine.set_config(SyncConfig {
        enabled: false,
        ..SyncConfig::default()
    });

    let pin_commit = a
        .engine
        .change_meta(id, orava_store::LocalMeta::Pinned(true), 2_000)
        .await
        .unwrap();
    assert!(pin_commit.won);
    assert!(!pin_commit.synced);
    assert!(a.engine.store().get(id).await.unwrap().summary.pinned);
    assert_eq!(a.engine.store().version_vector().await.unwrap(), vv_before);

    let del_commit = a
        .engine
        .change_meta(id, orava_store::LocalMeta::Deleted, 2_001)
        .await
        .unwrap();
    assert!(del_commit.won);
    assert!(!del_commit.synced);
    assert_eq!(a.engine.store().count().await.unwrap(), 0);
    assert_eq!(a.engine.store().version_vector().await.unwrap(), vv_before);
}

#[tokio::test]
async fn membership_tick_does_not_poison_shared_clock_with_far_future_device_hlc() {
    let net = MemoryNetwork::new();
    let a = TestNode::new("a", &net, SyncConfig::default());
    let b = TestNode::new("b", &net, SyncConfig::default());
    let now_ms = 10_000u64;
    let far_future = orava_core::Hlc::new(now_ms + 3_600_000, 0).unwrap();

    a.engine
        .store()
        .upsert_device(orava_store::DeviceRecord {
            device_id: b.engine.local_id(),
            name: "future-peer".into(),
            platform: "test".into(),
            trusted: true,
            sync_mode: orava_store::SyncMode::Both,
            added_by: Some(a.engine.local_id()),
            added_hlc: Some(far_future),
            last_seen_ms: Some(now_ms),
            last_direct_addrs: Vec::new(),
            last_relay_url: None,
            manual_direct_addrs: Vec::new(),
        })
        .await
        .unwrap();

    let removed = a
        .engine
        .record_device_removed(b.engine.local_id(), now_ms)
        .await
        .unwrap();
    assert!(removed.hlc > far_future);

    // 共享时钟不得被远未来成员记录污染，后续本机捕获仍使用当前时间。
    let clip_id = a.copy_text("local after removal", now_ms).await.unwrap();
    let created = a
        .engine
        .store()
        .get(clip_id)
        .await
        .unwrap()
        .summary
        .created_hlc;
    assert_eq!(created.physical_ms(), now_ms);
}
