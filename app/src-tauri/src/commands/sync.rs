//! 跨设备同步与配对相关的 IPC Command。

use std::collections::BTreeSet;
use std::net::SocketAddr;
use std::str::FromStr;
use std::sync::Arc;

use orava_core::DeviceId;
use orava_store::{DeviceRecord, SyncMode};
use orava_sync::{GroupKey, PairingInvite, PeerConnectionState, SyncError, Transport};
use serde::{Deserialize, Serialize};
use specta::Type;
use tauri::{AppHandle, Emitter, Manager, State};

use crate::error::IpcError;
use crate::state::{AppState, RelayModeSetting, current_unix_ms};

#[derive(Debug, Clone, Copy, Eq, PartialEq, Serialize, Deserialize, Type)]
#[serde(rename_all = "lowercase")]
pub enum SyncModeDto {
    Both,
    Send,
    Recv,
    Off,
}

impl From<SyncMode> for SyncModeDto {
    fn from(m: SyncMode) -> Self {
        match m {
            SyncMode::Both => Self::Both,
            SyncMode::Send => Self::Send,
            SyncMode::Recv => Self::Recv,
            SyncMode::Off => Self::Off,
        }
    }
}

impl From<SyncModeDto> for SyncMode {
    fn from(m: SyncModeDto) -> Self {
        match m {
            SyncModeDto::Both => Self::Both,
            SyncModeDto::Send => Self::Send,
            SyncModeDto::Recv => Self::Recv,
            SyncModeDto::Off => Self::Off,
        }
    }
}

#[derive(Debug, Clone, Copy, Eq, PartialEq, Serialize, Type)]
#[serde(rename_all = "snake_case")]
pub enum PeerStateDto {
    Idle,
    Connecting,
    Handshaking,
    CatchingUp,
    Live,
    Backoff,
}

impl From<PeerConnectionState> for PeerStateDto {
    fn from(s: PeerConnectionState) -> Self {
        match s {
            PeerConnectionState::Idle => Self::Idle,
            PeerConnectionState::Connecting => Self::Connecting,
            PeerConnectionState::Handshaking => Self::Handshaking,
            PeerConnectionState::CatchingUp => Self::CatchingUp,
            PeerConnectionState::Live => Self::Live,
            PeerConnectionState::Backoff => Self::Backoff,
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Type)]
#[serde(rename_all = "lowercase")]
pub enum TransportPathDto {
    Unknown,
    Direct,
    Relay,
    Mixed,
}

impl From<orava_sync::RegularPath> for TransportPathDto {
    fn from(path: orava_sync::RegularPath) -> Self {
        use orava_sync::RegularPath;
        match path {
            RegularPath::Unknown => Self::Unknown,
            RegularPath::Direct => Self::Direct,
            RegularPath::Relay => Self::Relay,
            RegularPath::Mixed => Self::Mixed,
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Type)]
#[serde(tag = "status", content = "path", rename_all = "camelCase")]
pub enum SyncProbeDto {
    Reached(TransportPathDto),
    Unsupported,
    Undetermined,
}

#[derive(Debug, Clone, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct SyncDeviceDto {
    pub device_id: String,
    pub name: String,
    pub platform: String,
    pub trusted: bool,
    pub sync_mode: SyncModeDto,
    pub state: PeerStateDto,
    pub last_seen_ms: Option<f64>,
    pub last_exchange_ms: Option<f64>,
    pub last_received_ms: Option<f64>,
    pub diagnostic_alias: Option<String>,
    pub exchange_failed: bool,
    pub transport_path: TransportPathDto,
    pub rtt_ms: Option<u32>,
    pub next_retry_ms: Option<f64>,
    pub last_direct_addrs: Vec<String>,
    pub manual_direct_addrs: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct SyncStatusDto {
    pub enabled: bool,
    pub universal_clipboard: bool,
    pub transport_ready: bool,
    pub effective_allow_relay: Option<bool>,
    pub effective_relay_mode: Option<RelayModeSetting>,
    pub effective_custom_relay_url: Option<String>,
    pub local_direct_addrs: Vec<String>,
    pub transport_start_failed: bool,
    pub local_device_id: String,
    pub device_name: String,
    pub online_count: u32,
    pub devices: Vec<SyncDeviceDto>,
}

#[derive(Debug, Clone, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct RelayTestDto {
    pub reachable: bool,
    pub rtt_ms: Option<u32>,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Type)]
pub struct SyncNowDto {
    pub attempted: u32,
    pub exchanged: u32,
}

#[derive(Debug, Clone, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct PairingInviteDto {
    pub token: String,
    pub expires_at_ms: f64,
}

#[tauri::command]
pub async fn sync_probe_device(
    state: State<'_, AppState>,
    device_id: String,
) -> Result<SyncProbeDto, IpcError> {
    let peer = DeviceId::from_hex(&device_id)
        .ok_or_else(|| IpcError::InvalidArgument("invalid deviceId".to_owned()))?;
    let permit = state.sync.engine.sync_permit().map_err(paused_ipc_error)?;
    let Some(device) = state
        .store
        .get_device(peer)
        .await
        .map_err(sync_storage_error)?
    else {
        return Ok(SyncProbeDto::Undetermined);
    };
    if peer == state.sync.engine.local_id() || !device.trusted || device.sync_mode == SyncMode::Off
    {
        return Ok(SyncProbeDto::Undetermined);
    }
    let Some(transport) = state.sync.current_transport() else {
        return Ok(SyncProbeDto::Undetermined);
    };
    let result = permit
        .run(transport.probe_path(peer))
        .await
        .map_err(paused_ipc_error)?;
    state.sync.engine.note_probe_diagnostic(
        peer,
        match result {
            orava_net::PathProbeResult::Reached(_) => Some(true),
            orava_net::PathProbeResult::Unsupported => Some(false),
            orava_net::PathProbeResult::Undetermined => None,
        },
    );
    Ok(match result {
        orava_net::PathProbeResult::Reached(path) => SyncProbeDto::Reached(path.into()),
        orava_net::PathProbeResult::Unsupported => SyncProbeDto::Unsupported,
        orava_net::PathProbeResult::Undetermined => SyncProbeDto::Undetermined,
    })
}

fn sync_storage_error<E>(_: E) -> IpcError {
    IpcError::Storage("sync device operation failed".into())
}

async fn paired_device(
    engine: &orava_sync::SyncEngine,
    peer: DeviceId,
) -> Result<DeviceRecord, IpcError> {
    let invalid = || IpcError::InvalidArgument("invalid paired device".into());
    if peer == engine.local_id() || engine.is_removing(peer) {
        return Err(invalid());
    }
    engine
        .store()
        .get_device(peer)
        .await
        .map_err(sync_storage_error)?
        .filter(|d| d.trusted && !engine.is_removing(peer))
        .ok_or_else(invalid)
}

fn paused_ipc_error(_: SyncError) -> IpcError {
    IpcError::Platform("synchronization is paused".to_owned())
}

fn starting_error() -> IpcError {
    IpcError::Platform("P2P sync transport is still starting".to_owned())
}

/// 查询当前同步状态、本机设备 ID 与已配对设备列表。
#[tauri::command]
pub async fn sync_status(state: State<'_, AppState>) -> Result<SyncStatusDto, IpcError> {
    let cfg = state.sync.engine.config();
    let local_info = state.sync.engine.local_device_info();
    let peer_states = state.sync.engine.peer_states();
    let records = state
        .store
        .list_devices()
        .await
        .map_err(sync_storage_error)?;

    let mut online_count = 0u32;
    let mut devices = Vec::new();
    for rec in records {
        if rec.device_id == local_info.device_id || !rec.trusted {
            continue;
        }
        let st = if cfg.enabled {
            peer_states
                .get(&rec.device_id)
                .copied()
                .unwrap_or(PeerConnectionState::Idle)
        } else {
            PeerConnectionState::Idle
        };
        if st == PeerConnectionState::Live {
            online_count = online_count.saturating_add(1);
        }
        let (exchange_ms, exchange_failed) = state.sync.engine.peer_exchange(rec.device_id);
        devices.push(SyncDeviceDto {
            device_id: rec.device_id.to_hex(),
            name: rec.name,
            platform: rec.platform,
            trusted: rec.trusted,
            sync_mode: rec.sync_mode.into(),
            state: st.into(),
            last_seen_ms: rec.last_seen_ms.map(|v| v as f64),
            last_exchange_ms: exchange_ms.map(|v| v as f64),
            last_received_ms: state
                .sync
                .engine
                .peer_last_received(rec.device_id)
                .map(|v| v as f64),
            exchange_failed,
            diagnostic_alias: state.sync.engine.peer_diagnostic_alias(rec.device_id),
            transport_path: state.sync.engine.peer_regular_path(rec.device_id).into(),
            rtt_ms: state.sync.engine.peer_rtt_ms(rec.device_id),
            next_retry_ms: state
                .sync
                .engine
                .peer_next_retry_ms(rec.device_id)
                .map(|v| v as f64),
            last_direct_addrs: rec.last_direct_addrs,
            manual_direct_addrs: rec.manual_direct_addrs,
        });
    }

    let effective_allow_relay = state.sync.effective_allow_relay();
    Ok(SyncStatusDto {
        enabled: cfg.enabled,
        universal_clipboard: cfg.universal_clipboard,
        transport_ready: effective_allow_relay.is_some(),
        effective_allow_relay,
        effective_relay_mode: state.sync.effective_relay_mode(),
        effective_custom_relay_url: state.sync.effective_custom_relay_url(),
        local_direct_addrs: state.sync.local_direct_addrs(),
        transport_start_failed: state.sync.transport_start_failed(),
        local_device_id: local_info.device_id.to_hex(),
        device_name: local_info.name,
        online_count,
        devices,
    })
}

/// 生成一次性 5 分钟有效配对邀请码（含本机公钥、直连地址、中继 URL 与 128-bit 随机秘钥）。
#[tauri::command]
pub async fn sync_create_invite(state: State<'_, AppState>) -> Result<PairingInviteDto, IpcError> {
    let engine = state.sync.engine.clone();
    let permit = engine.sync_permit().map_err(paused_ipc_error)?;
    let transport = state.sync.current_transport().ok_or_else(starting_error)?;

    // 最多等待 2 秒；旧启用周期不能在等待结束后签发邀请码。
    let _ = permit
        .run(tokio::time::timeout(
            std::time::Duration::from_secs(2),
            transport.wait_online(),
        ))
        .await
        .map_err(paused_ipc_error)?;

    let local_info = engine.local_device_info();
    let _guard = state.mailbox.lock_config().await;
    let group_key = state.sync.current_group_key();
    let expected = group_key.clone();
    let mailbox = state.mailbox.clone();
    let sync = state.sync.clone();
    let now_ms = current_unix_ms();
    let callback_permit = permit.clone();
    let invite = permit
        .if_current(|| {
            transport.create_pairing_invite(
                local_info,
                group_key,
                now_ms,
                Arc::new(move |joiner| {
                    let eng = engine.clone();
                    let permit = callback_permit.clone();
                    let expected = expected.clone();
                    let mailbox = mailbox.clone();
                    let sync = sync.clone();
                    Box::pin(async move {
                        let _guard = mailbox.lock_config().await;
                        if expected != sync.current_group_key() {
                            return Err(SyncError::Paused);
                        }
                        permit
                            .run(eng.record_device_added(joiner, current_unix_ms()))
                            .await??;
                        Ok(())
                    })
                }),
            )
        })
        .ok_or_else(|| paused_ipc_error(SyncError::Paused))?;

    let token = invite
        .encode_token()
        .map_err(|_| IpcError::Internal("could not encode pairing token".into()))?;

    Ok(PairingInviteDto {
        token,
        expires_at_ms: invite.expires_at_ms as f64,
    })
}

/// 使用另一台设备生成的配对邀请码完成 QUIC HMAC 认证并加入设备组。
#[tauri::command]
pub async fn sync_pair_with_token(
    app: AppHandle,
    state: State<'_, AppState>,
    token: String,
) -> Result<SyncDeviceDto, IpcError> {
    let permit = state.sync.engine.sync_permit().map_err(paused_ipc_error)?;
    if token.trim().is_empty() || token.len() > 8_192 {
        return Err(IpcError::InvalidArgument("pairMalformed".to_owned()));
    }
    let invite = PairingInvite::decode_token(&token)
        .map_err(|_| IpcError::InvalidArgument("pairMalformed".into()))?;
    if invite.is_expired(current_unix_ms()) {
        return Err(IpcError::InvalidArgument("pairExpired".to_owned()));
    }
    if invite.node_id == state.sync.engine.local_id() {
        return Err(IpcError::InvalidArgument("pairSelf".to_owned()));
    }

    let transport = state.sync.current_transport().ok_or_else(starting_error)?;
    let local_info = state.sync.engine.local_device_info();
    let expected = state.sync.current_group_key();
    let paired = permit
        .run(async {
            transport
                .pair_with_invite(&invite, local_info)
                .await
                .map_err(|err| {
                    use orava_net::NetError;
                    let code = match err {
                        NetError::PairRelayDisabled => "pairRelayDisabled",
                        NetError::PairTimeout => "pairTimeout",
                        NetError::PairExpired => "pairExpired",
                        NetError::PairInvalidated => "pairInvalidated",
                        NetError::PairVerification => "pairVerification",
                        _ => "pairFailed",
                    };
                    IpcError::Platform(code.into())
                })
        })
        .await
        .map_err(paused_ipc_error)??;
    let _guard = state.mailbox.lock_config().await;
    if expected != state.sync.current_group_key() {
        return Err(IpcError::Platform("pairInvalidated".into()));
    }
    let sync = state.sync.clone();
    let check = permit.clone();
    tokio::task::spawn_blocking(move || {
        check
            .if_current(|| sync.replace_group_key(paired.group_key))
            .ok_or_else(|| paused_ipc_error(SyncError::Paused))?
    })
    .await
    .map_err(|_| IpcError::Storage("mailbox_storage_error".into()))??;
    // 一旦组密钥切换，后续配对被暂停或写入失败也不能继续使用旧引擎。
    state.mailbox.rebuild_engine().await;
    let inviter = paired.inviter;
    permit
        .run(
            state
                .sync
                .engine
                .record_device_added(inviter.clone(), current_unix_ms()),
        )
        .await
        .map_err(paused_ipc_error)?
        .map_err(sync_storage_error)?;
    state.sync.engine.notify_peer_discovered();
    let _ = app.emit("sync_changed", ());

    Ok(SyncDeviceDto {
        device_id: inviter.device_id.to_hex(),
        name: inviter.name,
        platform: inviter.platform,
        trusted: true,
        sync_mode: SyncModeDto::Both,
        state: PeerStateDto::Connecting,
        last_seen_ms: Some(current_unix_ms() as f64),
        last_exchange_ms: None,
        last_received_ms: None,
        diagnostic_alias: None,
        exchange_failed: false,
        transport_path: TransportPathDto::Unknown,
        rtt_ms: None,
        next_retry_ms: None,
        last_direct_addrs: Vec::new(),
        manual_direct_addrs: Vec::new(),
    })
}

/// 修改某台已配对设备的同步方向（both / send / recv / off）。
#[tauri::command]
pub async fn sync_set_device_mode(
    app: AppHandle,
    state: State<'_, AppState>,
    device_id: String,
    mode: SyncModeDto,
) -> Result<(), IpcError> {
    let peer = DeviceId::from_hex(&device_id)
        .ok_or_else(|| IpcError::InvalidArgument("invalid deviceId".to_owned()))?;
    let _guard = state.mailbox.lock_config().await;
    let mut peer_guard = state.sync.address_updates.lock_peer(peer).await;
    let mut device = paired_device(&state.sync.engine, peer).await?;
    device.sync_mode = mode.into();
    state
        .store
        .set_device_sync_mode(peer, device.sync_mode)
        .await
        .map_err(sync_storage_error)?;
    if device.sync_mode == SyncMode::Off {
        peer_guard.clear_pending();
    }
    state.sync.refresh_peer_addrs(&device);
    drop(peer_guard);
    drop(_guard);
    if device.sync_mode == SyncMode::Off {
        state.sync.engine.disconnect_peer(peer);
    }
    state.sync.engine.notify_peer_discovered();
    let _ = app.emit("sync_changed", ());
    Ok(())
}

/// 移除一台已配对设备，广播签名的 `DeviceRemoved` Op 并轮换本机设备组密钥（sync-design.md §3.3）。
#[tauri::command]
pub async fn sync_remove_device(app: AppHandle, device_id: String) -> Result<(), IpcError> {
    let peer = DeviceId::from_hex(&device_id)
        .ok_or_else(|| IpcError::InvalidArgument("invalid deviceId".to_owned()))?;
    // 轮换一旦发起，IPC 取消也要走完成员撤销、地址清理和引擎恢复。
    tokio::spawn(async move {
        let state = app.state::<AppState>();
        remove_device(&app, &state, peer).await
    })
    .await
    .map_err(|_| IpcError::Storage("device removal interrupted".into()))?
}

async fn remove_device(app: &AppHandle, state: &AppState, peer: DeviceId) -> Result<(), IpcError> {
    let guard = state.mailbox.lock_config().await;
    let mut retired = false;
    let result = revoke_peer(&state.sync.engine, peer, guard, async {
        let sync = state.sync.clone();
        tokio::task::spawn_blocking(move || sync.replace_group_key(GroupKey::generate()))
            .await
            .map_err(|_| IpcError::Storage("mailbox_storage_error".into()))??;
        state.mailbox.retire_engine();
        retired = true;
        Ok(())
    })
    .await;
    if result.is_ok() {
        state.sync.clear_peer_addrs_after_removal(peer).await;
    }
    // 不论撤销成功或失败，都只恢复本次已退役且尚未被并发配置重建的引擎。
    if retired {
        let _guard = state.mailbox.lock_config().await;
        if state.mailbox.current_engine().is_none() {
            state.mailbox.rebuild_engine().await;
        }
    }
    result?;
    let _ = app.emit("sync_changed", ());
    Ok(())
}

/// 1. 仅在配置锁下登记租约并轮换密钥，不等待地址写入。
/// 2. 等待在线撤销广播期间不持有配置锁、地址锁。
async fn revoke_peer(
    engine: &orava_sync::SyncEngine,
    peer: DeviceId,
    config: tokio::sync::MutexGuard<'_, ()>,
    rotate: impl std::future::Future<Output = Result<(), IpcError>>,
) -> Result<(), IpcError> {
    paired_device(engine, peer).await?;
    let lease = engine
        .begin_device_removal(peer)
        .map_err(|_| IpcError::InvalidArgument("invalid paired device".into()))?;
    rotate.await?;
    drop(config);
    engine
        .finish_device_removal(lease, current_unix_ms())
        .await
        .map_err(sync_storage_error)?;
    Ok(())
}

/// 立即向所有已信任设备触发一次差量同步，返回本次成功同步的对端数量。
#[tauri::command]
pub async fn sync_now(state: State<'_, AppState>) -> Result<SyncNowDto, IpcError> {
    let engine = &state.sync.engine;
    let permit = engine.sync_permit().map_err(paused_ipc_error)?;
    permit
        .run(async {
            let devices = state
                .store
                .list_devices()
                .await
                .map_err(sync_storage_error)?;
            let mut summary = SyncNowDto {
                attempted: 0,
                exchanged: 0,
            };
            let devices = devices
                .into_iter()
                .filter(|dev| {
                    dev.trusted
                        && !engine.is_removing(dev.device_id)
                        && dev.sync_mode != SyncMode::Off
                        && dev.device_id != engine.local_id()
                })
                .collect::<Vec<_>>();
            if devices.is_empty() {
                return Ok(summary);
            }
            let transport: Arc<dyn Transport> =
                state.sync.current_transport().ok_or_else(starting_error)?;

            for dev in devices {
                summary.attempted += 1;
                match engine
                    .sync_records_with_peer(Arc::clone(&transport), dev.device_id)
                    .await
                {
                    Ok(_) => summary.exchanged += 1,
                    Err(SyncError::Paused) => return Err(paused_ipc_error(SyncError::Paused)),
                    Err(_) => {}
                }
            }
            Ok(summary)
        })
        .await
        .map_err(paused_ipc_error)?
}

const MAX_MANUAL_DIRECT_ADDRS: usize = 8;

fn normalize_manual_direct_addrs(addrs: &[String]) -> Result<Vec<String>, IpcError> {
    if addrs.len() > MAX_MANUAL_DIRECT_ADDRS {
        return Err(IpcError::InvalidArgument(
            "too many manual direct addresses".to_owned(),
        ));
    }
    let mut seen = BTreeSet::new();
    let mut normalized = Vec::with_capacity(addrs.len());
    for raw in addrs {
        let trimmed = raw.trim();
        let addr = SocketAddr::from_str(trimmed)
            .map_err(|_| IpcError::InvalidArgument("invalid direct socket address".to_owned()))?;
        if !orava_net::usable_direct(&addr) {
            return Err(IpcError::InvalidArgument(
                "invalid direct socket address".to_owned(),
            ));
        }
        let canonical = match addr {
            SocketAddr::V6(v6) if let Some(ip) = v6.ip().to_ipv4_mapped() => {
                SocketAddr::from((ip, v6.port()))
            }
            other => other,
        }
        .to_string();
        if seen.insert(canonical.clone()) {
            normalized.push(canonical);
        }
    }
    Ok(normalized)
}

/// 为指定已配对设备保存固定直连地址（`IP:端口`），并立即刷新传输地址与触发直连重连。
#[tauri::command]
pub async fn sync_set_device_manual_addrs(
    app: AppHandle,
    state: State<'_, AppState>,
    device_id: String,
    addrs: Vec<String>,
) -> Result<Vec<String>, IpcError> {
    let peer = DeviceId::from_hex(&device_id)
        .ok_or_else(|| IpcError::InvalidArgument("invalid deviceId".to_owned()))?;
    let normalized = normalize_manual_direct_addrs(&addrs)?;
    let _peer_guard = state.sync.address_updates.lock_peer(peer).await;
    let mut device = paired_device(&state.sync.engine, peer).await?;
    state
        .store
        .set_device_manual_addrs(peer, normalized.clone())
        .await
        .map_err(sync_storage_error)?;
    // 写入已按旧授权开始，但不得在撤销登记后重新放行目标的连接。
    if state.sync.engine.is_removing(peer) {
        return Err(IpcError::InvalidArgument("invalid paired device".into()));
    }
    device.manual_direct_addrs.clone_from(&normalized);
    state.sync.refresh_peer_addrs(&device);
    drop(_peer_guard);
    let _ = app.emit("sync_changed", ());
    Ok(normalized)
}

/// 立即唤醒指定已配对设备或全部已配对设备进行重连，跳过当前退避倒计时。
#[tauri::command]
pub async fn sync_reconnect_device(
    app: AppHandle,
    state: State<'_, AppState>,
    device_id: Option<String>,
) -> Result<(), IpcError> {
    let permit = state.sync.engine.sync_permit().map_err(paused_ipc_error)?;
    match device_id {
        Some(hex) => {
            let peer = DeviceId::from_hex(&hex)
                .ok_or_else(|| IpcError::InvalidArgument("invalid deviceId".to_owned()))?;
            let _peer_guard = state.sync.address_updates.lock_peer(peer).await;
            let device = paired_device(&state.sync.engine, peer).await?;
            if device.sync_mode == SyncMode::Off {
                return Err(IpcError::InvalidArgument("device sync is off".into()));
            }
            permit
                .if_current(|| state.sync.engine.reconnect_peer(peer))
                .ok_or_else(|| paused_ipc_error(SyncError::Paused))?;
        }
        None => {
            permit
                .if_current(|| state.sync.engine.reconnect_all())
                .ok_or_else(|| paused_ipc_error(SyncError::Paused))?;
        }
    }
    let _ = app.emit("sync_changed", ());
    Ok(())
}

/// 测试自建中继 URL（仅允许合法 `https://`）的可达性与握手耗时。
#[tauri::command]
pub async fn sync_test_relay(
    state: State<'_, AppState>,
    url: String,
) -> Result<RelayTestDto, IpcError> {
    test_relay(&state.sync.engine, &url).await
}

async fn test_relay(engine: &orava_sync::SyncEngine, url: &str) -> Result<RelayTestDto, IpcError> {
    super::settings::validate_custom_relay_url(url)?;
    let permit = engine.sync_permit().map_err(paused_ipc_error)?;
    match permit
        .run(orava_net::test_relay_url(url))
        .await
        .map_err(paused_ipc_error)?
    {
        Ok(rtt_ms) => Ok(RelayTestDto {
            reachable: true,
            rtt_ms: Some(rtt_ms),
            error: None,
        }),
        Err(orava_net::NetError::InvalidRelayUrl) => Err(IpcError::InvalidArgument(
            "invalid custom relay URL".to_owned(),
        )),
        Err(orava_net::NetError::RelayTimeout) => Ok(RelayTestDto {
            reachable: false,
            rtt_ms: None,
            error: Some("relay_timeout".to_owned()),
        }),
        Err(_) => Ok(RelayTestDto {
            reachable: false,
            rtt_ms: None,
            error: Some("relay_unreachable".to_owned()),
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn paused_relay_test_and_private_errors_do_not_disclose_input() {
        let dir = tempfile::tempdir().unwrap();
        let engine = orava_sync::SyncEngine::new(
            orava_sync::DeviceIdentity::generate(),
            "self",
            "test",
            orava_store::Store::open(dir.path()).unwrap(),
            Arc::default(),
            orava_sync::SyncConfig {
                enabled: false,
                ..Default::default()
            },
        );
        let url = "https://relay.example.com/private";
        assert!(matches!(
            test_relay(&engine, url).await,
            Err(IpcError::Platform(_))
        ));
        let error = test_relay(&engine, &format!(" {url}")).await.unwrap_err();
        assert!(matches!(error, IpcError::InvalidArgument(_)));
        assert!(!error.to_string().contains("private"));
        assert!(!sync_storage_error(url).to_string().contains("private"));
        assert!(paired_device(&engine, engine.local_id()).await.is_err());
        assert!(
            paired_device(&engine, DeviceId::from_bytes([9; 32]))
                .await
                .is_err()
        );
    }

    #[test]
    fn normalizes_and_validates_manual_direct_addrs() {
        let normalized = normalize_manual_direct_addrs(&[
            " 192.168.1.10:41842 ".to_owned(),
            "192.168.1.10:41842".to_owned(),
            "[fd00::1]:41842".to_owned(),
            "[::ffff:192.168.1.10]:41842".to_owned(),
        ])
        .unwrap();
        assert_eq!(normalized, vec!["192.168.1.10:41842", "[fd00::1]:41842"]);
        assert!(normalize_manual_direct_addrs(&[]).unwrap().is_empty());

        for invalid in [
            vec!["[::1]:41842".to_owned()],
            vec!["[::ffff:127.0.0.1]:41842".to_owned()],
            vec!["224.0.0.1:41842".to_owned()],
            vec!["255.255.255.255:41842".to_owned()],
            vec!["0.0.0.0:41842".to_owned()],
            vec!["[::]:41842".to_owned()],
            vec!["192.168.1.10:0".to_owned()],
            vec!["192.168.1.10".to_owned()],
            vec!["https://example.com:443".to_owned()],
            vec!["".to_owned()],
            (1..=9).map(|i| format!("192.168.1.{i}:41842")).collect(),
        ] {
            assert!(matches!(
                normalize_manual_direct_addrs(&invalid),
                Err(IpcError::InvalidArgument(_))
            ));
        }
    }

    #[tokio::test]
    async fn device_removal_lease_isolates_target_without_blocking_other_peers() {
        let dir = tempfile::tempdir().unwrap();
        let store = orava_store::Store::open(dir.path()).unwrap();
        let peer_a = orava_sync::DeviceIdentity::generate().device_id();
        let peer_b = orava_sync::DeviceIdentity::generate().device_id();
        for (id, name) in [(peer_a, "peer-a"), (peer_b, "peer-b")] {
            store
                .upsert_device(DeviceRecord {
                    device_id: id,
                    name: name.into(),
                    platform: "test".into(),
                    trusted: true,
                    sync_mode: SyncMode::Both,
                    added_by: None,
                    added_hlc: None,
                    last_seen_ms: None,
                    last_direct_addrs: vec![],
                    last_relay_url: None,
                    manual_direct_addrs: vec![],
                })
                .await
                .unwrap();
        }
        let engine = orava_sync::SyncEngine::new(
            orava_sync::DeviceIdentity::generate(),
            "self",
            "test",
            store.clone(),
            Arc::default(),
            orava_sync::SyncConfig::default(),
        );

        let lease = engine.begin_device_removal(peer_a).unwrap();
        assert!(engine.is_removing(peer_a));
        // 同一设备在租约期间拒绝并发移除与配置/地址修改，而另一台设备不受影响。
        assert!(engine.begin_device_removal(peer_a).is_err());
        assert!(paired_device(&engine, peer_a).await.is_err());
        assert!(paired_device(&engine, peer_b).await.is_ok());

        // 租约异常丢弃（如密钥轮换失败）后自动清理状态，避免残留脏标记。
        drop(lease);
        assert!(!engine.is_removing(peer_a));
        assert!(paired_device(&engine, peer_a).await.is_ok());

        // 正常完成移除后数据库信任被撤销，且 peer_b 仍保持可信。
        let lease = engine.begin_device_removal(peer_a).unwrap();
        engine.finish_device_removal(lease, 10_000).await.unwrap();
        assert!(!engine.is_removing(peer_a));
        assert!(paired_device(&engine, peer_a).await.is_err());
        assert!(paired_device(&engine, peer_b).await.is_ok());
    }

    #[tokio::test]
    async fn removal_lease_belongs_to_one_engine() {
        let dir = tempfile::tempdir().unwrap();
        let store = orava_store::Store::open(dir.path()).unwrap();
        let engine = || {
            orava_sync::SyncEngine::new(
                orava_sync::DeviceIdentity::generate(),
                "self",
                "test",
                store.clone(),
                Arc::default(),
                orava_sync::SyncConfig::default(),
            )
        };
        let a = engine();
        let b = engine();
        let peer = orava_sync::DeviceIdentity::generate().device_id();
        let lease = a.begin_device_removal(peer).unwrap();
        assert!(b.finish_device_removal(lease, 10000).await.is_err());
        assert!(!a.is_removing(peer));
    }

    #[tokio::test]
    async fn online_revocation_releases_config_and_peer_slots_during_flush() {
        use orava_sync::{DeviceIdentity, MemoryNetwork, SyncConfig, SyncEngine};
        use std::time::Duration;
        let net = MemoryNetwork::new();
        let node = || {
            let dir = tempfile::tempdir().unwrap();
            let store = orava_store::Store::open(dir.path()).unwrap();
            let identity = DeviceIdentity::generate();
            let transport: Arc<dyn Transport> = net.register(identity.device_id(), store.clone());
            let engine = SyncEngine::new(
                identity,
                "peer",
                "test",
                store,
                Arc::default(),
                SyncConfig::default(),
            );
            (dir, engine, transport)
        };
        let (_a, a, ta) = node();
        let (_b, b, tb) = node();
        let (_c, c, _tc) = node();
        let peer = b.local_id();
        let other = c.local_id();
        a.record_device_added(b.local_device_info(), 1000)
            .await
            .unwrap();
        a.record_device_added(c.local_device_info(), 1001)
            .await
            .unwrap();
        b.record_device_added(a.local_device_info(), 1002)
            .await
            .unwrap();
        let outgoing = tb.connect(a.local_id()).await.unwrap();
        let incoming = ta.accept().await.unwrap();
        let local = a.clone();
        let left = tokio::spawn(async move { local.handle_session(incoming, ta, false).await });
        let right = tokio::spawn(async move { b.handle_session(outgoing, tb, true).await });
        tokio::time::timeout(Duration::from_secs(4), async {
            while a.peer_states().get(&peer) != Some(&PeerConnectionState::Live) {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap();
        let config = tokio::sync::Mutex::new(());
        let addresses = crate::sync_runtime::PeerAddressUpdates::default();
        let guard = config.lock().await;
        let previous_write = addresses.lock_peer(peer).await;
        let removal = revoke_peer(&a, peer, guard, async {
            assert!(a.is_removing(peer));
            assert!(config.try_lock().is_err());
            drop(previous_write);
            Ok(())
        });
        let concurrent = async {
            let _config = config.lock().await;
            assert!(a.is_removing(peer));
            let _other = addresses.lock_peer(other).await;
            let _target = addresses.lock_peer(peer).await;
            assert!(paired_device(&a, peer).await.is_err());
            a.store()
                .set_device_manual_addrs(other, vec!["10.0.0.2:5000".into()])
                .await
                .unwrap();
            assert!(a.is_removing(peer));
        };
        let (result, progress) = tokio::join!(
            tokio::time::timeout(Duration::from_secs(3), removal),
            tokio::time::timeout(Duration::from_millis(210), concurrent)
        );
        progress.unwrap();
        result.unwrap().unwrap();
        assert_eq!(
            paired_device(&a, other).await.unwrap().manual_direct_addrs,
            ["10.0.0.2:5000"]
        );
        left.abort();
        right.abort();
    }
}
