#![allow(clippy::unwrap_used)]

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use iroh::endpoint::presets;
use iroh::{Endpoint, RelayMode};
use orava_core::{CaptureContext, CaptureOutcome, ContentHash, Format, HlcClock, RawClip, prepare};
use orava_net::{BLOB_ALPN, BlobReaderFn, IrohTransport};
use orava_store::{INLINE_THRESHOLD_BYTES, PageQuery, Store, SyncMode};
use orava_sync::{DeviceIdentity, GroupKey, PairingInvite, SyncConfig, SyncEngine, Transport};
use tempfile::tempdir;

fn make_blob_reader(engine: SyncEngine) -> BlobReaderFn {
    Arc::new(move |peer, hash| {
        let engine = engine.clone();
        Box::pin(async move { engine.read_shared_blob(peer, hash).await })
    })
}

#[tokio::test]
async fn two_iroh_nodes_pair_and_sync_clips_and_blobs_over_quic() {
    let dir_a = tempdir().unwrap();
    let dir_b = tempdir().unwrap();
    let store_a = Store::open(dir_a.path()).unwrap();
    let store_b = Store::open(dir_b.path()).unwrap();

    let id_a = DeviceIdentity::generate();
    let id_b = DeviceIdentity::generate();

    let engine_a = SyncEngine::new(
        id_a.clone(),
        "Windows PC",
        "windows",
        store_a.clone(),
        Arc::new(Mutex::new(HlcClock::default())),
        SyncConfig::default(),
    );
    let engine_b = SyncEngine::new(
        id_b.clone(),
        "MacBook",
        "macos",
        store_b.clone(),
        Arc::new(Mutex::new(HlcClock::default())),
        SyncConfig::default(),
    );

    let tr_a = IrohTransport::bind(
        id_a.secret_bytes(),
        false,
        make_blob_reader(engine_a.clone()),
    )
    .await
    .unwrap();
    let tr_b = IrohTransport::bind(
        id_b.secret_bytes(),
        false,
        make_blob_reader(engine_b.clone()),
    )
    .await
    .unwrap();

    // 1. 端到端 QUIC HMAC 配对握手（orava-pair/1）
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64;
    let group_key = GroupKey::generate();
    let eng_a_for_pair = engine_a.clone();
    let invite = tr_a.create_pairing_invite(
        engine_a.local_device_info(),
        group_key.clone(),
        now_ms,
        Arc::new(move |joiner| {
            let eng = eng_a_for_pair.clone();
            Box::pin(async move {
                eng.record_device_added(joiner, now_ms + 100).await?;
                Ok(())
            })
        }),
    );

    // 通过字符串配对码往返编解码（模拟二维码/复制粘贴）
    let token = invite.encode_token().unwrap();
    let decoded = PairingInvite::decode_token(&token).unwrap();

    let paired = tr_b
        .pair_with_invite(&decoded, engine_b.local_device_info())
        .await
        .unwrap();
    assert_eq!(paired.inviter.device_id, engine_a.local_id());
    assert_eq!(paired.group_key.as_bytes(), group_key.as_bytes());
    engine_b
        .record_device_added(paired.inviter, 10_200)
        .await
        .unwrap();

    // 双方互相记住地址（真实环境由 mDNS / 中继自动发现，回环测试无中继故显式交换本地端口）
    tr_a.remember_peer_addr(tr_b.endpoint_addr());
    tr_b.remember_peer_addr(tr_a.endpoint_addr());

    // 2. A 复制一条普通文本和一条大于 64KB 的图片 Blob
    let mut ctx_a = CaptureContext::new(engine_a.local_id());
    let CaptureOutcome::New(text_clip) = prepare(
        RawClip {
            formats: vec![Format::text("Hello over real QUIC!")],
            source_app: Some("Code.exe".to_owned()),
            is_sensitive: false,
            captured_at_ms: 20_000,
        },
        &mut ctx_a,
    ) else {
        panic!("expected text clip");
    };
    store_a.insert(text_clip.clone()).await.unwrap();
    engine_a.record_local_clip(&text_clip).await.unwrap();

    let big_png = vec![0x77u8; INLINE_THRESHOLD_BYTES + 4096];
    let big_hash = ContentHash::compute(&big_png);
    let CaptureOutcome::New(img_clip) = prepare(
        RawClip {
            formats: vec![Format::new("image/png", big_png.clone())],
            source_app: Some("Snip".to_owned()),
            is_sensitive: false,
            captured_at_ms: 21_000,
        },
        &mut ctx_a,
    ) else {
        panic!("expected image clip");
    };
    store_a.insert(img_clip.clone()).await.unwrap();
    engine_a.record_local_clip(&img_clip).await.unwrap();

    // 3. 通过真实 QUIC 执行一轮同步（含 orava-sync/1 与 orava-blob/1 自动拉取）
    let tr_a_dyn: Arc<dyn Transport> = tr_a.clone();
    let tr_b_dyn: Arc<dyn Transport> = tr_b.clone();

    let accept_task = {
        let eng_a = engine_a.clone();
        let tr = Arc::clone(&tr_a_dyn);
        tokio::spawn(async move { eng_a.accept_once(tr).await })
    };

    let applied = engine_b
        .sync_once_with_peer(Arc::clone(&tr_b_dyn), engine_a.local_id())
        .await
        .unwrap();
    assert!(applied >= 2);
    let _ = accept_task.await;

    // 4. 验证 B 收到文本、图片记录以及完整的 blake3 校验 Blob
    let b_page = store_b
        .page(PageQuery {
            limit: 10,
            ..PageQuery::default()
        })
        .await
        .unwrap();
    assert_eq!(b_page.items.len(), 2);
    assert!(
        b_page
            .items
            .iter()
            .any(|c| c.preview_text == "Hello over real QUIC!")
    );
    assert!(store_b.missing_blobs(10).await.unwrap().is_empty());
    assert_eq!(store_b.read_blob(big_hash).await.unwrap(), Some(big_png));

    store_a
        .set_device_sync_mode(engine_b.local_id(), SyncMode::Off)
        .await
        .unwrap();
    assert!(
        tr_b.fetch_blob(engine_a.local_id(), big_hash)
            .await
            .is_err()
    );
    let paired = store_a
        .get_device(engine_b.local_id())
        .await
        .unwrap()
        .unwrap();
    assert!(paired.trusted);
    store_a
        .set_device_sync_mode(engine_b.local_id(), SyncMode::Recv)
        .await
        .unwrap();
    assert!(
        tr_b.fetch_blob(engine_a.local_id(), big_hash)
            .await
            .is_err()
    );
    store_a
        .set_device_sync_mode(engine_b.local_id(), SyncMode::Send)
        .await
        .unwrap();
    assert!(tr_b.fetch_blob(engine_a.local_id(), big_hash).await.is_ok());

    tr_a.close().await;
    tr_b.close().await;
}

#[tokio::test]
async fn large_blob_survives_slow_reader_and_exits_promptly_on_normal_fetch() {
    let payload = vec![0x5Au8; 2 * 1024 * 1024];
    let expected_hash = ContentHash::compute(&payload);
    let shared_payload = Arc::new(payload);

    let id_a = DeviceIdentity::generate();
    let id_b = DeviceIdentity::generate();

    let payload_for_reader = Arc::clone(&shared_payload);
    let blob_reader: BlobReaderFn = Arc::new(move |_peer, hash| {
        let data = Arc::clone(&payload_for_reader);
        Box::pin(async move {
            if hash == expected_hash {
                Some((*data).clone())
            } else {
                None
            }
        })
    });

    let tr_a = IrohTransport::bind(id_a.secret_bytes(), false, blob_reader)
        .await
        .unwrap();
    let tr_b = IrohTransport::bind(
        id_b.secret_bytes(),
        false,
        Arc::new(|_, _| Box::pin(async { None })),
    )
    .await
    .unwrap();
    tr_b.remember_peer_addr(tr_a.endpoint_addr());

    // 1. 模拟跨网慢读：接收端在读取 2MB Blob 前停顿超过旧的 2s 刷盘超时，
    //    验证发送端不会在 2s 提前断连，最终能完整收到并通过 blake3 校验。
    let slow_client = Endpoint::builder(presets::Minimal)
        .relay_mode(RelayMode::Disabled)
        .bind()
        .await
        .unwrap();
    let conn = slow_client
        .connect(tr_a.endpoint_addr(), BLOB_ALPN)
        .await
        .unwrap();
    let (mut send, mut recv) = conn.open_bi().await.unwrap();
    send.write_all(expected_hash.as_bytes()).await.unwrap();
    send.finish().unwrap();

    let mut status = [0u8; 1];
    recv.read_exact(&mut status).await.unwrap();
    assert_eq!(status[0], 1);

    let mut len_buf = [0u8; 4];
    recv.read_exact(&mut len_buf).await.unwrap();
    let frame_len = u32::from_be_bytes(len_buf) as usize;
    assert_eq!(frame_len, shared_payload.len());

    // 故意慢读超过 2.5 秒，超过旧的 2 秒刷盘超时
    tokio::time::sleep(Duration::from_millis(2600)).await;

    let mut received = vec![0u8; frame_len];
    recv.read_exact(&mut received).await.unwrap();
    assert_eq!(ContentHash::compute(&received), expected_hash);
    assert_eq!(received.len(), shared_payload.len());
    conn.close(0_u32.into(), b"blob_received");
    slow_client.close().await;

    // 2. 验证正常 fetch_blob 读完后立刻优雅关闭，服务端不会等满 60 秒才退出
    let started = Instant::now();
    let fetched = tr_b
        .fetch_blob(id_a.device_id(), expected_hash)
        .await
        .unwrap();
    assert_eq!(fetched.len(), shared_payload.len());
    assert_eq!(ContentHash::compute(&fetched), expected_hash);

    tr_a.close().await;
    tr_b.close().await;
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "normal blob fetch and transport close took {:?}, expected prompt exit well under 60s",
        started.elapsed()
    );
}
