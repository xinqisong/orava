//! 离线加密信箱（Cloudflare R2 / 自定义 S3）IPC Command（规格 §7.3、§7.4）。
//!
//! 安全约束：
//! - 凭据仅存于系统钥匙串，绝不写入 `settings.json` / `orava.db` / 日志或回传前端；
//! - 启用信箱或改动连接参数/凭据时强制先通过公网 HTTPS 校验与 `test_connection()` 探针（保护 1）。

use std::fmt;

use orava_mailbox::{MailboxConfig, MailboxCredentials, MailboxError};
use serde::{Deserialize, Serialize};
use specta::Type;
use tauri::{AppHandle, Emitter, Manager, State};
use zeroize::Zeroize;

use crate::error::IpcError;
use crate::hotkey;
use crate::mailbox_runtime::{
    MailboxStatusDto, MailboxSyncSummaryDto, SETTING_MAILBOX_CONFIG_SENDER,
};
use crate::secrets;
use crate::state::{
    ALLOWED_AUTO_FETCH_IMAGE_MAX_MB, ALLOWED_MAILBOX_POLL_INTERVAL_SECS,
    ALLOWED_MAILBOX_RETENTION_DAYS, AppSettings, AppState, DEFAULT_AUTO_FETCH_IMAGE_MAX_MB,
    MailboxProviderSetting, SETTINGS_KEY, current_unix_ms,
};

/// `mailbox_test_connection` 入参：支持留空凭据以复用系统钥匙串已有凭据。
#[derive(Clone, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct MailboxConfigInput {
    pub provider: MailboxProviderSetting,
    pub account_id: Option<String>,
    pub endpoint: Option<String>,
    pub region: String,
    pub bucket: String,
    pub prefix: String,
    pub path_style: bool,
    pub retention_days: u16,
    pub access_key_id: Option<String>,
    pub secret_access_key: Option<String>,
}

impl fmt::Debug for MailboxConfigInput {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MailboxConfigInput")
            .field("provider", &self.provider)
            .field("bucket", &self.bucket)
            .field("prefix", &self.prefix)
            .field("path_style", &self.path_style)
            .field("retention_days", &self.retention_days)
            .field("access_key_id", &"<redacted>")
            .field("secret_access_key", &"<redacted>")
            .finish()
    }
}

impl Drop for MailboxConfigInput {
    fn drop(&mut self) {
        if let Some(s) = self.access_key_id.as_mut() {
            s.zeroize();
        }
        if let Some(s) = self.secret_access_key.as_mut() {
            s.zeroize();
        }
    }
}

/// `mailbox_test_connection` 返回结果（对应规格 §7.3）。
#[derive(Debug, Clone, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct MailboxTestResultDto {
    pub ok: bool,
    pub latency_ms: Option<u32>,
    pub error_code: Option<String>,
}

/// `mailbox_save_config` 入参（对应规格 §7.3）。
#[derive(Clone, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct MailboxSaveInput {
    pub enabled: bool,
    pub provider: MailboxProviderSetting,
    pub account_id: Option<String>,
    pub endpoint: Option<String>,
    pub region: String,
    pub bucket: Option<String>,
    pub prefix: String,
    pub path_style: bool,
    pub retention_days: u16,
    pub poll_interval_secs: u32,
    pub sync_config: bool,
    pub access_key_id: Option<String>,
    pub secret_access_key: Option<String>,
    #[serde(default)]
    pub clear_credentials: bool,
}

impl fmt::Debug for MailboxSaveInput {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MailboxSaveInput")
            .field("enabled", &self.enabled)
            .field("provider", &self.provider)
            .field("bucket", &self.bucket)
            .field("prefix", &self.prefix)
            .field("path_style", &self.path_style)
            .field("retention_days", &self.retention_days)
            .field("poll_interval_secs", &self.poll_interval_secs)
            .field("sync_config", &self.sync_config)
            .field("clear_credentials", &self.clear_credentials)
            .field("access_key_id", &"<redacted>")
            .field("secret_access_key", &"<redacted>")
            .finish()
    }
}

impl Drop for MailboxSaveInput {
    fn drop(&mut self) {
        if let Some(s) = self.access_key_id.as_mut() {
            s.zeroize();
        }
        if let Some(s) = self.secret_access_key.as_mut() {
            s.zeroize();
        }
    }
}

fn clean_opt(raw: Option<&str>) -> Option<String> {
    raw.map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

fn auto_fetch_max_bytes_from_settings(settings: &AppSettings) -> u64 {
    let mb = if ALLOWED_AUTO_FETCH_IMAGE_MAX_MB.contains(&settings.auto_fetch_image_max_mb) {
        settings.auto_fetch_image_max_mb
    } else {
        DEFAULT_AUTO_FETCH_IMAGE_MAX_MB
    };
    u64::from(mb) * 1024 * 1024
}

fn resolve_supplied_credentials(
    access_key_id: Option<&str>,
    secret_access_key: Option<&str>,
) -> Result<Option<MailboxCredentials>, MailboxError> {
    let ak = clean_opt(access_key_id);
    let sk = clean_opt(secret_access_key);
    match (ak, sk) {
        (Some(ak), Some(sk)) => {
            let creds = MailboxCredentials::new(ak, sk);
            creds.validate()?;
            Ok(Some(creds))
        }
        (None, None) => Ok(None),
        _ => Err(MailboxError::InvalidConfig(
            "both accessKeyId and secretAccessKey must be provided together".into(),
        )),
    }
}

async fn resolve_effective_credentials(
    is_dev: bool,
    access_key_id: Option<&str>,
    secret_access_key: Option<&str>,
) -> Result<(MailboxCredentials, bool), MailboxError> {
    if let Some(supplied) = resolve_supplied_credentials(access_key_id, secret_access_key)? {
        return Ok((supplied, true));
    }
    let stored = tokio::task::spawn_blocking(move || secrets::load_mailbox_credentials(is_dev))
        .await
        .map_err(|_| MailboxError::Storage("keyring task failed".into()))?
        .map_err(|_| MailboxError::Storage("keyring read failed".into()))?;
    match stored {
        Some(creds) => {
            creds.validate()?;
            Ok((creds, false))
        }
        None => Err(MailboxError::InvalidConfig(
            "mailbox credentials are required".into(),
        )),
    }
}

struct RawMailboxConfigFields<'a> {
    provider: MailboxProviderSetting,
    account_id: Option<&'a str>,
    endpoint: Option<&'a str>,
    region: &'a str,
    bucket: Option<&'a str>,
    prefix: &'a str,
    path_style: bool,
    retention_days: u16,
    auto_fetch_blob_max_bytes: u64,
}

fn build_validated_config(
    fields: RawMailboxConfigFields<'_>,
) -> Result<MailboxConfig, MailboxError> {
    let bucket_clean = clean_opt(fields.bucket)
        .ok_or_else(|| MailboxError::InvalidConfig("bucket is required".into()))?;
    let cfg = MailboxConfig {
        provider: fields.provider.into(),
        account_id: clean_opt(fields.account_id),
        endpoint: clean_opt(fields.endpoint),
        region: fields.region.trim().to_owned(),
        bucket: bucket_clean,
        prefix: fields.prefix.trim().to_owned(),
        path_style: fields.path_style,
        retention_days: fields.retention_days,
        auto_fetch_blob_max_bytes: fields.auto_fetch_blob_max_bytes,
    };
    cfg.validate()?;
    Ok(cfg)
}

pub(crate) fn needs_connection_probe(
    prev: &AppSettings,
    next_cfg: &MailboxConfig,
    new_credentials_supplied: bool,
    next_sync_config: bool,
    currently_circuit_broken: bool,
    has_active_engine: bool,
) -> bool {
    if !prev.mailbox_enabled
        || new_credentials_supplied
        || currently_circuit_broken
        || !has_active_engine
    {
        return true;
    }
    if !prev.mailbox_sync_config && next_sync_config {
        return true;
    }
    let prev_prefix = prev
        .to_mailbox_config()
        .and_then(|c| c.normalized_prefix().ok())
        .unwrap_or_else(|| prev.mailbox_prefix.clone());
    let next_prefix = next_cfg
        .normalized_prefix()
        .unwrap_or_else(|_| next_cfg.prefix.clone());
    let prev_region = prev
        .to_mailbox_config()
        .and_then(|c| c.effective_region().ok())
        .unwrap_or_else(|| prev.mailbox_region.clone());
    let next_region = next_cfg
        .effective_region()
        .unwrap_or_else(|_| next_cfg.region.clone());

    prev.mailbox_provider != MailboxProviderSetting::from(next_cfg.provider)
        || prev.mailbox_account_id != next_cfg.account_id
        || prev.mailbox_endpoint != next_cfg.endpoint
        || prev_region != next_region
        || prev.mailbox_bucket.as_deref() != Some(next_cfg.bucket.as_str())
        || prev_prefix != next_prefix
        || prev.mailbox_path_style != next_cfg.path_style
}

fn map_mailbox_ipc_error(err: MailboxError) -> IpcError {
    let code = err.error_code().to_owned();
    match err {
        MailboxError::InvalidConfig(_) => IpcError::InvalidArgument(code),
        MailboxError::Storage(_) => IpcError::Storage(code),
        _ => IpcError::Platform(code),
    }
}

/// 校验公网 HTTPS 与字段合法性，执行 `PUT → GET → 校验 → DELETE` 连接探针并返回耗时，不持久化配置。
#[tauri::command]
pub async fn mailbox_test_connection(
    state: State<'_, AppState>,
    input: MailboxConfigInput,
) -> Result<MailboxTestResultDto, IpcError> {
    let auto_fetch_bytes = {
        let guard = state
            .settings
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        auto_fetch_max_bytes_from_settings(&guard)
    };

    let config = match build_validated_config(RawMailboxConfigFields {
        provider: input.provider,
        account_id: input.account_id.as_deref(),
        endpoint: input.endpoint.as_deref(),
        region: &input.region,
        bucket: Some(input.bucket.as_str()),
        prefix: &input.prefix,
        path_style: input.path_style,
        retention_days: input.retention_days,
        auto_fetch_blob_max_bytes: auto_fetch_bytes,
    }) {
        Ok(cfg) => cfg,
        Err(err) => {
            return Ok(MailboxTestResultDto {
                ok: false,
                latency_ms: None,
                error_code: Some(err.error_code().to_owned()),
            });
        }
    };

    let (creds, _) = match resolve_effective_credentials(
        state.mailbox.is_dev(),
        input.access_key_id.as_deref(),
        input.secret_access_key.as_deref(),
    )
    .await
    {
        Ok(pair) => pair,
        Err(err) => {
            return Ok(MailboxTestResultDto {
                ok: false,
                latency_ms: None,
                error_code: Some(err.error_code().to_owned()),
            });
        }
    };

    match state.mailbox.test_connection_ephemeral(config, creds).await {
        Ok(latency_ms) => Ok(MailboxTestResultDto {
            ok: true,
            latency_ms: Some(u32::try_from(latency_ms).unwrap_or(u32::MAX)),
            error_code: None,
        }),
        Err(err) => Ok(MailboxTestResultDto {
            ok: false,
            latency_ms: None,
            error_code: Some(err.error_code().to_owned()),
        }),
    }
}

/// 保存并启用/关闭离线加密信箱，或清除系统钥匙串凭据。
///
/// 严格执行路线 A 保护 1（先测通再同步）与保护 3（单机退出开关）。
#[tauri::command]
pub async fn mailbox_save_config(
    app: AppHandle,
    state: State<'_, AppState>,
    input: MailboxSaveInput,
) -> Result<MailboxStatusDto, IpcError> {
    if !ALLOWED_MAILBOX_RETENTION_DAYS.contains(&input.retention_days)
        || !ALLOWED_MAILBOX_POLL_INTERVAL_SECS.contains(&input.poll_interval_secs)
    {
        return Err(IpcError::InvalidArgument(
            "mailbox_invalid_config".to_owned(),
        ));
    }

    let is_dev = state.mailbox.is_dev();

    // 路径 A：清除凭据并关闭信箱（保留 mailboxEverSyncedConfig 粘性标志，确保移除设备仍提醒轮换 Token）
    if input.clear_credentials {
        let runtime = app.state::<hotkey::Runtime>();
        let _writer = runtime.writer.lock().await;

        tokio::task::spawn_blocking(move || secrets::clear_mailbox_credentials(is_dev))
            .await
            .map_err(|_| IpcError::Storage("mailbox_storage_error".to_owned()))?
            .map_err(|_| IpcError::Storage("mailbox_storage_error".to_owned()))?;
        state.mailbox.set_credentials_known(false);

        let prev = state
            .settings
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        let next = AppSettings {
            mailbox_enabled: false,
            mailbox_account_id: None,
            mailbox_endpoint: None,
            mailbox_bucket: None,
            mailbox_config_hlc: None,
            mailbox_ever_synced_config: prev.mailbox_ever_synced_config,
            ..prev
        };
        let json = serde_json::to_string(&next)
            .map_err(|_| IpcError::Internal("failed to encode settings".to_owned()))?;
        state
            .store
            .set_setting(SETTINGS_KEY, &json)
            .await
            .map_err(|_| IpcError::Storage("mailbox_storage_error".to_owned()))?;
        let _ = state
            .store
            .set_setting(SETTING_MAILBOX_CONFIG_SENDER, "")
            .await;

        {
            let mut guard = state
                .settings
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            *guard = next.clone();
        }
        drop(_writer);

        state.mailbox.rebuild_engine().await;
        let _ = app.emit("settings_changed", &next);
        state.mailbox.emit_status_changed();
        return Ok(state.mailbox.status().await);
    }

    // 路径 B：关闭信箱（保留已保存凭据以便重新启用；若开启配置同步且此前已测通则同步关闭态）
    if !input.enabled {
        let runtime = app.state::<hotkey::Runtime>();
        let _writer = runtime.writer.lock().await;

        let prev = state
            .settings
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        let mut next = AppSettings {
            mailbox_enabled: false,
            mailbox_provider: input.provider,
            mailbox_account_id: clean_opt(input.account_id.as_deref()),
            mailbox_endpoint: clean_opt(input.endpoint.as_deref()),
            mailbox_region: if input.region.trim().is_empty() {
                "auto".to_owned()
            } else {
                input.region.trim().to_owned()
            },
            mailbox_bucket: clean_opt(input.bucket.as_deref()),
            mailbox_prefix: input.prefix.trim().to_owned(),
            mailbox_path_style: input.path_style,
            mailbox_retention_days: input.retention_days,
            mailbox_poll_interval_secs: input.poll_interval_secs,
            mailbox_sync_config: input.sync_config,
            mailbox_ever_synced_config: prev.mailbox_ever_synced_config,
            ..prev.clone()
        };

        let should_broadcast_disable = input.sync_config
            && prev.mailbox_enabled
            && prev.mailbox_config_hlc.is_some()
            && next
                .to_mailbox_config()
                .is_some_and(|c| c.validate().is_ok());
        if should_broadcast_disable {
            let hlc = {
                let mut ctx = state
                    .capture_ctx
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                ctx.clock
                    .tick(current_unix_ms())
                    .map_err(|_| IpcError::Internal("clock tick failed".to_owned()))?
            };
            next.mailbox_config_hlc = Some(hlc.to_i64());
            next.mailbox_ever_synced_config = true;
        }

        let json = serde_json::to_string(&next)
            .map_err(|_| IpcError::Internal("failed to encode settings".to_owned()))?;
        state
            .store
            .set_setting(SETTINGS_KEY, &json)
            .await
            .map_err(|_| IpcError::Storage("mailbox_storage_error".to_owned()))?;
        if should_broadcast_disable {
            let _ = state
                .store
                .set_setting(
                    SETTING_MAILBOX_CONFIG_SENDER,
                    &state.mailbox.local_id().to_hex(),
                )
                .await;
        }

        {
            let mut guard = state
                .settings
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            *guard = next.clone();
        }
        drop(_writer);

        state.mailbox.rebuild_engine().await;
        let _ = app.emit("settings_changed", &next);
        state.mailbox.emit_status_changed();
        if should_broadcast_disable {
            state.mailbox.broadcast_config_to_trusted_peers();
        }
        return Ok(state.mailbox.status().await);
    }

    // 路径 C：保存并启用（保护 1：先校验公网 HTTPS 与凭据，再在持锁外执行连接探针）
    let prev_snapshot = state
        .settings
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    let auto_fetch_bytes = auto_fetch_max_bytes_from_settings(&prev_snapshot);

    let validated_cfg = build_validated_config(RawMailboxConfigFields {
        provider: input.provider,
        account_id: input.account_id.as_deref(),
        endpoint: input.endpoint.as_deref(),
        region: &input.region,
        bucket: input.bucket.as_deref(),
        prefix: &input.prefix,
        path_style: input.path_style,
        retention_days: input.retention_days,
        auto_fetch_blob_max_bytes: auto_fetch_bytes,
    })
    .map_err(map_mailbox_ipc_error)?;

    let (effective_creds, new_creds_supplied) = resolve_effective_credentials(
        is_dev,
        input.access_key_id.as_deref(),
        input.secret_access_key.as_deref(),
    )
    .await
    .map_err(map_mailbox_ipc_error)?;

    let must_probe = needs_connection_probe(
        &prev_snapshot,
        &validated_cfg,
        new_creds_supplied,
        input.sync_config,
        state.mailbox.is_circuit_broken(),
        state.mailbox.current_engine().is_some(),
    );

    if must_probe {
        state
            .mailbox
            .test_connection_ephemeral(validated_cfg.clone(), effective_creds.clone())
            .await
            .map_err(map_mailbox_ipc_error)?;
    }

    let normalized_prefix = validated_cfg
        .normalized_prefix()
        .map_err(map_mailbox_ipc_error)?;
    let effective_region = validated_cfg
        .effective_region()
        .map_err(map_mailbox_ipc_error)?;

    let runtime = app.state::<hotkey::Runtime>();
    let _writer = runtime.writer.lock().await;

    if new_creds_supplied {
        let creds_to_save = effective_creds.clone();
        tokio::task::spawn_blocking(move || {
            secrets::save_mailbox_credentials(is_dev, &creds_to_save)
        })
        .await
        .map_err(|_| IpcError::Storage("mailbox_storage_error".to_owned()))?
        .map_err(|_| IpcError::Storage("mailbox_storage_error".to_owned()))?;
        state.mailbox.set_credentials_known(true);
    }

    let prev = state
        .settings
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();

    let next_hlc = {
        let mut ctx = state
            .capture_ctx
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        ctx.clock
            .tick(current_unix_ms())
            .map_err(|_| IpcError::Internal("clock tick failed".to_owned()))?
    };

    let next = AppSettings {
        mailbox_enabled: true,
        mailbox_provider: validated_cfg.provider.into(),
        mailbox_account_id: validated_cfg.account_id.clone(),
        mailbox_endpoint: validated_cfg.endpoint.clone(),
        mailbox_region: effective_region,
        mailbox_bucket: Some(validated_cfg.bucket.clone()),
        mailbox_prefix: normalized_prefix,
        mailbox_path_style: validated_cfg.path_style,
        mailbox_retention_days: validated_cfg.retention_days,
        mailbox_poll_interval_secs: input.poll_interval_secs,
        mailbox_sync_config: input.sync_config,
        mailbox_config_hlc: Some(next_hlc.to_i64()),
        mailbox_ever_synced_config: prev.mailbox_ever_synced_config || input.sync_config,
        ..prev
    };

    let json = serde_json::to_string(&next)
        .map_err(|_| IpcError::Internal("failed to encode settings".to_owned()))?;
    state
        .store
        .set_setting(SETTINGS_KEY, &json)
        .await
        .map_err(|_| IpcError::Storage("mailbox_storage_error".to_owned()))?;
    state
        .store
        .set_setting(
            SETTING_MAILBOX_CONFIG_SENDER,
            &state.mailbox.local_id().to_hex(),
        )
        .await
        .map_err(|_| IpcError::Storage("mailbox_storage_error".to_owned()))?;

    {
        let mut guard = state
            .settings
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *guard = next.clone();
    }
    drop(_writer);

    state.mailbox.rebuild_engine().await;
    state.mailbox.trigger_sync_soon();
    let _ = app.emit("settings_changed", &next);
    state.mailbox.emit_status_changed();

    if next.mailbox_sync_config {
        state.mailbox.broadcast_config_to_trusted_peers();
    }

    Ok(state.mailbox.status().await)
}

/// 立即执行一次单飞离线信箱推拉同步（熔断态直接返回对应错误码提示修复配置）。
#[tauri::command]
pub async fn mailbox_sync_now(
    state: State<'_, AppState>,
) -> Result<MailboxSyncSummaryDto, IpcError> {
    state.mailbox.sync_now().await
}

/// 返回离线加密信箱实时状态机视图与待上传条数。
#[tauri::command]
pub async fn mailbox_status(state: State<'_, AppState>) -> Result<MailboxStatusDto, IpcError> {
    Ok(state.mailbox.status().await)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn debug_redacts_secrets_in_inputs() {
        let test_input = MailboxConfigInput {
            provider: MailboxProviderSetting::R2,
            account_id: Some("0123456789abcdef0123456789abcdef".into()),
            endpoint: None,
            region: "auto".into(),
            bucket: "orava-box".into(),
            prefix: "orava/".into(),
            path_style: true,
            retention_days: 30,
            access_key_id: Some("AKIA-SECRET-ID".into()),
            secret_access_key: Some("SUPER-SECRET-KEY".into()),
        };
        let dbg = format!("{test_input:?}");
        assert!(!dbg.contains("AKIA-SECRET-ID"));
        assert!(!dbg.contains("SUPER-SECRET-KEY"));

        let save_input = MailboxSaveInput {
            enabled: true,
            provider: MailboxProviderSetting::CustomS3,
            account_id: None,
            endpoint: Some("https://s3.example.com".into()),
            region: "us-east-1".into(),
            bucket: Some("orava-box".into()),
            prefix: "orava/".into(),
            path_style: true,
            retention_days: 30,
            poll_interval_secs: 60,
            sync_config: true,
            access_key_id: Some("AKIA-SECRET-2".into()),
            secret_access_key: Some("SUPER-SECRET-2".into()),
            clear_credentials: false,
        };
        let dbg2 = format!("{save_input:?}");
        assert!(!dbg2.contains("AKIA-SECRET-2"));
        assert!(!dbg2.contains("SUPER-SECRET-2"));
    }

    #[test]
    fn validates_public_https_and_partial_credentials() {
        // 只填 AK 不填 SK 必须拒绝
        assert!(matches!(
            resolve_supplied_credentials(Some("ak-only"), None),
            Err(MailboxError::InvalidConfig(_))
        ));
        assert!(matches!(
            resolve_supplied_credentials(None, Some("sk-only")),
            Err(MailboxError::InvalidConfig(_))
        ));
        assert!(resolve_supplied_credentials(None, None).unwrap().is_none());
        assert!(
            resolve_supplied_credentials(Some("ak-ok"), Some("sk-ok"))
                .unwrap()
                .is_some()
        );

        // 非公网 HTTPS 端点被拒绝
        for bad_url in [
            "http://s3.example.com",
            "https://localhost:9000",
            "https://127.0.0.1:9000",
            "https://192.168.1.50:9000",
        ] {
            let err = build_validated_config(RawMailboxConfigFields {
                provider: MailboxProviderSetting::CustomS3,
                account_id: None,
                endpoint: Some(bad_url),
                region: "us-east-1",
                bucket: Some("orava-box"),
                prefix: "orava/",
                path_style: true,
                retention_days: 30,
                auto_fetch_blob_max_bytes: 16 * 1024 * 1024,
            })
            .unwrap_err();
            assert_eq!(err.error_code(), "mailbox_invalid_config");
        }
    }

    #[test]
    fn needs_connection_probe_enforces_protection_one() {
        let cfg = MailboxConfig::cloudflare_r2("0123456789abcdef0123456789abcdef", "orava-box");
        let disabled_prev = AppSettings::default();
        // 首次启用必须探针
        assert!(needs_connection_probe(
            &disabled_prev,
            &cfg,
            false,
            true,
            false,
            true
        ));

        let enabled_prev = AppSettings {
            mailbox_enabled: true,
            mailbox_provider: MailboxProviderSetting::R2,
            mailbox_account_id: Some("0123456789abcdef0123456789abcdef".into()),
            mailbox_bucket: Some("orava-box".into()),
            mailbox_prefix: "orava/".into(),
            mailbox_region: "auto".into(),
            mailbox_path_style: true,
            mailbox_sync_config: true,
            ..AppSettings::default()
        };
        // 仅改保留天数/轮询间隔，不改连接参数且未熔断时无需重复探针
        assert!(!needs_connection_probe(
            &enabled_prev,
            &cfg,
            false,
            true,
            false,
            true
        ));
        // 改凭据、熔断态、改 Bucket 或刚开启配置同步均强制探针
        assert!(needs_connection_probe(
            &enabled_prev,
            &cfg,
            true,
            true,
            false,
            true
        ));
        assert!(needs_connection_probe(
            &enabled_prev,
            &cfg,
            false,
            true,
            true,
            true
        ));
        let other_bucket =
            MailboxConfig::cloudflare_r2("0123456789abcdef0123456789abcdef", "other-box");
        assert!(needs_connection_probe(
            &enabled_prev,
            &other_bucket,
            false,
            true,
            false,
            true
        ));
        let sync_off_prev = AppSettings {
            mailbox_sync_config: false,
            ..enabled_prev
        };
        assert!(needs_connection_probe(
            &sync_off_prev,
            &cfg,
            false,
            true,
            false,
            true
        ));
    }
}
