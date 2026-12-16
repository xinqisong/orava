#![allow(clippy::unwrap_used)]

use std::sync::{Arc, Mutex};

use orava_core::{CaptureContext, CaptureOutcome, ContentHash, Format, HlcClock, RawClip, prepare};
use orava_net::{BlobReaderFn, IrohTransport};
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
