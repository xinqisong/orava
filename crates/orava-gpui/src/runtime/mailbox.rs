//! 信箱配置提交只走 Runtime 命令队列。网络探测和轮询独立运行，切换前取消旧任务。
use super::{Event, GpuiSettings, Runtime, SyncMode, cards, secrets};
use orava_core::{DeviceId, Hlc, compare_lww};
use orava_mailbox::{
    MailboxConfigEnvelope, MailboxConfigPayload, MailboxCredentials, MailboxCrypto,
};
use std::{
    sync::{Arc, PoisonError, atomic::Ordering},
    time::Duration,
};

fn newer(s: &GpuiSettings, version: Hlc, sender: DeviceId) -> bool {
    let Some((raw, id)) = &s.mailbox_version else {
        return true;
    };
    matches!((Hlc::from_i64(*raw),DeviceId::from_hex(id)),(Ok(last),Some(author)) if compare_lww(version,sender,last,author).is_gt())
}

async fn write_credentials(value: Option<MailboxCredentials>) -> bool {
    matches!(
        tokio::task::spawn_blocking(move || match value {
            Some(creds) => secrets::save_mailbox_credentials(&creds),
            None => secrets::clear_mailbox_credentials(),
        })
        .await,
        Ok(Ok(()))
    )
}

impl Runtime {
    pub(super) fn current_mailbox_epoch(&self) -> u64 {
        self.mailbox_epoch.load(Ordering::Acquire)
    }
    pub(super) fn advance_mailbox_epoch(&self) -> u64 {
        self.mailbox_epoch
            .fetch_add(1, Ordering::AcqRel)
            .wrapping_add(1)
    }

    pub(super) fn track_job(&self, job: tokio::task::JoinHandle<()>) {
        let mut jobs = self
            .mailbox_jobs
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        jobs.retain(|j| !j.is_finished());
        jobs.push(job);
    }
    pub(super) async fn cancel_mailbox_jobs(&self) {
        self.advance_mailbox_epoch();
        let jobs = std::mem::take(
            &mut *self
                .mailbox_jobs
                .lock()
                .unwrap_or_else(PoisonError::into_inner),
        );
        for job in &jobs {
            job.abort();
        }
        for job in jobs {
            let _ = job.await;
        }
    }

    pub(super) fn start_polling(
        self: &Arc<Self>,
        engine: orava_mailbox::MailboxEngine,
        seconds: u32,
    ) {
        let weak = Arc::downgrade(self);
        self.track_job(tokio::spawn(async move {
            loop {
                tokio::time::sleep(Duration::from_secs(seconds.max(30).into())).await;
                let Some(rt) = weak.upgrade() else {
                    break;
                };
                if !rt.settings_snapshot().sync_enabled {
                    continue;
                }
                if let Ok(Some(summary)) = engine.sync_auto(cards::now()).await
                    && (summary.pulled_ops > 0 || summary.downloaded_blobs > 0)
                {
                    let _ = rt.publish_cards().await;
                    rt.publish_storage_stats().await;
                }
                rt.publish_mailbox_status().await;
            }
        }));
    }

    fn stamp(&self, s: &mut GpuiSettings, incoming: Option<(Hlc, DeviceId)>) -> anyhow::Result<()> {
        let now = cards::now();
        let clock = self
            .capture
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clock
            .clone();
        let mut clock = clock.lock().unwrap_or_else(PoisonError::into_inner);
        let (hlc, id) = if let Some((hlc, author)) = incoming {
            clock.observe(hlc, now)?;
            (hlc, author)
        } else {
            if let Some((raw, _)) = s.mailbox_version
                && raw > clock.last().to_i64()
            {
                clock.observe(Hlc::from_i64(raw)?, now)?;
            }
            (clock.tick(now)?, self.sync_engine.local_id())
        };
        s.mailbox_version = Some((hlc.to_i64(), id.to_hex()));
        Ok(())
    }

    async fn trusted_peer(&self, peer: DeviceId) -> bool {
        self.sync_engine.local_id() != peer
            && !self.sync_engine.is_removing(peer)
            && self
                .store
                .get_device(peer)
                .await
                .ok()
                .flatten()
                .is_some_and(|d| d.trusted && d.sync_mode != SyncMode::Off)
    }

    pub(super) async fn receive_config(self: &Arc<Self>, peer: DeviceId, bytes: &[u8]) {
        let mut next = self.settings_snapshot();
        if !next.sync_enabled || !next.mailbox_sync_config || !self.trusted_peer(peer).await {
            return;
        }
        let key = self
            .group_key
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        let Ok(payload) = MailboxConfigEnvelope::decode(bytes)
            .and_then(|env| MailboxCrypto::from_group_key(&key)?.open_config_envelope(&env))
        else {
            return;
        };
        if payload.sender != peer
            || !newer(&next, payload.config_hlc, peer)
            || self
                .stamp(&mut next, Some((payload.config_hlc, peer)))
                .is_err()
        {
            return;
        }
        next.set_mailbox_config(payload.config);
        next.mailbox_enabled = payload.enabled;
        self.commit_mailbox(next, Some(payload.credentials), true)
            .await;
    }

    async fn send_config(&self, s: GpuiSettings, creds: MailboxCredentials) {
        if !s.mailbox_sync_config || !s.sync_enabled {
            return;
        }
        let Some((permit, transport)) = self
            .transport
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
        else {
            return;
        };
        let Some(config) = s.to_mailbox_config() else {
            return;
        };
        let Some((raw, author)) = s.mailbox_version else {
            return;
        };
        let sender = self.sync_engine.local_id();
        if author != sender.to_hex() {
            return;
        }
        let Ok(config_hlc) = Hlc::from_i64(raw) else {
            return;
        };
        let key = self
            .group_key
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        let Ok(bytes) = MailboxCrypto::from_group_key(&key)
            .and_then(|c| {
                c.seal_config_envelope(&MailboxConfigPayload {
                    enabled: s.mailbox_enabled,
                    config,
                    credentials: creds,
                    config_hlc,
                    sender,
                })
            })
            .and_then(|env| env.encode())
        else {
            return;
        };
        if let Ok(peers) = self.store.list_devices().await {
            for device in peers {
                if self.trusted_peer(device.device_id).await && permit.is_current() {
                    let _ = transport
                        .send_config_envelope(device.device_id, &bytes)
                        .await;
                }
            }
        }
    }

    pub(super) async fn commit_mailbox(
        self: &Arc<Self>,
        mut next: GpuiSettings,
        replacement: Option<MailboxCredentials>,
        remote: bool,
    ) {
        let fail = || self.emit(Event::MailboxAction(Err("mailbox_storage_error".into())));
        if !remote && self.stamp(&mut next, None).is_err() {
            return fail();
        }
        let Ok(Ok(previous)) = tokio::task::spawn_blocking(secrets::load_mailbox_credentials).await
        else {
            return fail();
        };
        let clear = next.mailbox_bucket.is_none();
        let changed = clear || replacement.is_some();
        let active = replacement.clone().or_else(|| previous.clone());
        if next.mailbox_enabled && active.is_none() {
            return fail();
        }
        if changed && !write_credentials(replacement).await {
            return fail();
        }
        if !self.save_settings(next.clone()).await {
            if changed && !write_credentials(previous).await {
                tracing::warn!("failed to restore isolated mailbox credentials");
            }
            return fail();
        }
        self.rebuild_mailbox_engine().await;
        let en = next.is_english();
        let message = if clear {
            crate::settings::tr(en, "已清除信箱凭据", "Mailbox credentials cleared")
        } else if next.mailbox_enabled {
            crate::settings::tr(en, "已启用离线加密信箱", "Encrypted mailbox enabled")
        } else {
            crate::settings::tr(en, "已关闭离线加密信箱", "Encrypted mailbox disabled")
        };
        self.emit(Event::MailboxAction(Ok(message.into())));
        if !remote
            && next.mailbox_sync_config
            && let Some(creds) = active
        {
            let this = self.clone();
            self.track_job(tokio::spawn(async move {
                this.send_config(next, creds).await;
            }));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn config_version_rejects_replay_and_persists_no_credentials() -> anyhow::Result<()> {
        let id = DeviceId::from_bytes([3; 32]);
        let hlc = Hlc::new(42, 0)?;
        let payload = MailboxConfigPayload {
            sender: id,
            config_hlc: hlc,
            enabled: true,
            config: orava_mailbox::MailboxConfig::cloudflare_r2("a".repeat(32), "test-bucket"),
            credentials: MailboxCredentials::new("TEST-ACCESS-KEY", "TEST-SECRET-KEY"),
        };
        let crypto = MailboxCrypto::from_group_key(&orava_sync::GroupKey::generate())?;
        let bytes = crypto.seal_config_envelope(&payload)?.encode()?;
        let received = crypto.open_config_envelope(&MailboxConfigEnvelope::decode(&bytes)?)?;
        let mut s = GpuiSettings::default();
        s.set_mailbox_config(received.config);
        s.mailbox_version = Some((hlc.to_i64(), id.to_hex()));
        assert!(!newer(&s, hlc, id));
        assert!(newer(&s, Hlc::new(43, 0)?, id));
        let raw = serde_json::to_string(&s)?;
        assert!(
            !raw.contains("TEST-")
                && !raw.contains("accessKeyId")
                && !raw.contains("secretAccessKey")
        );
        Ok(())
    }
}
