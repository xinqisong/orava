#![allow(clippy::unwrap_used)]

use std::net::{Ipv4Addr, UdpSocket};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use orava_core::HlcClock;
use orava_net::{
    BlobReaderFn, IrohTransport, RelaySelection, TransportOptions, validate_relay_url,
};
use orava_store::Store;
use orava_sync::{DeviceIdentity, SyncConfig, SyncEngine, Transport};

fn blob_reader() -> BlobReaderFn {
    Arc::new(|_, _| Box::pin(async { None }))
}

fn make_engine(store: Store) -> SyncEngine {
    SyncEngine::new(
        DeviceIdentity::generate(),
        "transport test",
        "test",
        store,
        Arc::new(Mutex::new(HlcClock::default())),
        SyncConfig::default(),
    )
}

#[test]
fn validates_only_https_relay_urls() {
    for url in ["https://relay.example.com", "https://[::1]:8443/relay"] {
        assert!(validate_relay_url(url).is_ok(), "{url}");
    }
    for url in [
        "http://relay.example.com",
        "https:///relay.example.com",
        "https://",
        "https:// relay.example.com",
        "https://relay.example.com/%XX",
        "https://relay.example.com/#fragment",
        "https://user@relay.example.com",
    ] {
        assert!(validate_relay_url(url).is_err(), "{url}");
    }
}

#[tokio::test]
async fn occupied_preferred_port_falls_back_and_can_be_reused_after_release() {
    let dir = tempfile::tempdir().unwrap();
    let engine = make_engine(Store::open(dir.path()).unwrap());
    engine.set_config_and_relay(engine.config(), Some(false));
    let occupied = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).unwrap();
    let port = occupied.local_addr().unwrap().port();
    let bind = || {
        IrohTransport::bind_probing(
            engine.identity().secret_bytes(),
            RelaySelection::Disabled,
            blob_reader(),
            engine.sync_permit().unwrap(),
            Arc::new(|_| Box::pin(async { false })),
            TransportOptions {
                preferred_port: Some(port),
                ..Default::default()
            },
        )
    };
    let fallback = bind().await.unwrap();
    assert!(
        fallback
            .local_listen_addrs()
            .iter()
            .any(|addr| addr.is_ipv4() && addr.port() != port)
    );
    fallback.close().await;

    drop(occupied);
    let fixed = bind().await.unwrap();
    assert!(
        fixed
            .local_listen_addrs()
            .iter()
            .any(|addr| addr.is_ipv4() && addr.port() == port)
    );
    fixed.close().await;
}

#[tokio::test]
async fn addresses_read_from_sqlite_enable_direct_dial() {
    let dir = tempfile::tempdir().unwrap();
    let remote_dir = tempfile::tempdir().unwrap();
    let engine = make_engine(Store::open(dir.path()).unwrap());
    let remote = make_engine(Store::open(remote_dir.path()).unwrap());
    let a = IrohTransport::bind_loopback_for_test(
        engine.identity().secret_bytes(),
        blob_reader(),
        None,
    )
    .await
    .unwrap();
    let b = IrohTransport::bind_loopback_for_test(
        remote.identity().secret_bytes(),
        blob_reader(),
        None,
    )
    .await
    .unwrap();
    let direct = b.endpoint_addr().ip_addrs().next().unwrap().to_string();
    let peer = b.local_id();

    engine
        .record_device_added(remote.local_device_info(), 1)
        .await
        .unwrap();
    engine
        .store()
        .set_device_manual_addrs(peer, vec!["invalid".into(), direct.clone()])
        .await
        .unwrap();
    engine
        .store()
        .update_device_known_addrs(peer, vec![direct], Some("https://relay.example.com".into()))
        .await
        .unwrap();
    let device = engine.store().get_device(peer).await.unwrap().unwrap();
    let mut direct_addrs = device.manual_direct_addrs;
    direct_addrs.extend(device.last_direct_addrs);
    a.set_peer_known_addrs(peer, &direct_addrs, device.last_relay_url.as_deref());

    let known = a.known_peer_addrs();
    assert_eq!(known.len(), 1);
    assert_eq!(known[0].ip_addrs().count(), 1);
    assert_eq!(known[0].relay_urls().count(), 1);
    let session = tokio::time::timeout(Duration::from_secs(4), a.connect(peer))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(session.peer_id(), peer);
    a.close().await;
    b.close().await;
}

#[test]
fn only_transport_changes_revoke_transport_permits() {
    use orava_sync::engine::SyncTransportConfig;

    let dir = tempfile::tempdir().unwrap();
    let engine = make_engine(Store::open(dir.path()).unwrap());
    let start = engine.sync_permit().unwrap();
    engine.set_config(SyncConfig {
        universal_clipboard: true,
        ..engine.config()
    });
    assert!(start.is_current());

    let mut config = SyncTransportConfig {
        preferred_port: Some(0),
        ..Default::default()
    };
    engine.set_config_and_transport(engine.config(), config.clone());
    assert!(!start.is_current());
    let port = engine.sync_permit().unwrap();
    engine.set_config_and_transport(engine.config(), config.clone());
    assert!(port.is_current());

    config.lan_discovery = false;
    engine.set_config_and_transport(engine.config(), config.clone());
    assert!(!port.is_current());
    let discovery = engine.sync_permit().unwrap();

    config.custom_relay_url = Some("https://relay.example.com".into());
    engine.set_config_and_transport(engine.config(), config.clone());
    assert!(!discovery.is_current());
    assert_eq!(engine.sync_permit().unwrap().transport_config(), &config);
}
