use orava_core::{
    CaptureContext, CaptureOutcome, ContentHash, DeviceId, Format, Hlc, Kind, PreparedClip,
    RawClip, RetentionPolicy, prepare,
};
use orava_store::{INLINE_THRESHOLD_BYTES, PageQuery, SearchQuery, Store, StoreError};
use tempfile::tempdir;

fn make_clip(ctx: &mut CaptureContext, text: &str, app: Option<&str>, now_ms: u64) -> PreparedClip {
    let raw = RawClip {
        formats: vec![Format::text(text)],
        source_app: app.map(str::to_owned),
        is_sensitive: false,
        captured_at_ms: now_ms,
    };
    match prepare(raw, ctx) {
        CaptureOutcome::New(clip) => clip,
        CaptureOutcome::Skip(reason) => panic!("unexpected skip: {reason:?}"),
    }
}

#[tokio::test]
async fn store_inserts_dedups_pages_searches_and_pins() {
    let dir = tempdir().unwrap();
    let store = Store::open(dir.path()).unwrap();
    let dev = DeviceId::from_bytes([1; 32]);
    let mut ctx = CaptureContext::new(dev);

    let c1 = make_clip(&mut ctx, "hello world", Some("Code.exe"), 1_000);
    let c2 = make_clip(
        &mut ctx,
        "https://github.com/xinqisong/orava",
        Some("Chrome"),
        2_000,
    );
    let c3 = make_clip(&mut ctx, "你好 Orava 剪贴板", Some("WeChat"), 3_000);

    let r1 = store.insert(c1).await.unwrap();
    let r2 = store.insert(c2).await.unwrap();
    let r3 = store.insert(c3).await.unwrap();
    assert!(!r1.deduped && !r2.deduped && !r3.deduped);
    assert_eq!(store.count().await.unwrap(), 3);

    // 再次复制与 c1 等价的内容：去重并刷新 sort_hlc 使其排到最前
    let c1_dup = make_clip(&mut ctx, "  hello world\r\n", Some("Notepad"), 4_000);
    let r1_dup = store.insert(c1_dup).await.unwrap();
    assert!(r1_dup.deduped);
    assert_eq!(r1_dup.summary.id, r1.summary.id);
    assert!(r1_dup.summary.sort_hlc > r3.summary.sort_hlc);
    assert_eq!(store.count().await.unwrap(), 3);

    // 分页游标验证：顺序应为 c1 -> c3 -> c2
    let p1 = store
        .page(PageQuery {
            limit: 2,
            ..PageQuery::default()
        })
        .await
        .unwrap();
    assert_eq!(p1.items.len(), 2);
    assert_eq!(p1.items[0].id, r1.summary.id);
    assert_eq!(p1.items[1].id, r3.summary.id);
    assert!(p1.next_cursor.is_some());

    let p2 = store
        .page(PageQuery {
            cursor: p1.next_cursor,
            limit: 2,
            ..PageQuery::default()
        })
        .await
        .unwrap();
    assert_eq!(p2.items.len(), 1);
    assert_eq!(p2.items[0].id, r2.summary.id);
    assert!(p2.next_cursor.is_none());

    // 类型筛选与中文/应用名搜索
    let links = store
        .page(PageQuery {
            kind: Some(Kind::Link),
            limit: 10,
            ..PageQuery::default()
        })
        .await
        .unwrap();
    assert_eq!(links.items.len(), 1);
    assert_eq!(links.items[0].id, r2.summary.id);

    let cn_hits = store
        .search(SearchQuery {
            query: "剪贴板".to_owned(),
            kind: None,
            pinned_only: false,
            limit: 10,
        })
        .await
        .unwrap();
    assert_eq!(cn_hits.len(), 1);
    assert_eq!(cn_hits[0].id, r3.summary.id);

    // 置顶与 pinned_only 过滤
    let pin_hlc = Hlc::new(5_000, 0).unwrap();
    store
        .set_pinned(r2.summary.id, true, pin_hlc, dev)
        .await
        .unwrap();
    let pinned_page = store
        .page(PageQuery {
            pinned_only: true,
            limit: 10,
            ..PageQuery::default()
        })
        .await
        .unwrap();
    assert_eq!(pinned_page.items.len(), 1);
    assert_eq!(pinned_page.items[0].id, r2.summary.id);
    assert!(pinned_page.items[0].pinned);
    assert_eq!(store.latest_hlc().await.unwrap(), pin_hlc);
}

#[tokio::test]
async fn code_filter_upgrades_recopied_v1_text_locally_without_changing_the_sync_header() {
    use orava_store::{AppliedRemoteOp, RemoteOpMutation};
    use rusqlite::{Connection, params};

    let dir = tempdir().unwrap();
    let db = dir.path().join("orava.db");
    let dev = DeviceId::from_bytes([1; 32]);
    let mut ctx = CaptureContext::new(dev);
    let source = "cache.save(sample).await?;";
    let old = make_clip(&mut ctx, source, None, 1_000);

    // 用 v1 结构模拟升级前的记录；迁移本身不扫描或重写历史内容。
    let conn = Connection::open(&db).unwrap();
    conn.execute_batch(include_str!("../migrations/0001_init.sql"))
        .unwrap();
    conn.pragma_update(None, "user_version", 1).unwrap();
    conn.execute(
        "INSERT INTO clips (id, content_hash, origin_device, created_hlc, kind, preview_text, total_size, sort_hlc)
         VALUES (?1, ?2, ?3, ?4, 'text', ?5, ?6, ?4)",
        params![
            old.id.as_bytes().as_slice(), old.content_hash.as_bytes().as_slice(),
            dev.as_bytes().as_slice(), old.created_hlc.to_i64(), source, old.total_size as i64,
        ],
    ).unwrap();
    conn.execute(
        "INSERT INTO clip_formats (clip_id, mime, inline, size) VALUES (?1, 'text/plain', ?2, ?3)",
        params![
            old.id.as_bytes().as_slice(),
            source.as_bytes(),
            old.total_size as i64
        ],
    )
    .unwrap();
    drop(conn);

    let store = Store::open(dir.path()).unwrap();
    assert_eq!(store.get(old.id).await.unwrap().summary.kind, Kind::Text);
    store
        .set_pinned(old.id, true, Hlc::new(1_100, 0).unwrap(), dev)
        .await
        .unwrap();
    let recopy = make_clip(&mut ctx, source, None, 2_000);
    let result = store.insert(recopy).await.unwrap();
    assert!(result.deduped && result.summary.pinned);
    assert_eq!(result.summary.id, old.id);
    assert_eq!(result.summary.kind, Kind::Code);
    assert_eq!(store.count().await.unwrap(), 1);
    drop(store);

    let store = Store::open(dir.path()).unwrap();
    let detail = store.get(old.id).await.unwrap();
    assert_eq!(detail.summary.kind, Kind::Code);
    assert_eq!(detail.formats, old.formats);
    let new = make_clip(&mut ctx, "let sample = 42;", None, 3_000);
    let fresh = store.insert(new).await.unwrap();
    assert!(!fresh.deduped);
    assert_eq!(fresh.summary.kind, Kind::Code);
    store
        .insert(make_clip(&mut ctx, "sample notes", None, 4_000))
        .await
        .unwrap();
    let page = store
        .page(PageQuery {
            kind: Some(Kind::Code),
            limit: 10,
            ..PageQuery::default()
        })
        .await
        .unwrap();
    assert_eq!(page.items.len(), 2);
    assert_eq!(page.items[1].id, old.id);
    let hits = store
        .search(SearchQuery {
            query: "sample".to_owned(),
            kind: Some(Kind::Code),
            pinned_only: true,
            limit: 10,
        })
        .await
        .unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].id, old.id);

    // 旧版本设备传来的重复内容也应返回本机的展示分类。
    let peer = DeviceId::from_bytes([2; 32]);
    let hlc = Hlc::new(5_000, 0).unwrap();
    let applied = store
        .apply_remote_op(
            peer,
            1,
            hlc,
            vec![1],
            RemoteOpMutation::ClipAdded {
                id: orava_core::ClipId::new_v7(5_000),
                content_hash: old.content_hash,
                origin_device: peer,
                created_hlc: hlc,
                kind: Kind::Text,
                preview_text: source.into(),
                source_app: None,
                total_size: old.total_size,
                formats: vec![],
            },
        )
        .await
        .unwrap();
    let AppliedRemoteOp::ClipMerged { summary } = applied else {
        panic!("expected merged clip");
    };
    assert_eq!(summary.id, old.id);
    assert_eq!(summary.kind, Kind::Code);
    let conn = Connection::open(&db).unwrap();
    let header: String = conn
        .query_row(
            "SELECT kind FROM clips WHERE id = ?1",
            [old.id.as_bytes().as_slice()],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(header, "text");
}

#[tokio::test]
async fn store_offloads_large_payloads_to_blobs_and_reclaims_on_delete() {
    let dir = tempdir().unwrap();
    let store = Store::open(dir.path()).unwrap();
    let dev = DeviceId::from_bytes([2; 32]);
    let mut ctx = CaptureContext::new(dev);

    // 构造超过 64KB 的图片负载
    let img_bytes = vec![0xABu8; INLINE_THRESHOLD_BYTES + 1024];
    let expected_blob_hash = ContentHash::compute(&img_bytes);

    let raw = RawClip {
        formats: vec![Format::new("image/png", img_bytes.clone())],
        source_app: Some("SnippingTool".to_owned()),
        is_sensitive: false,
        captured_at_ms: 10_000,
    };
    let CaptureOutcome::New(prepared) = prepare(raw, &mut ctx) else {
        panic!("expected New");
    };

    let inserted = store.insert(prepared).await.unwrap();
    let blob_path = store.blob_path(&expected_blob_hash);
    assert!(blob_path.is_some());

    let detail = store.get(inserted.summary.id).await.unwrap();
    assert_eq!(detail.formats.len(), 1);
    assert_eq!(detail.formats[0].bytes, img_bytes);
    assert_eq!(detail.formats_meta[0].blob_hash, Some(expected_blob_hash));

    // 删除记录后，refcount 归零，Blob 文件同步清理
    store.delete(inserted.summary.id).await.unwrap();
    assert!(store.blob_path(&expected_blob_hash).is_none());
    assert!(matches!(
        store.get(inserted.summary.id).await,
        Err(StoreError::NotFound)
    ));
}

#[tokio::test]
async fn store_evicts_respecting_pinned_and_persists_settings() {
    let dir = tempdir().unwrap();
    let store = Store::open(dir.path()).unwrap();
    let dev = DeviceId::from_bytes([3; 32]);
    let mut ctx = CaptureContext::new(dev);

    let pinned_clip = make_clip(&mut ctx, "pinned old", None, 1_000);
    let old_clip = make_clip(&mut ctx, "expired", None, 2_000);
    let mid_clip = make_clip(&mut ctx, "mid", None, 8_000);
    let new_clip = make_clip(&mut ctx, "new", None, 9_000);

    let p_ins = store.insert(pinned_clip).await.unwrap();
    let _ = store.insert(old_clip).await.unwrap();
    let _ = store.insert(mid_clip).await.unwrap();
    let n_ins = store.insert(new_clip).await.unwrap();

    store
        .set_pinned(p_ins.summary.id, true, Hlc::new(9_500, 0).unwrap(), dev)
        .await
        .unwrap();

    let policy = RetentionPolicy {
        max_items: Some(1),
        max_age_ms: Some(5_000),
    };
    let evicted = store.evict(&policy, 10_000).await.unwrap();
    assert_eq!(evicted, 2);
    assert_eq!(store.count().await.unwrap(), 2);

    let remaining = store
        .page(PageQuery {
            limit: 10,
            ..PageQuery::default()
        })
        .await
        .unwrap();
    let ids: Vec<_> = remaining.items.iter().map(|i| i.id).collect();
    assert!(ids.contains(&p_ins.summary.id));
    assert!(ids.contains(&n_ins.summary.id));

    // 设置持久化 & 重新打开数据库（迁移幂等）
    store.set_setting("theme", "\"dark\"").await.unwrap();
    assert_eq!(
        store.get_setting("theme").await.unwrap().as_deref(),
        Some("\"dark\"")
    );
    drop(store);

    let reopened = Store::open(dir.path()).unwrap();
    assert_eq!(
        reopened.get_setting("theme").await.unwrap().as_deref(),
        Some("\"dark\"")
    );
    assert_eq!(reopened.count().await.unwrap(), 2);
}
