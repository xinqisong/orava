#![allow(clippy::unwrap_used)]
use orava_core::HlcClock;
use orava_net::{BlobReaderFn, IrohTransport, PrivateTextHandler};
use orava_store::Store;
use orava_sync::{DeviceIdentity, SyncConfig, SyncEngine};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

#[tokio::test]
async fn private_alpn_never_loads_clipboard_before_trusted_opt_in_and_acks_only_insertion() {
    let id_a = DeviceIdentity::generate();
    let id_b = DeviceIdentity::generate();
    let id_old = DeviceIdentity::generate();
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).unwrap();
    let engine = SyncEngine::new(
        id_b.clone(),
        "synthetic",
        "test",
        store.clone(),
        Arc::new(Mutex::new(HlcClock::default())),
        SyncConfig::default(),
    );
    let read_blob: BlobReaderFn = Arc::new(|_| Box::pin(async { None }));
    let a = IrohTransport::bind_loopback_for_test(id_a.secret_bytes(), read_blob.clone(), None)
        .await
        .unwrap();
    let old = IrohTransport::bind_loopback_for_test(id_old.secret_bytes(), read_blob.clone(), None)
        .await
        .unwrap();
    let allows = Arc::new(AtomicBool::new(false));
    let inserted = Arc::new(Mutex::new(Vec::new()));
    let ack = Arc::new(AtomicBool::new(false));
    let reads = AtomicUsize::new(0);
    let sender_id = id_a.device_id();
    let handler: PrivateTextHandler = {
        let allows = allows.clone();
        let inserted = inserted.clone();
        let ack = ack.clone();
        Arc::new(move |peer, _offer, payload| {
            let allows = allows.clone();
            let inserted = inserted.clone();
            let ack = ack.clone();
            Box::pin(async move {
                if peer != sender_id || !allows.load(Ordering::SeqCst) {
                    return false;
                }
                match payload {
                    None => true,
                    Some(text) if ack.load(Ordering::SeqCst) => {
                        inserted.lock().unwrap().push(text);
                        true
                    }
                    Some(_) => false,
                }
            })
        })
    };
    let b = IrohTransport::bind_loopback_for_test(
        id_b.secret_bytes(),
        read_blob,
        Some((engine.sync_permit().unwrap(), handler)),
    )
    .await
    .unwrap();
    a.remember_peer_addr(b.endpoint_addr());
    a.remember_peer_addr(old.endpoint_addr());
    old.remember_peer_addr(b.endpoint_addr());
    let load = || async {
        reads.fetch_add(1, Ordering::SeqCst);
        Some("synthetic-only".to_owned())
    };
    assert!(a.send_private_text(id_old.device_id(), load).await.is_err());
    assert_eq!(a.send_private_text(id_b.device_id(), load).await, Ok(false));
    allows.store(true, Ordering::SeqCst);
    assert_eq!(
        old.send_private_text(id_b.device_id(), load).await,
        Ok(false)
    );
    assert_eq!(reads.load(Ordering::SeqCst), 0);
    assert!(
        a.send_private_text(id_b.device_id(), || async { None })
            .await
            .is_err()
    );
    assert!(
        a.send_private_text(id_b.device_id(), || async {
            Some("x".repeat(16 * 1024 + 1))
        })
        .await
        .is_err()
    );
    assert_eq!(a.send_private_text(id_b.device_id(), load).await, Ok(false));
    assert!(inserted.lock().unwrap().is_empty());
    ack.store(true, Ordering::SeqCst);
    assert_eq!(a.send_private_text(id_b.device_id(), load).await, Ok(true));
    assert_eq!(&*inserted.lock().unwrap(), &["synthetic-only"]);
    assert!(
        store
            .page(orava_store::PageQuery::default())
            .await
            .unwrap()
            .items
            .is_empty()
    );
    assert!(store.version_vector().await.unwrap().is_empty());
    a.close().await;
    b.close().await;
    old.close().await;
}
