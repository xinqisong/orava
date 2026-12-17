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
    let limit = format!("https://relay.example/{}", "a".repeat(234));
    assert_eq!(limit.len(), 256);
    assert!(validate_relay_url(&limit).is_ok());
    assert!(validate_relay_url(&format!("{limit}a")).is_err());
    assert!(validate_relay_url(&format!("{}é", &limit[..255])).is_err());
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
        "https://:443/",
        "https://./",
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
    drop(fallback);

    drop(occupied);
    let fixed = bind().await.unwrap();
    for addr in fixed.local_listen_addrs() {
        assert!(
            addr.port() == port,
            "preferred port missed for IPv6={}",
            addr.is_ipv6()
        );
    }
    assert!(
        fixed
            .local_listen_addrs()
            .iter()
            .any(|addr| addr.is_ipv4() && addr.port() == port)
    );
    fixed.close().await;
}

#[tokio::test]
async fn sqlite_cache_supplies_sync_blob_and_probe_independently() {
    let dir = tempfile::tempdir().unwrap();
    let remote_dir = tempfile::tempdir().unwrap();
    let engine = make_engine(Store::open(dir.path()).unwrap());
    let remote = make_engine(Store::open(remote_dir.path()).unwrap());
    let b = IrohTransport::bind_direct_probe_for_test(
        remote.identity().secret_bytes(),
        Arc::new(|_, _| Box::pin(async { Some(b"test blob".to_vec()) })),
        Arc::new(|_| Box::pin(async { true })),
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
    // 每次新建拨号端，避免先前成功的 QUIC 路径掩盖地址加载回归。
    for alpn in [
        orava_net::SYNC_ALPN,
        orava_net::BLOB_ALPN,
        b"orava-path-probe/1",
    ] {
        let a = IrohTransport::bind_direct_probe_for_test(
            DeviceIdentity::generate().secret_bytes(),
            blob_reader(),
            Arc::new(|_| Box::pin(async { false })),
        )
        .await
        .unwrap();
        a.set_peer_known_addrs(peer, &direct_addrs, device.last_relay_url.as_deref());
        let known = a.known_peer_addrs();
        assert_eq!(known.len(), 1);
        assert_eq!(known[0].ip_addrs().count(), 1);
        assert_eq!(known[0].relay_urls().count(), 0);
        tokio::time::timeout(Duration::from_secs(4), async {
            match alpn {
                orava_net::SYNC_ALPN => assert_eq!(a.connect(peer).await.unwrap().peer_id(), peer),
                orava_net::BLOB_ALPN => {
                    let hash = orava_core::ContentHash::compute(b"test blob");
                    assert_eq!(a.fetch_blob(peer, hash).await.unwrap(), b"test blob");
                }
                _ => assert_eq!(
                    a.probe_path(peer).await,
                    orava_net::PathProbeResult::Reached(orava_sync::RegularPath::Direct)
                ),
            }
        })
        .await
        .unwrap();
        a.set_peer_known_addrs(peer, &[], None);
        assert!(a.known_peer_addrs().is_empty());
        a.close().await;
    }
    b.close().await;
}

#[tokio::test]
async fn production_cache_filters_non_unicast_and_mapped_addresses() {
    let tr = IrohTransport::bind(
        DeviceIdentity::generate().secret_bytes(),
        false,
        blob_reader(),
    )
    .await
    .unwrap();
    let peer = DeviceIdentity::generate().device_id();
    let addresses = [
        "127.0.0.1:1",
        "[::1]:1",
        "0.0.0.0:1",
        "[::]:1",
        "192.168.0.2:0",
        "224.0.0.1:1",
        "[ff02::1]:1",
        "255.255.255.255:1",
        "[::ffff:127.0.0.1]:1",
        "[::ffff:0.0.0.0]:1",
        "[::ffff:224.0.0.1]:1",
        "[::ffff:255.255.255.255]:1",
        "198.18.0.1:41842",
        "198.19.255.254:41842",
        "[::ffff:198.18.0.1]:41842",
        "169.254.1.10:41842",
        "[::ffff:169.254.1.10]:41842",
        "[fe80::1]:41842",
        "[::ffff:192.168.0.2]:12",
        "192.168.0.2:12",
        "100.64.0.1:41842",
        "10.0.0.5:41842",
        "172.16.1.5:41842",
        "198.51.100.10:41842",
        "[fd00::2]:12",
        "[2001:db8::1]:41842",
    ]
    .map(str::to_owned);
    tr.set_peer_known_addrs(peer, &addresses, None);
    let known = tr.known_peer_addrs();
    let ips: Vec<_> = known[0].ip_addrs().map(ToString::to_string).collect();
    assert_eq!(
        ips,
        [
            "10.0.0.5:41842",
            "100.64.0.1:41842",
            "172.16.1.5:41842",
            "192.168.0.2:12",
            "198.51.100.10:41842",
            "[2001:db8::1]:41842",
            "[fd00::2]:12",
        ]
    );
    tr.close().await;
}

#[test]
fn usable_direct_filters_benchmarking_and_link_local_while_keeping_tailscale_and_lan() {
    use orava_net::usable_direct;
    use std::net::SocketAddr;

    let rejected = [
        "198.18.0.1:41842",
        "198.18.128.42:41842",
        "198.19.255.254:41842",
        "[::ffff:198.18.0.1]:41842",
        "[::ffff:198.19.0.1]:41842",
        "169.254.0.1:41842",
        "169.254.255.254:41842",
        "[::ffff:169.254.1.2]:41842",
        "[fe80::1]:41842",
        "[febf::abcd]:41842",
    ];
    for raw in rejected {
        let addr: SocketAddr = raw.parse().unwrap();
        assert!(!usable_direct(&addr), "expected {raw} to be rejected");
    }

    let accepted = [
        "100.64.0.1:41842",
        "100.100.100.100:41842",
        "10.0.0.1:41842",
        "172.16.0.1:41842",
        "192.168.1.20:41842",
        "198.17.255.254:41842",
        "198.20.0.1:41842",
        "198.51.100.1:41842",
        "[fd00::1]:41842",
        "[2001:db8::1]:41842",
    ];
    for raw in accepted {
        let addr: SocketAddr = raw.parse().unwrap();
        assert!(usable_direct(&addr), "expected {raw} to be accepted");
    }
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
