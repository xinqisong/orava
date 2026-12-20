#![allow(clippy::unwrap_used)]

use std::collections::BTreeMap;

use orava_core::{ClipId, ContentHash, DeviceId, Hlc, Kind};
use orava_store::{
    AppliedRemoteOp, DeviceRecord, MissingBlobCursor, PageQuery, RemoteFormat, RemoteOpMutation,
    Store, StoreError, SyncMode,
};
use rusqlite::{Connection, params};
use tempfile::tempdir;

#[tokio::test]
async fn paired_settings_roll_back_if_second_write_fails() {
    let dir = tempdir().unwrap();
    let store = Store::open(dir.path()).unwrap();
    store
        .set_settings_pair("fp", "old", "seq", "99")
        .await
        .unwrap();
    let conn = Connection::open(dir.path().join("orava.db")).unwrap();
    conn.execute_batch(
        "CREATE TRIGGER fail_second BEFORE UPDATE ON settings
                        WHEN NEW.key = 'seq' BEGIN SELECT RAISE(ABORT, 'injected'); END;",
    )
    .unwrap();
    assert!(
        store
            .set_settings_pair("fp", "new", "seq", "1")
            .await
            .is_err()
    );
    assert_eq!(
        store.get_settings_pair("fp", "seq").await.unwrap(),
        (Some("old".into()), Some("99".into()))
    );
}

#[tokio::test]
async fn store_sync_oplog_version_vector_and_idempotent_remote_apply() {
    let dir = tempdir().unwrap();
    let store = Store::open(dir.path()).unwrap();
    let dev_a = DeviceId::from_bytes([1; 32]);
    let dev_b = DeviceId::from_bytes([2; 32]);

    // 1. 本地追加 oplog，seq 单调递增
    let s1 = store
        .append_local_op(dev_a, Hlc::new(1_000, 0).unwrap(), b"op1".to_vec())
        .await
        .unwrap();
    let s2 = store
        .append_local_op(dev_a, Hlc::new(2_000, 0).unwrap(), b"op2".to_vec())
        .await
        .unwrap();
    assert_eq!((s1, s2), (1, 2));

    let vv = store.version_vector().await.unwrap();
    assert_eq!(vv.get(&dev_a), Some(&2));

    // 差量查询：对端已知 seq=1，只应返回 seq=2
    let mut peer_vv = BTreeMap::new();
    peer_vv.insert(dev_a, 1);
    let diff = store.ops_since(&peer_vv, 256, 1024 * 1024).await.unwrap();
    assert_eq!(diff.len(), 1);
    assert_eq!(diff[0].seq, 2);

    // 2. 应用远端 ClipAdded（带未拉取 Blob 引用）
    let clip_id = ClipId::new_v7(3_000);
    let blob_data = vec![0x42u8; 1024];
    let blob_hash = ContentHash::compute(&blob_data);
    let mutation = RemoteOpMutation::ClipAdded {
        id: clip_id,
        content_hash: blob_hash,
        origin_device: dev_b,
        created_hlc: Hlc::new(3_000, 0).unwrap(),
        kind: Kind::Image,
        preview_text: String::new(),
        source_app: Some("Preview".to_owned()),
        total_size: blob_data.len() as u64,
        formats: vec![RemoteFormat::BlobRef {
            mime: "image/png".to_owned(),
            hash: blob_hash,
            size: blob_data.len() as u64,
        }],
    };
    let applied = store
        .apply_remote_op(
            dev_b,
            1,
            Hlc::new(3_000, 0).unwrap(),
            b"raw1".to_vec(),
            mutation.clone(),
        )
        .await
        .unwrap();
    match applied {
        AppliedRemoteOp::ClipInserted { missing_blobs, .. } => {
            assert_eq!(missing_blobs, vec![blob_hash]);
        }
        other => panic!("expected ClipInserted, got {other:?}"),
    }

    // 重复应用同一 (dev_b, 1)：幂等跳过
    let dup = store
        .apply_remote_op(
            dev_b,
            1,
            Hlc::new(3_000, 0).unwrap(),
            b"raw1".to_vec(),
            mutation,
        )
        .await
        .unwrap();
    assert!(matches!(dup, AppliedRemoteOp::AlreadyApplied));

    // 缺失 blob 列表应包含该哈希，补齐后变为已存在
    let missing = store.missing_blobs(10).await.unwrap();
    assert_eq!(missing.len(), 1);
    assert_eq!(missing[0].0, blob_hash);

    // 写入错误内容被拒绝
    assert!(store.put_blob(blob_hash, vec![0x00; 16]).await.is_err());
    // 写入正确内容成功并标记 present=1
    store.put_blob(blob_hash, blob_data.clone()).await.unwrap();
    assert!(store.missing_blobs(10).await.unwrap().is_empty());
    assert_eq!(store.read_blob(blob_hash).await.unwrap(), Some(blob_data));

    // 3. LWW MetaSet 冲突裁决与墓碑删除
    let meta_high = store
        .apply_remote_op(
            dev_b,
            2,
            Hlc::new(4_000, 0).unwrap(),
            b"m_high".to_vec(),
            RemoteOpMutation::MetaSet {
                clip_id,
                field: "pinned".to_owned(),
                value: vec![1],
                hlc: Hlc::new(4_000, 0).unwrap(),
                device: dev_b,
            },
        )
        .await
        .unwrap();
    assert!(matches!(
        meta_high,
        AppliedRemoteOp::MetaApplied { won: true, .. }
    ));

    // 更旧的 HLC 不能覆盖更新的元数据
    let meta_old = store
        .apply_remote_op(
            dev_b,
            3,
            Hlc::new(3_500, 0).unwrap(),
            b"m_old".to_vec(),
            RemoteOpMutation::MetaSet {
                clip_id,
                field: "pinned".to_owned(),
                value: vec![0],
                hlc: Hlc::new(3_500, 0).unwrap(),
                device: dev_a,
            },
        )
        .await
        .unwrap();
    assert!(matches!(
        meta_old,
        AppliedRemoteOp::MetaApplied { won: false, .. }
    ));
    assert!(store.get(clip_id).await.unwrap().summary.pinned);

    // 墓碑删除使记录不可见
    store
        .tombstone_delete(clip_id, Hlc::new(5_000, 0).unwrap(), dev_a)
        .await
        .unwrap();
    let page = store
        .page(PageQuery {
            limit: 10,
            ..PageQuery::default()
        })
        .await
        .unwrap();
    assert!(page.items.is_empty());

    // 4. 设备信任表管理
    store
        .upsert_device(DeviceRecord {
            device_id: dev_b,
            name: "MacBook Pro".to_owned(),
            platform: "macos".to_owned(),
            trusted: true,
            sync_mode: SyncMode::Both,
            added_by: Some(dev_a),
            added_hlc: Some(Hlc::new(1_000, 0).unwrap()),
            last_seen_ms: Some(5_000),
            last_direct_addrs: Vec::new(),
            last_relay_url: None,
            manual_direct_addrs: Vec::new(),
        })
        .await
        .unwrap();
    assert_eq!(store.list_devices().await.unwrap().len(), 1);
    store
        .set_device_sync_mode(dev_b, SyncMode::Recv)
        .await
        .unwrap();
    assert_eq!(
        store.get_device(dev_b).await.unwrap().unwrap().sync_mode,
        SyncMode::Recv
    );
    store.remove_device(dev_b).await.unwrap();
    assert!(!store.get_device(dev_b).await.unwrap().unwrap().trusted);
}

#[tokio::test]
async fn migration_v5_to_v6_backfills_default_endpoint_columns() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("orava.db");
    let legacy_dev = DeviceId::from_bytes([9; 32]);

    // 模拟停留在 v5 schema 的旧库，并提前插入一条设备记录
    {
        let conn = Connection::open(&db_path).unwrap();
        let migrations = [
            include_str!("../migrations/0001_init.sql"),
            include_str!("../migrations/0002_local_kind.sql"),
            include_str!("../migrations/0003_sensitive.sql"),
            include_str!("../migrations/0004_backup_local.sql"),
            include_str!("../migrations/0005_detach_clip_meta.sql"),
        ];
        for (idx, sql) in migrations.iter().enumerate() {
            conn.execute_batch(sql).unwrap();
            conn.pragma_update(None, "user_version", (idx + 1) as i32)
                .unwrap();
        }
        conn.execute(
            "INSERT INTO devices (device_id, name, platform, trusted, sync_mode, last_seen)
             VALUES (?1, 'Legacy PC', 'windows', 1, 'both', 12345)",
            params![legacy_dev.as_bytes().as_slice()],
        )
        .unwrap();
    }

    // Store::open 应自动执行 v6 迁移，原有设备行默认带上空地址列表和 None 中继
    let store = Store::open(dir.path()).unwrap();
    let rec = store.get_device(legacy_dev).await.unwrap().unwrap();
    assert_eq!(rec.name, "Legacy PC");
    assert!(rec.last_direct_addrs.is_empty());
    assert_eq!(rec.last_relay_url, None);
    assert!(rec.manual_direct_addrs.is_empty());

    let list = store.list_devices().await.unwrap();
    assert_eq!(list.len(), 1);
    assert_eq!(list[0], rec);

    // 确认 user_version 已推进至 6
    let conn = Connection::open(&db_path).unwrap();
    let version: i32 = conn
        .query_row("PRAGMA user_version", [], |row| row.get(0))
        .unwrap();
    assert_eq!(version, 6);
}

#[tokio::test]
async fn device_known_and_manual_addrs_normalize_limit_and_preserve_relay() {
    let dir = tempdir().unwrap();
    let store = Store::open(dir.path()).unwrap();
    let dev_a = DeviceId::from_bytes([11; 32]);
    let dev_missing = DeviceId::from_bytes([99; 32]);

    // 未登记设备更新地址应返回 NotFound
    assert!(matches!(
        store
            .update_device_known_addrs(dev_missing, vec!["10.0.0.1:4000".to_owned()], None)
            .await,
        Err(StoreError::NotFound)
    ));
    assert!(matches!(
        store
            .set_device_manual_addrs(dev_missing, vec!["10.0.0.1:4000".to_owned()])
            .await,
        Err(StoreError::NotFound)
    ));

    store
        .upsert_device(DeviceRecord {
            device_id: dev_a,
            name: "Workstation".to_owned(),
            platform: "linux".to_owned(),
            trusted: true,
            sync_mode: SyncMode::Both,
            added_by: None,
            added_hlc: None,
            last_seen_ms: Some(1_000),
            last_direct_addrs: Vec::new(),
            last_relay_url: None,
            manual_direct_addrs: Vec::new(),
        })
        .await
        .unwrap();

    // 1. update_device_known_addrs：去空白、去重、最多保留 8 条，并写入 relay_url
    let raw_direct = vec![
        "   ".to_owned(),
        " 192.168.1.10:5000 ".to_owned(),
        "192.168.1.10:5000".to_owned(),
        "192.168.1.11:5000".to_owned(),
        "192.168.1.12:5000".to_owned(),
        "192.168.1.13:5000".to_owned(),
        "192.168.1.14:5000".to_owned(),
        "192.168.1.15:5000".to_owned(),
        "192.168.1.16:5000".to_owned(),
        "192.168.1.17:5000".to_owned(),
        "192.168.1.18:5000".to_owned(),
    ];
    store
        .update_device_known_addrs(
            dev_a,
            raw_direct,
            Some(" https://relay.example.com ".to_owned()),
        )
        .await
        .unwrap();

    let rec = store.get_device(dev_a).await.unwrap().unwrap();
    assert_eq!(rec.last_direct_addrs.len(), 8);
    assert_eq!(
        rec.last_direct_addrs,
        vec![
            "192.168.1.10:5000",
            "192.168.1.11:5000",
            "192.168.1.12:5000",
            "192.168.1.13:5000",
            "192.168.1.14:5000",
            "192.168.1.15:5000",
            "192.168.1.16:5000",
            "192.168.1.17:5000",
        ]
    );
    assert_eq!(
        rec.last_relay_url.as_deref(),
        Some("https://relay.example.com")
    );

    // 2. relay_url 传 None 时必须保留原有 last_relay_url
    store
        .update_device_known_addrs(dev_a, vec!["10.0.0.2:5000".to_owned()], None)
        .await
        .unwrap();
    let rec = store.get_device(dev_a).await.unwrap().unwrap();
    assert_eq!(rec.last_direct_addrs, vec!["10.0.0.2:5000"]);
    assert_eq!(
        rec.last_relay_url.as_deref(),
        Some("https://relay.example.com")
    );

    // 3. relay_url 传 Some("") 时清除 last_relay_url
    store
        .update_device_known_addrs(dev_a, vec!["10.0.0.2:5000".to_owned()], Some(String::new()))
        .await
        .unwrap();
    let rec = store.get_device(dev_a).await.unwrap().unwrap();
    assert_eq!(rec.last_relay_url, None);

    // 4. set_device_manual_addrs：去空白、去重、最多 8 条
    let raw_manual = (1..=10)
        .map(|i| format!(" 10.1.0.{i}:6000 "))
        .chain(std::iter::once("10.1.0.1:6000".to_owned()))
        .chain(std::iter::once("".to_owned()))
        .collect();
    store
        .set_device_manual_addrs(dev_a, raw_manual)
        .await
        .unwrap();
    let rec = store.get_device(dev_a).await.unwrap().unwrap();
    assert_eq!(rec.manual_direct_addrs.len(), 8);
    assert_eq!(rec.manual_direct_addrs[0], "10.1.0.1:6000");
    assert_eq!(rec.manual_direct_addrs[7], "10.1.0.8:6000");
}

#[tokio::test]
async fn upsert_and_remote_device_added_do_not_overwrite_persisted_endpoints() {
    let dir = tempdir().unwrap();
    let store = Store::open(dir.path()).unwrap();
    let dev_a = DeviceId::from_bytes([21; 32]);
    let dev_b = DeviceId::from_bytes([22; 32]);

    store
        .upsert_device(DeviceRecord {
            device_id: dev_b,
            name: "Laptop".to_owned(),
            platform: "macos".to_owned(),
            trusted: true,
            sync_mode: SyncMode::Both,
            added_by: Some(dev_a),
            added_hlc: Some(Hlc::new(1_000, 0).unwrap()),
            last_seen_ms: Some(1_000),
            last_direct_addrs: Vec::new(),
            last_relay_url: None,
            manual_direct_addrs: Vec::new(),
        })
        .await
        .unwrap();

    store
        .update_device_known_addrs(
            dev_b,
            vec!["192.168.2.5:7000".to_owned()],
            Some("https://relay.orava.test".to_owned()),
        )
        .await
        .unwrap();
    store
        .set_device_manual_addrs(dev_b, vec!["100.64.0.2:7000".to_owned()])
        .await
        .unwrap();

    // 1. 再次 upsert_device（带空地址或不同地址）均不得清空/覆盖已有本地地址
    store
        .upsert_device(DeviceRecord {
            device_id: dev_b,
            name: "Laptop Renamed".to_owned(),
            platform: "macos".to_owned(),
            trusted: true,
            sync_mode: SyncMode::Send,
            added_by: Some(dev_a),
            added_hlc: Some(Hlc::new(2_000, 0).unwrap()),
            last_seen_ms: Some(2_000),
            last_direct_addrs: Vec::new(),
            last_relay_url: None,
            manual_direct_addrs: Vec::new(),
        })
        .await
        .unwrap();

    let after_upsert = store.get_device(dev_b).await.unwrap().unwrap();
    assert_eq!(after_upsert.name, "Laptop Renamed");
    assert_eq!(after_upsert.sync_mode, SyncMode::Send);
    assert_eq!(after_upsert.last_direct_addrs, vec!["192.168.2.5:7000"]);
    assert_eq!(
        after_upsert.last_relay_url.as_deref(),
        Some("https://relay.orava.test")
    );
    assert_eq!(after_upsert.manual_direct_addrs, vec!["100.64.0.2:7000"]);

    // 2. 应用远端 DeviceAdded Op 也不得清空/覆盖本机已保存地址
    let applied = store
        .apply_remote_op(
            dev_a,
            1,
            Hlc::new(3_000, 0).unwrap(),
            b"device_added_raw".to_vec(),
            RemoteOpMutation::DeviceAdded {
                device: DeviceRecord {
                    device_id: dev_b,
                    name: "Laptop Remote".to_owned(),
                    platform: "macos".to_owned(),
                    trusted: true,
                    sync_mode: SyncMode::Both,
                    added_by: Some(dev_a),
                    added_hlc: Some(Hlc::new(3_000, 0).unwrap()),
                    last_seen_ms: Some(3_000),
                    last_direct_addrs: vec!["203.0.113.1:9000".to_owned()],
                    last_relay_url: Some("https://other.relay.test".to_owned()),
                    manual_direct_addrs: vec!["203.0.113.2:9000".to_owned()],
                },
            },
        )
        .await
        .unwrap();
    assert!(matches!(applied, AppliedRemoteOp::DeviceAdded(id) if id == dev_b));

    let after_remote = store.get_device(dev_b).await.unwrap().unwrap();
    assert_eq!(after_remote.name, "Laptop Remote");
    assert_eq!(after_remote.sync_mode, SyncMode::Send);
    assert_eq!(after_remote.last_direct_addrs, vec!["192.168.2.5:7000"]);
    assert_eq!(
        after_remote.last_relay_url.as_deref(),
        Some("https://relay.orava.test")
    );
    assert_eq!(after_remote.manual_direct_addrs, vec!["100.64.0.2:7000"]);
}

fn device_with_endpoints() -> DeviceRecord {
    DeviceRecord {
        device_id: DeviceId::from_bytes([42; 32]),
        name: "Laptop".to_owned(),
        platform: "linux".to_owned(),
        trusted: true,
        sync_mode: SyncMode::Both,
        added_by: Some(DeviceId::from_bytes([41; 32])),
        added_hlc: Some(Hlc::new(1_000, 0).unwrap()),
        last_seen_ms: None,
        last_direct_addrs: vec!["192.0.2.1:7000".to_owned()],
        last_relay_url: Some("https://relay.example.com".to_owned()),
        manual_direct_addrs: vec!["192.0.2.2:7000".to_owned()],
    }
}

async fn clear_endpoints(store: &Store, id: DeviceId) {
    store
        .update_device_known_addrs(id, vec![], Some(String::new()))
        .await
        .unwrap();
    store.set_device_manual_addrs(id, vec![]).await.unwrap();
}

async fn assert_no_endpoints(store: &Store, id: DeviceId, name: &str) {
    let saved = store.get_device(id).await.unwrap().unwrap();
    assert_eq!(saved.name, name);
    assert!(saved.last_direct_addrs.is_empty());
    assert_eq!(saved.last_relay_url, None);
    assert!(saved.manual_direct_addrs.is_empty());
}

#[tokio::test]
async fn stale_upsert_cannot_restore_cleared_endpoints() {
    let dir = tempdir().unwrap();
    let store = Store::open(dir.path()).unwrap();
    let mut device = device_with_endpoints();
    let id = device.device_id;
    store.upsert_device(device.clone()).await.unwrap();
    assert_eq!(store.get_device(id).await.unwrap().unwrap(), device);
    clear_endpoints(&store, id).await;

    device.name = "Renamed".to_owned();
    store.upsert_device(device).await.unwrap();
    assert_no_endpoints(&store, id, "Renamed").await;
}

async fn check_remote_device_added(local_mode: Option<SyncMode>) {
    let dir = tempdir().unwrap();
    let store = Store::open(dir.path()).unwrap();
    let mut device = device_with_endpoints();
    let id = device.device_id;
    if let Some(mode) = local_mode {
        store.upsert_device(device.clone()).await.unwrap();
        store.set_device_sync_mode(id, mode).await.unwrap();
        clear_endpoints(&store, id).await;
    }
    device.name = "Remote".to_owned();
    let applied = store
        .apply_remote_op(
            device.added_by.unwrap(),
            1,
            device.added_hlc.unwrap(),
            b"device_added".to_vec(),
            RemoteOpMutation::DeviceAdded { device },
        )
        .await
        .unwrap();
    assert!(matches!(applied, AppliedRemoteOp::DeviceAdded(peer) if peer == id));
    assert_no_endpoints(&store, id, "Remote").await;
    assert_eq!(
        store.get_device(id).await.unwrap().unwrap().sync_mode,
        local_mode.unwrap_or(SyncMode::Both)
    );
}

#[tokio::test]
async fn remote_device_added_cannot_restore_cleared_endpoints() {
    check_remote_device_added(Some(SyncMode::Both)).await;
}

#[tokio::test]
async fn remote_device_added_preserves_local_sync_mode() {
    check_remote_device_added(Some(SyncMode::Off)).await;
    check_remote_device_added(Some(SyncMode::Recv)).await;
}

#[tokio::test]
async fn remote_device_added_cannot_seed_endpoints() {
    check_remote_device_added(None).await;
}

#[tokio::test]
async fn corrupted_endpoint_json_falls_back_to_empty_vec() {
    let dir = tempdir().unwrap();
    let store = Store::open(dir.path()).unwrap();
    let dev = DeviceId::from_bytes([33; 32]);

    store
        .upsert_device(DeviceRecord {
            device_id: dev,
            name: "BrokenJson".to_owned(),
            platform: "windows".to_owned(),
            trusted: true,
            sync_mode: SyncMode::Both,
            added_by: None,
            added_hlc: None,
            last_seen_ms: None,
            last_direct_addrs: Vec::new(),
            last_relay_url: None,
            manual_direct_addrs: Vec::new(),
        })
        .await
        .unwrap();

    let conn = Connection::open(dir.path().join("orava.db")).unwrap();
    conn.execute(
        "UPDATE devices SET last_direct_addrs = '{not-json', manual_direct_addrs = '123' WHERE device_id = ?1",
        params![dev.as_bytes().as_slice()],
    )
    .unwrap();

    let rec = store.get_device(dev).await.unwrap().unwrap();
    assert!(rec.last_direct_addrs.is_empty());
    assert!(rec.manual_direct_addrs.is_empty());
}

#[tokio::test]
async fn clip_ids_by_blob_hash_and_missing_blobs_for_clip_track_presence_and_deletion() {
    let dir = tempdir().unwrap();
    let store = Store::open(dir.path()).unwrap();
    let origin = DeviceId::from_bytes([7; 32]);
    let clip_id = ClipId::new_v7(10_000);
    let hlc = Hlc::new(10_000, 0).unwrap();
    let payload = vec![0x42u8; 80 * 1024];
    let blob_hash = ContentHash::compute(&payload);

    let applied = store
        .apply_remote_op(
            origin,
            1,
            hlc,
            b"clip_added".to_vec(),
            RemoteOpMutation::ClipAdded {
                id: clip_id,
                content_hash: blob_hash,
                origin_device: origin,
                created_hlc: hlc,
                kind: Kind::Image,
                preview_text: String::new(),
                source_app: None,
                total_size: payload.len() as u64,
                formats: vec![RemoteFormat::BlobRef {
                    mime: "image/png".to_owned(),
                    hash: blob_hash,
                    size: payload.len() as u64,
                }],
            },
        )
        .await
        .unwrap();
    assert!(matches!(
        applied,
        AppliedRemoteOp::ClipInserted {
            ref missing_blobs,
            ..
        } if missing_blobs == &[blob_hash]
    ));

    // 落盘前：clip_ids_by_blob_hash 精确命中，missing_blobs_for_clip 返回缺失哈希
    assert_eq!(
        store.clip_ids_by_blob_hash(blob_hash).await.unwrap(),
        vec![clip_id]
    );
    assert_eq!(
        store.missing_blobs_for_clip(clip_id).await.unwrap(),
        vec![blob_hash]
    );

    // 落盘后：missing_blobs_for_clip 清空，clip_ids_by_blob_hash 仍命中
    store.put_blob(blob_hash, payload).await.unwrap();
    assert!(
        store
            .missing_blobs_for_clip(clip_id)
            .await
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        store.clip_ids_by_blob_hash(blob_hash).await.unwrap(),
        vec![clip_id]
    );

    // 墓碑删除后：clip_ids_by_blob_hash 不再返回已删除记录
    store
        .tombstone_delete(clip_id, Hlc::new(10_001, 0).unwrap(), origin)
        .await
        .unwrap();
    assert!(
        store
            .clip_ids_by_blob_hash(blob_hash)
            .await
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn membership_tombstone_wins_equal_or_older_add_and_yields_to_repair() {
    let dir = tempdir().unwrap();
    let store = Store::open(dir.path()).unwrap();
    let device = device_with_endpoints();
    let id = device.device_id;
    let signer = device.added_by.unwrap();
    let removed = Hlc::new(2000, 0).unwrap();
    store
        .apply_remote_op(
            signer,
            1,
            removed,
            vec![1],
            RemoteOpMutation::DeviceRemoved { device_id: id },
        )
        .await
        .unwrap();
    for (seq, time) in [(2, 1000), (3, 2000), (4, 3000)] {
        store
            .apply_remote_op(
                signer,
                seq,
                Hlc::new(time, 0).unwrap(),
                vec![2],
                RemoteOpMutation::DeviceAdded {
                    device: device.clone(),
                },
            )
            .await
            .unwrap();
        let current = store.get_device(id).await.unwrap().unwrap();
        assert_eq!(current.trusted, time > 2000);
        assert_eq!(
            current.sync_mode,
            if time > 2000 {
                SyncMode::Both
            } else {
                SyncMode::Off
            }
        );
        assert_eq!(
            current.added_hlc,
            Some(Hlc::new(time.max(2000), 0).unwrap())
        );
    }
    assert!(!store.remove_device_at(id, removed).await.unwrap());
    assert!(store.get_device(id).await.unwrap().unwrap().trusted);
}

#[tokio::test]
async fn ops_since_trusted_filters_revoked_allows_oversized_single_op_and_uses_pk_index() {
    let dir = tempdir().unwrap();
    let store = Store::open(dir.path()).unwrap();
    let local_id = DeviceId::from_bytes([1; 32]);
    let trusted_peer = DeviceId::from_bytes([2; 32]);
    let revoked_peer = DeviceId::from_bytes([3; 32]);

    store
        .upsert_device(DeviceRecord {
            device_id: trusted_peer,
            name: "Trusted".to_owned(),
            platform: "linux".to_owned(),
            trusted: true,
            sync_mode: SyncMode::Both,
            added_by: Some(local_id),
            added_hlc: Some(Hlc::new(1_000, 0).unwrap()),
            last_seen_ms: Some(1_000),
            last_direct_addrs: Vec::new(),
            last_relay_url: None,
            manual_direct_addrs: Vec::new(),
        })
        .await
        .unwrap();
    store
        .upsert_device(DeviceRecord {
            device_id: revoked_peer,
            name: "Revoked".to_owned(),
            platform: "linux".to_owned(),
            trusted: false,
            sync_mode: SyncMode::Off,
            added_by: Some(local_id),
            added_hlc: Some(Hlc::new(1_000, 0).unwrap()),
            last_seen_ms: Some(1_000),
            last_direct_addrs: Vec::new(),
            last_relay_url: None,
            manual_direct_addrs: Vec::new(),
        })
        .await
        .unwrap();

    // 写入撤销设备的历史 Op，应被过滤
    store
        .append_local_op(revoked_peer, Hlc::new(2_000, 0).unwrap(), vec![0xAA; 64])
        .await
        .unwrap();
    // 写入受信任设备的单条超大 Op（160 KiB > 128 KiB 批字节上限）
    let oversized_payload = vec![0xBB; 160 * 1024];
    store
        .append_local_op(
            trusted_peer,
            Hlc::new(3_000, 0).unwrap(),
            oversized_payload.clone(),
        )
        .await
        .unwrap();
    // 写入本机的正常 Op
    store
        .append_local_op(local_id, Hlc::new(4_000, 0).unwrap(), b"local-op".to_vec())
        .await
        .unwrap();

    // max_count = 0 返回空
    assert!(
        store
            .ops_since_trusted(&BTreeMap::new(), local_id, 0, 128 * 1024)
            .await
            .unwrap()
            .is_empty()
    );

    // 即使首条之后的超大 Op 大于 128 KiB，分批拉取也不能卡死
    let mut vv = BTreeMap::new();
    let mut collected = Vec::new();
    loop {
        let batch = store
            .ops_since_trusted(&vv, local_id, 64, 128 * 1024)
            .await
            .unwrap();
        if batch.is_empty() {
            break;
        }
        for op in batch {
            vv.insert(op.origin, op.seq);
            collected.push(op);
        }
    }
    assert!(collected.iter().all(|op| op.origin != revoked_peer));
    assert_eq!(collected.len(), 2);
    assert!(
        collected
            .iter()
            .any(|op| op.origin == trusted_peer && op.payload == oversized_payload)
    );
    assert!(
        collected
            .iter()
            .any(|op| op.origin == local_id && op.payload == b"local-op")
    );

    // 验证 oplog 按 (origin_device, seq) 查询走主键索引而非全表扫描
    let conn = Connection::open(dir.path().join("orava.db")).unwrap();
    let plan: Vec<String> = conn
        .prepare(
            "EXPLAIN QUERY PLAN
             SELECT seq, hlc, op
             FROM oplog
             WHERE origin_device = ?1 AND seq > ?2
             ORDER BY seq ASC",
        )
        .unwrap()
        .query_map(params![trusted_peer.as_bytes().as_slice(), 0_i64], |row| {
            row.get::<_, String>(3)
        })
        .unwrap()
        .map(Result::unwrap)
        .collect();
    let plan_joined = plan.join(" | ");
    assert!(
        plan_joined.contains("SEARCH oplog USING")
            && (plan_joined.contains("PRIMARY KEY")
                || plan_joined.contains("sqlite_autoindex_oplog")),
        "expected oplog query to use (origin_device, seq) primary key index, got: {plan_joined}"
    );
}

#[tokio::test]
async fn apply_remote_op_capped_preserves_raw_hlc_on_clip_meta_and_oplog() {
    let dir = tempdir().unwrap();
    let store = Store::open(dir.path()).unwrap();
    let origin = DeviceId::from_bytes([9; 32]);
    let clip_id = ClipId::new_v7(10_000);
    let created_hlc = Hlc::new(500_000, 0).unwrap();
    let touched_hlc = Hlc::new(600_000, 0).unwrap();
    let cap = Hlc::new(100_000, orava_core::MAX_LOGICAL).unwrap();
    let hash = ContentHash::compute(b"clock-skew-meta-test");

    let inserted = store
        .apply_remote_op_capped(
            origin,
            1,
            created_hlc,
            b"op-insert".to_vec(),
            RemoteOpMutation::ClipAdded {
                id: clip_id,
                content_hash: hash,
                origin_device: origin,
                created_hlc,
                kind: Kind::Text,
                preview_text: "clock-skew-meta-test".to_owned(),
                source_app: None,
                total_size: 20,
                formats: vec![RemoteFormat::Inline {
                    mime: "text/plain".to_owned(),
                    bytes: b"clock-skew-meta-test".to_vec(),
                }],
            },
            cap,
        )
        .await
        .unwrap();
    match inserted {
        AppliedRemoteOp::ClipInserted { summary, .. } => {
            assert_eq!(summary.created_hlc, created_hlc);
            assert_eq!(summary.sort_hlc, cap);
        }
        other => panic!("expected ClipInserted, got {other:?}"),
    }

    let touch_cap = Hlc::new(120_000, orava_core::MAX_LOGICAL).unwrap();
    let meta_applied = store
        .apply_remote_op_capped(
            origin,
            2,
            touched_hlc,
            b"op-touch".to_vec(),
            RemoteOpMutation::MetaSet {
                clip_id,
                field: "touched".to_owned(),
                value: touched_hlc.to_i64().to_be_bytes().to_vec(),
                hlc: touched_hlc,
                device: origin,
            },
            touch_cap,
        )
        .await
        .unwrap();
    assert!(matches!(
        meta_applied,
        AppliedRemoteOp::MetaApplied { won: true, .. }
    ));

    let page = store
        .page(PageQuery {
            limit: 10,
            ..PageQuery::default()
        })
        .await
        .unwrap();
    assert_eq!(page.items.len(), 1);
    assert_eq!(page.items[0].created_hlc, created_hlc);
    assert_eq!(page.items[0].sort_hlc, touch_cap);

    // 验证底层 clip_meta.hlc 与 oplog.hlc 未被封顶改写
    let conn = Connection::open(dir.path().join("orava.db")).unwrap();
    let meta_hlc_raw: i64 = conn
        .query_row(
            "SELECT hlc FROM clip_meta WHERE clip_id = ?1 AND field = 'touched'",
            params![clip_id.as_bytes().as_slice()],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(Hlc::from_i64(meta_hlc_raw).unwrap(), touched_hlc);

    let oplog_hlcs: Vec<Hlc> = conn
        .prepare("SELECT hlc FROM oplog WHERE origin_device = ?1 ORDER BY seq ASC")
        .unwrap()
        .query_map(params![origin.as_bytes().as_slice()], |row| {
            row.get::<_, i64>(0)
        })
        .unwrap()
        .map(|r| Hlc::from_i64(r.unwrap()).unwrap())
        .collect();
    assert_eq!(oplog_hlcs, vec![created_hlc, touched_hlc]);
}

#[tokio::test]
async fn missing_blobs_after_paginates_newest_first_with_ties_without_loops_or_skips() {
    let dir = tempdir().unwrap();
    let store = Store::open(dir.path()).unwrap();
    let origin = DeviceId::from_bytes([7; 32]);

    // 插入 40 条缺失 Blob，刻意制造多个相同 sort_hlc 的 tie（每 4 条共用同一时间戳）
    let mut expected = Vec::new();
    let mut blobs_by_hash = BTreeMap::new();
    for i in 0..40_u64 {
        let ts = 10_000 + (i / 4) * 1_000;
        let hlc = Hlc::new(ts, 0).unwrap();
        let data = format!("multi-page-blob-{i:02}").into_bytes();
        let hash = ContentHash::compute(&data);
        let clip_id = ClipId::new_v7(ts + i);
        store
            .apply_remote_op(
                origin,
                i + 1,
                hlc,
                format!("op-{i}").into_bytes(),
                RemoteOpMutation::ClipAdded {
                    id: clip_id,
                    content_hash: hash,
                    origin_device: origin,
                    created_hlc: hlc,
                    kind: Kind::Image,
                    preview_text: String::new(),
                    source_app: None,
                    total_size: 4096,
                    formats: vec![RemoteFormat::BlobRef {
                        mime: "image/png".to_owned(),
                        hash,
                        size: 4096,
                    }],
                },
            )
            .await
            .unwrap();
        blobs_by_hash.insert(hash, data);
        expected.push((hlc, hash));
    }
    expected.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));

    // 边翻页边将前几项写入磁盘（模拟真实拉取中已完成项消失），验证游标不漏不循环
    let mut cursor: Option<MissingBlobCursor> = None;
    let mut visited = Vec::new();
    let mut pages = 0usize;
    loop {
        let page = store.missing_blobs_after(cursor, 12).await.unwrap();
        if page.is_empty() {
            break;
        }
        pages += 1;
        assert!(pages <= 5, "pagination must not loop");
        for entry in &page {
            if let Some(prev) = cursor {
                assert!(
                    prev.precedes(entry.sort_hlc, entry.hash),
                    "cursor must advance strictly along (sort_hlc DESC, hash ASC)"
                );
            }
            cursor = Some(MissingBlobCursor {
                sort_hlc: entry.sort_hlc,
                hash: entry.hash,
            });
            visited.push((entry.sort_hlc, entry.hash));
            // 偶数条模拟立即落盘成功（present=1）
            if visited.len() % 2 == 0 {
                store
                    .put_blob(entry.hash, blobs_by_hash[&entry.hash].clone())
                    .await
                    .unwrap();
            }
        }
    }
    assert_eq!(visited, expected);
}

#[tokio::test]
async fn ops_since_origin_and_count_filter_single_origin_and_respect_limits() {
    let dir = tempdir().unwrap();
    let store = Store::open(dir.path()).unwrap();
    let local_id = DeviceId::from_bytes([1; 32]);
    let peer_id = DeviceId::from_bytes([2; 32]);

    for seq in 1..=5_u64 {
        let hlc = Hlc::new(10_000 + seq, 0).unwrap();
        let payload = vec![u8::try_from(seq).unwrap(); 100];
        let assigned = store.append_local_op(local_id, hlc, payload).await.unwrap();
        assert_eq!(assigned, seq);
    }
    // 另一台设备也有 oplog，单源查询必须严格隔离
    for seq in 1..=3_u64 {
        let hlc = Hlc::new(20_000 + seq, 0).unwrap();
        store
            .append_local_op(peer_id, hlc, vec![9u8; 50])
            .await
            .unwrap();
    }

    assert_eq!(store.count_ops_since_origin(local_id, 0).await.unwrap(), 5);
    assert_eq!(store.count_ops_since_origin(local_id, 2).await.unwrap(), 3);
    assert_eq!(store.count_ops_since_origin(local_id, 5).await.unwrap(), 0);
    assert_eq!(store.count_ops_since_origin(peer_id, 1).await.unwrap(), 2);

    // 按字节上限分批（每条 100B，max_bytes=250 应返回前 2 条）
    let batch1 = store.ops_since_origin(local_id, 0, 64, 250).await.unwrap();
    assert_eq!(batch1.len(), 2);
    assert_eq!(batch1[0].seq, 1);
    assert_eq!(batch1[1].seq, 2);
    assert!(batch1.iter().all(|op| op.origin == local_id));

    // 单条超字节上限时仍至少返回 1 条，避免大载荷死锁
    let single = store.ops_since_origin(local_id, 2, 64, 10).await.unwrap();
    assert_eq!(single.len(), 1);
    assert_eq!(single[0].seq, 3);

    // 按条数上限返回剩余全部
    let batch2 = store.ops_since_origin(local_id, 3, 2, 1024).await.unwrap();
    assert_eq!(batch2.len(), 2);
    assert_eq!(batch2[0].seq, 4);
    assert_eq!(batch2[1].seq, 5);

    assert!(
        store
            .ops_since_origin(local_id, 5, 64, 1024)
            .await
            .unwrap()
            .is_empty()
    );
}

fn prepared(device: DeviceId, time: u64) -> orava_core::PreparedClip {
    use orava_core::{CaptureContext, CaptureOutcome, Format, RawClip, prepare};
    let CaptureOutcome::New(clip) = prepare(
        RawClip {
            formats: vec![Format::text("atomic fixture")],
            source_app: None,
            is_sensitive: false,
            captured_at_ms: time,
        },
        &mut CaptureContext::new(device),
    ) else {
        panic!("fixture")
    };
    clip
}

#[tokio::test]
async fn oplog_failure_rolls_back_business_rows_and_sequence() {
    use orava_store::LocalMeta;
    let dir = tempdir().unwrap();
    let store = Store::open(dir.path()).unwrap();
    let conn = Connection::open(dir.path().join("orava.db")).unwrap();
    let dev = DeviceId::from_bytes([1; 32]);
    let inject = || {
        conn.execute_batch("CREATE TRIGGER fail_log AFTER INSERT ON oplog BEGIN SELECT RAISE(ABORT,'injected'); END;").unwrap()
    };
    let recover = || conn.execute_batch("DROP TRIGGER fail_log").unwrap();
    let insert = |ms| {
        store.insert_local(
            prepared(dev, ms),
            Some(Box::new(|seq, _, _| Ok((vec![1], seq)))),
        )
    };
    inject();
    assert!(matches!(insert(100).await, Err(StoreError::Sqlite(_))));
    assert_eq!(store.count().await.unwrap(), 0);
    assert!(store.version_vector().await.unwrap().is_empty());
    recover();
    let (added, seq) = insert(100).await.unwrap();
    assert_eq!(seq, Some(1));
    let id = added.summary.id;
    let change = |m| {
        store.change_local_meta(
            id,
            m,
            Hlc::new(300, 0).unwrap(),
            dev,
            Some(Box::new(|seq| Ok((vec![2], seq)))),
        )
    };
    inject();
    assert!(insert(200).await.is_err());
    assert!(change(LocalMeta::Pinned(true)).await.is_err());
    assert!(change(LocalMeta::Deleted).await.is_err());
    let saved = store.get(id).await.unwrap().summary;
    assert_eq!(saved.sort_hlc, added.summary.sort_hlc);
    assert!(!saved.pinned);
    assert_eq!(
        conn.query_row("SELECT COUNT(*) FROM clip_meta", [], |r| r.get::<_, i64>(0))
            .unwrap(),
        0
    );
    assert_eq!(store.version_vector().await.unwrap()[&dev], 1);
    recover();
    assert_eq!(insert(200).await.unwrap().1, Some(2));
    assert_eq!(
        change(LocalMeta::Pinned(true)).await.unwrap(),
        (true, Some(3))
    );
    assert_eq!(
        change(LocalMeta::Pinned(false)).await.unwrap(),
        (false, None)
    );
    assert!(store.get(id).await.unwrap().summary.pinned);
    assert_eq!(change(LocalMeta::Deleted).await.unwrap(), (true, Some(4)));
    assert_eq!(store.count().await.unwrap(), 0);
    assert_eq!(store.count_ops_since_origin(dev, 0).await.unwrap(), 4);
    let plan: String = conn
        .query_row(
            "EXPLAIN QUERY PLAN SELECT MAX(seq) FROM oplog WHERE origin_device=?1",
            params![dev.as_bytes().as_slice()],
            |row| row.get(3),
        )
        .unwrap();
    assert!(
        plan.contains("SEARCH") && plan.contains("origin_device"),
        "{plan}"
    );
}

#[tokio::test]
async fn skewed_pin_and_same_millisecond_unpin_converge_in_clip_meta() {
    use orava_core::HlcClock;
    let (ad, bd) = (tempdir().unwrap(), tempdir().unwrap());
    let (a, b) = (
        Store::open(ad.path()).unwrap(),
        Store::open(bd.path()).unwrap(),
    );
    let (aid, bid) = (DeviceId::from_bytes([1; 32]), DeviceId::from_bytes([2; 32]));
    let clip = prepared(aid, 999);
    let id = clip.id;
    a.insert(clip.clone()).await.unwrap();
    b.insert(clip).await.unwrap();
    let mut clock = HlcClock::default();
    let fast = HlcClock::default().tick(6000).unwrap();
    b.set_pinned(id, true, fast, bid).await.unwrap();
    let meta = |device, hlc, pinned| RemoteOpMutation::MetaSet {
        clip_id: id,
        field: "pinned".into(),
        value: vec![u8::from(pinned)],
        hlc,
        device,
    };
    a.apply_remote_op(bid, 1, fast, vec![], meta(bid, fast, true))
        .await
        .unwrap();
    clock.observe(fast, 1000).unwrap();
    a.set_pinned(id, false, fast, aid).await.unwrap();
    assert!(a.get(id).await.unwrap().summary.pinned);
    for (seq, pin) in [(1, false), (2, true), (3, false)] {
        let hlc = clock.tick(1000).unwrap();
        assert!(hlc > fast);
        a.set_pinned(id, pin, hlc, aid).await.unwrap();
        b.apply_remote_op(aid, seq, hlc, vec![], meta(aid, hlc, pin))
            .await
            .unwrap();
        assert_eq!(a.get(id).await.unwrap().summary.pinned, pin);
        assert_eq!(b.get(id).await.unwrap().summary.pinned, pin);
        for d in [&ad, &bd] {
            let db = Connection::open(d.path().join("orava.db")).unwrap();
            let row: (Vec<u8>, i64, Vec<u8>) = db
                .query_row(
                    "SELECT value,hlc,device FROM clip_meta WHERE clip_id=?1 AND field='pinned'",
                    params![id.as_bytes().as_slice()],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .unwrap();
            assert_eq!(
                row,
                (vec![u8::from(pin)], hlc.to_i64(), aid.as_bytes().to_vec())
            );
        }
    }
    a.tombstone_delete(id, Hlc::MAX, bid).await.unwrap();
    assert_eq!(a.latest_hlc_within_drift(1000).await.unwrap(), clock.last());
}

#[tokio::test]
async fn latest_hlc_within_drift_covers_created_hlc_meta_and_oplog_and_filters_outliers() {
    let dir = tempdir().unwrap();
    let store = Store::open(dir.path()).unwrap();
    let local_dev = DeviceId::from_bytes([1; 32]);
    let remote_dev = DeviceId::from_bytes([2; 32]);
    let now_ms = 10_000u64;
    let local_cap = Hlc::new(now_ms, orava_core::MAX_LOGICAL).unwrap();

    // 1. 远端 +5s 快钟 ClipAdded：sort_hlc 被封顶在 now_ms，但 created_hlc 和 oplog.hlc 为 now_ms + 5000。
    let clip_id = ClipId::new_v7(now_ms + 5_000);
    let skew_hlc = Hlc::new(now_ms + 5_000, 3).unwrap();
    store
        .apply_remote_op_capped(
            remote_dev,
            1,
            skew_hlc,
            vec![1],
            RemoteOpMutation::ClipAdded {
                id: clip_id,
                content_hash: ContentHash::compute(b"skewed clip"),
                origin_device: remote_dev,
                created_hlc: skew_hlc,
                kind: Kind::Text,
                preview_text: "skewed clip".into(),
                source_app: None,
                total_size: 11,
                formats: vec![RemoteFormat::Inline {
                    mime: "text/plain".into(),
                    bytes: b"skewed clip".to_vec(),
                }],
            },
            local_cap,
        )
        .await
        .unwrap();
    assert_eq!(
        store.get(clip_id).await.unwrap().summary.sort_hlc,
        local_cap
    );
    assert_eq!(
        store.latest_hlc_within_drift(now_ms).await.unwrap(),
        skew_hlc
    );

    // 2. 仅写入 oplog 的事件（例如成员事件或已被硬删记录对应的日志）在 60s 窗口内也必须被恢复。
    let oplog_hlc = Hlc::new(now_ms + 12_000, 7).unwrap();
    store
        .append_local_op(local_dev, oplog_hlc, vec![2])
        .await
        .unwrap();
    assert_eq!(
        store.latest_hlc_within_drift(now_ms).await.unwrap(),
        oplog_hlc
    );

    // 3. 超前 > 60s 的异常时间（覆盖 clips.created_hlc / clip_meta.hlc / oplog.hlc）全部被启动过滤。
    let outlier = Hlc::new(now_ms + orava_core::DEFAULT_MAX_DRIFT_MS + 5_000, 1).unwrap();
    let outlier_clip = ClipId::new_v7(now_ms + 100_000);
    store
        .apply_remote_op_capped(
            remote_dev,
            2,
            outlier,
            vec![3],
            RemoteOpMutation::ClipAdded {
                id: outlier_clip,
                content_hash: ContentHash::compute(b"future clip"),
                origin_device: remote_dev,
                created_hlc: outlier,
                kind: Kind::Text,
                preview_text: "future clip".into(),
                source_app: None,
                total_size: 11,
                formats: vec![RemoteFormat::Inline {
                    mime: "text/plain".into(),
                    bytes: b"future clip".to_vec(),
                }],
            },
            local_cap,
        )
        .await
        .unwrap();
    store
        .apply_remote_op_capped(
            remote_dev,
            3,
            outlier,
            vec![4],
            RemoteOpMutation::MetaSet {
                clip_id,
                field: "pinned".into(),
                value: vec![1],
                hlc: outlier,
                device: remote_dev,
            },
            local_cap,
        )
        .await
        .unwrap();
    assert_eq!(
        store.latest_hlc_within_drift(now_ms).await.unwrap(),
        oplog_hlc
    );
}

#[tokio::test]
async fn encoder_error_and_blob_oplog_failure_roll_back_rows_and_sequence() {
    use orava_core::{CaptureContext, CaptureOutcome, Format, RawClip, prepare};
    use orava_store::LocalMeta;

    let dir = tempdir().unwrap();
    let store = Store::open(dir.path()).unwrap();
    let conn = Connection::open(dir.path().join("orava.db")).unwrap();
    let dev = DeviceId::from_bytes([7; 32]);

    // 1. 编码回调失败时，clips、clip_formats、blobs 与序号全部回滚。
    let big_bytes = vec![0xABu8; orava_store::INLINE_THRESHOLD_BYTES + 1024];
    let CaptureOutcome::New(big_clip) = prepare(
        RawClip {
            formats: vec![Format::new("image/png", big_bytes.clone())],
            source_app: None,
            is_sensitive: false,
            captured_at_ms: 1_000,
        },
        &mut CaptureContext::new(dev),
    ) else {
        panic!("expected prepared image clip");
    };
    let err = store
        .insert_local::<u64>(
            big_clip.clone(),
            Some(Box::new(|_, _, _| Err(StoreError::EncodeOp))),
        )
        .await
        .unwrap_err();
    assert!(matches!(err, StoreError::EncodeOp));
    assert_eq!(store.count().await.unwrap(), 0);
    assert!(store.version_vector().await.unwrap().is_empty());
    assert_eq!(
        conn.query_row("SELECT COUNT(*) FROM blobs", [], |r| r.get::<_, i64>(0))
            .unwrap(),
        0
    );

    // 2. SQL 注入 oplog 写入失败时，Blob 引用表与 clips 一同回滚，恢复后重试序号仍从 1 开始。
    conn.execute_batch(
        "CREATE TRIGGER fail_blob_log AFTER INSERT ON oplog BEGIN SELECT RAISE(ABORT,'injected'); END;",
    )
    .unwrap();
    assert!(
        store
            .insert_local(
                big_clip.clone(),
                Some(Box::new(|seq, _, _| Ok((vec![1], seq)))),
            )
            .await
            .is_err()
    );
    assert_eq!(store.count().await.unwrap(), 0);
    assert_eq!(
        conn.query_row("SELECT COUNT(*) FROM blobs", [], |r| r.get::<_, i64>(0))
            .unwrap(),
        0
    );
    assert_eq!(
        conn.query_row("SELECT COUNT(*) FROM clip_formats", [], |r| {
            r.get::<_, i64>(0)
        })
        .unwrap(),
        0
    );

    conn.execute_batch("DROP TRIGGER fail_blob_log").unwrap();
    let (inserted, seq) = store
        .insert_local(big_clip, Some(Box::new(|seq, _, _| Ok((vec![1], seq)))))
        .await
        .unwrap();
    assert_eq!(seq, Some(1));
    assert_eq!(
        conn.query_row("SELECT refcount FROM blobs", [], |r| r.get::<_, i64>(0))
            .unwrap(),
        1
    );

    // 3. 元数据编码回调失败时，clip_meta 与序号一并回滚，重试获得连续序号 2。
    let meta_err = store
        .change_local_meta::<u64>(
            inserted.summary.id,
            LocalMeta::Pinned(true),
            Hlc::new(2_000, 0).unwrap(),
            dev,
            Some(Box::new(|_| Err(StoreError::EncodeOp))),
        )
        .await
        .unwrap_err();
    assert!(matches!(meta_err, StoreError::EncodeOp));
    assert!(!store.get(inserted.summary.id).await.unwrap().summary.pinned);
    assert_eq!(
        store
            .change_local_meta(
                inserted.summary.id,
                LocalMeta::Pinned(true),
                Hlc::new(2_000, 0).unwrap(),
                dev,
                Some(Box::new(|seq| Ok((vec![2], seq)))),
            )
            .await
            .unwrap(),
        (true, Some(2))
    );
}
