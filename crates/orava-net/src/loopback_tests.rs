#![allow(clippy::unwrap_used)]

use super::*;
use orava_sync::DeviceIdentity;
use std::sync::atomic::{AtomicUsize, Ordering};

async fn node() -> Arc<IrohTransport> {
    IrohTransport::bind_loopback_for_test(
        DeviceIdentity::generate().secret_bytes(),
        Arc::new(|_, hash| {
            Box::pin(async move {
                (0..5)
                    .map(|i| vec![i; 80_000])
                    .find(|data| ContentHash::compute(data) == hash)
            })
        }),
        None,
    )
    .await
    .unwrap()
}

fn info(node: &IrohTransport) -> DeviceInfo {
    DeviceInfo {
        device_id: node.local_id(),
        name: "Test".into(),
        platform: "test".into(),
    }
}

#[tokio::test]
async fn five_blobs_share_one_connection_until_revoked() {
    let a = node().await;
    let b = node().await;
    let peer = a.local_id();
    b.remember_peer_addr(a.endpoint_addr());
    let mut first: Option<Connection> = None;
    for i in 0..5 {
        let bytes = vec![i; 80_000];
        let hash = ContentHash::compute(&bytes);
        assert_eq!(b.fetch_blob(peer, hash).await.unwrap(), bytes);
        let conn = b.blobs.lock().unwrap()[&peer]
            .as_ref()
            .unwrap()
            .connection
            .clone()
            .unwrap();
        assert_eq!(
            first.get_or_insert_with(|| conn.clone()).stable_id(),
            conn.stable_id()
        );
        assert!(conn.close_reason().is_none());
    }
    b.evict_peer_connections(peer);
    assert!(first.unwrap().close_reason().is_some());
    assert!(b.blobs.lock().unwrap()[&peer].is_none());
    let hash = ContentHash::compute(&vec![1; 80_000]);
    assert!(matches!(
        b.fetch_blob(peer, hash).await,
        Err(TransportError::Closed)
    ));
    b.allow_peer_connections(peer);
    assert!(b.fetch_blob(peer, hash).await.is_ok());
    b.set_peer_known_addrs(peer, &[], None);
    assert!(!b.blobs.lock().unwrap().contains_key(&peer));
    a.close().await;
    b.close().await;
}

#[tokio::test]
async fn dropping_session_notifies_remote_immediately() {
    let a = node().await;
    let b = node().await;
    b.remember_peer_addr(a.endpoint_addr());
    let mut sender = b.connect(a.local_id()).await.unwrap();
    sender.send(SyncMsg::Ping).await.unwrap();
    let mut remote = a.accept().await.unwrap();
    assert!(matches!(remote.recv().await, Ok(Some(SyncMsg::Ping))));
    drop(sender);
    let end = tokio::time::timeout(Duration::from_secs(1), remote.recv())
        .await
        .unwrap();
    assert!(!matches!(end, Ok(Some(_))));
    a.close().await;
    b.close().await;
}

#[tokio::test]
async fn invite_survives_bad_mac_and_failed_save_but_has_only_one_winner() {
    let a = node().await;
    let b = node().await;
    let saves = Arc::new(AtomicUsize::new(0));
    let counter = saves.clone();
    let invite = a.create_pairing_invite(
        info(&a),
        GroupKey::generate(),
        current_unix_ms(),
        Arc::new(move |_| {
            let attempt = counter.fetch_add(1, Ordering::SeqCst);
            Box::pin(async move {
                if attempt == 0 {
                    return Err(SyncError::Paused);
                }
                tokio::time::sleep(Duration::from_millis(40)).await;
                Ok(())
            })
        }),
    );
    let mut wrong = invite.clone();
    wrong.secret[0] ^= 1;
    assert!(matches!(
        b.pair_with_invite(&wrong, info(&b)).await,
        Err(NetError::PairVerification)
    ));
    assert_eq!(saves.load(Ordering::SeqCst), 0);
    assert!(matches!(
        b.pair_with_invite(&invite, info(&b)).await,
        Err(NetError::Pairing(_))
    ));
    let (one, two) = tokio::join!(
        b.pair_with_invite(&invite, info(&b)),
        b.pair_with_invite(&invite, info(&b))
    );
    assert_ne!(one.is_ok(), two.is_ok());
    assert_eq!(saves.load(Ordering::SeqCst), 2);
    assert!(matches!(
        b.pair_with_invite(&invite, info(&b)).await,
        Err(NetError::PairInvalidated)
    ));
    a.close().await;
    b.close().await;
}

#[tokio::test]
async fn pairing_errors_distinguish_expiry_no_route_and_attempt_limit() {
    let a = node().await;
    let b = node().await;
    let invite = a.create_pairing_invite(
        info(&a),
        GroupKey::generate(),
        current_unix_ms(),
        Arc::new(|_| Box::pin(async { Ok(()) })),
    );
    let mut expired = invite.clone();
    expired.expires_at_ms = 0;
    assert!(matches!(
        b.pair_with_invite(&expired, info(&b)).await,
        Err(NetError::PairExpired)
    ));
    let mut unreachable = invite.clone();
    unreachable.direct_addrs.clear();
    assert!(matches!(
        b.pair_with_invite(&unreachable, info(&b)).await,
        Err(NetError::PairRelayDisabled)
    ));
    let mut wrong = invite.clone();
    wrong.secret[0] ^= 1;
    for _ in 0..5 {
        assert!(matches!(
            b.pair_with_invite(&wrong, info(&b)).await,
            Err(NetError::PairVerification)
        ));
    }
    assert!(matches!(
        b.pair_with_invite(&invite, info(&b)).await,
        Err(NetError::PairInvalidated)
    ));
    a.close().await;
    b.close().await;
}
