//! Local multicast discovery. Beacons are address hints, never proof of identity.

use std::net::{Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use iroh::{EndpointAddr, PublicKey};
use orava_core::DeviceId;
use tokio::{net::UdpSocket, sync::watch};

use crate::{PeerAddresses, ProbeAuthorizer};

const GROUP: Ipv4Addr = Ipv4Addr::new(239, 255, 147, 82);
const PORT: u16 = 41843;
const MAGIC: &[u8; 6] = b"ORAVA1";
const BEACON_LEN: usize = 40;
const BEACON_INTERVAL: Duration = Duration::from_secs(15);

fn encode(peer: DeviceId, port: u16) -> [u8; BEACON_LEN] {
    let mut bytes = [0; BEACON_LEN];
    bytes[..6].copy_from_slice(MAGIC);
    bytes[6..38].copy_from_slice(peer.as_bytes());
    bytes[38..].copy_from_slice(&port.to_be_bytes());
    bytes
}

fn candidate(bytes: &[u8], source: SocketAddr, local: DeviceId) -> Option<(DeviceId, SocketAddr)> {
    let bytes: &[u8; BEACON_LEN] = bytes.try_into().ok()?;
    let port = u16::from_be_bytes([bytes[38], bytes[39]]);
    if &bytes[..6] != MAGIC
        || port == 0
        || !source.is_ipv4()
        || source.ip().is_unspecified()
        || source.ip().is_multicast()
        || source.ip().is_loopback()
    {
        return None;
    }
    let peer = DeviceId::from_bytes(bytes[6..38].try_into().ok()?);
    (peer != local).then_some((peer, SocketAddr::new(source.ip(), port)))
}

async fn bind() -> std::io::Result<UdpSocket> {
    let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, PORT)).await?;
    socket.join_multicast_v4(GROUP, Ipv4Addr::UNSPECIFIED)?;
    socket.set_multicast_ttl_v4(1)?;
    Ok(socket)
}

async fn authorized_candidate(
    bytes: &[u8],
    source: SocketAddr,
    local: DeviceId,
    authorize: &ProbeAuthorizer,
) -> Option<(PublicKey, SocketAddr)> {
    let (peer, addr) = candidate(bytes, source, local)?;
    let id = PublicKey::from_bytes(peer.as_bytes()).ok()?;
    authorize(peer).await.then_some((id, addr))
}

pub(crate) async fn run(
    local: DeviceId,
    listen_port: u16,
    mut network: watch::Receiver<()>,
    authorize: ProbeAuthorizer,
    peer_addrs: PeerAddresses,
    on_discovered: Option<Arc<dyn Fn(DeviceId) + Send + Sync>>,
) {
    let beacon = encode(local, listen_port);
    let mut bytes = vec![0; usize::from(u16::MAX)];
    loop {
        let socket = match bind().await {
            Ok(socket) => socket,
            Err(err) => {
                tracing::warn!(error = %err, "LAN discovery unavailable");
                tokio::select! {
                    result = network.changed() => if result.is_err() { return; },
                    _ = tokio::time::sleep(BEACON_INTERVAL) => {}
                }
                continue;
            }
        };
        let mut interval = tokio::time::interval(BEACON_INTERVAL);
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            tokio::select! {
                result = network.changed() => {
                    if result.is_err() { return; }
                    // Rejoin on the current default interface and announce immediately.
                    break;
                }
                _ = interval.tick() => {
                    if let Err(err) = socket.send_to(&beacon, (GROUP, PORT)).await {
                        tracing::warn!(error = %err, "failed to send LAN discovery beacon");
                    }
                }
                result = socket.recv_from(&mut bytes) => match result {
                    Ok((len, source)) => {
                        if let Some((id, addr)) =
                            authorized_candidate(&bytes[..len], source, local, &authorize).await
                        {
                            peer_addrs.discover(EndpointAddr::new(id), addr);
                            if let Some(on_discovered) = &on_discovered {
                                on_discovered(DeviceId::from_bytes(*id.as_bytes()));
                            }
                        }
                    }
                    Err(err) => {
                        tracing::warn!(error = %err, "failed to receive LAN discovery beacon");
                        if network.changed().await.is_err() { return; }
                        break;
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_only_well_formed_remote_beacons_and_uses_datagram_source() {
        let local = DeviceId::from_bytes([1; 32]);
        let peer = DeviceId::from_bytes([2; 32]);
        let source = "192.168.2.3:41843".parse().unwrap();
        let mut bytes = encode(peer, 41842);
        assert_eq!(&bytes[..6], b"ORAVA1");
        assert_eq!(&bytes[38..], &[0xa3, 0x72]);
        assert_eq!(
            candidate(&bytes, source, local),
            Some((peer, "192.168.2.3:41842".parse().unwrap()))
        );
        assert_eq!(candidate(&bytes, source, peer), None);
        assert_eq!(
            candidate(&bytes, "127.0.0.1:41843".parse().unwrap(), local),
            None
        );
        assert_eq!(candidate(&bytes[..39], source, local), None);
        assert_eq!(
            candidate(&[bytes.as_slice(), &[0]].concat(), source, local),
            None
        );
        assert_eq!(candidate(&encode(peer, 0), source, local), None);
        bytes[0] = b'X';
        assert_eq!(candidate(&bytes, source, local), None);
    }

    #[tokio::test]
    async fn requires_a_trusted_peer_before_returning_a_discovery_hint() {
        let local = DeviceId::from_bytes([1; 32]);
        let id = iroh::SecretKey::from_bytes(&[2; 32]).public();
        let peer = DeviceId::from_bytes(*id.as_bytes());
        let beacon = encode(peer, 41842);
        let source = "192.168.2.3:41843".parse().unwrap();
        let reject: ProbeAuthorizer = Arc::new(|_| Box::pin(async { false }));
        let allow: ProbeAuthorizer =
            Arc::new(move |candidate| Box::pin(async move { candidate == peer }));
        assert_eq!(
            authorized_candidate(&beacon, source, local, &reject).await,
            None
        );
        assert_eq!(
            authorized_candidate(&beacon, source, local, &allow).await,
            Some((id, "192.168.2.3:41842".parse().unwrap()))
        );
    }
}
