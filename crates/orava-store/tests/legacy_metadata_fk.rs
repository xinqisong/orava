#![allow(clippy::unwrap_used)]
use orava_core::{ClipId, ContentHash, DeviceId, Hlc, Kind};
use orava_store::{AppliedRemoteOp, RemoteFormat, RemoteOpMutation, Store};
use rusqlite::Connection;

#[tokio::test]
async fn legacy_metadata_fk_is_repaired_without_losing_metadata_or_oplog() {
    let dir = tempfile::tempdir().unwrap();
    let seeded = Store::open(dir.path()).unwrap();
    let db = std::fs::read_dir(dir.path())
        .unwrap()
        .filter_map(Result::ok)
        .find(|p| {
            matches!(
                p.path().extension().and_then(|e| e.to_str()),
                Some("db" | "sqlite" | "sqlite3")
            )
        })
        .unwrap()
        .path();
    let conn = Connection::open(db).unwrap();
    conn.execute_batch("PRAGMA foreign_keys=ON;
       DROP TABLE clip_meta;
       CREATE TABLE clip_meta (
           clip_id BLOB NOT NULL, field TEXT NOT NULL, value BLOB NOT NULL,
           hlc INTEGER NOT NULL, device BLOB NOT NULL, PRIMARY KEY (clip_id, field),
           FOREIGN KEY (clip_id) REFERENCES clips(id) ON DELETE CASCADE
       );
       CREATE INDEX clip_meta_field ON clip_meta(field, clip_id);
       INSERT INTO clips VALUES(X'11111111111111111111111111111111',zeroblob(32),zeroblob(32),1,'text','fixture',NULL,0,1,NULL,0,0);
       INSERT INTO clip_meta VALUES(X'11111111111111111111111111111111','pinned',X'01',1,zeroblob(32));
       INSERT INTO oplog VALUES(zeroblob(32),1,1,X'00');
       PRAGMA user_version=4;
    ").unwrap();
    let err = conn
        .execute_batch("INSERT INTO clip_meta VALUES(zeroblob(16),'deleted',X'01',2,zeroblob(32));")
        .unwrap_err();
    assert!(matches!(err,rusqlite::Error::SqliteFailure(e, _) if e.extended_code.get() == 787));
    drop(conn);

    let dev = DeviceId::from_bytes([7; 32]);
    let id = ClipId::new_v7(2000);
    let hlc = Hlc::new(2000, 0).unwrap();
    let mutation = RemoteOpMutation::MetaSet {
        clip_id: id,
        field: "deleted".into(),
        value: vec![1],
        hlc,
        device: dev,
    };
    let old_error = seeded
        .apply_remote_op(dev, 1, hlc, vec![1], mutation.clone())
        .await
        .unwrap_err();
    assert!(
        matches!(old_error, orava_store::StoreError::Sqlite(rusqlite::Error::SqliteFailure(e,_)) if e.extended_code.get() == 787)
    );
    assert!(!seeded.version_vector().await.unwrap().contains_key(&dev));
    drop(seeded);
    let store = Store::open(dir.path()).unwrap();
    assert!(matches!(
        store
            .apply_remote_op(dev, 1, hlc, vec![1], mutation.clone())
            .await
            .unwrap(),
        AppliedRemoteOp::MetaApplied { won: true, .. }
    ));
    assert_eq!(store.version_vector().await.unwrap().get(&dev), Some(&1));
    assert_eq!(
        store
            .version_vector()
            .await
            .unwrap()
            .get(&DeviceId::from_bytes([0; 32])),
        Some(&1)
    );
    drop(store);
    let store = Store::open(dir.path()).unwrap();
    assert!(matches!(
        store
            .apply_remote_op(dev, 1, hlc, vec![1], mutation)
            .await
            .unwrap(),
        AppliedRemoteOp::AlreadyApplied
    ));
    let bytes = b"synthetic".to_vec();
    store
        .apply_remote_op(
            dev,
            2,
            hlc,
            vec![2],
            RemoteOpMutation::ClipAdded {
                id,
                content_hash: ContentHash::compute(&bytes),
                origin_device: dev,
                created_hlc: hlc,
                kind: Kind::Text,
                preview_text: "synthetic".into(),
                source_app: None,
                total_size: 9,
                formats: vec![RemoteFormat::Inline {
                    mime: "text/plain".into(),
                    bytes,
                }],
            },
        )
        .await
        .unwrap();
    assert_eq!(store.version_vector().await.unwrap().get(&dev), Some(&2));
    assert!(store.get(id).await.is_err());
    assert!(
        store
            .get(ClipId::from_bytes([0x11; 16]))
            .await
            .unwrap()
            .summary
            .pinned
    );
}
