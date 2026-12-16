//! 组播仅触发挑战。设备签名、来源地址和一次性随机数全部匹配后才接受直连地址。

use std::collections::BTreeMap;
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::{Duration, Instant};

use iroh::{Endpoint, EndpointAddr, PublicKey, SecretKey};
use orava_core::DeviceId;
use orava_sync::random_challenge_nonce;
use tokio::{net::UdpSocket, sync::watch};

use crate::{PeerAddresses, ProbeAuthorizer};

const GROUP: Ipv4Addr = Ipv4Addr::new(239, 255, 147, 82);
const PORT: u16 = 41843;
const MAGIC: &[u8; 6] = b"ORAVA1";
const BEACON_LEN: usize = 40;
const BEACON_INTERVAL: Duration = Duration::from_secs(15);
const CHALLENGE: &[u8; 6] = b"ORAVAC";
const RESPONSE: &[u8; 6] = b"ORAVAR";
const CHALLENGE_LEN: usize = 92;
const RESPONSE_LEN: usize = 102;
const MAX_PENDING: usize = 64;
const TTL: Duration = Duration::from_secs(3);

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
    if &bytes[..6] != MAGIC || !valid_source(source) || port == 0 {
        return None;
    }
    let peer = DeviceId::from_bytes(bytes[6..38].try_into().ok()?);
    (peer != local).then_some((peer, SocketAddr::new(source.ip(), port)))
}

fn valid_source(source: SocketAddr) -> bool {
    source.port() == PORT && source.is_ipv4() && crate::usable_direct(&source)
}

struct Pending {
    source: SocketAddr,
    addr: SocketAddr,
    challenge: [u8; CHALLENGE_LEN],
    issued: Instant,
}

type Challenges = BTreeMap<DeviceId, Pending>;

async fn challenge(
    pending: &mut Challenges,
    beacon: &[u8],
    source: SocketAddr,
    local: DeviceId,
    authorize: &ProbeAuthorizer,
) -> Option<[u8; CHALLENGE_LEN]> {
    let (peer, addr) = candidate(beacon, source, local)?;
    let SocketAddr::V4(v4) = addr else {
        return None;
    };
    pending.retain(|_, entry| entry.issued.elapsed() < TTL);
    if pending.len() >= MAX_PENDING || pending.contains_key(&peer) || !authorize(peer).await {
        return None;
    }
    PublicKey::from_bytes(peer.as_bytes()).ok()?;
    // 域分离标识、被发现方 ID、实际监听端口、报文源 IP、请求方 ID、随机数。
    let mut bytes = [0; CHALLENGE_LEN];
    bytes[..6].copy_from_slice(CHALLENGE);
    bytes[6..40].copy_from_slice(&beacon[6..]);
    bytes[40..44].copy_from_slice(&v4.ip().octets());
    bytes[44..76].copy_from_slice(local.as_bytes());
    bytes[76..].copy_from_slice(&random_challenge_nonce());
    pending.insert(
        peer,
        Pending {
            source,
            addr,
            challenge: bytes,
            issued: Instant::now(),
        },
    );
    Some(bytes)
}

async fn answer(
    bytes: &[u8],
    key: &SecretKey,
    local: &EndpointAddr,
    authorize: &ProbeAuthorizer,
) -> Option<[u8; RESPONSE_LEN]> {
    let bytes: &[u8; CHALLENGE_LEN] = bytes.try_into().ok()?;
    let port = u16::from_be_bytes([bytes[38], bytes[39]]);
    let ip = Ipv4Addr::new(bytes[40], bytes[41], bytes[42], bytes[43]);
    let addr = SocketAddr::from((ip, port));
    let requester = DeviceId::from_bytes(bytes[44..76].try_into().ok()?);
    // 不为转发者提供的其他 IP 或端口签名。
    if &bytes[..6] != CHALLENGE
        || &bytes[6..38] != key.public().as_bytes()
        || !local.ip_addrs().any(|a| *a == addr)
        || !authorize(requester).await
    {
        return None;
    }
    let mut response = [0; RESPONSE_LEN];
    response[..6].copy_from_slice(RESPONSE);
    response[6..38].copy_from_slice(key.public().as_bytes());
    response[38..].copy_from_slice(&key.sign(bytes).to_bytes());
    Some(response)
}

async fn bind() -> std::io::Result<UdpSocket> {
    let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, PORT)).await?;
    socket.join_multicast_v4(GROUP, Ipv4Addr::UNSPECIFIED)?;
    socket.set_multicast_ttl_v4(1)?;
    Ok(socket)
}

async fn authorized_candidate(
    pending: &mut Challenges,
    bytes: &[u8],
    source: SocketAddr,
    authorize: &ProbeAuthorizer,
) -> Option<(PublicKey, SocketAddr)> {
    let bytes: &[u8; RESPONSE_LEN] = bytes.try_into().ok()?;
    let peer = DeviceId::from_bytes(bytes[6..38].try_into().ok()?);
    let entry = pending.get(&peer)?;
    if &bytes[..6] != RESPONSE || source != entry.source || entry.issued.elapsed() >= TTL {
        return None;
    }
    let id = PublicKey::from_bytes(peer.as_bytes()).ok()?;
    let signature = bytes[38..].try_into().ok()?;
    id.verify(&entry.challenge, &signature).ok()?;
    let entry = pending.remove(&peer)?;
    (authorize(peer).await && entry.issued.elapsed() < TTL).then_some((id, entry.addr))
}

pub(crate) async fn run(
    endpoint: Endpoint,
    key: SecretKey,
    mut network: watch::Receiver<()>,
    authorize: ProbeAuthorizer,
    peer_addrs: PeerAddresses,
    on_discovered: Option<Arc<dyn Fn(DeviceId) + Send + Sync>>,
) {
    let local = DeviceId::from_bytes(*key.public().as_bytes());
    let mut bytes = vec![0; usize::from(u16::MAX)];
    loop {
        let socket = match bind().await {
            Ok(socket) => socket,
            Err(_) => {
                // 同机其他实例可能已占用组播端口。只在网络变化或端点重建后重试。
                tracing::warn!("LAN discovery unavailable until network changes");
                if network.changed().await.is_err() {
                    return;
                }
                continue;
            }
        };
        let mut pending = Challenges::new();
        let mut interval = tokio::time::interval(BEACON_INTERVAL);
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            tokio::select! {
                biased;
                result = network.changed() => {
                    if result.is_err() { return; }
                    // Rejoin on the current default interface and announce immediately.
                    break;
                }
                _ = interval.tick() => {
                    if let Some(addr) = endpoint.bound_sockets().into_iter().find(SocketAddr::is_ipv4)
                        && socket.send_to(&encode(local, addr.port()), (GROUP, PORT)).await.is_err() {
                        tracing::warn!("failed to send LAN discovery beacon");
                    }
                }
                result = socket.recv_from(&mut bytes) => match result {
                    Ok((len, source)) if valid_source(source) => {
                        let packet = &bytes[..len];
                        if len == BEACON_LEN {
                            if let Some(msg) = challenge(&mut pending, packet, source, local, &authorize).await
                                && socket.send_to(&msg, source).await.is_err() {
                                tracing::warn!("failed to send LAN challenge");
                            }
                        } else if len == CHALLENGE_LEN {
                            if let Some(msg) = answer(packet, &key, &endpoint.addr(), &authorize).await
                                && socket.send_to(&msg, source).await.is_err() {
                                tracing::warn!("failed to answer LAN challenge");
                            }
                        } else if let Some((id, addr)) =
                            authorized_candidate(&mut pending, packet, source, &authorize).await
                            && matches!(network.has_changed(), Ok(false)) {
                            peer_addrs.discover(EndpointAddr::new(id), addr);
                            if let Some(on_discovered) = &on_discovered {
                                on_discovered(DeviceId::from_bytes(*id.as_bytes()));
                            }
                        }
                    }
                    Ok(_) => {}
                    Err(_) => {
                        tracing::warn!("failed to receive LAN discovery beacon");
                        if network.changed().await.is_err() {
                            return;
                        }
                        break;
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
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
    async fn trusted_id_alone_does_not_authenticate_a_beacon() {
        let local = DeviceId::from_bytes([1; 32]);
        let key = SecretKey::from_bytes(&[2; 32]);
        let id = key.public();
        let peer = DeviceId::from_bytes(*id.as_bytes());
        let beacon = encode(peer, 41842);
        let source = "192.168.2.3:41843".parse().unwrap();
        let reject: ProbeAuthorizer = Arc::new(|_| Box::pin(async { false }));
        let allow: ProbeAuthorizer =
            Arc::new(move |candidate| Box::pin(async move { candidate == peer }));
        let requester: ProbeAuthorizer = Arc::new(move |p| Box::pin(async move { p == local }));
        let mut pending = Challenges::new();
        let addr = "192.168.2.3:41842".parse().unwrap();
        let endpoint = EndpointAddr::new(id).with_ip_addr(addr);
        assert!(
            challenge(&mut pending, &beacon, source, local, &reject)
                .await
                .is_none()
        );
        let msg = challenge(&mut pending, &beacon, source, local, &allow)
            .await
            .unwrap();
        assert!(
            authorized_candidate(&mut pending, &beacon, source, &allow)
                .await
                .is_none()
        );
        for index in [39, 43, 44] {
            let mut wrong = msg;
            wrong[index] ^= 1;
            assert!(answer(&wrong, &key, &endpoint, &requester).await.is_none());
        }
        let response = answer(&msg, &key, &endpoint, &requester).await.unwrap();
        let mut forged = response;
        forged[38..].copy_from_slice(&SecretKey::from_bytes(&[3; 32]).sign(&msg).to_bytes());
        assert!(
            authorized_candidate(&mut pending, &forged, source, &allow)
                .await
                .is_none()
        );
        for other in ["192.168.2.4:41843", "192.168.2.3:1234"] {
            assert!(
                authorized_candidate(&mut pending, &response, other.parse().unwrap(), &allow)
                    .await
                    .is_none()
            );
        }
        assert_eq!(
            authorized_candidate(&mut pending, &response, source, &allow).await,
            Some((id, addr))
        );
        assert!(
            authorized_candidate(&mut pending, &response, source, &allow)
                .await
                .is_none()
        );
        let fresh = challenge(&mut pending, &beacon, source, local, &allow)
            .await
            .unwrap();
        assert_ne!(fresh, msg);
        assert!(
            authorized_candidate(&mut pending, &response, source, &allow)
                .await
                .is_none()
        );
        let response = answer(&fresh, &key, &endpoint, &requester).await.unwrap();
        pending.get_mut(&peer).unwrap().issued -= TTL;
        assert!(
            authorized_candidate(&mut pending, &response, source, &allow)
                .await
                .is_none()
        );
    }
}
