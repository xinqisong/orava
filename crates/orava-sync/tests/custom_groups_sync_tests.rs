#![allow(clippy::unwrap_used)]

use std::sync::{Arc, Mutex};

use orava_core::{CaptureContext, CaptureOutcome, Format, HlcClock, RawClip, prepare};
use orava_store::Store;
use orava_sync::{DeviceIdentity, MemoryNetwork, SyncConfig, SyncEngine, Transport};
use tempfile::TempDir;

struct Node {
    _dir: TempDir,
    engine: SyncEngine,
    capture: Arc<Mutex<CaptureContext>>,
    transport: Arc<dyn Transport>,
}

impl Node {
    fn new(name: &str, net: &MemoryNetwork) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path()).unwrap();
        let identity = DeviceIdentity::generate();
        let clock = Arc::new(Mutex::new(HlcClock::default()));
        let capture = Arc::new(Mutex::new(
            CaptureContext::new(identity.device_id()).with_clock(Arc::clone(&clock)),
        ));
        let transport: Arc<dyn Transport> = net.register(identity.device_id(), store.clone());
        let engine = SyncEngine::new(identity, name, "test", store, clock, SyncConfig::default());
        Self {
            _dir: dir,
            engine,
            capture,
            transport,
        }
    }

    async fn copy_text(&self, text: &str, now_ms: u64) -> orava_core::ClipId {
        let raw = RawClip {
            formats: vec![Format::text(text)],
            source_app: Some("TestApp".to_owned()),
            is_sensitive: false,
            captured_at_ms: now_ms,
        };
        let CaptureOutcome::New(prepared) = prepare(raw, &mut self.capture.lock().unwrap()) else {
            panic!("failed to prepare clip");
        };
        self.engine
            .insert_clip(prepared)
            .await
            .unwrap()
            .inserted
            .summary
            .id
    }
}

async fn pair_and_sync(a: &Node, b: &Node) {
    let b_engine = b.engine.clone();
    let b_tr = Arc::clone(&b.transport);
    let accept = tokio::spawn(async move { b_engine.accept_once(b_tr).await });
    a.engine
        .sync_once_with_peer(Arc::clone(&a.transport), b.engine.local_id())
        .await
        .unwrap();
    let _ = accept.await.unwrap();
}

#[tokio::test]
async fn title_board_rename_and_clear_converge_across_two_devices() {
    let net = MemoryNetwork::new();
    let a = Node::new("Desktop", &net);
    let b = Node::new("Laptop", &net);

    a.engine
        .record_device_added(b.engine.local_device_info(), 1_000)
        .await
        .unwrap();
    b.engine
        .record_device_added(a.engine.local_device_info(), 1_001)
        .await
        .unwrap();

    // 设备 A 新增两条记录，并设置备注名与分组
    let id1 = a.copy_text("clip one content", 2_000).await;
    let id2 = a.copy_text("clip two content", 2_010).await;
    assert!(
        a.engine
            .set_title(id1, Some("常用 SQL"), 2_020)
            .await
            .unwrap()
            .synced
    );
    assert!(
        a.engine
            .set_board(id1, Some("工作"), 2_030)
            .await
            .unwrap()
            .synced
    );
    assert!(
        a.engine
            .set_board(id2, Some("工作"), 2_040)
            .await
            .unwrap()
            .synced
    );

    pair_and_sync(&a, &b).await;

    let b1 = b.engine.store().get(id1).await.unwrap();
    let b2 = b.engine.store().get(id2).await.unwrap();
    assert_eq!(b1.summary.title.as_deref(), Some("常用 SQL"));
    assert_eq!(b1.summary.board.as_deref(), Some("工作"));
    assert_eq!(b2.summary.board.as_deref(), Some("工作"));

    // 设备 B 重命名分组并同步回设备 A
    let renamed = b
        .engine
        .rename_board("工作", "研发模板", 2_100)
        .await
        .unwrap();
    assert_eq!(renamed, 2);
    pair_and_sync(&b, &a).await;

    assert_eq!(
        a.engine
            .store()
            .get(id1)
            .await
            .unwrap()
            .summary
            .board
            .as_deref(),
        Some("研发模板")
    );
    assert_eq!(
        a.engine
            .store()
            .get(id2)
            .await
            .unwrap()
            .summary
            .board
            .as_deref(),
        Some("研发模板")
    );

    // 设备 A 删除分组（仅清空 board，绝不删除卡片）并同步给设备 B
    let cleared = a.engine.clear_board("研发模板", 2_200).await.unwrap();
    assert_eq!(cleared, 2);
    pair_and_sync(&a, &b).await;

    assert_eq!(a.engine.store().count().await.unwrap(), 2);
    assert_eq!(b.engine.store().count().await.unwrap(), 2);
    assert_eq!(b.engine.store().get(id1).await.unwrap().summary.board, None);
    assert_eq!(b.engine.store().get(id2).await.unwrap().summary.board, None);
    // 备注名保持不变
    assert_eq!(
        b.engine
            .store()
            .get(id1)
            .await
            .unwrap()
            .summary
            .title
            .as_deref(),
        Some("常用 SQL")
    );
}
