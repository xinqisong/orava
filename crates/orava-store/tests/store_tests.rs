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

#[tokio::test]
async fn local_sensitive_projection_survives_remote_and_local_dedup_and_reopen() {
    let dir = tempdir().unwrap();
    let store = Store::open(dir.path()).unwrap();
    let dev = DeviceId::from_bytes([1; 32]);
    let remote = DeviceId::from_bytes([2; 32]);
    let mut ctx = CaptureContext::new(dev);
    for (ix, size) in [16, INLINE_THRESHOLD_BYTES + 64].into_iter().enumerate() {
        let now = 1000 + ix as u64 * 10;
        let body = format!("fixture-redaction-{} {}", ix, "x".repeat(size));
        let raw = make_clip(&mut ctx, &body, Some("FixtureSource"), now);
        let id = raw.id;
        let content_hash = raw.content_hash;
        store.insert(raw).await.unwrap();
        assert!(store.reveal_sensitive(id).await.is_err());
        let before = store.version_vector().await.unwrap();
        store.set_sensitive(id, true).await.unwrap();
        assert_eq!(store.version_vector().await.unwrap(), before);

        let view = store.get_for_preview(id).await.unwrap();
        assert!(view.summary.sensitive);
        assert!(view.summary.preview_text.is_empty());
        assert!(view.summary.source_app.is_none());
        assert!(view.formats.is_empty());
        assert!(view.formats_meta.is_empty());
        let copy = store.get(id).await.unwrap();
        assert_eq!(copy.formats[0].bytes, body.as_bytes());
        assert_eq!(store.reveal_sensitive(id).await.unwrap(), body);

        for key in ["fixture-redaction", "FixtureSource"] {
            let matches = store
                .search(SearchQuery {
                    query: key.into(),
                    kind: None,
                    pinned_only: false,
                    limit: 20,
                })
                .await
                .unwrap();
            assert!(!matches.iter().any(|summary| summary.id == id));
        }
        let page = store.page(PageQuery::default()).await.unwrap();
        let summary = page.items.iter().find(|s| s.id == id).unwrap();
        assert!(summary.sensitive);
        assert!(summary.preview_text.is_empty());
        assert!(summary.source_app.is_none());

        let duplicate = make_clip(&mut ctx, &body, Some("FixtureSource"), now + 1);
        let dedup = store.insert(duplicate).await.unwrap();
        assert!(dedup.deduped);
        assert_eq!(dedup.summary.id, id);
        assert!(dedup.summary.sensitive);

        let hlc = Hlc::new(now + 2, 0).unwrap();
        store
            .apply_remote_op(
                remote,
                ix as u64 + 1,
                hlc,
                vec![ix as u8],
                orava_store::RemoteOpMutation::ClipAdded {
                    id,
                    content_hash,
                    origin_device: remote,
                    created_hlc: hlc,
                    kind: Kind::Text,
                    preview_text: "fixture".into(),
                    source_app: None,
                    total_size: body.len() as u64,
                    formats: Vec::new(),
                },
            )
            .await
            .unwrap();
        assert_eq!(store.reveal_sensitive(id).await.unwrap(), body);
        if ix == 0 {
            store.set_sensitive(id, false).await.unwrap();
            assert!(!store.get_for_preview(id).await.unwrap().summary.sensitive);
            assert!(store.reveal_sensitive(id).await.is_err());
            store.set_sensitive(id, true).await.unwrap();
            store
                .tombstone_delete(id, Hlc::new(now + 3, 0).unwrap(), dev)
                .await
                .unwrap();
            assert!(store.reveal_sensitive(id).await.is_err());
            assert!(store.get_for_preview(id).await.is_err());
        }
    }
    drop(store);
    let reopened = Store::open(dir.path()).unwrap();
    let page = reopened.page(PageQuery::default()).await.unwrap();
    assert_eq!(page.items.len(), 1);
    assert!(page.items[0].sensitive);
    assert!(page.items[0].preview_text.is_empty());
}

#[tokio::test]
async fn private_blob_is_not_served_to_the_view_but_sync_read_is_unchanged() {
    let dir = tempdir().unwrap();
    let store = Store::open(dir.path()).unwrap();
    let dev = DeviceId::from_bytes([1; 32]);
    let mut ctx = CaptureContext::new(dev);
    let body = "x".repeat(INLINE_THRESHOLD_BYTES + 8);
    let mut clip = make_clip(&mut ctx, &body, None, 1000);
    clip.formats.push(Format {
        mime: "image/png".into(),
        bytes: body.as_bytes().to_vec(),
    });
    let id = clip.id;
    store.insert(clip).await.unwrap();
    let hash = ContentHash::compute(body.as_bytes());
    assert!(store.blob_path_for_preview(&hash).is_some());
    store.set_sensitive(id, true).await.unwrap();
    assert!(store.blob_path_for_preview(&hash).is_none());
    assert_eq!(
        store.read_blob(hash).await.unwrap().unwrap(),
        body.as_bytes()
    );
}

#[tokio::test]
async fn opt_in_to_sensitive_previews_does_not_enable_full_content_or_search() {
    let temp = tempdir().unwrap();
    let store = Store::open(temp.path()).unwrap();
    let mut ctx = CaptureContext::new(DeviceId::from_bytes([3; 32]));
    let body = format!(
        "fixture-preview-word {}",
        "x".repeat(INLINE_THRESHOLD_BYTES + 30)
    );
    let clip = make_clip(&mut ctx, &body, Some("fixture-private-source"), 3000);
    let clipped = clip.preview_text.clone();
    assert!(clipped.len() < body.len());
    let item = store.insert(clip).await.unwrap().summary.id;
    store.set_sensitive(item, true).await.unwrap();

    for show in [false, true, false] {
        let page = store
            .page_for_preview(PageQuery::default(), show)
            .await
            .unwrap();
        let expected = if show { clipped.as_str() } else { "" };
        assert!(page.items[0].sensitive);
        assert_eq!(page.items[0].preview_text, expected);
        assert!(page.items[0].source_app.is_none());
        let detail = store.get_for_preview_with_policy(item, show).await.unwrap();
        assert!(detail.summary.sensitive);
        assert_eq!(detail.summary.preview_text, expected);
        assert!(detail.summary.source_app.is_none());
        assert!(detail.formats.is_empty() && detail.formats_meta.is_empty());
        for query in ["fixture-preview-word", "fixture-private-source", ""] {
            let results = store
                .search_for_preview(
                    SearchQuery {
                        query: query.into(),
                        kind: None,
                        pinned_only: false,
                        limit: 10,
                    },
                    show,
                )
                .await
                .unwrap();
            if query.is_empty() {
                assert!(results[0].sensitive);
                assert_eq!(results[0].preview_text, expected);
            } else {
                assert!(results.is_empty());
            }
        }
        assert_eq!(store.reveal_sensitive(item).await.unwrap(), body);
    }
}

// A raster fixture may be stored inline or by hash. The view only sees bytes for its
// selected record after the matching display projection authorizes them.
#[tokio::test]
async fn sensitive_image_preview_is_item_scoped_inline_and_blob() {
    use orava_store::ImagePreviewAccess;

    let tmp = tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let device = DeviceId::from_bytes([109; 32]);
    let mut ctx = CaptureContext::new(device);
    let masked = ImagePreviewAccess::Card {
        show_sensitive: false,
    };
    let visible = ImagePreviewAccess::Card {
        show_sensitive: true,
    };
    let reveal = ImagePreviewAccess::Reveal;

    for (ix, size) in [128, INLINE_THRESHOLD_BYTES + 27].into_iter().enumerate() {
        let mut pixel_bytes = b"\x89PNG\r\n\x1a\n".to_vec();
        pixel_bytes.resize(size, 0x29);
        let now = 7_000 + (ix as u64) * 100;
        let raw = RawClip {
            formats: vec![Format::new("image/png", pixel_bytes.clone())],
            source_app: Some("fixture-only-source.exe".to_owned()),
            is_sensitive: false,
            captured_at_ms: now,
        };
        let CaptureOutcome::New(mut prepared) = prepare(raw, &mut ctx) else {
            panic!("synthetic raster not accepted");
        };
        prepared.preview_text = "fixture-only-private-name".into();
        let id = store.insert(prepared).await.unwrap().summary.id;
        assert_eq!(
            store.read_preview_image(id, masked).await.unwrap(),
            Some(pixel_bytes.clone())
        );
        assert!(!store.can_preview_image(id, reveal).await.unwrap());

        let payload = store.get(id).await.unwrap();
        let blob_hash = payload.formats_meta[0].blob_hash;
        assert_eq!(blob_hash.is_some(), ix == 1);
        store.set_sensitive(id, true).await.unwrap();

        assert!(
            store
                .read_preview_image(id, masked)
                .await
                .unwrap()
                .is_none()
        );
        for mode in [visible, reveal] {
            assert_eq!(
                store.read_preview_image(id, mode).await.unwrap(),
                Some(pixel_bytes.clone())
            );
        }
        let detail = store.get_for_preview_with_policy(id, true).await.unwrap();
        assert!(detail.summary.sensitive && detail.summary.preview_text.is_empty());
        assert!(detail.summary.source_app.is_none() && detail.formats.is_empty());
        let page = store
            .page_for_preview(PageQuery::default(), true)
            .await
            .unwrap();
        assert!(
            page.items
                .iter()
                .any(|p| p.id == id && p.sensitive && p.preview_text.is_empty())
        );
        assert!(store.reveal_sensitive(id).await.is_err());
        assert_eq!(store.get(id).await.unwrap().formats[0].bytes, pixel_bytes);
        if let Some(hash) = blob_hash {
            assert!(store.blob_path_for_preview(&hash).is_none());
            assert_eq!(
                store.read_blob(hash).await.unwrap(),
                Some(pixel_bytes.clone())
            );
        }

        store.set_sensitive(id, false).await.unwrap();
        for access in [masked, visible] {
            assert_eq!(
                store.read_preview_image(id, access).await.unwrap(),
                Some(pixel_bytes.clone())
            );
        }
        assert!(!store.can_preview_image(id, reveal).await.unwrap());
        for show in [false, true] {
            let page = store
                .page_for_preview(PageQuery::default(), show)
                .await
                .unwrap();
            assert!(page.items.iter().any(|p| p.id == id && !p.sensitive));
        }

        store
            .tombstone_delete(id, Hlc::new(now + 10, 0).unwrap(), device)
            .await
            .unwrap();
        assert!(!store.can_preview_image(id, visible).await.unwrap());
        assert!(
            store
                .read_preview_image(id, reveal)
                .await
                .unwrap()
                .is_none()
        );
    }
}

#[tokio::test]
async fn equal_sort_times_page_once_per_id() {
    let dir = tempdir().unwrap();
    let store = Store::open(dir.path()).unwrap();
    let mut ctx = CaptureContext::new(DeviceId::from_bytes([1; 32]));
    let mut expected = Vec::new();
    for i in 0..11 {
        let mut clip = make_clip(&mut ctx, &format!("tie {i}"), None, 100 + i);
        clip.created_hlc = Hlc::new(100, 7).unwrap();
        expected.push(store.insert(clip).await.unwrap().summary.id);
    }
    expected.sort_by(|a, b| b.cmp(a));
    let mut cursor = None;
    let mut actual = Vec::new();
    loop {
        let page = store
            .page(PageQuery {
                cursor,
                limit: 3,
                ..Default::default()
            })
            .await
            .unwrap();
        actual.extend(page.items.iter().map(|item| item.id));
        assert!(actual.len() <= expected.len());
        cursor = page.next_cursor;
        if cursor.is_none() {
            break;
        }
        assert_eq!(page.items.len(), 3);
    }
    assert_eq!(actual, expected);
}

#[tokio::test]
async fn unlimited_retention_never_needs_a_writer() {
    let dir = tempdir().unwrap();
    drop(Store::open(dir.path()).unwrap());
    let store = Store::open_read_only(dir.path()).unwrap();
    let policy = RetentionPolicy {
        max_items: None,
        max_age_ms: None,
    };
    assert_eq!(store.evict(&policy, 100).await.unwrap(), 0);
}

#[tokio::test]
async fn sql_evictions_match_core_with_pins_ties_and_age_boundary() {
    use orava_core::{RetentionCandidate, select_evictions};
    for (max_items, max_age_ms) in [
        (Some(2), None),
        (None, Some(50)),
        (Some(2), Some(50)),
        (Some(0), Some(200)),
        (None, Some(0)),
    ] {
        let dir = tempdir().unwrap();
        let store = Store::open(dir.path()).unwrap();
        let dev = DeviceId::from_bytes([2; 32]);
        let mut ctx = CaptureContext::new(dev);
        let mut candidates = Vec::new();
        for (i, (ms, logical)) in [
            (1, 7),
            (49, orava_core::MAX_LOGICAL),
            (50, 0),
            (50, 7),
            (50, 7),
            (101, 7),
            (120, 7),
        ]
        .into_iter()
        .enumerate()
        {
            let mut clip = make_clip(&mut ctx, &format!("age {i}"), None, 100 + i as u64);
            clip.created_hlc = Hlc::new(ms, logical).unwrap();
            let item = store.insert(clip).await.unwrap().summary;
            let pinned = i == 0 || i == 6;
            store
                .set_pinned(item.id, pinned, Hlc::new(200, 0).unwrap(), dev)
                .await
                .unwrap();
            candidates.push(RetentionCandidate {
                id: item.id,
                sort_hlc: item.sort_hlc,
                pinned,
            });
        }
        let policy = RetentionPolicy {
            max_items,
            max_age_ms,
        };
        let expected = select_evictions(&candidates, &policy, 100);
        assert_eq!(store.evict(&policy, 100).await.unwrap(), expected.len());
        let page = store
            .page(PageQuery {
                limit: 20,
                ..Default::default()
            })
            .await
            .unwrap();
        for item in candidates {
            assert_eq!(
                page.items.iter().any(|c| c.id == item.id),
                !expected.contains(&item.id)
            );
        }
    }
}

#[tokio::test]
async fn tombstones_are_neither_counted_nor_evicted() {
    let dir = tempdir().unwrap();
    let store = Store::open(dir.path()).unwrap();
    let mut ctx = CaptureContext::new(DeviceId::from_bytes([1; 32]));
    let live = store
        .insert(make_clip(&mut ctx, "live", None, 100))
        .await
        .unwrap();
    let deleted = store
        .insert(make_clip(&mut ctx, "deleted", None, 200))
        .await
        .unwrap();
    let db = rusqlite::Connection::open(dir.path().join("orava.db")).unwrap();
    db.execute("INSERT INTO clip_meta (clip_id,field,value,hlc,device) VALUES (?1,'deleted',X'01',1,zeroblob(32))",
        [deleted.summary.id.as_bytes().as_slice()]).unwrap();
    let mut policy = RetentionPolicy {
        max_items: Some(1),
        max_age_ms: None,
    };
    assert_eq!(store.evict(&policy, 300).await.unwrap(), 0);
    assert_eq!(
        store.page(PageQuery::default()).await.unwrap().items[0].id,
        live.summary.id
    );
    policy.max_age_ms = Some(0);
    assert_eq!(store.evict(&policy, 300).await.unwrap(), 1);
    let remaining: Vec<u8> = db
        .query_row("SELECT id FROM clips", [], |row| row.get(0))
        .unwrap();
    assert_eq!(remaining, deleted.summary.id.as_bytes());
}

#[tokio::test]
async fn filtered_cursor_paging_respects_local_kind_pins_and_tombstones_on_ties() {
    let dir = tempdir().unwrap();
    let store = Store::open(dir.path()).unwrap();
    let dev = DeviceId::from_bytes([3; 32]);
    let mut ctx = CaptureContext::new(dev);
    let tied = Hlc::new(500, 9).unwrap();

    let mut expected_code_pinned = Vec::new();
    let mut deleted_id = None;
    for i in 0..9 {
        let mut clip = make_clip(&mut ctx, &format!("item {i}"), None, 500 + i);
        clip.created_hlc = tied;
        let id = store.insert(clip).await.unwrap().summary.id;
        if i % 2 == 0 {
            store
                .set_pinned(id, true, Hlc::new(600, i as u16).unwrap(), dev)
                .await
                .unwrap();
        }
        if i == 8 {
            deleted_id = Some(id);
        } else if i % 2 == 0 && i != 2 {
            expected_code_pinned.push(id);
        }
    }
    let db = rusqlite::Connection::open(dir.path().join("orava.db")).unwrap();
    for id in &expected_code_pinned {
        db.execute(
            "UPDATE clips SET local_kind = 'code' WHERE id = ?1",
            [id.as_bytes().as_slice()],
        )
        .unwrap();
    }
    let del = deleted_id.unwrap();
    db.execute(
        "UPDATE clips SET local_kind = 'code' WHERE id = ?1",
        [del.as_bytes().as_slice()],
    )
    .unwrap();
    db.execute(
        "INSERT INTO clip_meta (clip_id,field,value,hlc,device) VALUES (?1,'deleted',X'01',700,zeroblob(32))",
        [del.as_bytes().as_slice()],
    )
    .unwrap();

    expected_code_pinned.sort_by(|a, b| b.cmp(a));
    let mut cursor = None;
    let mut actual = Vec::new();
    loop {
        let page = store
            .page(PageQuery {
                cursor,
                limit: 2,
                kind: Some(orava_core::Kind::Code),
                pinned_only: true,
            })
            .await
            .unwrap();
        actual.extend(page.items.iter().map(|c| c.id));
        cursor = page.next_cursor;
        if cursor.is_none() {
            break;
        }
    }
    assert_eq!(actual, expected_code_pinned);
}

#[tokio::test]
async fn flush_without_writer_returns_closed() {
    let dir = tempdir().unwrap();
    drop(Store::open(dir.path()).unwrap());
    let reader = Store::open_read_only(dir.path()).unwrap();
    assert!(matches!(
        reader.flush().await,
        Err(orava_store::StoreError::WriterClosed)
    ));
}
