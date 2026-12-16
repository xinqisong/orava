#![allow(clippy::unwrap_used)]
use orava_net::{BlobReaderFn, IrohTransport, PathProbeResult, ProbeAuthorizer};
use orava_sync::{DeviceIdentity, RegularPath, Transport};
use std::{sync::Arc, time::Duration};

#[tokio::test]
async fn active_path_probe_isolated_from_sync_data_and_legacy_fallback() {
    let a_id = DeviceIdentity::generate();
    let b_id = DeviceIdentity::generate();
    let old_id = DeviceIdentity::generate();
    let a_device = a_id.device_id();
    let a_allowed: ProbeAuthorizer = Arc::new(move |p| Box::pin(async move { p == a_device }));
    let none_allowed: ProbeAuthorizer = Arc::new(|_| Box::pin(async { false }));
    let forbidden_data: BlobReaderFn =
        Arc::new(|_, _| Box::pin(async { panic!("path probe attempted blob access") }));
    let a = IrohTransport::bind_direct_probe_for_test(
        a_id.secret_bytes(),
        forbidden_data.clone(),
        none_allowed,
    )
    .await
    .unwrap();
    let b = IrohTransport::bind_direct_probe_for_test(
        b_id.secret_bytes(),
        forbidden_data.clone(),
        a_allowed,
    )
    .await
    .unwrap();
    let old = IrohTransport::bind_loopback_for_test(old_id.secret_bytes(), forbidden_data, None)
        .await
        .unwrap();
    a.remember_peer_addr(b.endpoint_addr());
    a.remember_peer_addr(old.endpoint_addr());
    old.remember_peer_addr(b.endpoint_addr());
    assert_eq!(
        a.probe_path(b_id.device_id()).await,
        PathProbeResult::Reached(RegularPath::Direct)
    );
    assert_eq!(
        old.probe_path(b_id.device_id()).await,
        PathProbeResult::Undetermined
    );
    assert_eq!(
        a.probe_path(old_id.device_id()).await,
        PathProbeResult::Unsupported
    );
    assert!(
        tokio::time::timeout(Duration::from_millis(50), b.accept())
            .await
            .is_err()
    );
    assert!(
        tokio::time::timeout(Duration::from_millis(50), old.accept())
            .await
            .is_err()
    );
    a.close().await;
    b.close().await;
    old.close().await;
}
