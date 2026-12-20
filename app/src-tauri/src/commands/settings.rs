//! 应用设置读写与存储统计相关的 IPC Command。

use tauri::{AppHandle, Emitter, Manager, State};

use crate::error::IpcError;
use crate::hotkey;
use crate::state::{
    ALLOWED_AUTO_FETCH_IMAGE_MAX_MB, ALLOWED_MAILBOX_POLL_INTERVAL_SECS,
    ALLOWED_MAILBOX_RETENTION_DAYS, ALLOWED_UNIVERSAL_CLIPBOARD_WINDOW_SECS, AppSettings, AppState,
    RelayModeSetting, StorageStatsDto, is_valid_dock_float_pos, is_valid_dock_size,
};

/// 读取当前应用设置。
#[tauri::command]
pub async fn settings_get(state: State<'_, AppState>) -> Result<AppSettings, IpcError> {
    let settings = state
        .settings
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    Ok(settings)
}

/// 更新并持久化应用设置，同时同步热键与捕获策略。
#[tauri::command]
pub async fn settings_patch(
    app: AppHandle,
    state: State<'_, AppState>,
    patch: crate::state::SettingsPatch,
) -> Result<AppSettings, IpcError> {
    let runtime = app.state::<hotkey::Runtime>();
    let _in_flight = runtime.begin_settings_patch();
    update(&app, &state, |prev| patch.merge(prev)).await
}

pub(crate) async fn update(
    app: &AppHandle,
    state: &AppState,
    change: impl FnOnce(&AppSettings) -> AppSettings,
) -> Result<AppSettings, IpcError> {
    let runtime = app.state::<hotkey::Runtime>();
    let (_writer, prev, next) = begin_update(&runtime, &state.settings, change).await?;

    if prev.show_sensitive_previews && !next.show_sensitive_previews {
        // Fail closed while a requested disable is being saved. A failed save
        // restores the previous opt-in in a fresh epoch, not the old permit.
        state.sensitive_previews.publish(false);
    }
    if let Err(error) = hotkey::save_settings(app, state, &prev, &next).await {
        state
            .sensitive_previews
            .publish(prev.show_sensitive_previews);
        return Err(match error {
            IpcError::Storage(_) => IpcError::Storage("failed to save settings".into()),
            IpcError::Internal(_) => IpcError::Internal("failed to encode settings".into()),
            other => other,
        });
    }

    {
        let mut guard = state
            .settings
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state
            .sensitive_previews
            .publish(next.show_sensitive_previews);
        *guard = next.clone();
    }
    {
        let mut ctx = state
            .capture_ctx
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        ctx.policy = next.to_capture_policy();
    }
    state
        .sync
        .engine
        .set_config_and_transport(next.to_sync_config(), next.to_sync_transport_config());
    if prev.auto_fetch_image_max_mb != next.auto_fetch_image_max_mb
        && let Some(engine) = state.mailbox.current_engine()
    {
        engine.set_auto_fetch_blob_max_bytes(u64::from(next.auto_fetch_image_max_mb) * 1024 * 1024);
    }
    crate::edge_dock::changed(app, &prev, &next);
    crate::tray::refresh_labels(app, &next);
    let _ = app.emit("settings_changed", &next);
    let _ = app.emit("sync_changed", ());
    Ok(next)
}

// 守卫交还调用方，锁持续到持久化、快照发布及运行时通知结束。
async fn begin_update<'a>(
    runtime: &'a hotkey::Runtime,
    settings: &std::sync::RwLock<AppSettings>,
    change: impl FnOnce(&AppSettings) -> AppSettings,
) -> Result<(tokio::sync::MutexGuard<'a, ()>, AppSettings, AppSettings), IpcError> {
    let writer = runtime.writer.lock().await;
    let prev = settings
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    let mut next = change(&prev);
    validate_dock_settings(&next)?;
    validate_sync_settings(&prev, &mut next)?;
    if next.max_items > 100_000 {
        return Err(IpcError::InvalidArgument(
            "maxItems exceeds limit".to_owned(),
        ));
    }
    if next.max_age_days > 3_650 {
        return Err(IpcError::InvalidArgument(
            "maxAgeDays exceeds limit".to_owned(),
        ));
    }
    if next.ignored_apps.len() > 256 || next.ignored_apps.iter().any(|app| app.len() > 256) {
        return Err(IpcError::InvalidArgument(
            "too many ignored apps".to_owned(),
        ));
    }
    if !matches!(next.language.as_str(), "system" | "zh-CN" | "en") {
        return Err(IpcError::InvalidArgument("unsupported language".to_owned()));
    }

    Ok((writer, prev, next))
}

pub(super) fn validate_custom_relay_url(url: &str) -> Result<(), IpcError> {
    if url.len() > 256 || orava_net::validate_relay_url(url).is_err() {
        return Err(IpcError::InvalidArgument(
            "invalid custom relay URL".to_owned(),
        ));
    }
    Ok(())
}

fn validate_dock_settings(next: &AppSettings) -> Result<(), IpcError> {
    if !crate::state::is_valid_dock_hover_delay(next.edge_dock_hover_delay_ms)
        || !crate::state::is_valid_dock_vertical_pct(next.edge_dock_vertical_pct)
    {
        return Err(IpcError::InvalidArgument("invalid dock settings".into()));
    }
    if !is_valid_dock_size(next.edge_dock_size) {
        return Err(IpcError::InvalidArgument(
            "edgeDockSize must be an even value within 40..=96".to_owned(),
        ));
    }
    if !is_valid_dock_float_pos(next.edge_dock_float_x, next.edge_dock_float_y) {
        return Err(IpcError::InvalidArgument(
            "edgeDockFloatX and edgeDockFloatY must both be null or within 0..=1000".to_owned(),
        ));
    }
    Ok(())
}

fn validate_sync_settings(prev: &AppSettings, next: &mut AppSettings) -> Result<(), IpcError> {
    // 包括托盘在内的通用写入口均不得绕过钥匙串、探针、版本及单机退出校验。
    next.copy_mailbox_from(prev);
    // The existing frontend can change allowRelay while echoing the previous relayMode.
    if prev.relay_mode == next.relay_mode && prev.allow_relay != next.allow_relay {
        next.relay_mode = if next.allow_relay {
            RelayModeSetting::Default
        } else {
            RelayModeSetting::Disabled
        };
    }
    next.allow_relay = next.relay_mode != RelayModeSetting::Disabled;
    if let Some(url) = &next.custom_relay_url {
        validate_custom_relay_url(url)?;
    } else if next.relay_mode == RelayModeSetting::Custom {
        return Err(IpcError::InvalidArgument(
            "invalid custom relay URL".to_owned(),
        ));
    }
    next.sync_port = next.sync_port.filter(|port| *port != 0);
    if next.sync_port.is_some_and(|port| port < 1024) {
        return Err(IpcError::InvalidArgument(
            "syncPort must be null, 0 or at least 1024".to_owned(),
        ));
    }
    if !ALLOWED_AUTO_FETCH_IMAGE_MAX_MB.contains(&next.auto_fetch_image_max_mb) {
        return Err(IpcError::InvalidArgument(
            "autoFetchImageMaxMb must be one of 0, 5, 16, 32".to_owned(),
        ));
    }
    if !ALLOWED_UNIVERSAL_CLIPBOARD_WINDOW_SECS.contains(&next.universal_clipboard_window_secs) {
        return Err(IpcError::InvalidArgument(
            "universalClipboardWindowSecs must be one of 15, 30, 60".to_owned(),
        ));
    }
    if !ALLOWED_MAILBOX_RETENTION_DAYS.contains(&next.mailbox_retention_days) {
        return Err(IpcError::InvalidArgument(
            "mailboxRetentionDays must be one of 7, 30, 90".to_owned(),
        ));
    }
    if !ALLOWED_MAILBOX_POLL_INTERVAL_SECS.contains(&next.mailbox_poll_interval_secs) {
        return Err(IpcError::InvalidArgument(
            "mailboxPollIntervalSecs must be one of 30, 60, 180, 300".to_owned(),
        ));
    }
    Ok(())
}

/// 查询当前本地存储条数、磁盘占用与数据目录位置。
#[tauri::command]
pub async fn storage_stats(state: State<'_, AppState>) -> Result<StorageStatsDto, IpcError> {
    let count = state
        .store
        .count()
        .await
        .map_err(|e| IpcError::Storage(e.to_string()))?;
    let total_bytes = state
        .store
        .storage_bytes()
        .await
        .map_err(|e| IpcError::Storage(e.to_string()))?;

    Ok(StorageStatsDto {
        count: u32::try_from(count).unwrap_or(u32::MAX),
        total_bytes: total_bytes as f64,
        data_dir: state.data_dir.display().to_string(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn patches_serialize_on_the_settings_writer_and_preserve_omitted_fields() {
        use crate::state::SettingsPatch;
        use std::sync::RwLock;
        let runtime = hotkey::Runtime::default();
        let latest = RwLock::new(AppSettings {
            mailbox_enabled: true,
            sync_port: Some(12345),
            max_items: 300,
            max_age_days: 7,
            screenshot_shortcut: Some("Alt+Q".into()),
            ..Default::default()
        });
        let submit = async |json: &'static str| {
            let patch: SettingsPatch = serde_json::from_str(json).unwrap();
            let (_writer, _, next) = begin_update(&runtime, &latest, |prev| patch.merge(prev))
                .await
                .unwrap();
            tokio::task::yield_now().await;
            *latest.write().unwrap() = next;
        };
        tokio::join!(
            submit(r#"{"paused":true}"#),
            submit(r#"{"edgeDockSize":84}"#),
            submit(r#"{"maxItems":null,"syncPort":null}"#)
        );
        let saved = latest.into_inner().unwrap();
        assert!(saved.paused && saved.mailbox_enabled);
        assert_eq!(
            (saved.edge_dock_size, saved.max_items, saved.max_age_days),
            (84, 0, 7)
        );
        assert_eq!(saved.sync_port, None);
        assert_eq!(saved.screenshot_shortcut.as_deref(), Some("Alt+Q"));
        let clear: SettingsPatch =
            serde_json::from_str(r#"{"maxAgeDays":null,"screenshotShortcut":null}"#).unwrap();
        let saved = clear.merge(&saved);
        assert_eq!(saved.max_age_days, 0);
        assert!(saved.screenshot_shortcut.is_none());
        for bad in [
            r#"{"paused":null}"#,
            r#"{"mailboxEnabled":false}"#,
            r#"{"maxItems":-1}"#,
            r#"{"panelLayout":null}"#,
            r#"{"panelLayout":"unknown"}"#,
        ] {
            assert!(serde_json::from_str::<SettingsPatch>(bad).is_err());
        }
    }

    #[tokio::test]
    async fn patch_validation_rejects_invalid_values_without_partial_mutation() {
        use crate::state::SettingsPatch;
        use std::sync::RwLock;

        let runtime = hotkey::Runtime::default();
        let initial = AppSettings {
            relay_mode: RelayModeSetting::Custom,
            allow_relay: true,
            custom_relay_url: Some("https://relay.example.com".into()),
            edge_dock_float_x: Some(400),
            edge_dock_float_y: Some(500),
            max_items: 200,
            max_age_days: 14,
            ..Default::default()
        };
        let latest = RwLock::new(initial.clone());

        let apply = async |json: &str| {
            let patch: SettingsPatch = serde_json::from_str(json).unwrap();
            let (_writer, _, next) =
                begin_update(&runtime, &latest, |prev| patch.merge(prev)).await?;
            *latest.write().unwrap() = next;
            Ok::<(), IpcError>(())
        };

        // 非法补丁全部拒绝且不留半修改状态。
        for bad in [
            r#"{"customRelayUrl":null}"#,
            r#"{"edgeDockFloatX":null}"#,
            r#"{"edgeDockFloatY":1200}"#,
            r#"{"edgeDockHoverDelayMs":123}"#,
            r#"{"edgeDockVerticalPct":10}"#,
            r#"{"edgeDockSize":41}"#,
            r#"{"language":"fr-FR"}"#,
        ] {
            assert!(
                matches!(apply(bad).await, Err(IpcError::InvalidArgument(_))),
                "expected InvalidArgument for {bad}"
            );
            assert_eq!(*latest.read().unwrap(), initial);
        }

        // 合法补丁：成对清空浮点坐标、切换 relay 模式并清空 URL、0 映射到不限。
        apply(r#"{"edgeDockFloatX":null,"edgeDockFloatY":null,"relayMode":"default","customRelayUrl":null,"maxItems":0,"maxAgeDays":0}"#)
            .await
            .unwrap();
        let saved = latest.into_inner().unwrap();
        assert_eq!(
            (saved.edge_dock_float_x, saved.edge_dock_float_y),
            (None, None)
        );
        assert_eq!(saved.relay_mode, RelayModeSetting::Default);
        assert!(saved.custom_relay_url.is_none());
        assert_eq!((saved.max_items, saved.max_age_days), (0, 0));
    }

    #[test]
    fn generic_settings_cannot_reconfigure_mailbox() {
        let prev = AppSettings {
            mailbox_enabled: true,
            mailbox_account_id: Some("1234567890abcdef".into()),
            mailbox_bucket: Some("trusted".into()),
            mailbox_prefix: "safe/".into(),
            mailbox_sync_config: false,
            mailbox_config_hlc: Some(i64::MAX),
            mailbox_ever_synced_config: true,
            ..Default::default()
        };
        let mut next = AppSettings {
            mailbox_endpoint: Some("https://other.example".into()),
            ..Default::default()
        };
        validate_sync_settings(&prev, &mut next).unwrap();
        assert_eq!(prev, next);
    }

    #[test]
    fn validates_and_normalizes_sync_transport_settings() {
        let prev = AppSettings::default();
        let mut next = AppSettings {
            relay_mode: RelayModeSetting::Custom,
            ..prev.clone()
        };
        assert!(matches!(
            validate_sync_settings(&prev, &mut next),
            Err(IpcError::InvalidArgument(_))
        ));

        next.custom_relay_url = Some(" http://relay.example.com ".into());
        assert!(matches!(
            validate_sync_settings(&prev, &mut next),
            Err(IpcError::InvalidArgument(_))
        ));

        next.custom_relay_url = Some("https://relay.example.com".into());
        next.sync_port = Some(1023);
        assert!(matches!(
            validate_sync_settings(&prev, &mut next),
            Err(IpcError::InvalidArgument(_))
        ));

        next.sync_port = Some(0);
        validate_sync_settings(&prev, &mut next).unwrap();
        assert_eq!(next.sync_port, None);
        assert_eq!(
            next.custom_relay_url.as_deref(),
            Some("https://relay.example.com")
        );
        assert!(next.allow_relay);
    }

    #[test]
    fn validates_original_relay_bytes_before_parsing() {
        let prev = AppSettings::default();
        let prefix = "https://relay.example.com/";
        let exact = format!("{prefix}{}", "a".repeat(256 - prefix.len()));
        let mut next = AppSettings {
            relay_mode: RelayModeSetting::Custom,
            custom_relay_url: Some(exact.clone()),
            ..prev.clone()
        };
        validate_sync_settings(&prev, &mut next).unwrap();
        for invalid in [
            format!(" {prefix}"),
            format!("{prefix}\t"),
            format!("{exact} "),
            format!("{prefix}{}", "界".repeat(80)),
        ] {
            next.custom_relay_url = Some(invalid);
            assert!(matches!(
                validate_sync_settings(&prev, &mut next),
                Err(IpcError::InvalidArgument(_))
            ));
        }
    }

    #[test]
    fn legacy_toggle_and_explicit_relay_mode_keep_the_boolean_consistent() {
        let prev = AppSettings::default();
        let mut next = AppSettings {
            allow_relay: false,
            ..prev.clone()
        };
        validate_sync_settings(&prev, &mut next).unwrap();
        assert_eq!(next.relay_mode, RelayModeSetting::Disabled);

        let mut explicit = AppSettings {
            relay_mode: RelayModeSetting::Default,
            ..next.clone()
        };
        validate_sync_settings(&next, &mut explicit).unwrap();
        assert!(explicit.allow_relay);
    }

    #[test]
    fn validates_auto_fetch_image_limit_and_universal_clipboard_window() {
        let prev = AppSettings::default();
        for mb in [0, 5, 16, 32] {
            for secs in [15, 30, 60] {
                let mut next = AppSettings {
                    auto_fetch_image_max_mb: mb,
                    universal_clipboard_window_secs: secs,
                    ..prev.clone()
                };
                validate_sync_settings(&prev, &mut next).unwrap();
                assert_eq!(next.auto_fetch_image_max_mb, mb);
                assert_eq!(next.universal_clipboard_window_secs, secs);
            }
        }

        for invalid_mb in [1, 4, 8, 10, 64, 100] {
            let mut next = AppSettings {
                auto_fetch_image_max_mb: invalid_mb,
                ..prev.clone()
            };
            assert!(matches!(
                validate_sync_settings(&prev, &mut next),
                Err(IpcError::InvalidArgument(_))
            ));
        }

        for invalid_secs in [0, 5, 10, 45, 90, 120] {
            let mut next = AppSettings {
                universal_clipboard_window_secs: invalid_secs,
                ..prev.clone()
            };
            assert!(matches!(
                validate_sync_settings(&prev, &mut next),
                Err(IpcError::InvalidArgument(_))
            ));
        }
    }

    #[test]
    fn validates_edge_dock_size_bounds() {
        for size in [0, 39, 40, 41, 42, 60, 61, 95, 96, 97, u16::MAX] {
            let settings = AppSettings {
                edge_dock_size: size,
                ..Default::default()
            };
            let result = validate_dock_settings(&settings);
            if (40..=96).contains(&size) && size % 2 == 0 {
                assert!(result.is_ok(), "expected valid size {size}");
            } else {
                assert!(
                    matches!(result, Err(IpcError::InvalidArgument(_))),
                    "expected InvalidArgument for size {size}"
                );
            }
        }
    }

    #[test]
    fn validates_edge_dock_float_coordinate_pairs() {
        let valid_docked = AppSettings::default();
        assert!(validate_dock_settings(&valid_docked).is_ok());

        let valid_floating = AppSettings {
            edge_dock_float_x: Some(0),
            edge_dock_float_y: Some(1000),
            ..AppSettings::default()
        };
        assert!(validate_dock_settings(&valid_floating).is_ok());

        for (x, y) in [
            (Some(500), None),
            (None, Some(500)),
            (Some(1001), Some(500)),
            (Some(500), Some(1001)),
        ] {
            let invalid = AppSettings {
                edge_dock_float_x: x,
                edge_dock_float_y: y,
                ..AppSettings::default()
            };
            assert!(matches!(
                validate_dock_settings(&invalid),
                Err(IpcError::InvalidArgument(_))
            ));
        }
    }
}
