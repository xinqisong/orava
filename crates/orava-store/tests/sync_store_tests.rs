use std::collections::BTreeMap;

use orava_core::{ClipId, ContentHash, DeviceId, Hlc, Kind};
use orava_store::{
    AppliedRemoteOp, DeviceRecord, PageQuery, RemoteFormat, RemoteOpMutation, Store, SyncMode,
};
use tempfile::tempdir;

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
