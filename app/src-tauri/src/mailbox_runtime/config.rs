//! 本地与远端共用的配置提交路径。锁顺序固定为配置锁 → 通用设置写锁。
//! 网络探针在锁外运行，返回后必须再次核对引擎代次。
use super::*;
use orava_mailbox::MailboxError;

const PENDING: &str = "keyring-update-pending";

pub(crate) enum CredentialChange {
    Keep,
    Replace(MailboxCredentials),
    Clear,
}

impl AppSettings {
    pub(crate) fn apply_mailbox_config(
        &mut self,
        config: MailboxConfig,
        enabled: bool,
        hlc: Hlc,
    ) -> Result<(), MailboxError> {
        config.validate()?;
        self.mailbox_prefix = config.normalized_prefix()?;
        self.mailbox_region = config.effective_region()?;
        self.mailbox_enabled = enabled;
        self.mailbox_provider = config.provider.into();
        self.mailbox_account_id = config.account_id;
        self.mailbox_endpoint = config.endpoint;
        self.mailbox_bucket = Some(config.bucket);
        self.mailbox_path_style = config.path_style;
        self.mailbox_retention_days = config.retention_days;
        self.mailbox_config_hlc = Some(hlc.to_i64());
        Ok(())
    }
}

fn storage_error() -> MailboxError {
    MailboxError::Storage("mailbox configuration unavailable".into())
}

async fn read_credentials(is_dev: bool) -> Result<Option<MailboxCredentials>, MailboxError> {
    tokio::task::spawn_blocking(move || secrets::load_mailbox_credentials(is_dev))
        .await
        .map_err(|_| storage_error())?
        .map_err(|_| storage_error())
}

async fn write_credentials(
    is_dev: bool,
    value: Option<MailboxCredentials>,
) -> Result<(), MailboxError> {
    tokio::task::spawn_blocking(move || match value {
        Some(creds) => secrets::save_mailbox_credentials(is_dev, &creds),
        None => secrets::clear_mailbox_credentials(is_dev),
    })
    .await
    .map_err(|_| storage_error())?
    .map_err(|_| storage_error())
}

fn sender_from_disk(value: &str) -> Result<Option<DeviceId>, MailboxError> {
    if value.is_empty() {
        return Ok(None);
    }
    DeviceId::from_hex(value)
        .map(Some)
        .ok_or_else(storage_error)
}

pub(crate) fn next_hlc(previous: Option<i64>, now: u64) -> Result<Hlc, MailboxError> {
    // 独立版本仅依赖已提交的配置，重启或系统时钟回拨也不能让它倒退。
    let last = previous
        .map(Hlc::from_i64)
        .transpose()
        .map_err(|_| storage_error())?
        .unwrap_or_default();
    HlcClock::new(last).tick(now).map_err(|_| storage_error())
}

impl MailboxRuntime {
    pub(crate) async fn lock_config(&self) -> tokio::sync::MutexGuard<'_, ()> {
        self.inner.cfg_apply_lock.lock().await
    }

    pub(crate) fn settings_snapshot(&self) -> AppSettings {
        self.inner
            .settings
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    async fn sender_raw(&self) -> Result<String, MailboxError> {
        self.inner
            .store
            .get_setting(SETTING_MAILBOX_CONFIG_SENDER)
            .await
            .map(|s| s.unwrap_or_default())
            .map_err(|_| storage_error())
    }

    pub(super) async fn config_sender(&self) -> Result<Option<DeviceId>, MailboxError> {
        sender_from_disk(&self.sender_raw().await?)
    }

    pub(crate) async fn load_committed_credentials(
        &self,
    ) -> Result<Option<MailboxCredentials>, MailboxError> {
        self.config_sender().await?;
        read_credentials(self.is_dev()).await
    }

    /// 所有调用方持有配置锁（`cfg_apply_lock`）。SQLite 和系统钥匙串没有共享事务，先写不含密钥的
    /// 意向标记，失败时补偿回滚。若中途崩溃，旧配置不能复用或外发新凭据。
    ///
    /// 锁拆分约束：慢速钥匙串读写、失败回滚与引擎重建均在配置锁内、通用设置写锁（`hotkey::Runtime::writer`）
    /// 之外执行；仅在合并最新 `AppSettings` 快照并原子落库 `set_settings_pair` 的最小临界区持有通用写锁，
    /// 保持固定锁顺序 `cfg_apply_lock → writer`，避免阻塞并发的通用设置修改与托盘操作。
    pub(crate) async fn commit_config(
        &self,
        draft: AppSettings,
        change: CredentialChange,
        sender: Option<DeviceId>,
    ) -> Result<(), MailboxError> {
        let writer = self
            .inner
            .app
            .try_state::<hotkey::Runtime>()
            .ok_or_else(storage_error)?;
        let old_sender = self.sender_raw().await?;
        if matches!(change, CredentialChange::Keep) && old_sender == PENDING && sender.is_some() {
            return Err(storage_error());
        }
        let new_sender = if matches!(change, CredentialChange::Clear) {
            String::new()
        } else {
            sender
                .map(|s| s.to_hex())
                .unwrap_or_else(|| old_sender.clone())
        };
        let store = &self.inner.store;
        let cred_changed = !matches!(change, CredentialChange::Keep);
        let mutation = match change {
            CredentialChange::Keep => None,
            CredentialChange::Replace(c) => Some(Some(c)),
            CredentialChange::Clear => Some(None),
        };
        // 1. 慢速钥匙串 IO 在 cfg_apply_lock 内、全局 writer 锁外执行，不阻塞并发 settings_patch。
        let rollback = if let Some(value) = mutation {
            let old = read_credentials(self.is_dev()).await?;
            store
                .set_setting(SETTING_MAILBOX_CONFIG_SENDER, PENDING)
                .await
                .map_err(|_| storage_error())?;
            if let Err(err) = write_credentials(self.is_dev(), value.clone()).await {
                tracing::warn!("mailbox keyring update failed");
                if store
                    .set_setting(SETTING_MAILBOX_CONFIG_SENDER, &old_sender)
                    .await
                    .is_err()
                {
                    self.set_init_error("mailbox_storage_error");
                }
                return Err(err);
            }
            Some((old, value.is_some()))
        } else {
            None
        };

        // 2. 最小临界区持有全局设置写锁：基于最新快照合并信箱字段并原子提交 SQLite + 内存快照。
        let commit_result = {
            let _writer = writer.writer.lock().await;
            let mut next = self.settings_snapshot();
            let rebuild = next.mailbox_enabled != draft.mailbox_enabled
                || next.mailbox_config_hlc != draft.mailbox_config_hlc
                || cred_changed;
            next.copy_mailbox_from(&draft);
            let json = serde_json::to_string(&next).map_err(|_| storage_error());
            match json {
                Ok(json) => {
                    match store
                        .set_settings_pair(
                            SETTINGS_KEY,
                            &json,
                            SETTING_MAILBOX_CONFIG_SENDER,
                            &new_sender,
                        )
                        .await
                    {
                        Ok(()) => {
                            if let Some((_, present)) = &rollback {
                                self.set_credentials_known(*present);
                            }
                            *self
                                .inner
                                .settings
                                .write()
                                .unwrap_or_else(std::sync::PoisonError::into_inner) = next;
                            Ok(rebuild)
                        }
                        Err(_) => Err(storage_error()),
                    }
                }
                Err(err) => Err(err),
            }
        };

        // 3. 通用写锁已释放：若 SQLite 事务失败则执行钥匙串补偿回滚；成功则重建信箱引擎并广播事件。
        let rebuild = match commit_result {
            Ok(rebuild) => rebuild,
            Err(err) => {
                tracing::warn!("mailbox settings transaction failed");
                if let Some((old, _)) = rollback
                    && (write_credentials(self.is_dev(), old).await.is_err()
                        || store
                            .set_setting(SETTING_MAILBOX_CONFIG_SENDER, &old_sender)
                            .await
                            .is_err())
                {
                    tracing::warn!(
                        "mailbox credential rollback incomplete, blocking credential reuse"
                    );
                    self.set_init_error("mailbox_storage_error");
                }
                return Err(err);
            }
        };

        if rebuild {
            self.rebuild_engine().await;
        } else {
            self.inner.engine.send_modify(|_| {});
        }
        // 通用补丁可能在重建期间已经发出更新。在读锁内选取并广播当前快照，
        // 避免晚到的旧事件重新打开已经关闭的敏感预览。
        notify_current_settings(&self.inner.settings, |latest| {
            if self.inner.app.emit("settings_changed", latest).is_err() {
                tracing::warn!("failed to notify settings change");
            }
        });
        self.emit_status_changed();
        Ok(())
    }
}

fn notify_current_settings(settings: &RwLock<AppSettings>, notify: impl FnOnce(&AppSettings)) {
    let latest = settings
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    notify(&latest);
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn pending_or_corrupt_sender_never_allows_credential_reuse() {
        assert!(sender_from_disk(PENDING).is_err());
        assert!(sender_from_disk("broken").is_err());
        let peer = DeviceId::from_bytes([42; 32]);
        assert_eq!(sender_from_disk(&peer.to_hex()).unwrap(), Some(peer));
    }

    #[test]
    fn next_version_survives_restart_and_clock_rollback() {
        let old = Hlc::new(1_800_000_000_000, 34).unwrap();
        let next = next_hlc(Some(old.to_i64()), 1_799_999_999_998).unwrap();
        assert!(next > old);
        assert!(next_hlc(Some(i64::MAX), 1).is_err());
    }

    #[test]
    fn rebuild_notification_preserves_newer_general_patch() {
        let settings = RwLock::new(AppSettings {
            mailbox_config_hlc: Some(42),
            show_sensitive_previews: true,
            ..Default::default()
        });
        settings.write().unwrap().show_sensitive_previews = false;
        notify_current_settings(&settings, |latest| {
            assert_eq!(latest.mailbox_config_hlc, Some(42));
            assert!(!latest.show_sensitive_previews);
        });
    }
}
