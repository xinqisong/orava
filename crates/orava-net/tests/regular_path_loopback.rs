#![allow(clippy::unwrap_used)]
use orava_core::HlcClock;
use orava_net::{BlobReaderFn, IrohTransport};
use orava_store::Store;
use orava_sync::{DeviceIdentity, RegularPath, SyncConfig, SyncEngine, Transport};
use std::sync::{Arc, Mutex};
use std::time::Duration;

#[tokio::test]
async fn selected_loopback_path_and_relay_policy_generations() {
    let a_id = DeviceIdentity::generate();
    let b_id = DeviceIdentity::generate();
    let da = tempfile::tempdir().unwrap();
    let db = tempfile::tempdir().unwrap();
    let a = SyncEngine::new(
        a_id.clone(),
        "a",
        "test",
        Store::open(da.path()).unwrap(),
        Arc::new(Mutex::new(HlcClock::default())),
        SyncConfig::default(),
    );
    let b = SyncEngine::new(
        b_id.clone(),
        "b",
        "test",
        Store::open(db.path()).unwrap(),
        Arc::new(Mutex::new(HlcClock::default())),
        SyncConfig::default(),
    );
    a.record_device_added(b.local_device_info(), 1)
        .await
        .unwrap();
    b.record_device_added(a.local_device_info(), 2)
        .await
        .unwrap();
    let blob: BlobReaderFn = Arc::new(|_, _| Box::pin(async { None }));
    let ta = IrohTransport::bind_loopback_for_test(
        a_id.secret_bytes(),
        blob.clone(),
        Some(a.sync_permit().unwrap()),
    )
    .await
    .unwrap();
    let tb = IrohTransport::bind_loopback_for_test(b_id.secret_bytes(), blob, None)
        .await
        .unwrap();
    assert!(ta.endpoint_addr().relay_urls().next().is_none());
    assert!(tb.endpoint_addr().relay_urls().next().is_none());
    // A deliberately relay-only local hint does not become a fallback. No external
    // relay or DNS is reachable/selected in this loopback-only fixture.
    let probe = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let relay: iroh::RelayUrl = format!("http://{}", probe.local_addr().unwrap())
        .parse()
        .unwrap();
    let unreachable = DeviceIdentity::generate();
    let public_key = iroh::SecretKey::from_bytes(&unreachable.secret_bytes()).public();
    ta.remember_peer_addr(iroh::EndpointAddr::new(public_key).with_relay_url(relay));
    let (dial, socket) = tokio::join!(
        tokio::time::timeout(Duration::from_secs(2), ta.connect(unreachable.device_id())),
        tokio::time::timeout(Duration::from_millis(600), probe.accept()),
    );
    assert!(
        !matches!(dial, Ok(Ok(_))),
        "relay-only address must not establish a connection"
    );
    assert!(socket.is_err(), "disabled relay must not be contacted");

    ta.remember_peer_addr(tb.endpoint_addr());
    tb.remember_peer_addr(ta.endpoint_addr());
    let ra: Arc<dyn Transport> = ta.clone();
    let rb: Arc<dyn Transport> = tb.clone();
    let from = a.local_id();
    let to = b.local_id();
    assert_eq!(a.peer_regular_path(to), RegularPath::Unknown);
    let old = a.sync_permit().unwrap();
    let a_task = {
        let a = a.clone();
        tokio::spawn(async move {
            let session = ra.connect(to).await.unwrap();
            a.handle_session(session, ra, true).await
        })
    };
    let b_task = {
        let b = b.clone();
        tokio::spawn(async move {
            let session = rb.accept().await.unwrap();
            b.handle_session(session, rb, false).await
        })
    };
    tokio::time::timeout(Duration::from_secs(8), async {
        while a.peer_regular_path(to) != RegularPath::Direct
            || b.peer_regular_path(from) != RegularPath::Direct
        {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();

    // Reconfiguring policy must invalidate path reports and the old transport admission,
    // but not the global synchronization preference or the stored trust relationship.
    a.set_config_and_relay(a.config(), Some(false));
    assert!(!old.is_current());
    // A retained old transport Arc is denied before network admission, even
    // though the engine has already issued a new generation.
    assert!(matches!(
        ta.connect(to).await,
        Err(orava_sync::TransportError::Closed)
    ));
    assert!(matches!(
        ta.fetch_blob(to, orava_core::ContentHash::compute(b"fixture"))
            .await,
        Err(orava_sync::TransportError::Closed)
    ));
    let invite = tb.create_pairing_invite(
        b.local_device_info(),
        orava_sync::GroupKey::generate(),
        50,
        Arc::new(|_| Box::pin(async { Ok(()) })),
    );
    assert!(
        ta.pair_with_invite(&invite, a.local_device_info())
            .await
            .is_err()
    );
    assert!(a.config().enabled);
    assert_eq!(a.peer_regular_path(to), RegularPath::Unknown);
    let off = a.sync_permit().unwrap();
    assert!(!off.allow_relay());
    a.set_config_and_relay(a.config(), Some(false));
    assert!(off.is_current());
    assert!(a.store().get_device(to).await.unwrap().unwrap().trusted);
    a.set_config_and_relay(
        SyncConfig {
            enabled: false,
            ..a.config()
        },
        Some(true),
    );
    assert!(!off.is_current());
    assert!(a.sync_permit().is_err());
    a_task.abort();
    b_task.abort();
    ta.close().await;
    tb.close().await;
}

#[tokio::test]
async fn retired_private_text_alpn_is_not_negotiated() {
    let identity = DeviceIdentity::generate();
    let blob: BlobReaderFn = Arc::new(|_, _| Box::pin(async { None }));
    let orava = IrohTransport::bind_loopback_for_test(identity.secret_bytes(), blob, None)
        .await
        .unwrap();
    let legacy = iroh::Endpoint::builder(iroh::endpoint::presets::Minimal)
        .relay_mode(iroh::RelayMode::Disabled)
        .clear_ip_transports()
        .bind_addr("127.0.0.1:0")
        .unwrap()
        .bind()
        .await
        .unwrap();
    let attempted = tokio::time::timeout(
        Duration::from_secs(5),
        legacy.connect(orava.endpoint_addr(), b"orava-private-text/1"),
    )
    .await
    .expect("retired handshake should be actively rejected");
    assert!(attempted.is_err());
    legacy.close().await;
    orava.close().await;
}
