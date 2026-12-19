//! 离线加密信箱（Cloudflare R2 / 自定义 S3）IPC Command（规格 §7.3、§7.4）。
//!
//! 安全约束：
//! - 凭据仅存于系统钥匙串，绝不写入 `settings.json` / `orava.db` / 日志或回传前端；
//! - 启用信箱或改动连接参数/凭据时强制先通过公网 HTTPS 校验与 `test_connection()` 探针（保护 1）。

use std::fmt;

use orava_mailbox::{MailboxConfig, MailboxCredentials, MailboxError};
use serde::{Deserialize, Serialize};
use specta::Type;
use tauri::State;
use zeroize::Zeroize;

use crate::error::IpcError;
use crate::mailbox_runtime::{
    CredentialChange, MailboxRuntime, MailboxStatusDto, MailboxSyncSummaryDto,
};
use crate::state::{
    ALLOWED_AUTO_FETCH_IMAGE_MAX_MB, ALLOWED_MAILBOX_POLL_INTERVAL_SECS,
    ALLOWED_MAILBOX_RETENTION_DAYS, AppSettings, AppState, DEFAULT_AUTO_FETCH_IMAGE_MAX_MB,
    MailboxProviderSetting,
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
    #[serde(default)]
    pub sync_config_only: bool,
    #[serde(default)]
    pub expected_config_hlc: Option<String>,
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
    let ak = access_key_id.map(str::trim).filter(|s| !s.is_empty());
    let sk = secret_access_key.map(str::trim).filter(|s| !s.is_empty());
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
    runtime: &MailboxRuntime,
    config: &MailboxConfig,
    access_key_id: Option<&str>,
    secret_access_key: Option<&str>,
) -> Result<(MailboxCredentials, bool), MailboxError> {
    if let Some(supplied) = resolve_supplied_credentials(access_key_id, secret_access_key)? {
        return Ok((supplied, true));
    }
    // 不允许通过新的 Endpoint 或虚拟主机向任意目标发送已保存的签名和 AK。
    if !can_reuse_credentials(&runtime.settings_snapshot(), config) {
        return Err(MailboxError::InvalidConfig(
            "credentials required for new target".into(),
        ));
    }
    let stored = runtime.load_committed_credentials().await?;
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
        account_id: clean_opt(
            fields
                .account_id
                .filter(|_| fields.provider == MailboxProviderSetting::R2),
        ),
        endpoint: clean_opt(
            fields
                .endpoint
                .filter(|_| fields.provider == MailboxProviderSetting::CustomS3),
        ),
        region: fields.region.trim().to_owned(),
        bucket: bucket_clean,
        prefix: fields.prefix.to_owned(),
        path_style: fields.path_style,
        retention_days: fields.retention_days,
        auto_fetch_blob_max_bytes: fields.auto_fetch_blob_max_bytes,
    };
    cfg.validate()?;
    Ok(cfg)
}

fn can_reuse_credentials(prev: &AppSettings, config: &MailboxConfig) -> bool {
    prev.mailbox_config_hlc.is_some()
        && prev.mailbox_provider == config.provider.into()
        && prev.mailbox_endpoint == config.endpoint
        && prev.mailbox_account_id == config.account_id
        && prev.mailbox_bucket.as_deref() == Some(config.bucket.as_str())
        && prev.mailbox_path_style == config.path_style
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

    let guard = state.mailbox.lock_config().await;
    let mut generation = state.mailbox.subscribe_engine();
    let (creds, supplied) = match resolve_effective_credentials(
        &state.mailbox,
        &config,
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

    let active_target = !supplied
        && state
            .mailbox
            .settings_snapshot()
            .to_mailbox_config()
            .as_ref()
            == Some(&config);
    drop(guard);
    let result = tokio::select! {
        biased;
        _ = generation.changed() => Err(MailboxError::InvalidConfig("configuration changed".into())),
        test = state.mailbox.test_connection_ephemeral(config, creds) => test,
    };
    match result {
        Ok(latency_ms) => {
            let _guard = state.mailbox.lock_config().await;
            if active_target
                && matches!(generation.has_changed(), Ok(false))
                && let Some(engine) = state.mailbox.current_engine()
            {
                engine.reset_circuit_breaker();
                state.mailbox.trigger_sync_soon();
                state.mailbox.emit_status_changed();
            }
            Ok(MailboxTestResultDto {
                ok: true,
                latency_ms: Some(u32::try_from(latency_ms).unwrap_or(u32::MAX)),
                error_code: None,
            })
        }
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
    state: State<'_, AppState>,
    input: MailboxSaveInput,
) -> Result<MailboxStatusDto, IpcError> {
    let runtime = &state.mailbox;
    let guard = runtime.lock_config().await;
    let prev = runtime.settings_snapshot();
    let invalid = || IpcError::InvalidArgument("mailbox_invalid_config".into());
    if !ALLOWED_MAILBOX_RETENTION_DAYS.contains(&input.retention_days)
        || !ALLOWED_MAILBOX_POLL_INTERVAL_SECS.contains(&input.poll_interval_secs)
        || input.expected_config_hlc != prev.mailbox_config_hlc.map(|n| n.to_string())
    {
        return Err(invalid());
    }

    if input.clear_credentials || input.sync_config_only || !input.enabled {
        let previous_version = prev.mailbox_config_hlc;
        let (next, change, broadcast) =
            local_action(prev, &input, crate::state::current_unix_ms())?;
        let sender = (next.mailbox_config_hlc != previous_version
            && next.mailbox_config_hlc.is_some())
        .then(|| runtime.local_id());
        runtime
            .commit_config(next, change, sender)
            .await
            .map_err(map_mailbox_ipc_error)?;
        drop(guard);
        if broadcast {
            runtime.broadcast_config_to_trusted_peers();
        }
        return Ok(runtime.status().await);
    }

    let config = build_validated_config(RawMailboxConfigFields {
        provider: input.provider,
        account_id: input.account_id.as_deref(),
        endpoint: input.endpoint.as_deref(),
        region: &input.region,
        bucket: input.bucket.as_deref(),
        prefix: &input.prefix,
        path_style: input.path_style,
        retention_days: input.retention_days,
        auto_fetch_blob_max_bytes: auto_fetch_max_bytes_from_settings(&prev),
    })
    .map_err(map_mailbox_ipc_error)?;
    let (creds, supplied) = resolve_effective_credentials(
        runtime,
        &config,
        input.access_key_id.as_deref(),
        input.secret_access_key.as_deref(),
    )
    .await
    .map_err(map_mailbox_ipc_error)?;
    let probe = needs_connection_probe(
        &prev,
        &config,
        supplied,
        input.sync_config,
        runtime.is_circuit_broken(),
        runtime.current_engine().is_some(),
    );
    let mut generation = runtime.subscribe_engine();
    drop(guard);
    if probe {
        tokio::select! {
            biased;
            _ = generation.changed() => return Err(invalid()),
            result = runtime.test_connection_ephemeral(config.clone(), creds.clone()) => {
                result.map_err(map_mailbox_ipc_error)?;
            }
        }
    }

    let guard = runtime.lock_config().await;
    if !matches!(generation.has_changed(), Ok(false)) || (!probe && runtime.is_circuit_broken()) {
        return Err(invalid());
    }
    let version =
        crate::mailbox_runtime::next_hlc(prev.mailbox_config_hlc, crate::state::current_unix_ms())
            .map_err(map_mailbox_ipc_error)?;
    let mut next = prev;
    next.apply_mailbox_config(config, true, version)
        .map_err(map_mailbox_ipc_error)?;
    next.mailbox_poll_interval_secs = input.poll_interval_secs;
    next.mailbox_sync_config = input.sync_config;
    next.mailbox_ever_synced_config |= input.sync_config;
    let change = if supplied {
        CredentialChange::Replace(creds)
    } else {
        CredentialChange::Keep
    };
    runtime
        .commit_config(next, change, Some(runtime.local_id()))
        .await
        .map_err(map_mailbox_ipc_error)?;
    drop(guard);
    if input.sync_config {
        runtime.broadcast_config_to_trusted_peers();
    }
    Ok(runtime.status().await)
}

// 关闭、退出同步与清除均只能操作已保存配置，绝不接受 UI 尚未测通的草稿。
fn local_action(
    mut next: AppSettings,
    input: &MailboxSaveInput,
    now: u64,
) -> Result<(AppSettings, CredentialChange, bool), IpcError> {
    if input.clear_credentials {
        next.mailbox_enabled = false;
        next.mailbox_sync_config = false;
        next.mailbox_account_id = None;
        next.mailbox_endpoint = None;
        next.mailbox_bucket = None;
        next.mailbox_config_hlc = None;
        return Ok((next, CredentialChange::Clear, false));
    }
    if !input.sync_config_only && next.mailbox_enabled {
        next.mailbox_enabled = false;
        if next.mailbox_config_hlc.is_some() {
            next.mailbox_config_hlc = Some(
                crate::mailbox_runtime::next_hlc(next.mailbox_config_hlc, now)
                    .map_err(map_mailbox_ipc_error)?
                    .to_i64(),
            );
        }
    }
    next.mailbox_sync_config = input.sync_config;
    let broadcast = next.mailbox_sync_config && next.mailbox_config_hlc.is_some();
    next.mailbox_ever_synced_config |= broadcast;
    Ok((next, CredentialChange::Keep, broadcast))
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
            sync_config_only: false,
            expected_config_hlc: None,
        };
        let dbg2 = format!("{save_input:?}");
        assert!(!dbg2.contains("AKIA-SECRET-2"));
        assert!(!dbg2.contains("SUPER-SECRET-2"));
    }

    #[test]
    fn disable_and_opt_out_never_apply_an_unverified_draft() {
        let prev = AppSettings {
            mailbox_enabled: true,
            mailbox_ever_synced_config: true,
            mailbox_config_hlc: Some(42),
            mailbox_bucket: Some("verified".into()),
            ..Default::default()
        };
        let mut input: MailboxSaveInput = serde_json::from_value(serde_json::json!({
            "enabled": false, "provider":"custom_s3","endpoint":"https://other.example",
            "region":"auto","bucket":"unverified","prefix":"other","pathStyle":false,
            "retentionDays":30,"pollIntervalSecs":60,"syncConfig":true
        }))
        .unwrap();
        let (disabled, _, send) = local_action(prev.clone(), &input, 1).unwrap();
        assert!(send && !disabled.mailbox_enabled);
        assert!(disabled.mailbox_config_hlc > prev.mailbox_config_hlc);
        assert_eq!(disabled.mailbox_bucket, prev.mailbox_bucket);
        assert_eq!(disabled.mailbox_endpoint, None);
        input.sync_config_only = true;
        input.sync_config = false;
        let (local, _, send) = local_action(prev.clone(), &input, 1).unwrap();
        assert!(!send && local.mailbox_enabled && !local.mailbox_sync_config);
        assert_eq!(local.mailbox_config_hlc, prev.mailbox_config_hlc);
        input.clear_credentials = true;
        input.sync_config = true;
        let (cleared, change, send) = local_action(prev, &input, 1).unwrap();
        assert!(!send && !cleared.mailbox_sync_config && cleared.mailbox_ever_synced_config);
        assert!(matches!(change, CredentialChange::Clear));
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
        let saved = AppSettings {
            mailbox_config_hlc: Some(i64::MAX),
            ..enabled_prev.clone()
        };
        assert!(can_reuse_credentials(&saved, &cfg));
        let mut foreign = cfg.clone();
        foreign.account_id = Some("fedcba9876543210".into());
        assert!(!can_reuse_credentials(&saved, &foreign));
        assert!(!can_reuse_credentials(&disabled_prev, &cfg));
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
