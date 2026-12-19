#![allow(clippy::unwrap_used)]

use super::*;
use orava_sync::DeviceIdentity;
use std::sync::atomic::{AtomicUsize, Ordering};

async fn node() -> Arc<IrohTransport> {
    IrohTransport::bind_loopback_for_test(
        DeviceIdentity::generate().secret_bytes(),
        Arc::new(|_, hash| {
            Box::pin(async move {
                (0..5)
                    .map(|i| vec![i; 80_000])
                    .find(|data| ContentHash::compute(data) == hash)
            })
        }),
        None,
    )
    .await
    .unwrap()
}

fn info(node: &IrohTransport) -> DeviceInfo {
    DeviceInfo {
        device_id: node.local_id(),
        name: "Test".into(),
        platform: "test".into(),
    }
}

#[tokio::test]
async fn five_blobs_share_one_connection_until_revoked() {
    let a = node().await;
    let b = node().await;
    let peer = a.local_id();
    b.remember_peer_addr(a.endpoint_addr());
    let mut first: Option<Connection> = None;
    for i in 0..5 {
        let bytes = vec![i; 80_000];
        let hash = ContentHash::compute(&bytes);
        assert_eq!(b.fetch_blob(peer, hash).await.unwrap(), bytes);
        let conn = b.blobs.lock().unwrap()[&peer]
            .as_ref()
            .unwrap()
            .connection
            .clone()
            .unwrap();
        assert_eq!(
            first.get_or_insert_with(|| conn.clone()).stable_id(),
            conn.stable_id()
        );
        assert!(conn.close_reason().is_none());
    }
    b.evict_peer_connections(peer);
    assert!(first.unwrap().close_reason().is_some());
    assert!(b.blobs.lock().unwrap()[&peer].is_none());
    let hash = ContentHash::compute(&vec![1; 80_000]);
    assert!(matches!(
        b.fetch_blob(peer, hash).await,
        Err(TransportError::Closed)
    ));
    b.allow_peer_connections(peer);
    assert!(b.fetch_blob(peer, hash).await.is_ok());
    b.set_peer_known_addrs(peer, &[], None);
    assert!(!b.blobs.lock().unwrap().contains_key(&peer));
    a.close().await;
    b.close().await;
}

#[tokio::test]
async fn dropping_session_notifies_remote_immediately() {
    let a = node().await;
    let b = node().await;
    b.remember_peer_addr(a.endpoint_addr());
    let mut sender = b.connect(a.local_id()).await.unwrap();
    sender.send(SyncMsg::Ping).await.unwrap();
    let mut remote = a.accept().await.unwrap();
    assert!(matches!(remote.recv().await, Ok(Some(SyncMsg::Ping))));
    drop(sender);
    let end = tokio::time::timeout(Duration::from_secs(1), remote.recv())
        .await
        .unwrap();
    assert!(!matches!(end, Ok(Some(_))));
    a.close().await;
    b.close().await;
}

#[tokio::test]
async fn invite_survives_bad_mac_and_failed_save_but_has_only_one_winner() {
    let a = node().await;
    let b = node().await;
    let saves = Arc::new(AtomicUsize::new(0));
    let counter = saves.clone();
    let invite = a.create_pairing_invite(
        info(&a),
        GroupKey::generate(),
        current_unix_ms(),
        Arc::new(move |_| {
            let attempt = counter.fetch_add(1, Ordering::SeqCst);
            Box::pin(async move {
                if attempt == 0 {
                    return Err(SyncError::Paused);
                }
                tokio::time::sleep(Duration::from_millis(40)).await;
                Ok(())
            })
        }),
    );
    let mut wrong = invite.clone();
    wrong.secret[0] ^= 1;
    assert!(matches!(
        b.pair_with_invite(&wrong, info(&b)).await,
        Err(NetError::PairVerification)
    ));
    assert_eq!(saves.load(Ordering::SeqCst), 0);
    assert!(matches!(
        b.pair_with_invite(&invite, info(&b)).await,
        Err(NetError::Pairing(_))
    ));
    let (one, two) = tokio::join!(
        b.pair_with_invite(&invite, info(&b)),
        b.pair_with_invite(&invite, info(&b))
    );
    assert_ne!(one.is_ok(), two.is_ok());
    assert_eq!(saves.load(Ordering::SeqCst), 2);
    assert!(matches!(
        b.pair_with_invite(&invite, info(&b)).await,
        Err(NetError::PairInvalidated)
    ));
    a.close().await;
    b.close().await;
}

#[tokio::test]
async fn pairing_errors_distinguish_expiry_no_route_and_attempt_limit() {
    let a = node().await;
    let b = node().await;
    let invite = a.create_pairing_invite(
        info(&a),
        GroupKey::generate(),
        current_unix_ms(),
        Arc::new(|_| Box::pin(async { Ok(()) })),
    );
    let mut expired = invite.clone();
    expired.expires_at_ms = 0;
    assert!(matches!(
        b.pair_with_invite(&expired, info(&b)).await,
        Err(NetError::PairExpired)
    ));
    let mut unreachable = invite.clone();
    unreachable.direct_addrs.clear();
    assert!(matches!(
        b.pair_with_invite(&unreachable, info(&b)).await,
        Err(NetError::PairRelayDisabled)
    ));
    let mut wrong = invite.clone();
    wrong.secret[0] ^= 1;
    for _ in 0..5 {
        assert!(matches!(
            b.pair_with_invite(&wrong, info(&b)).await,
            Err(NetError::PairVerification)
        ));
    }
    assert!(matches!(
        b.pair_with_invite(&invite, info(&b)).await,
        Err(NetError::PairInvalidated)
    ));
    a.close().await;
    b.close().await;
}

#[tokio::test]
async fn concurrent_blob_fetches_do_not_head_of_line_block_on_reused_connection() {
    let slow_bytes = vec![0x11u8; 32 * 1024];
    let fast_bytes = vec![0x22u8; 4 * 1024];
    let slow_hash = ContentHash::compute(&slow_bytes);
    let fast_hash = ContentHash::compute(&fast_bytes);

    let (release_tx, release_rx) = tokio::sync::watch::channel(false);
    let (slow_started_tx, slow_started_rx) = tokio::sync::oneshot::channel();
    let slow_started = Arc::new(Mutex::new(Some(slow_started_tx)));

    let slow_payload = slow_bytes.clone();
    let fast_payload = fast_bytes.clone();
    let server = IrohTransport::bind_loopback_for_test(
        DeviceIdentity::generate().secret_bytes(),
        Arc::new(move |_, hash| {
            let mut rx = release_rx.clone();
            let slow_started = Arc::clone(&slow_started);
            let slow_payload = slow_payload.clone();
            let fast_payload = fast_payload.clone();
            Box::pin(async move {
                if hash == slow_hash {
                    if let Some(tx) = slow_started
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .take()
                    {
                        let _ = tx.send(());
                    }
                    let _ = rx.wait_for(|&done| done).await;
                    Some(slow_payload)
                } else if hash == fast_hash {
                    Some(fast_payload)
                } else {
                    None
                }
            })
        }),
        None,
    )
    .await
    .unwrap();
    let client = node().await;
    client.remember_peer_addr(server.endpoint_addr());

    // 先预热一条复用 BLOB_ALPN 连接
    assert_eq!(
        client
            .fetch_blob(server.local_id(), fast_hash)
            .await
            .unwrap(),
        fast_bytes
    );

    let client_for_slow = Arc::clone(&client);
    let server_id = server.local_id();
    let slow_task =
        tokio::spawn(async move { client_for_slow.fetch_blob(server_id, slow_hash).await });

    // 等慢流已经进入服务端 reader 阻塞态
    tokio::time::timeout(Duration::from_secs(3), slow_started_rx)
        .await
        .unwrap()
        .unwrap();

    // 在慢流仍在阻塞时，复用同一条连接拉取 fast_hash 必须立即完成，不被队头阻塞
    let fast_got = tokio::time::timeout(
        Duration::from_secs(3),
        client.fetch_blob(server.local_id(), fast_hash),
    )
    .await
    .expect("fast blob fetch must not be blocked by slow blob stream")
    .unwrap();
    assert_eq!(fast_got, fast_bytes);

    let _ = release_tx.send(true);
    let slow_got = tokio::time::timeout(Duration::from_secs(3), slow_task)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(slow_got, slow_bytes);

    client.close().await;
    server.close().await;
}

#[tokio::test]
async fn stale_reused_blob_connection_recovers_automatically() {
    let payload = vec![0xABu8; 8 * 1024];
    let hash = ContentHash::compute(&payload);
    let payload_for_reader = payload.clone();
    let server = IrohTransport::bind_loopback_for_test(
        DeviceIdentity::generate().secret_bytes(),
        Arc::new(move |_, requested| {
            let out = (requested == hash).then(|| payload_for_reader.clone());
            Box::pin(async move { out })
        }),
        None,
    )
    .await
    .unwrap();
    let client = node().await;
    client.remember_peer_addr(server.endpoint_addr());

    // 建立缓存连接并完成首次拉取
    assert_eq!(
        client.fetch_blob(server.local_id(), hash).await.unwrap(),
        payload
    );
    // 强制关闭缓存连接，模拟跨网长连接半断/重置
    {
        let slots = client.blobs.lock().unwrap();
        let conn = slots
            .get(&server.local_id())
            .and_then(Option::as_ref)
            .and_then(|slot| slot.connection.as_ref())
            .unwrap();
        conn.close(0_u32.into(), b"simulated_drop");
    }
    // 再次拉取应自动重拨新连接并成功取回
    let recovered = tokio::time::timeout(
        Duration::from_secs(5),
        client.fetch_blob(server.local_id(), hash),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(recovered, payload);

    client.close().await;
    server.close().await;
}

#[tokio::test]
async fn config_envelope_delivers_for_trusted_peer_and_rejects_untrusted_and_oversized() {
    let trusted_sender = node().await;
    let untrusted_sender = node().await;
    let trusted_id = trusted_sender.local_id();

    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<(DeviceId, Vec<u8>)>();
    let receiver = IrohTransport::bind_loopback_with_options_for_test(
        DeviceIdentity::generate().secret_bytes(),
        Arc::new(|_, _| Box::pin(async { None })),
        TransportOptions {
            cfg_authorizer: Some(Arc::new(move |peer| {
                Box::pin(async move { peer == trusted_id })
            })),
            on_config_envelope: Some(Arc::new(move |peer, payload| {
                let tx = tx.clone();
                Box::pin(async move {
                    let _ = tx.send((peer, payload));
                })
            })),
            ..Default::default()
        },
    )
    .await
    .unwrap();

    trusted_sender.remember_peer_addr(receiver.endpoint_addr());
    untrusted_sender.remember_peer_addr(receiver.endpoint_addr());

    // 1. 超过 16 KiB 硬上限在发送侧即被拒绝
    let oversized = vec![0x5Au8; MAX_CFG_FRAME_BYTES + 1];
    assert!(matches!(
        trusted_sender
            .send_config_envelope(receiver.local_id(), &oversized)
            .await,
        Err(TransportError::Codec(_))
    ));

    // 2. 原始流发送超限帧时接收侧亦必须拒绝且不触发回调
    let raw_conn = trusted_sender
        .endpoint
        .connect(receiver.endpoint_addr(), CFG_ALPN)
        .await
        .unwrap();
    let (mut raw_send, _raw_recv) = raw_conn.open_bi().await.unwrap();
    let too_big_len = u32::try_from(MAX_CFG_FRAME_BYTES + 1).unwrap();
    raw_send
        .write_all(&too_big_len.to_be_bytes())
        .await
        .unwrap();
    let _ = raw_send.finish();
    tokio::time::sleep(Duration::from_millis(80)).await;
    assert!(rx.try_recv().is_err());

    // 3. 未信任对端发来的配置信封被拒绝，不触发回调
    let rejected = untrusted_sender
        .send_config_envelope(receiver.local_id(), b"untrusted-cfg")
        .await;
    assert_ne!(rejected.ok(), Some(ConfigSendOutcome::Sent));
    tokio::time::sleep(Duration::from_millis(80)).await;
    assert!(rx.try_recv().is_err());

    // 4. 可信对端正常投递并触发宿主回调
    let expected = b"encrypted-mailbox-config-envelope-v1".to_vec();
    let outcome = trusted_sender
        .send_config_envelope(receiver.local_id(), &expected)
        .await
        .unwrap();
    assert_eq!(outcome, ConfigSendOutcome::Sent);

    let (got_peer, got_payload) = tokio::time::timeout(Duration::from_secs(3), rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(got_peer, trusted_id);
    assert_eq!(got_payload, expected);

    trusted_sender.close().await;
    untrusted_sender.close().await;
    receiver.close().await;
}

#[tokio::test]
async fn config_envelope_skips_legacy_peer_without_affecting_p2p_sync() {
    let modern = node().await;
    // legacy 节点不注册 orava-cfg/1，模拟 v0.1.2 对端
    let legacy = node().await;
    modern.remember_peer_addr(legacy.endpoint_addr());

    let outcome = modern
        .send_config_envelope(legacy.local_id(), b"cfg-payload")
        .await
        .unwrap();
    assert_eq!(outcome, ConfigSendOutcome::Unsupported);

    // 确认既有 orava-sync/1 完全不受影响
    let mut sender = modern.connect(legacy.local_id()).await.unwrap();
    sender.send(SyncMsg::Ping).await.unwrap();
    let mut remote = legacy.accept().await.unwrap();
    assert!(matches!(remote.recv().await, Ok(Some(SyncMsg::Ping))));

    modern.close().await;
    legacy.close().await;
}
