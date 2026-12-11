use std::sync::{Arc, Mutex, RwLock};

use orava_core::{
    CaptureContext, ClipboardSource, DeviceId, FakeClipboard, Format, RawClip, compute_primary_hash,
};
use orava_lib::capture::run_capture_pipeline;
use orava_lib::state::AppSettings;
use orava_store::{PageQuery, Store};
use tempfile::tempdir;
use tokio::sync::mpsc;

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

    let (async_tx, async_rx) = mpsc::unbounded_channel();
    while let Ok(raw) = std_rx.try_recv() {
        async_tx.send(raw).unwrap();
    }
    drop(async_tx);

    let mut events = Vec::new();
    run_capture_pipeline(store.clone(), ctx, settings, None, async_rx, |ins| {
        events.push((ins.summary.preview_text, ins.deduped));
    })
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
