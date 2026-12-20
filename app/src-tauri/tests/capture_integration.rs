use std::sync::{Arc, Mutex, RwLock};

use orava_core::{
    CaptureContext, ClipboardSource, DeviceId, FakeClipboard, Format, RawClip, compute_primary_hash,
};
use orava_lib::capture::{
    CaptureQueueLimits, PushOutcome, bounded_capture_queue, run_capture_pipeline,
};
use orava_lib::lifecycle::ShutdownToken;
use orava_lib::state::AppSettings;
use orava_store::{PageQuery, Store};
use tempfile::tempdir;

#[tokio::test]
async fn capture_pipeline_integrates_fake_clipboard_with_store_and_echo_guard() {
    let dir = tempdir().unwrap();
    let store = Store::open(dir.path()).unwrap();
    let ctx = Arc::new(Mutex::new(CaptureContext::new(DeviceId::from_bytes(
        [7; 32],
    ))));
    let settings = Arc::new(RwLock::new(AppSettings::default()));

    let fake = FakeClipboard::new();
    let (std_tx, std_rx) = std::sync::mpsc::channel();
    let _handle = fake.watch(std_tx).unwrap();

    // 1. 模拟正常复制、敏感复制、重复复制、回声复制
    assert!(fake.simulate_copy(RawClip {
        formats: vec![Format::text("first clip")],
        source_app: Some("Code.exe".to_owned()),
        is_sensitive: false,
        captured_at_ms: 1_000,
    }));
    assert!(fake.simulate_copy(RawClip {
        formats: vec![Format::text("secret password")],
        source_app: Some("1Password.exe".to_owned()),
        is_sensitive: true,
        captured_at_ms: 2_000,
    }));
    assert!(fake.simulate_copy(RawClip {
        formats: vec![Format::text("https://orava.app/docs")],
        source_app: Some("Chrome.exe".to_owned()),
        is_sensitive: false,
        captured_at_ms: 3_000,
    }));

    // 登记回声后模拟写回引发的剪贴板事件：应被防回环跳过
    let echo_fmt = vec![Format::text("echoed back")];
    let echo_hash = compute_primary_hash(&echo_fmt).unwrap();
    ctx.lock().unwrap().echo_guard.remember(echo_hash, 3_500);
    assert!(fake.simulate_copy(RawClip {
        formats: echo_fmt,
        source_app: Some("orava.exe".to_owned()),
        is_sensitive: false,
        captured_at_ms: 3_600,
    }));

    // 再次复制第一条等价文本：应去重并置顶
    assert!(fake.simulate_copy(RawClip {
        formats: vec![Format::text("  first clip\r\n")],
        source_app: Some("Notepad.exe".to_owned()),
        is_sensitive: false,
        captured_at_ms: 4_000,
    }));

    let (queue_tx, queue_rx) = bounded_capture_queue(CaptureQueueLimits::default());
    while let Ok(raw) = std_rx.try_recv() {
        assert_eq!(queue_tx.try_push(raw), PushOutcome::Enqueued);
    }
    queue_tx.close();

    let mut events = Vec::new();
    run_capture_pipeline(
        store.clone(),
        ctx,
        settings,
        None,
        queue_rx,
        ShutdownToken::never(),
        |commit| {
            assert!(!commit.synced);
            events.push((
                commit.inserted.summary.preview_text,
                commit.inserted.deduped,
            ));
        },
    )
    .await;

    assert_eq!(
        events,
        vec![
            ("first clip".to_owned(), false),
            ("https://orava.app/docs".to_owned(), false),
            ("first clip".to_owned(), true),
        ]
    );

    let page = store
        .page(PageQuery {
            limit: 10,
            ..PageQuery::default()
        })
        .await
        .unwrap();
    assert_eq!(page.items.len(), 2);
    assert_eq!(page.items[0].preview_text, "first clip");
    assert_eq!(page.items[1].preview_text, "https://orava.app/docs");
}

#[tokio::test]
async fn committed_captures_and_metadata_share_the_engine_log() {
    use orava_store::{BackupEntry, BackupFormat, LocalMeta};
    use orava_sync::{DeviceIdentity, MetaField, Op, OpEnvelope, SyncConfig, SyncEngine};
    let dir = tempdir().unwrap();
    let store = Store::open(dir.path()).unwrap();
    let identity = DeviceIdentity::generate();
    let origin = identity.device_id();
    let ctx = CaptureContext::new(origin);
    let engine = SyncEngine::new(
        identity,
        "local",
        "test",
        store.clone(),
        ctx.clock.clone(),
        SyncConfig::default(),
    );
    let ctx = Arc::new(Mutex::new(ctx));
    let prefs = Arc::new(RwLock::new(AppSettings::default()));
    let synced_flags = Arc::new(Mutex::new(Vec::new()));
    let capture = |text: &str, time| {
        let (tx, rx) = bounded_capture_queue(CaptureQueueLimits::default());
        assert_eq!(
            tx.try_push(RawClip {
                formats: vec![Format::text(text)],
                source_app: None,
                is_sensitive: false,
                captured_at_ms: time,
            }),
            PushOutcome::Enqueued
        );
        tx.close();
        let flags = Arc::clone(&synced_flags);
        run_capture_pipeline(
            store.clone(),
            ctx.clone(),
            prefs.clone(),
            Some(engine.clone()),
            rx,
            ShutdownToken::never(),
            move |commit| {
                flags.lock().unwrap().push(commit.synced);
            },
        )
    };
    capture("normal", 1000).await;
    capture("normal", 1000).await;
    let id = store
        .page(PageQuery {
            limit: 1,
            ..Default::default()
        })
        .await
        .unwrap()
        .items[0]
        .id;
    for change in [LocalMeta::Pinned(true), LocalMeta::Deleted] {
        let commit = engine.change_meta(id, change, 1000).await.unwrap();
        assert!(commit.won && commit.synced);
    }

    #[cfg(windows)]
    {
        let (shot, allowed) =
            orava_lib::capture::publish_edited_png(vec![1, 2, 3], &ctx, &prefs, |_| Ok(()))
                .unwrap()
                .unwrap();
        assert!(allowed);
        let saved = orava_lib::capture::commit_capture(&store, Some(&engine), shot)
            .await
            .unwrap();
        assert!(saved.synced);
        assert_eq!(saved.inserted.summary.kind, orava_core::Kind::Image);
    }
    let ops = store
        .ops_since_origin(origin, 0, 20, 1 << 20)
        .await
        .unwrap();
    assert_eq!(ops.len(), if cfg!(windows) { 5 } else { 4 });
    let envs: Vec<_> = ops
        .iter()
        .enumerate()
        .map(|(i, row)| {
            let env = OpEnvelope::decode(&row.payload).unwrap();
            assert_eq!(row.seq, i as u64 + 1);
            assert_eq!((env.seq, env.origin, env.hlc), (row.seq, origin, row.hlc));
            env
        })
        .collect();
    assert!(envs.windows(2).all(|p| p[0].hlc < p[1].hlc));
    assert!(matches!(envs[0].op,Op::ClipAdded{id:added,..} if added==id));
    for (env, expected) in
        envs[1..4]
            .iter()
            .zip([MetaField::Touched, MetaField::Pinned, MetaField::Deleted])
    {
        assert!(matches!(env.op,Op::MetaSet{clip_id,field,..} if clip_id==id && field==expected));
    }
    #[cfg(windows)]
    assert!(matches!(
        envs[4].op,
        Op::ClipAdded {
            kind: orava_core::Kind::Image,
            ..
        }
    ));

    store
        .backup_restore(
            vec![BackupEntry {
                captured_ms: 500,
                pinned: false,
                format: BackupFormat::Text,
                data: b"restored".to_vec(),
            }],
            origin,
        )
        .await
        .unwrap();
    capture("restored", 2000).await;
    let restored = store
        .page(PageQuery {
            limit: 1,
            ..Default::default()
        })
        .await
        .unwrap()
        .items[0]
        .id;
    assert!(store.is_local_restore(restored).await.unwrap());
    for change in [LocalMeta::Pinned(true), LocalMeta::Deleted] {
        let commit = engine.change_meta(restored, change, 2000).await.unwrap();
        assert!(commit.won && !commit.synced);
    }
    prefs.write().unwrap().sync_enabled = false;
    capture("local only", 3000).await;
    // 前两次普通捕获应唤醒同步，备份恢复去重和关闭同步期间捕获均不唤醒同步。
    assert_eq!(
        *synced_flags.lock().unwrap(),
        vec![true, true, false, false]
    );
    assert_eq!(
        store
            .ops_since_origin(origin, 0, 20, 1 << 20)
            .await
            .unwrap(),
        ops
    );
}

#[tokio::test]
async fn offloaded_image_and_small_text_keep_fifo_order() {
    let dir = tempdir().unwrap();
    let store = Store::open(dir.path()).unwrap();
    let (tx, rx) = bounded_capture_queue(Default::default());
    for (i, format) in [
        Format::new("image/png", vec![5; 256 * 1024]),
        Format::text("next"),
    ]
    .into_iter()
    .enumerate()
    {
        assert_eq!(
            tx.try_push(RawClip {
                formats: vec![format],
                source_app: None,
                is_sensitive: false,
                captured_at_ms: 1000 + i as u64
            }),
            PushOutcome::Enqueued
        );
    }
    tx.close();
    let mut kinds = vec![];
    run_capture_pipeline(
        store,
        Arc::new(Mutex::new(CaptureContext::new(DeviceId::from_bytes(
            [7; 32],
        )))),
        Arc::default(),
        None,
        rx,
        ShutdownToken::never(),
        |commit| kinds.push(commit.inserted.summary.kind),
    )
    .await;
    assert_eq!(kinds, [orava_core::Kind::Image, orava_core::Kind::Text]);
}
