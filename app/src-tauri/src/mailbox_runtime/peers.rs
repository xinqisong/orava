//! 配置仅通过独立 ALPN 在当前可信设备间传递。重连转发保留原始 LWW 作者。
use super::*;

impl MailboxRuntime {
    async fn accepts_peer(&self, peer: DeviceId) -> Result<bool, MailboxError> {
        if peer == self.local_id() || self.inner.sync.engine.is_removing(peer) {
            return Ok(false);
        }
        let device = self.inner.store.get_device(peer).await?;
        Ok(device.is_some_and(|d| d.trusted && d.sync_mode != SyncMode::Off))
    }

    pub fn broadcast_config_to_trusted_peers(&self) {
        let runtime = self.clone();
        tauri::async_runtime::spawn(async move {
            let Ok(devices) = runtime.inner.store.list_devices().await else {
                tracing::warn!("cannot enumerate mailbox configuration peers");
                return;
            };
            for dev in devices {
                if dev.trusted
                    && dev.sync_mode != SyncMode::Off
                    && dev.device_id != runtime.local_id()
                {
                    runtime.push_config_to_peer_if_enabled(dev.device_id);
                }
            }
        });
    }

    pub fn push_config_to_peer_if_enabled(&self, peer: DeviceId) {
        let runtime = self.clone();
        tauri::async_runtime::spawn(async move {
            if let Err(err) = runtime.send_config(peer).await {
                tracing::warn!(
                    error_code = err.error_code(),
                    "mailbox configuration send failed"
                );
            }
        });
    }

    async fn send_config(&self, peer: DeviceId) -> Result<(), MailboxError> {
        let guard = self.lock_config().await;
        let settings = self.settings_snapshot();
        if !settings.mailbox_sync_config
            || !settings.mailbox_ever_synced_config
            || self.is_circuit_broken()
        {
            return Ok(());
        }
        let Some(raw) = settings.mailbox_config_hlc else {
            return Ok(());
        };
        let Some(transport) = self.inner.sync.current_transport() else {
            return Ok(());
        };
        if !self.accepts_peer(peer).await? {
            return Ok(());
        }
        let config_hlc = Hlc::from_i64(raw)
            .map_err(|_| MailboxError::InvalidConfig("invalid version".into()))?;
        let config = settings
            .to_mailbox_config()
            .ok_or_else(|| MailboxError::InvalidConfig("missing bucket".into()))?;
        let sender = self
            .config_sender()
            .await?
            .ok_or_else(|| MailboxError::Storage("missing author".into()))?;
        if sender != self.local_id() && !self.accepts_peer(sender).await? {
            return Ok(());
        }
        let credentials = self
            .load_committed_credentials()
            .await?
            .ok_or(MailboxError::AuthFailed)?;
        let crypto = MailboxCrypto::from_group_key(&self.inner.sync.current_group_key())?;
        let encoded = crypto
            .seal_config_envelope(&MailboxConfigPayload {
                enabled: settings.mailbox_enabled,
                config,
                credentials,
                config_hlc,
                sender,
            })?
            .encode()?;
        let mut generation = self.subscribe_engine();
        drop(guard);
        tokio::select! {
            biased;
            _ = generation.changed() => Ok(()),
            outcome = transport.send_config_envelope(peer, &encoded) => match outcome {
                Ok(orava_net::ConfigSendOutcome::Sent | orava_net::ConfigSendOutcome::Unsupported) => Ok(()),
                _ => Err(MailboxError::NetworkTransient("peer unavailable".into())),
            }
        }
    }

    pub async fn handle_inbound_config_envelope(&self, peer: DeviceId, bytes: Vec<u8>) {
        if let Err(err) = self.receive_config(peer, &bytes).await {
            tracing::warn!(
                error_code = err.error_code(),
                "rejected mailbox configuration"
            );
        }
    }

    async fn receive_config(&self, peer: DeviceId, bytes: &[u8]) -> Result<(), MailboxError> {
        let _guard = self.lock_config().await;
        let mut next = self.settings_snapshot();
        if !next.mailbox_sync_config || !self.accepts_peer(peer).await? {
            return Ok(());
        }
        let crypto = MailboxCrypto::from_group_key(&self.inner.sync.current_group_key())?;
        let payload = crypto.open_config_envelope(&MailboxConfigEnvelope::decode(bytes)?)?;
        if payload.sender != peer && !self.accepts_peer(payload.sender).await? {
            return Ok(());
        }
        let local = next
            .mailbox_config_hlc
            .map(Hlc::from_i64)
            .transpose()
            .map_err(|_| MailboxError::InvalidConfig("invalid local version".into()))?;
        if !should_accept_config_lww(
            local,
            self.config_sender().await?,
            payload.config_hlc,
            payload.sender,
        ) {
            return Ok(());
        }
        // 复用 HLC 的漂移上限，不能让远未来版本永久压制本机保存。
        HlcClock::default()
            .observe(payload.config_hlc, current_unix_ms())
            .map_err(|_| MailboxError::InvalidConfig("invalid remote version".into()))?;
        next.apply_mailbox_config(payload.config, payload.enabled, payload.config_hlc)?;
        next.mailbox_ever_synced_config = true;
        self.commit_config(
            next,
            CredentialChange::Replace(payload.credentials),
            Some(payload.sender),
        )
        .await
    }
}
