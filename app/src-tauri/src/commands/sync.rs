//! 跨设备同步与配对相关的 IPC Command。

use std::sync::Arc;

use orava_core::DeviceId;
use orava_store::SyncMode;
use orava_sync::{GroupKey, PairingInvite, PeerConnectionState, Transport};
use serde::{Deserialize, Serialize};
use specta::Type;
use tauri::{AppHandle, Emitter, State};

use crate::error::IpcError;
use crate::state::{AppState, current_unix_ms};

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
}

#[derive(Debug, Clone, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct SyncStatusDto {
    pub enabled: bool,
    pub universal_clipboard: bool,
    pub transport_ready: bool,
    pub local_device_id: String,
    pub device_name: String,
    pub online_count: u32,
    pub devices: Vec<SyncDeviceDto>,
}

#[derive(Debug, Clone, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct PairingInviteDto {
    pub token: String,
    pub expires_at_ms: f64,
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
        .map_err(|e| IpcError::Storage(e.to_string()))?;

    let mut online_count = 0u32;
    let mut devices = Vec::new();
    for rec in records {
        if rec.device_id == local_info.device_id || !rec.trusted {
            continue;
        }
        let st = peer_states
            .get(&rec.device_id)
            .copied()
            .unwrap_or(PeerConnectionState::Idle);
        if st == PeerConnectionState::Live {
            online_count = online_count.saturating_add(1);
        }
        devices.push(SyncDeviceDto {
            device_id: rec.device_id.to_hex(),
            name: rec.name,
            platform: rec.platform,
            trusted: rec.trusted,
            sync_mode: rec.sync_mode.into(),
            state: st.into(),
            last_seen_ms: rec.last_seen_ms.map(|v| v as f64),
        });
    }

    Ok(SyncStatusDto {
        enabled: cfg.enabled,
        universal_clipboard: cfg.universal_clipboard,
        transport_ready: state.sync.current_transport().is_some(),
        local_device_id: local_info.device_id.to_hex(),
        device_name: local_info.name,
        online_count,
        devices,
    })
}

/// 生成一次性 5 分钟有效配对邀请码（含本机公钥、直连地址、中继 URL 与 128-bit 随机秘钥）。
#[tauri::command]
pub async fn sync_create_invite(state: State<'_, AppState>) -> Result<PairingInviteDto, IpcError> {
    let transport = state
        .sync
        .current_transport()
        .ok_or_else(|| IpcError::Platform("P2P sync transport is still starting".to_owned()))?;

    // 短暂等待中继上线（最多 2 秒），未上线也可直接用局域网地址配对
    let _ = tokio::time::timeout(std::time::Duration::from_secs(2), transport.wait_online()).await;

    let engine = state.sync.engine.clone();
    let local_info = engine.local_device_info();
    let group_key = state.sync.current_group_key();
    let now_ms = current_unix_ms();

    let invite = transport.create_pairing_invite(
        local_info,
        group_key,
        now_ms,
        Arc::new(move |joiner| {
            let eng = engine.clone();
            Box::pin(async move {
                eng.record_device_added(joiner, current_unix_ms()).await?;
                Ok(())
            })
        }),
    );

    let token = invite
        .encode_token()
        .map_err(|e| IpcError::Internal(e.to_string()))?;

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
    if token.trim().is_empty() || token.len() > 8_192 {
        return Err(IpcError::InvalidArgument(
            "invalid pairing token".to_owned(),
        ));
    }
    let invite = PairingInvite::decode_token(&token)
        .map_err(|e| IpcError::InvalidArgument(e.to_string()))?;
    if invite.is_expired(current_unix_ms()) {
        return Err(IpcError::InvalidArgument(
            "pairing invite has expired".to_owned(),
        ));
    }
    if invite.node_id == state.sync.engine.local_id() {
        return Err(IpcError::InvalidArgument(
            "cannot pair a device with itself".to_owned(),
        ));
    }

    let transport = state
        .sync
        .current_transport()
        .ok_or_else(|| IpcError::Platform("P2P sync transport is still starting".to_owned()))?;

    let local_info = state.sync.engine.local_device_info();
    let paired = transport
        .pair_with_invite(&invite, local_info)
        .await
        .map_err(|e| IpcError::Platform(e.to_string()))?;

    // 保存邀请方下发的 256-bit 设备组密钥到系统钥匙串
    state.sync.replace_group_key(paired.group_key);

    let inviter = paired.inviter;
    state
        .sync
        .engine
        .record_device_added(inviter.clone(), current_unix_ms())
        .await
        .map_err(|e| IpcError::Storage(e.to_string()))?;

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
    state
        .store
        .set_device_sync_mode(peer, mode.into())
        .await
        .map_err(|e| IpcError::Storage(e.to_string()))?;
    state.sync.engine.notify_peer_discovered();
    let _ = app.emit("sync_changed", ());
    Ok(())
}

/// 移除一台已配对设备，广播签名的 `DeviceRemoved` Op 并轮换本机设备组密钥（sync-design.md §3.3）。
#[tauri::command]
pub async fn sync_remove_device(
    app: AppHandle,
    state: State<'_, AppState>,
    device_id: String,
) -> Result<(), IpcError> {
    let peer = DeviceId::from_hex(&device_id)
        .ok_or_else(|| IpcError::InvalidArgument("invalid deviceId".to_owned()))?;
    state
        .sync
        .engine
        .record_device_removed(peer, current_unix_ms())
        .await
        .map_err(|e| IpcError::Storage(e.to_string()))?;
    state.sync.replace_group_key(GroupKey::generate());
    let _ = app.emit("sync_changed", ());
    Ok(())
}

/// 立即向所有已信任设备触发一次差量同步，返回本次成功同步的对端数量。
#[tauri::command]
pub async fn sync_now(state: State<'_, AppState>) -> Result<u32, IpcError> {
    let transport = state
        .sync
        .current_transport()
        .ok_or_else(|| IpcError::Platform("P2P sync transport is still starting".to_owned()))?;

    state.sync.engine.notify_peer_discovered();
    let devices = state
        .store
        .list_devices()
        .await
        .map_err(|e| IpcError::Storage(e.to_string()))?;

    let dyn_tr: Arc<dyn Transport> = transport;
    let local_id = state.sync.engine.local_id();
    let mut synced_peers = 0u32;

    for dev in devices {
        if !dev.trusted || dev.sync_mode == SyncMode::Off || dev.device_id == local_id {
            continue;
        }
        if state
            .sync
            .engine
            .sync_once_with_peer(Arc::clone(&dyn_tr), dev.device_id)
            .await
            .is_ok()
        {
            synced_peers = synced_peers.saturating_add(1);
        }
    }

    Ok(synced_peers)
}
