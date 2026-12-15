#![allow(clippy::unwrap_used)]

use std::sync::mpsc;
use std::time::Duration;

use orava_core::{CaptureContext, CaptureOutcome, ClipId, DeviceId, Format, Hlc, RawClip, prepare};
use rusqlite::{Connection, params};
use tempfile::TempDir;

use super::{ImagePreviewAccess, preview_image, read_blob_image};
use crate::{PageQuery, Store};

const DEVICE: DeviceId = DeviceId::from_bytes([73; 32]);
const MASKED: ImagePreviewAccess = ImagePreviewAccess::Card {
    show_sensitive: false,
};
const REVEAL: ImagePreviewAccess = ImagePreviewAccess::Reveal;

async fn fixture() -> (TempDir, Store, ClipId, Vec<u8>) {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).unwrap();
    let mut ctx = CaptureContext::new(DEVICE);
    // A valid uncompressed 24-bit 4K BMP; row stride (3840 * 3) is DWORD-aligned.
    let size = 54 + 3840 * 2160 * 3;
    let mut bmp = vec![0x62; size];
    bmp[..54].fill(0);
    bmp[0..2].copy_from_slice(b"BM");
    bmp[2..6].copy_from_slice(&(size as u32).to_le_bytes());
    bmp[10..14].copy_from_slice(&54u32.to_le_bytes());
    bmp[14..18].copy_from_slice(&40u32.to_le_bytes());
    bmp[18..22].copy_from_slice(&3840u32.to_le_bytes());
    bmp[22..26].copy_from_slice(&2160u32.to_le_bytes());
    bmp[26..28].copy_from_slice(&1u16.to_le_bytes());
    bmp[28..30].copy_from_slice(&24u16.to_le_bytes());
    let raw = RawClip {
        formats: vec![Format::new("image/bmp", bmp.clone())],
        source_app: None,
        is_sensitive: false,
        captured_at_ms: 8_000,
    };
    let CaptureOutcome::New(prepared) = prepare(raw, &mut ctx) else {
        panic!("fixture was not accepted");
    };
    let id = store.insert(prepared).await.unwrap().summary.id;
    (dir, store, id, bmp)
}

/// Pause in the disk reader, after the initial selection but before reauthorization.
#[tokio::test]
async fn paused_image_reads_leave_database_slots_available() {
    let (_dir, store, id, expected) = fixture().await;
    let mut active = Vec::new();
    let (ready, mut poll) = tokio::sync::mpsc::unbounded_channel();
    for _ in 0..crate::DEFAULT_READ_POOL_SIZE {
        let store = store.clone();
        let ready = ready.clone();
        let (release, hold) = mpsc::channel();
        let job = tokio::task::spawn_blocking(move || {
            preview_image(&store.inner.read_pool, id, MASKED, |hash| {
                ready.send(()).unwrap();
                hold.recv_timeout(Duration::from_secs(5)).unwrap();
                read_blob_image(&store.inner.blobs_dir, hash)
            })
        });
        active.push((job, release));
    }
    for _ in 0..active.len() {
        tokio::time::timeout(Duration::from_secs(5), poll.recv())
            .await
            .unwrap()
            .unwrap();
    }
    let page = tokio::time::timeout(
        Duration::from_secs(1),
        store.page_for_preview(PageQuery::default(), false),
    )
    .await;

    // Release the workers even if the pool unexpectedly became unavailable.
    for (_, release) in &active {
        release.send(()).unwrap();
    }
    for (job, _) in active {
        assert_eq!(
            job.await.unwrap().unwrap().as_deref(),
            Some(expected.as_slice())
        );
    }
    assert_eq!(page.unwrap().unwrap().items[0].id, id);
}

#[tokio::test]
async fn in_flight_blob_is_rechecked_after_mark_unmark_delete_and_replacement() {
    for change in 0..4 {
        let (_dir, store, id, _) = fixture().await;
        let access = if change == 1 {
            store.set_sensitive(id, true).await.unwrap();
            REVEAL
        } else {
            MASKED
        };
        let (ready, pending) = tokio::sync::oneshot::channel();
        let (release, hold) = mpsc::channel();
        let reader = store.clone();
        let job = tokio::task::spawn_blocking(move || {
            preview_image(&reader.inner.read_pool, id, access, |hash| {
                // Read bytes before blocking so deletion can also reclaim the backing file.
                let bytes = read_blob_image(&reader.inner.blobs_dir, hash)?;
                ready.send(()).unwrap();
                hold.recv_timeout(Duration::from_secs(5)).unwrap();
                Ok(bytes)
            })
        });
        tokio::time::timeout(Duration::from_secs(5), pending)
            .await
            .unwrap()
            .unwrap();
        match change {
            0 => store.set_sensitive(id, true).await.unwrap(),
            1 => store.set_sensitive(id, false).await.unwrap(),
            2 => store
                .tombstone_delete(id, Hlc::new(9_000, 0).unwrap(), DEVICE)
                .await
                .unwrap(),
            3 => {
                // Model a concurrent replacement of the selected format through the SQL writer.
                let writer = Connection::open(&store.inner.db_path).unwrap();
                assert_eq!(
                    writer
                        .execute(
                            "UPDATE clip_formats SET blob_hash = ?1 WHERE clip_id = ?2",
                            params![&[0xee_u8; 32][..], id.as_bytes().as_slice()]
                        )
                        .unwrap(),
                    1
                );
            }
            _ => unreachable!(),
        }
        release.send(()).unwrap();
        assert!(
            job.await.unwrap().unwrap().is_none(),
            "change {change} returned obsolete bytes"
        );
    }
}

#[tokio::test]
async fn protected_transform_never_updates_history_or_survives_privacy_changes() {
    let (_root, store, id, bytes) = fixture().await;
    let page_before = store
        .page_for_preview(PageQuery::default(), false)
        .await
        .unwrap();
    let compact = store
        .read_preview_image_with_blob_transform(id, MASKED, |_| b"derivative".to_vec())
        .await
        .unwrap();
    assert_eq!(compact.as_deref(), Some(b"derivative".as_slice()));
    let full = store.get(id).await.unwrap();
    assert_eq!(full.formats[0].bytes.as_slice(), bytes.as_slice());
    let page_after = store
        .page_for_preview(PageQuery::default(), false)
        .await
        .unwrap();
    assert_eq!(page_before.items[0].id, page_after.items[0].id);
    assert_eq!(page_before.items[0].sort_hlc, page_after.items[0].sort_hlc);

    let (ready, pending) = tokio::sync::oneshot::channel();
    let (release, hold) = mpsc::channel();
    let reader = store.clone();
    let job = tokio::spawn(async move {
        reader
            .read_preview_image_with_blob_transform(id, MASKED, move |_| {
                ready.send(()).unwrap();
                hold.recv_timeout(Duration::from_secs(5)).unwrap();
                b"must not publish".to_vec()
            })
            .await
    });
    tokio::time::timeout(Duration::from_secs(5), pending)
        .await
        .unwrap()
        .unwrap();
    store.set_sensitive(id, true).await.unwrap();
    release.send(()).unwrap();
    assert!(job.await.unwrap().unwrap().is_none());
    assert_eq!(
        store.read_preview_image(id, REVEAL).await.unwrap(),
        Some(bytes)
    );
}
