#![allow(clippy::unwrap_used)]

use orava_core::{CaptureContext, CaptureOutcome, DeviceId, Format, RawClip, prepare};
use orava_store::{BackupEntry, BackupFormat, BackupScope, PageQuery, Store, backup_hash};

async fn add(
    store: &Store,
    device: DeviceId,
    formats: Vec<Format>,
    time: u64,
) -> orava_core::ClipId {
    let CaptureOutcome::New(clip) = prepare(
        RawClip {
            formats,
            source_app: Some("fixture-app".to_owned()),
            is_sensitive: false,
            captured_at_ms: time,
        },
        &mut CaptureContext::new(device),
    ) else {
        panic!("invalid fixture");
    };
    store.insert(clip).await.unwrap().summary.id
}

#[tokio::test]
async fn selected_backup_flattens_markup_and_excludes_marked_and_files() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).unwrap();
    let device = DeviceId::from_bytes([4; 32]);
    let normal = add(
        &store,
        device,
        vec![Format::html("<b>test-only</b>"), Format::text("test-only")],
        1000,
    )
    .await;
    store
        .set_pinned(normal, true, orava_core::Hlc::new(1500, 0).unwrap(), device)
        .await
        .unwrap();
    let masked = add(&store, device, vec![Format::text("fixture-secret")], 2000).await;
    store.set_sensitive(masked, true).await.unwrap();
    store
        .set_pinned(masked, true, orava_core::Hlc::new(2500, 0).unwrap(), device)
        .await
        .unwrap();
    let file = add(
        &store,
        device,
        vec![
            Format::new(
                "text/uri-list",
                b"file:///D:/nonexistent-synthetic-fixture.txt".to_vec(),
            ),
            Format::text("do not export file aliases"),
        ],
        3000,
    )
    .await;
    let plain = add(&store, device, vec![Format::text("fixture ordinary")], 4000).await;
    assert_ne!(file, plain);

    let all = store.backup_snapshot(BackupScope::All).await.unwrap();
    assert_eq!(all.entries.len(), 2);
    assert_eq!(all.excluded, 2);
    let ignored = store
        .backup_snapshot_excluding_apps(BackupScope::All, vec!["FIXTURE-APP.exe".into()])
        .await
        .unwrap();
    assert!(ignored.entries.is_empty());
    assert_eq!(ignored.excluded, 4);
    let pinned = store.backup_snapshot(BackupScope::Pinned).await.unwrap();
    assert_eq!(pinned.excluded, 1);
    assert_eq!(pinned.entries.len(), 1);
    assert_eq!(pinned.entries[0].data, b"test-only");
    assert!(pinned.entries[0].pinned);
}

#[tokio::test]
async fn restore_rechecks_duplicates_and_rolls_back_whole_archive_on_error() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).unwrap();
    let device = DeviceId::from_bytes([8; 32]);
    let existing = add(&store, device, vec![Format::text("fixture existing")], 1000).await;
    let entry = |data: &[u8], pinned| BackupEntry {
        captured_ms: 1000,
        pinned,
        format: BackupFormat::Text,
        data: data.to_vec(),
    };
    let plan = [
        entry(b"fixture existing", true),
        entry(b"fixture to add", true),
    ];
    let preview = store
        .backup_preview_counts(plan.iter().map(|x| backup_hash(x).unwrap()).collect())
        .await
        .unwrap();
    assert_eq!((preview.proposed, preview.duplicates), (1, 1));
    assert!(
        store
            .backup_restore(
                vec![entry(b"fixture should roll back", true), entry(&[0], false)],
                device
            )
            .await
            .is_err()
    );
    assert_eq!(store.count().await.unwrap(), 1);
    let before = store.version_vector().await.unwrap();
    let outcome = store.backup_restore(Vec::from(plan), device).await.unwrap();
    assert_eq!((outcome.proposed, outcome.duplicates), (1, 1));
    let page = store
        .page(PageQuery {
            limit: 20,
            ..PageQuery::default()
        })
        .await
        .unwrap();
    let original = page.items.iter().find(|x| x.id == existing).unwrap();
    let restored = page.items.iter().find(|x| x.id != existing).unwrap();
    assert!(!original.pinned);
    assert!(restored.pinned);
    assert!(restored.source_app.is_none());
    assert!(store.is_local_restore(restored.id).await.unwrap());
    assert!(!store.is_local_restore(original.id).await.unwrap());
    assert_eq!(store.version_vector().await.unwrap(), before);
    let existing_repeat = store
        .backup_restore(vec![entry(b"fixture to add", false)], device)
        .await
        .unwrap();
    assert_eq!(
        (existing_repeat.proposed, existing_repeat.duplicates),
        (0, 1)
    );
    assert!(store.get(restored.id).await.unwrap().summary.pinned);
}

#[tokio::test]
async fn windows_png_bytes_roundtrip_and_render_from_local_restore() {
    const PNG: &[u8] = &[
        137, 80, 78, 71, 13, 10, 26, 10, 0, 0, 0, 13, 73, 72, 68, 82, 0, 0, 0, 1, 0, 0, 0, 1, 8, 4,
        0, 0, 0, 181, 28, 12, 2, 0, 0, 0, 11, 73, 68, 65, 84, 120, 218, 99, 252, 255, 31, 0, 3, 3,
        2, 0, 239, 163, 221, 245, 0, 0, 0, 0, 73, 69, 78, 68, 174, 66, 96, 130,
    ];
    assert!(orava_store::valid_format(BackupFormat::Png, PNG));
    let a = tempfile::tempdir().unwrap();
    let b = tempfile::tempdir().unwrap();
    let old = Store::open(a.path()).unwrap();
    let restored = Store::open(b.path()).unwrap();
    let local = DeviceId::from_bytes([6; 32]);
    add(
        &old,
        local,
        vec![Format::new("image/png", PNG.to_vec())],
        1000,
    )
    .await;
    let snapshot = old.backup_snapshot(BackupScope::All).await.unwrap();
    assert!(snapshot.entries[0].format == BackupFormat::Png);
    assert_eq!(snapshot.entries[0].data, PNG);
    assert_eq!(
        restored
            .backup_restore(snapshot.entries, local)
            .await
            .unwrap()
            .proposed,
        1
    );
    let id = restored
        .page(PageQuery {
            limit: 10,
            ..PageQuery::default()
        })
        .await
        .unwrap()
        .items[0]
        .id;
    let png = restored
        .read_preview_image(
            id,
            orava_store::ImagePreviewAccess::Card {
                show_sensitive: false,
            },
        )
        .await
        .unwrap()
        .unwrap();
    assert_eq!(png, PNG);
}
