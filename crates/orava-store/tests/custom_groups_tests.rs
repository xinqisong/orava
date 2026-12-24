#![allow(clippy::unwrap_used)]

use orava_core::{
    CaptureContext, CaptureOutcome, ClipId, ContentHash, DeviceId, Format, Hlc, Kind,
    MAX_CLIP_BOARD_CHARS, MAX_CLIP_TITLE_CHARS, RawClip, prepare,
};
use orava_store::{PageQuery, RemoteFormat, RemoteOpMutation, SearchQuery, Store};
use tempfile::tempdir;

fn make_clip(ctx: &mut CaptureContext, text: &str, ts: u64) -> orava_core::PreparedClip {
    let raw = RawClip {
        formats: vec![Format::text(text)],
        source_app: Some("TestApp".to_owned()),
        is_sensitive: false,
        captured_at_ms: ts,
    };
    let CaptureOutcome::New(prepared) = prepare(raw, ctx) else {
        panic!("expected prepared clip");
    };
    prepared
}

#[tokio::test]
async fn title_and_board_roundtrip_normalization_lww_and_clear() {
    let dir = tempdir().unwrap();
    let store = Store::open(dir.path()).unwrap();
    let dev_a = DeviceId::from_bytes([1; 32]);
    let dev_b = DeviceId::from_bytes([2; 32]);
    let mut ctx = CaptureContext::new(dev_a);

    let id = store
        .insert(make_clip(&mut ctx, "普通剪贴板正文内容", 10_000))
        .await
        .unwrap()
        .summary
        .id;

    // 规范化：去空白、控制字符折叠、截断 40 / 20 字符
    let long_title = format!("  {}  ", "备".repeat(50));
    let long_board = format!("  {}  ", "组".repeat(30));
    store
        .set_title(id, Some(&long_title), Hlc::new(10_010, 0).unwrap(), dev_a)
        .await
        .unwrap();
    store
        .set_board(id, Some(&long_board), Hlc::new(10_010, 0).unwrap(), dev_a)
        .await
        .unwrap();

    let detail = store.get(id).await.unwrap();
    assert_eq!(
        detail.summary.title.as_deref().map(|s| s.chars().count()),
        Some(MAX_CLIP_TITLE_CHARS)
    );
    assert_eq!(
        detail.summary.board.as_deref().map(|s| s.chars().count()),
        Some(MAX_CLIP_BOARD_CHARS)
    );

    // 较旧 HLC 不能覆盖较新值
    store
        .set_title(id, Some("旧备注"), Hlc::new(10_005, 0).unwrap(), dev_b)
        .await
        .unwrap();
    assert_eq!(
        store.get(id).await.unwrap().summary.title.as_deref(),
        Some("备".repeat(MAX_CLIP_TITLE_CHARS).as_str())
    );

    // 相同 HLC 时 device_id 更大者胜出
    store
        .set_title(id, Some("设备B胜出"), Hlc::new(10_010, 0).unwrap(), dev_b)
        .await
        .unwrap();
    assert_eq!(
        store.get(id).await.unwrap().summary.title.as_deref(),
        Some("设备B胜出")
    );

    // 清空为 None（写空字节胜出）
    store
        .set_title(id, None, Hlc::new(10_020, 0).unwrap(), dev_a)
        .await
        .unwrap();
    store
        .set_board(id, Some("   "), Hlc::new(10_020, 0).unwrap(), dev_a)
        .await
        .unwrap();

    let page = store
        .page(PageQuery {
            limit: 20,
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(page.items.len(), 1);
    assert_eq!(page.items[0].title, None);
    assert_eq!(page.items[0].board, None);
}

#[tokio::test]
async fn rename_and_clear_board_never_delete_clips_and_search_matches_title_and_board() {
    let dir = tempdir().unwrap();
    let store = Store::open(dir.path()).unwrap();
    let dev = DeviceId::from_bytes([7; 32]);
    let mut ctx = CaptureContext::new(dev);

    let id1 = store
        .insert(make_clip(&mut ctx, "body alpha one", 20_000))
        .await
        .unwrap()
        .summary
        .id;
    let id2 = store
        .insert(make_clip(&mut ctx, "body beta two", 20_100))
        .await
        .unwrap()
        .summary
        .id;
    let id3 = store
        .insert(make_clip(&mut ctx, "body gamma three", 20_200))
        .await
        .unwrap()
        .summary
        .id;

    store
        .set_title(
            id1,
            Some("发票抬头 Note"),
            Hlc::new(20_300, 0).unwrap(),
            dev,
        )
        .await
        .unwrap();
    store
        .set_board(id1, Some("工作常用"), Hlc::new(20_300, 0).unwrap(), dev)
        .await
        .unwrap();
    store
        .set_board(id2, Some("工作常用"), Hlc::new(20_301, 0).unwrap(), dev)
        .await
        .unwrap();
    store
        .set_board(id3, Some("DevOps"), Hlc::new(20_302, 0).unwrap(), dev)
        .await
        .unwrap();

    assert_eq!(
        store.list_boards().await.unwrap(),
        vec!["DevOps", "工作常用"]
    );
    assert_eq!(store.clip_ids_in_board("工作常用").await.unwrap().len(), 2);

    // 搜索同时命中中文备注名、英文大小写备注名与分组名
    let hit_title_cn = store
        .search(SearchQuery {
            query: "发票抬头".to_owned(),
            kind: None,
            pinned_only: false,
            limit: 10,
        })
        .await
        .unwrap();
    assert_eq!(hit_title_cn.len(), 1);
    assert_eq!(hit_title_cn[0].id, id1);

    let hit_title_en = store
        .search(SearchQuery {
            query: "NOTE".to_owned(),
            kind: None,
            pinned_only: false,
            limit: 10,
        })
        .await
        .unwrap();
    assert_eq!(hit_title_en.len(), 1);
    assert_eq!(hit_title_en[0].id, id1);

    let hit_board = store
        .search(SearchQuery {
            query: "devops".to_owned(),
            kind: None,
            pinned_only: false,
            limit: 10,
        })
        .await
        .unwrap();
    assert_eq!(hit_board.len(), 1);
    assert_eq!(hit_board[0].id, id3);

    // 重命名分组
    let renamed = store
        .rename_board("工作常用", "报销模板", Hlc::new(20_400, 0).unwrap(), dev)
        .await
        .unwrap();
    assert_eq!(renamed.len(), 2);
    assert_eq!(
        store.list_boards().await.unwrap(),
        vec!["DevOps", "报销模板"]
    );
    assert!(
        store
            .clip_ids_in_board("工作常用")
            .await
            .unwrap()
            .is_empty()
    );

    let hit_new_board = store
        .search(SearchQuery {
            query: "报销模板".to_owned(),
            kind: None,
            pinned_only: false,
            limit: 10,
        })
        .await
        .unwrap();
    assert_eq!(hit_new_board.len(), 2);

    // 删除分组只清空 board，绝不删除卡片
    let cleared = store
        .clear_board("报销模板", Hlc::new(20_500, 0).unwrap(), dev)
        .await
        .unwrap();
    assert_eq!(cleared.len(), 2);
    assert_eq!(store.count().await.unwrap(), 3);
    assert_eq!(store.get(id1).await.unwrap().summary.board, None);
    assert_eq!(store.get(id2).await.unwrap().summary.board, None);
    assert_eq!(
        store.get(id3).await.unwrap().summary.board.as_deref(),
        Some("DevOps")
    );
    assert!(
        store
            .search(SearchQuery {
                query: "报销模板".to_owned(),
                kind: None,
                pinned_only: false,
                limit: 10,
            })
            .await
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn out_of_order_title_and_board_meta_survive_before_clip_added() {
    let dir = tempdir().unwrap();
    let store = Store::open(dir.path()).unwrap();
    let dev = DeviceId::from_bytes([11; 32]);
    let clip_id = ClipId::new_v7(30_000);
    let hlc_meta = Hlc::new(30_050, 0).unwrap();
    let hlc_clip = Hlc::new(30_000, 0).unwrap();

    store
        .apply_remote_op(
            dev,
            1,
            hlc_meta,
            vec![1],
            RemoteOpMutation::MetaSet {
                clip_id,
                field: "title".to_owned(),
                value: "先到达的备注".as_bytes().to_vec(),
                hlc: hlc_meta,
                device: dev,
            },
        )
        .await
        .unwrap();
    store
        .apply_remote_op(
            dev,
            2,
            hlc_meta,
            vec![2],
            RemoteOpMutation::MetaSet {
                clip_id,
                field: "board".to_owned(),
                value: "先到达的分组".as_bytes().to_vec(),
                hlc: hlc_meta,
                device: dev,
            },
        )
        .await
        .unwrap();

    let applied = store
        .apply_remote_op(
            dev,
            3,
            hlc_clip,
            vec![3],
            RemoteOpMutation::ClipAdded {
                id: clip_id,
                content_hash: ContentHash::compute(b"late body"),
                origin_device: dev,
                created_hlc: hlc_clip,
                kind: Kind::Text,
                preview_text: "late body".to_owned(),
                source_app: None,
                total_size: 9,
                formats: vec![RemoteFormat::Inline {
                    mime: "text/plain".to_owned(),
                    bytes: b"late body".to_vec(),
                }],
            },
        )
        .await
        .unwrap();

    match applied {
        orava_store::AppliedRemoteOp::ClipInserted { summary, .. } => {
            assert_eq!(summary.title.as_deref(), Some("先到达的备注"));
            assert_eq!(summary.board.as_deref(), Some("先到达的分组"));
        }
        other => panic!("unexpected outcome: {other:?}"),
    }
}
