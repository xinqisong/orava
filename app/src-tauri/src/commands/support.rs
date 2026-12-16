//! 关于页：只在用户请求时读取本地日志尾部。不把日志行、路径或底层错误传给 WebView。

use std::fs::{self, File};
use std::io::{self, Read, Seek, SeekFrom};
use std::path::Path;

use serde::Serialize;
use specta::Type;
use tauri::{State, WebviewWindow};

use crate::error::IpcError;
use crate::state::AppState;

const MAX_BYTES: u64 = 128 * 1024;
const MAX_EVENTS: usize = 20;

#[derive(Debug, Clone, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub enum DiagnosticLevel {
    Info,
    Warn,
    Error,
}

#[derive(Debug, Clone, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub enum DiagnosticEvent {
    Started,
    SyncStarted,
    StorageUpgraded,
    RelayThrottled,
    SyncRejected,
    SyncFailed,
    SyncHandshakeStarted,
    SyncSessionReady,
    SyncReconnectWaiting,
    SyncPhaseChanged,
    SyncExchangeConfirmed,
    SyncExchangeFailed,
    SyncContentApplied,
    SyncContentRejected,
    SyncDialFailed,
    SyncSessionEnded,
    SyncSessionIdle,
    SyncKeepaliveTimeout,
    SyncAttachmentApplied,
    SyncAttachmentFailed,
    SyncProbeReached,
    SyncProbeUnsupported,
    SyncProbeUndetermined,
    PasteFallback,
    HistoryWriteFailed,
    CaptureFailed,
    ScreenshotHistoryFailed,
    ScreenshotSyncFailed,
    ShortcutFailed,
    PanelFailed,
    TrayFailed,
    KeychainFailed,
    StorageFailed,
    ClipboardFailed,
    ApplicationFailed,
}

#[derive(Debug, Clone, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct DiagnosticEntry {
    at: String,
    level: DiagnosticLevel,
    event: DiagnosticEvent,
    #[serde(skip_serializing_if = "Option::is_none")]
    peer_trace: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    phase: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    duration_ms: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    coalesced: Option<u32>,
}

fn settings_only(label: &str) -> Result<(), IpcError> {
    if label != "settings" {
        return Err(IpcError::InvalidArgument("settings window required".into()));
    }
    Ok(())
}

#[tauri::command]
pub async fn support_diagnostics(
    window: WebviewWindow,
    state: State<'_, AppState>,
) -> Result<Vec<DiagnosticEntry>, IpcError> {
    settings_only(window.label())?;
    let dir = crate::paths::logs_dir(&state.data_dir);
    tauri::async_runtime::spawn_blocking(move || read_latest(&dir))
        .await
        .map_err(|_| IpcError::Internal("diagnostics unavailable".into()))?
        .map_err(|_| IpcError::Storage("diagnostics unavailable".into()))
}

#[tauri::command]
pub async fn support_open_issue(window: WebviewWindow) -> Result<(), IpcError> {
    settings_only(window.label())?;
    tauri::async_runtime::spawn_blocking(orava_platform::support::open_issue)
        .await
        .map_err(|_| IpcError::Internal("browser unavailable".into()))?
        .map_err(|_| IpcError::Platform("browser unavailable".into()))
}

fn date_shape(date: &str) -> bool {
    date.len() == 10
        && date.bytes().enumerate().all(|(i, b)| match i {
            4 | 7 => b == b'-',
            _ => b.is_ascii_digit(),
        })
}

fn read_latest(dir: &Path) -> io::Result<Vec<DiagnosticEntry>> {
    match fs::symlink_metadata(dir) {
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Ok(meta) if meta.is_dir() && !meta.is_symlink() => {}
        Ok(_) => return Err(io::ErrorKind::InvalidData.into()),
        Err(err) => return Err(err),
    }
    // tracing_appender::rolling::daily 输出的日期已经可按文件名排序。
    let mut latest = None;
    for item in fs::read_dir(dir)? {
        let item = item?;
        let name = item.file_name();
        let Some(date) = name.to_str().and_then(|s| s.strip_prefix("orava.log.")) else {
            continue;
        };
        if date_shape(date)
            && item.file_type()?.is_file()
            && latest.as_ref().is_none_or(|n| n < &name)
        {
            latest = Some(name);
        }
    }
    let Some(name) = latest else {
        return Ok(Vec::new());
    };
    let mut file = File::open(dir.join(name))?;
    let size = file.metadata()?.len();
    let start = size.saturating_sub(MAX_BYTES);
    file.seek(SeekFrom::Start(start))?;
    let mut bytes = Vec::new();
    file.take(MAX_BYTES).read_to_end(&mut bytes)?;
    // 忽略从中间截断的首行和写入中的末行；按行校验 UTF-8。
    let Some(end) = bytes.iter().rposition(|&b| b == b'\n') else {
        return Ok(Vec::new());
    };
    let first = if start == 0 {
        0
    } else {
        bytes[..end]
            .iter()
            .position(|&b| b == b'\n')
            .map_or(end, |i| i + 1)
    };
    Ok(bytes[first..end]
        .rsplit(|&b| b == b'\n')
        .filter_map(|line| parse_entry(std::str::from_utf8(line).ok()?))
        .take(MAX_EVENTS)
        .collect())
}

// 仅接受 tracing 的 UTC 时间格式。秒以下的小数仅校验，不导出。
fn timestamp(raw: &str) -> Option<String> {
    let value = raw.strip_suffix('Z')?;
    let (time, fraction) = value.split_once('.').unwrap_or((value, "0"));
    if !(1..=9).contains(&fraction.len())
        || !fraction.bytes().all(|b| b.is_ascii_digit())
        || time.len() != 19
        || !date_shape(time.get(..10)?)
        || !time.bytes().enumerate().skip(10).all(|(i, b)| match i {
            10 => b == b'T',
            13 | 16 => b == b':',
            _ => b.is_ascii_digit(),
        })
    {
        return None;
    }
    if !("01"..="12").contains(&&time[5..7])
        || !("01"..="31").contains(&&time[8..10])
        || &time[11..13] > "23"
        || &time[14..16] > "59"
        || &time[17..19] > "59"
    {
        return None;
    }
    Some(format!("{time}Z"))
}

fn diagnostic_field<'a>(message: &'a str, name: &str) -> Option<&'a str> {
    message
        .split_whitespace()
        .filter_map(|token| token.split_once('='))
        .find_map(|(key, value)| (key == name).then_some(value.trim_matches('"')))
}
fn diagnostic_kind(kind: &str) -> Option<DiagnosticEvent> {
    use DiagnosticEvent as E;
    Some(match kind {
        "handshake_started" => E::SyncHandshakeStarted,
        "session_ready" => E::SyncSessionReady,
        "reconnect_waiting" => E::SyncReconnectWaiting,
        "phase_changed" => E::SyncPhaseChanged,
        "exchange_confirmed" => E::SyncExchangeConfirmed,
        "exchange_failed" => E::SyncExchangeFailed,
        "content_applied" => E::SyncContentApplied,
        "content_rejected" => E::SyncContentRejected,
        "dial_failed" => E::SyncDialFailed,
        "session_ended" => E::SyncSessionEnded,
        "session_idle_close" => E::SyncSessionIdle,
        "keepalive_timeout" => E::SyncKeepaliveTimeout,
        "attachment_applied" => E::SyncAttachmentApplied,
        "attachment_failed" => E::SyncAttachmentFailed,
        "probe_reached" => E::SyncProbeReached,
        "probe_unsupported" => E::SyncProbeUnsupported,
        "probe_undetermined" => E::SyncProbeUndetermined,
        _ => return None,
    })
}

fn parse_entry(line: &str) -> Option<DiagnosticEntry> {
    use DiagnosticEvent as Event;
    use DiagnosticLevel as Level;
    let (time, rest) = line.split_once(' ')?;
    let (severity, rest) = rest.trim_start().split_once(' ')?;
    let (target, message) = rest.trim_start().split_once(": ")?;
    let level = match severity {
        "INFO" => Level::Info,
        "WARN" => Level::Warn,
        "ERROR" => Level::Error,
        _ => return None,
    };
    // 正向匹配稳定的事件类别。原始 fields、span、网络地址及未知消息一律不外传。
    if target == "orava.sync.diagnostic" && message.starts_with("sync diagnostic ") {
        let event = diagnostic_kind(diagnostic_field(message, "kind")?)?;
        let peer_trace = diagnostic_field(message, "peer_trace")
            .filter(|s| s.len() == 8 && s.bytes().all(|b| b.is_ascii_hexdigit()))
            .map(str::to_owned);
        let phase = diagnostic_field(message, "phase")
            .filter(|s| {
                matches!(
                    *s,
                    "idle" | "connecting" | "handshaking" | "catching_up" | "live" | "backoff"
                )
            })
            .map(str::to_owned);
        let duration_ms = diagnostic_field(message, "duration_ms")
            .and_then(|v| v.parse::<u32>().ok())
            .filter(|v| (1..=60_000).contains(v));
        let coalesced = diagnostic_field(message, "coalesced")
            .and_then(|v| v.parse::<u32>().ok())
            .filter(|v| *v > 0);
        return Some(DiagnosticEntry {
            at: timestamp(time)?,
            level,
            event,
            peer_trace,
            phase,
            duration_ms,
            coalesced,
        });
    }
    let event = match target {
        "orava_lib" if message.starts_with("Orava initialized") => Event::Started,
        "orava_lib::sync_runtime" if message.starts_with("iroh P2P sync transport started") => {
            Event::SyncStarted
        }
        "orava_store::migrate" if message.starts_with("applied SQLite migration") => {
            Event::StorageUpgraded
        }
        _ if matches!(level, Level::Info) => return None,
        _ if rest.contains(
            "iroh::socket::transports::relay::actor: The relay is rate-limiting this endpoint",
        ) =>
        {
            Event::RelayThrottled
        }
        "orava_sync::engine"
            if message.starts_with("rejected remote op")
                || message.starts_with("rejected deferred remote op") =>
        {
            Event::SyncRejected
        }
        "orava_sync::engine" | "orava_lib::sync_runtime" => Event::SyncFailed,
        "orava_lib::commands::clips" if message.starts_with("auto-paste unavailable") => {
            Event::PasteFallback
        }
        "orava_lib::commands::clips" => Event::SyncFailed,
        "orava_lib::capture" if message.starts_with("failed to store clip") => {
            Event::HistoryWriteFailed
        }
        "orava_lib::capture" if message.contains("sync op") => Event::SyncFailed,
        "orava_lib::capture" => Event::CaptureFailed,
        "orava_lib::screenshot"
            if message.starts_with("screenshot copied; local history unavailable") =>
        {
            Event::ScreenshotHistoryFailed
        }
        "orava_lib::screenshot"
            if message.starts_with("screenshot saved locally; sync enqueue failed") =>
        {
            Event::ScreenshotSyncFailed
        }
        "orava_lib::hotkey" => Event::ShortcutFailed,
        "orava_lib::panel" => Event::PanelFailed,
        "orava_lib::tray" | "orava_lib::tray::brand" | "orava_lib::commands::settings" => {
            Event::TrayFailed
        }
        "orava_lib::secrets" => Event::KeychainFailed,
        "orava_store::blobs" => Event::StorageFailed,
        "orava_platform::windows" => Event::ClipboardFailed,
        "orava_lib" => Event::ApplicationFailed,
        _ => return None,
    };
    Some(DiagnosticEntry {
        at: timestamp(time)?,
        level,
        event,
        peer_trace: None,
        phase: None,
        duration_ms: None,
        coalesced: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const START: &str = "2026-12-15T12:00:00.123456Z  INFO orava_lib: Orava initialized app_name=secret device_id=private data_dir=C:\\private\n";

    #[test]
    fn output_is_a_closed_schema_not_a_scrubbed_line() -> anyhow::Result<()> {
        let sample = parse_entry(START).ok_or_else(|| anyhow::anyhow!("missing entry"))?;
        assert_eq!(
            serde_json::to_value(sample)?,
            serde_json::json!({
                "at": "2026-12-15T12:00:00Z", "level": "info", "event": "started"
            })
        );
        for (input, expected) in [
            (
                "WARN orava_sync::engine: rejected remote op during catchup peer=private error=secret",
                "syncRejected",
            ),
            (
                "WARN endpoint{id=private}:relay{url=https://private}: iroh::socket::transports::relay::actor: The relay is rate-limiting this endpoint; secret",
                "relayThrottled",
            ),
            (
                "WARN orava_lib::screenshot: screenshot saved locally; sync enqueue failed",
                "screenshotSyncFailed",
            ),
            (
                "WARN orava_lib::commands::clips: auto-paste unavailable, fell back to clipboard copy error=secret",
                "pasteFallback",
            ),
            (
                "ERROR orava_lib::capture: failed to store clip token=private",
                "historyWriteFailed",
            ),
        ] {
            let row = parse_entry(&format!("2026-12-15T12:00:00Z {input}"));
            let json = serde_json::to_value(row)?;
            assert_eq!(json["event"], expected);
            assert!(!json.to_string().contains("secret") && !json.to_string().contains("private"));
        }
        Ok(())
    }

    #[test]
    fn unrelated_records_and_invalid_time_do_not_cross_ipc() {
        for bad in [
            "secret",
            "2026-12-15T12:00:00.secretZ",
            "2026-12-15T99:00:00Z",
            "2026-12-15T12:00:00Z/token",
            "2026-12-15T12:00:00+09:00",
        ] {
            assert!(parse_entry(&format!("{bad} WARN orava_lib: secret")).is_none());
        }
        for bad in [
            "DEBUG orava_lib: something",
            "INFO orava_lib: unknown",
            "WARN unrelated: secret",
            "WARN orava_lib::screenshot: unknown",
        ] {
            assert!(parse_entry(&format!("2026-12-15T12:00:00Z {bad}")).is_none());
        }
    }

    #[test]
    fn reads_only_latest_daily_file_and_only_complete_records() -> anyhow::Result<()> {
        let tmp = tempfile::tempdir()?;
        let dir = tmp.path().join("logs");
        assert!(read_latest(&dir)?.is_empty());
        fs::create_dir(&dir)?;
        fs::write(dir.join("orava.log.2026-12-15.bak"), START)?;
        fs::write(dir.join("orava.log.9999-XX-xx"), START)?;
        fs::create_dir(dir.join("orava.log.9999-11-01"))?;
        assert!(read_latest(&dir)?.is_empty());
        fs::write(dir.join("orava.log.2026-12-14"), START)?;
        let latest = dir.join("orava.log.2026-12-15");
        fs::write(&latest, "")?;
        assert!(read_latest(&dir)?.is_empty());
        fs::write(&latest, format!("\n{START}{START}{}", START.trim_end()))?;
        assert_eq!(read_latest(&dir)?.len(), 2);
        assert!(read_latest(&latest).is_err());
        Ok(())
    }

    #[test]
    fn limits_bytes_then_events_with_newest_first() -> anyhow::Result<()> {
        let tmp = tempfile::tempdir()?;
        let file = tmp.path().join("orava.log.2026-12-15");
        fs::write(
            &file,
            format!("{START}{}\n{START}", "x".repeat(MAX_BYTES as usize)),
        )?;
        assert_eq!(read_latest(tmp.path())?.len(), 1);
        let rows: String = (0..30)
            .map(|i| START.replace("12:00:00", &format!("12:00:{i:02}")))
            .collect();
        fs::write(&file, rows)?;
        let result = read_latest(tmp.path())?;
        assert_eq!(result.len(), MAX_EVENTS);
        assert_eq!(result[0].at, "2026-12-15T12:00:29Z");
        assert_eq!(result[MAX_EVENTS - 1].at, "2026-12-15T12:00:10Z");
        Ok(())
    }

    #[test]
    fn settings_window_is_the_only_consumer() {
        assert!(settings_only("settings").is_ok());
        for label in [
            "",
            "Settings",
            "settings_1",
            "panel",
            "screenshot_editor",
            "screenshot_pin_0",
        ] {
            assert!(settings_only(label).is_err());
        }
    }
}

#[cfg(test)]
mod redacted_sync_diagnostic_tests {
    use super::*;
    #[test]
    fn keepalive_timeout_exposes_only_safe_diagnostics() {
        let line = r#"2026-12-16T05:30:02Z INFO orava.sync.diagnostic: sync diagnostic kind="keepalive_timeout" peer_trace=00A19c2D addr=10.1.2.3:4567 relay=https://private.example/token clipboard="do not show""#;
        let entry = parse_entry(line).unwrap();
        assert_eq!(
            serde_json::to_value(&entry.event).unwrap(),
            "syncKeepaliveTimeout"
        );
        assert_eq!(entry.peer_trace.as_deref(), Some("00A19c2D"));
        let serialized = serde_json::to_string(&entry).unwrap();
        for secret in ["10.1.2.3", "private.example", "token", "do not show"] {
            assert!(!serialized.contains(secret));
        }
    }

    #[test]
    fn retains_only_the_allowlisted_fields_for_scoped_diagnostics() {
        let line = r#"2026-12-16T05:30:02Z INFO orava.sync.diagnostic: sync diagnostic kind="attachment_applied" phase="live" peer_trace=00A19c2D duration_ms=91 coalesced=4 device=123456789abcdef private_path=/anything clipboard="do not show""#;
        let entry = parse_entry(line).unwrap();
        assert!(matches!(
            entry.event,
            DiagnosticEvent::SyncAttachmentApplied
        ));
        assert_eq!(entry.peer_trace.as_deref(), Some("00A19c2D"));
        assert_eq!(entry.phase.as_deref(), Some("live"));
        assert_eq!(entry.duration_ms, Some(91));
        assert_eq!(entry.coalesced, Some(4));
        let serialized = serde_json::to_string(&entry).unwrap();
        for secret in ["123456789abcdef", "/anything", "do not show"] {
            assert!(!serialized.contains(secret));
        }
        let forged = line
            .replace("peer_trace=00A19c2D", "peer_trace=long_private_raw")
            .replace("duration_ms=91", "duration_ms=600001");
        let entry = parse_entry(&forged).unwrap();
        assert!(entry.peer_trace.is_none() && entry.duration_ms.is_none());
        assert!(parse_entry(&line.replace("attachment_applied", "unknown_kind")).is_none());
    }
}
