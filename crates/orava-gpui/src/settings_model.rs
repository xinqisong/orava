//! 持久化设置模型、实时状态快照与快捷键解析校验。
use orava_core::{CapturePolicy, RetentionPolicy};
use orava_mailbox::{MailboxConfig, MailboxProvider};
use orava_store::SyncMode;
use orava_sync::{PeerConnectionState, RegularPath, SyncConfig, engine::SyncTransportConfig};
use serde::{Deserialize, Serialize};

pub const SETTINGS_KEY: &str = "app_settings_v1";
pub const APP_VERSION: &str = env!("CARGO_PKG_VERSION");

/// GPUI 隔离实验版默认主面板快捷键（避开正式版 Alt+V）。
pub const DEFAULT_GPUI_SHORTCUT: &str = "Ctrl+Alt+Shift+V";
/// GPUI 隔离实验版默认 P2P 同步端口（避开正式版 41842）。
pub const DEFAULT_GPUI_SYNC_PORT: u16 = 41843;

pub const DOCK_SIZE_MIN: u16 = orava_platform::dock::DOCK_SIZE_MIN;
pub const DOCK_SIZE_MAX: u16 = orava_platform::dock::DOCK_SIZE_MAX;
pub const DOCK_SIZE_STEP: u16 = orava_platform::dock::DOCK_SIZE_STEP;
pub const DOCK_SIZE_DEFAULT: u16 = orava_platform::dock::DOCK_SIZE_DEFAULT;

pub const ALLOWED_IMAGE_MAX_MB: [u32; 4] = [5, 16, 32, 0];
pub const ALLOWED_UCB_WINDOW_SECS: [u32; 3] = [15, 30, 60];
pub const ALLOWED_MAILBOX_RETENTION_DAYS: [u16; 3] = [7, 30, 90];
pub const ALLOWED_MAILBOX_POLL_SECS: [u32; 4] = [30, 60, 180, 300];

#[derive(Debug, Clone, Copy, Eq, PartialEq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum ThemeMode {
    #[default]
    System,
    Light,
    Dark,
}

#[derive(Debug, Clone, Copy, Eq, PartialEq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum PanelLayout {
    #[default]
    BottomCards,
    CenteredList,
}

#[derive(Debug, Clone, Copy, Eq, PartialEq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum DensityMode {
    Compact,
    #[default]
    #[serde(alias = "auto", alias = "standard")]
    Default,
    Comfortable,
}

#[derive(Debug, Clone, Copy, Eq, PartialEq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum EdgeDockEdge {
    Left,
    #[default]
    Right,
}

#[derive(Debug, Clone, Copy, Eq, PartialEq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum EdgeDockStyle {
    #[default]
    #[serde(alias = "tab")]
    Squirrel,
    Minimal,
}

#[derive(Debug, Clone, Copy, Eq, PartialEq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum RelayModeSetting {
    #[default]
    Default,
    Custom,
    Disabled,
}

#[derive(Debug, Clone, Copy, Eq, PartialEq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum MailboxProviderSetting {
    #[default]
    R2,
    CustomS3,
}

impl From<MailboxProviderSetting> for MailboxProvider {
    fn from(value: MailboxProviderSetting) -> Self {
        match value {
            MailboxProviderSetting::R2 => Self::R2,
            MailboxProviderSetting::CustomS3 => Self::CustomS3,
        }
    }
}

fn default_true() -> bool {
    true
}

fn default_dock_size() -> u16 {
    DOCK_SIZE_DEFAULT
}

fn default_language() -> String {
    "system".to_owned()
}

fn default_shortcut() -> String {
    DEFAULT_GPUI_SHORTCUT.to_owned()
}

fn default_max_items() -> u32 {
    1_000
}

fn default_max_age_days() -> u32 {
    30
}

fn default_sync_port() -> Option<u16> {
    Some(DEFAULT_GPUI_SYNC_PORT)
}

fn default_ucb_window_secs() -> u32 {
    30
}

fn default_image_max_mb() -> u32 {
    16
}

fn default_mailbox_region() -> String {
    "auto".to_owned()
}

fn default_mailbox_prefix() -> String {
    orava_mailbox::DEFAULT_PREFIX.to_owned()
}

fn default_mailbox_retention_days() -> u16 {
    30
}

fn default_mailbox_poll_secs() -> u32 {
    60
}

#[derive(Debug, Clone, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GpuiSettings {
    #[serde(default)]
    pub theme: ThemeMode,
    #[serde(default)]
    pub panel_layout: PanelLayout,
    #[serde(default)]
    pub density: DensityMode,
    #[serde(default = "default_language")]
    pub language: String,

    #[serde(default = "default_true")]
    pub edge_dock_enabled: bool,
    #[serde(default)]
    pub edge_dock_style: EdgeDockStyle,
    #[serde(default = "default_dock_size")]
    pub edge_dock_size: u16,
    #[serde(default)]
    pub edge_dock_edge: EdgeDockEdge,
    #[serde(default = "default_true")]
    pub edge_dock_hide_fullscreen: bool,

    #[serde(default = "default_shortcut")]
    pub shortcut: String,
    #[serde(default)]
    pub screenshot_shortcut: Option<String>,

    #[serde(default)]
    pub paused: bool,
    #[serde(default)]
    pub show_sensitive_previews: bool,
    #[serde(default = "default_max_items")]
    pub max_items: u32,
    #[serde(default = "default_max_age_days")]
    pub max_age_days: u32,
    #[serde(default)]
    pub ignored_apps: Vec<String>,

    #[serde(default = "default_true")]
    pub sync_enabled: bool,
    #[serde(default)]
    pub relay_mode: RelayModeSetting,
    #[serde(default)]
    pub custom_relay_url: Option<String>,
    #[serde(default = "default_true")]
    pub lan_discovery: bool,
    #[serde(default = "default_sync_port")]
    pub sync_port: Option<u16>,
    #[serde(default)]
    pub universal_clipboard: bool,
    #[serde(default = "default_ucb_window_secs")]
    pub universal_clipboard_window_secs: u32,
    #[serde(default = "default_image_max_mb")]
    pub auto_fetch_image_max_mb: u32,

    #[serde(default)]
    pub mailbox_enabled: bool,
    #[serde(default)]
    pub mailbox_provider: MailboxProviderSetting,
    #[serde(default)]
    pub mailbox_account_id: Option<String>,
    #[serde(default)]
    pub mailbox_endpoint: Option<String>,
    #[serde(default = "default_mailbox_region")]
    pub mailbox_region: String,
    #[serde(default)]
    pub mailbox_bucket: Option<String>,
    #[serde(default = "default_mailbox_prefix")]
    pub mailbox_prefix: String,
    #[serde(default = "default_true")]
    pub mailbox_path_style: bool,
    #[serde(default = "default_mailbox_retention_days")]
    pub mailbox_retention_days: u16,
    #[serde(default = "default_mailbox_poll_secs")]
    pub mailbox_poll_interval_secs: u32,
    // M2 旧开关默认开启但并未发送过凭据。新协议必须重新明确选择。
    #[serde(default, rename = "shareVerifiedMailboxConfig")]
    pub mailbox_sync_config: bool,
    #[serde(default)]
    pub mailbox_version: Option<(i64, String)>,

    #[serde(default)]
    pub auto_check_updates: bool,
}

impl Default for GpuiSettings {
    fn default() -> Self {
        Self {
            theme: ThemeMode::System,
            panel_layout: PanelLayout::BottomCards,
            density: DensityMode::Default,
            language: default_language(),
            edge_dock_enabled: true,
            edge_dock_style: EdgeDockStyle::Squirrel,
            edge_dock_size: DOCK_SIZE_DEFAULT,
            edge_dock_edge: EdgeDockEdge::Right,
            edge_dock_hide_fullscreen: true,
            shortcut: default_shortcut(),
            screenshot_shortcut: None,
            paused: false,
            show_sensitive_previews: false,
            max_items: default_max_items(),
            max_age_days: default_max_age_days(),
            ignored_apps: Vec::new(),
            sync_enabled: true,
            relay_mode: RelayModeSetting::Default,
            custom_relay_url: None,
            lan_discovery: true,
            sync_port: default_sync_port(),
            universal_clipboard: false,
            universal_clipboard_window_secs: default_ucb_window_secs(),
            auto_fetch_image_max_mb: default_image_max_mb(),
            mailbox_enabled: false,
            mailbox_provider: MailboxProviderSetting::R2,
            mailbox_account_id: None,
            mailbox_endpoint: None,
            mailbox_region: default_mailbox_region(),
            mailbox_bucket: None,
            mailbox_prefix: default_mailbox_prefix(),
            mailbox_path_style: true,
            mailbox_retention_days: default_mailbox_retention_days(),
            mailbox_poll_interval_secs: default_mailbox_poll_secs(),
            mailbox_sync_config: false,
            mailbox_version: None,
            auto_check_updates: false,
        }
    }
}

impl GpuiSettings {
    pub fn from_disk(raw: &str) -> Self {
        let mut s: Self = serde_json::from_str(raw).unwrap_or_default();
        s.edge_dock_size = s.edge_dock_size.clamp(DOCK_SIZE_MIN, DOCK_SIZE_MAX);
        if !(s.edge_dock_size - DOCK_SIZE_MIN).is_multiple_of(DOCK_SIZE_STEP) {
            s.edge_dock_size = ((s.edge_dock_size - DOCK_SIZE_MIN) / DOCK_SIZE_STEP)
                * DOCK_SIZE_STEP
                + DOCK_SIZE_MIN;
        }
        if !ALLOWED_IMAGE_MAX_MB.contains(&s.auto_fetch_image_max_mb) {
            s.auto_fetch_image_max_mb = default_image_max_mb();
        }
        if !ALLOWED_UCB_WINDOW_SECS.contains(&s.universal_clipboard_window_secs) {
            s.universal_clipboard_window_secs = default_ucb_window_secs();
        }
        if !ALLOWED_MAILBOX_RETENTION_DAYS.contains(&s.mailbox_retention_days) {
            s.mailbox_retention_days = default_mailbox_retention_days();
        }
        if !ALLOWED_MAILBOX_POLL_SECS.contains(&s.mailbox_poll_interval_secs) {
            s.mailbox_poll_interval_secs = default_mailbox_poll_secs();
        }
        if s.shortcut.trim().is_empty() || parse_hotkey(&s.shortcut).is_none() {
            s.shortcut = default_shortcut();
        }
        s.custom_relay_url = s
            .custom_relay_url
            .filter(|url| orava_net::validate_relay_url(url).is_ok());
        s.sync_port = match s.sync_port {
            Some(41842) => default_sync_port(),
            p => p.filter(|&p| p >= 1024),
        };
        s.screenshot_shortcut = s
            .screenshot_shortcut
            .filter(|key| parse_hotkey(key).is_some() && !shortcuts_conflict(key, &s.shortcut));

        s
    }

    // 设置窗口只提交本次用户改动，保留托盘、信箱等其他写入者已提交的字段。
    pub fn apply_changes(&mut self, base: &Self, draft: &Self) {
        macro_rules! patch {
            ($($field:ident),*) => { $(if base.$field != draft.$field {
                self.$field.clone_from(&draft.$field);
            })* };
        }
        patch!(
            theme,
            panel_layout,
            density,
            language,
            edge_dock_enabled,
            edge_dock_style,
            edge_dock_size,
            edge_dock_edge,
            edge_dock_hide_fullscreen,
            shortcut,
            screenshot_shortcut,
            paused,
            show_sensitive_previews,
            max_items,
            max_age_days,
            ignored_apps,
            sync_enabled,
            relay_mode,
            custom_relay_url,
            lan_discovery,
            sync_port,
            universal_clipboard,
            universal_clipboard_window_secs,
            auto_fetch_image_max_mb,
            auto_check_updates
        );
    }

    pub fn is_english(&self) -> bool {
        self.language.eq_ignore_ascii_case("en")
            || (self.language == "system" && crate::native::system_english())
    }

    pub fn to_capture_policy(&self) -> CapturePolicy {
        CapturePolicy {
            ignored_apps: self.ignored_apps.clone(),
            ..CapturePolicy::default()
        }
    }

    pub fn to_retention_policy(&self) -> RetentionPolicy {
        RetentionPolicy {
            max_items: (self.max_items > 0).then_some(self.max_items as usize),
            max_age_ms: (self.max_age_days > 0)
                .then_some(u64::from(self.max_age_days) * 24 * 60 * 60 * 1_000),
        }
    }

    pub fn to_sync_config(&self) -> SyncConfig {
        SyncConfig {
            enabled: self.sync_enabled,
            universal_clipboard: self.universal_clipboard,
            universal_clipboard_window_ms: u64::from(self.universal_clipboard_window_secs) * 1_000,
            auto_fetch_blob_max_bytes: u64::from(self.auto_fetch_image_max_mb) * 1024 * 1024,
        }
    }

    pub fn to_sync_transport_config(&self) -> SyncTransportConfig {
        SyncTransportConfig {
            allow_relay: self.relay_mode != RelayModeSetting::Disabled,
            custom_relay_url: self
                .custom_relay_url
                .clone()
                .filter(|_| self.relay_mode == RelayModeSetting::Custom),
            lan_discovery: self.lan_discovery,
            preferred_port: self.sync_port.filter(|&p| p >= 1024),
        }
    }

    pub fn set_mailbox_config(&mut self, cfg: MailboxConfig) {
        self.mailbox_provider = match cfg.provider {
            MailboxProvider::R2 => MailboxProviderSetting::R2,
            MailboxProvider::CustomS3 => MailboxProviderSetting::CustomS3,
        };
        self.mailbox_account_id = cfg.account_id;
        self.mailbox_endpoint = cfg.endpoint;
        self.mailbox_region = cfg.region;
        self.mailbox_bucket = Some(cfg.bucket);
        self.mailbox_prefix = cfg.prefix;
        self.mailbox_path_style = cfg.path_style;
        self.mailbox_retention_days = cfg.retention_days;
    }

    pub fn to_mailbox_config(&self) -> Option<MailboxConfig> {
        let bucket = self
            .mailbox_bucket
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())?
            .to_owned();
        Some(MailboxConfig {
            provider: self.mailbox_provider.into(),
            account_id: self
                .mailbox_account_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned),
            endpoint: self
                .mailbox_endpoint
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned),
            region: self.mailbox_region.trim().to_owned(),
            bucket,
            prefix: self.mailbox_prefix.clone(),
            path_style: self.mailbox_path_style,
            retention_days: self.mailbox_retention_days,
            auto_fetch_blob_max_bytes: u64::from(self.auto_fetch_image_max_mb) * 1024 * 1024,
        })
    }
}

#[derive(Debug, Clone, Default)]
pub struct AutostartSnapshot {
    pub supported: bool,
    pub enabled: bool,
    pub blocked_by_system: bool,
    pub read_error: bool,
}

#[derive(Debug, Clone, Default)]
pub struct StorageStats {
    pub count: u64,
    pub blob_count: u64,
    pub total_bytes: u64,
    pub data_dir: String,
}

#[derive(Debug, Clone)]
pub struct SyncDeviceSnapshot {
    pub device_id: String,
    pub name: String,
    pub platform: String,
    pub sync_mode: SyncMode,
    pub state: PeerConnectionState,
    pub transport_path: RegularPath,
    pub rtt_ms: Option<u32>,
}

#[derive(Debug, Clone, Default)]
pub struct SyncStatusSnapshot {
    pub transport_ready: bool,
    pub transport_start_failed: bool,
    pub local_device_id: String,
    pub device_name: String,
    pub local_direct_addrs: Vec<String>,
    pub online_count: u32,
    pub devices: Vec<SyncDeviceSnapshot>,
}

#[derive(Debug, Clone, Copy, Eq, PartialEq, Default)]
pub enum MailboxRunPhase {
    #[default]
    Disabled,
    Idle,
    Syncing,
    Backoff,
    CircuitBroken,
}

#[derive(Debug, Clone, Default)]
pub struct MailboxStatusSnapshot {
    pub enabled: bool,
    pub configured: bool,
    pub phase: MailboxRunPhase,
    pub pending_ops: u32,
    pub last_error_code: Option<String>,
}

pub struct MailboxFormSubmission {
    pub provider: MailboxProviderSetting,
    pub account_id: Option<String>,
    pub endpoint: Option<String>,
    pub region: String,
    pub bucket: String,
    pub prefix: String,
    pub path_style: bool,
    pub retention_days: u16,
    pub poll_interval_secs: u32,
    pub sync_config: bool,
    pub access_key_id: Option<String>,
    pub secret_access_key: Option<String>,
}

impl Drop for MailboxFormSubmission {
    fn drop(&mut self) {
        use zeroize::Zeroize;
        self.access_key_id.zeroize();
        self.secret_access_key.zeroize();
    }
}

#[derive(Clone)]
pub struct BackupPreviewInfo {
    pub scope: orava_store::BackupScope,
    pub item_count: u32,
    pub pinned_count: u32,
    pub duplicate_count: u32,
    pub would_import_count: u32,
}

#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub enum ChecksumVerification {
    Verified,
    Missing,
    Invalid,
    #[allow(dead_code)]
    SkippedUpToDate,
}

#[derive(Debug, Clone)]
pub enum UpdateCheckState {
    Idle,
    Checking,
    UpToDate {
        latest_version: Option<String>,
        checksum_status: ChecksumVerification,
    },
    Available {
        latest_version: String,
        release_url: String,
        release_notes: Option<String>,
        asset_name: Option<String>,
        asset_size_bytes: Option<u32>,
        checksum_status: ChecksumVerification,
        checksum_sha256_prefix: Option<String>,
    },
    Error(String),
}

/// 解析类似 `Ctrl+Alt+Shift+V` 的组合键为 `(ctrl, alt, shift, win, vk_code)`。
#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub struct ParsedHotkey {
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
    pub win: bool,
    pub vk: u32,
}

pub fn parse_hotkey(raw: &str) -> Option<ParsedHotkey> {
    let mut ctrl = false;
    let mut alt = false;
    let mut shift = false;
    let mut win = false;
    let mut key: Option<u32> = None;

    for part in raw.split('+').map(str::trim).filter(|s| !s.is_empty()) {
        match part.to_ascii_lowercase().as_str() {
            "ctrl" | "control" | "commandorcontrol" => ctrl = true,
            "alt" | "option" => alt = true,
            "shift" => shift = true,
            "win" | "super" | "meta" | "cmd" => win = true,
            other => {
                if key.is_some() {
                    return None;
                }
                key = parse_vk(other);
                key?;
            }
        }
    }

    let vk = key?;
    if !ctrl && !alt && !win {
        return None;
    }
    Some(ParsedHotkey {
        ctrl,
        alt,
        shift,
        win,
        vk,
    })
}

fn parse_vk(name: &str) -> Option<u32> {
    let bytes = name.as_bytes();
    if bytes.len() == 1 {
        let b = bytes[0].to_ascii_uppercase();
        if b.is_ascii_alphanumeric() {
            return Some(u32::from(b));
        }
    }
    if let Some(num) = name
        .strip_prefix('f')
        .or_else(|| name.strip_prefix('F'))
        .and_then(|rest| rest.parse::<u32>().ok())
        && (1..=12).contains(&num)
    {
        return Some(0x70 + (num - 1));
    }
    match name.to_ascii_lowercase().as_str() {
        "space" => Some(0x20),
        "enter" | "return" => Some(0x0D),
        "tab" => Some(0x09),
        "backspace" => Some(0x08),
        "insert" => Some(0x2D),
        "delete" => Some(0x2E),
        "home" => Some(0x24),
        "end" => Some(0x23),
        "pageup" => Some(0x21),
        "pagedown" => Some(0x22),
        "up" => Some(0x26),
        "down" => Some(0x28),
        "left" => Some(0x25),
        "right" => Some(0x27),
        _ => None,
    }
}

/// 将 GPUI 按键事件标准化为快捷键字符串，返回 `Err(reason_key)` 表示非法或保留键。
pub fn format_gpui_keystroke(ks: &gpui::Keystroke) -> Result<String, &'static str> {
    let key = ks.key.as_str();
    let lower = key.to_ascii_lowercase();
    if matches!(
        lower.as_str(),
        "control" | "alt" | "shift" | "platform" | "meta" | "super"
    ) {
        return Err("modifier_only");
    }
    if ks.modifiers.platform {
        return Err("reserved");
    }
    if !ks.modifiers.control && !ks.modifiers.alt {
        return Err("invalid");
    }
    let normalized = if key.len() == 1 && key.as_bytes()[0].is_ascii_alphanumeric() {
        key.to_ascii_uppercase()
    } else if let Some(rest) = lower.strip_prefix('f')
        && rest.parse::<u8>().is_ok_and(|n| (1..=12).contains(&n))
    {
        format!("F{rest}")
    } else {
        match lower.as_str() {
            "space" => "Space".to_owned(),
            "insert" => "Insert".to_owned(),
            "home" => "Home".to_owned(),
            "end" => "End".to_owned(),
            "pageup" => "PageUp".to_owned(),
            "pagedown" => "PageDown".to_owned(),
            _ => return Err("reserved"),
        }
    };
    let mut parts = Vec::with_capacity(4);
    if ks.modifiers.control {
        parts.push("Ctrl".to_owned());
    }
    if ks.modifiers.alt {
        parts.push("Alt".to_owned());
    }
    if ks.modifiers.shift {
        parts.push("Shift".to_owned());
    }
    parts.push(normalized);
    let chord = parts.join("+");
    if is_reserved_shortcut(&chord) {
        return Err("reserved");
    }
    Ok(chord)
}

fn is_reserved_shortcut(chord: &str) -> bool {
    matches!(
        chord.to_ascii_lowercase().as_str(),
        "ctrl+c"
            | "ctrl+v"
            | "ctrl+x"
            | "ctrl+a"
            | "ctrl+z"
            | "ctrl+p"
            | "alt+f4"
            | "ctrl+alt+delete"
    )
}

pub fn shortcuts_conflict(a: &str, b: &str) -> bool {
    match (parse_hotkey(a), parse_hotkey(b)) {
        (Some(pa), Some(pb)) => pa == pb,
        _ => a.eq_ignore_ascii_case(b),
    }
}

pub fn format_bytes(bytes: u64) -> String {
    if bytes < 1024 {
        format!("{bytes} B")
    } else if bytes < 1024 * 1024 {
        format!("{:.1} KB", bytes as f64 / 1024.0)
    } else if bytes < 1024 * 1024 * 1024 {
        format!("{:.2} MB", bytes as f64 / (1024.0 * 1024.0))
    } else {
        format!("{:.2} GB", bytes as f64 / (1024.0 * 1024.0 * 1024.0))
    }
}

pub fn short_device_id(id: &str) -> String {
    if id.len() <= 16 {
        id.to_owned()
    } else {
        format!("{}…{}", &id[..8], &id[id.len() - 8..])
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {

    #[test]
    fn stale_settings_ack_cannot_revert_concurrent_privacy_or_mailbox_changes() {
        let base = GpuiSettings::default();
        let mut latest = base.clone();
        latest.paused = true;
        latest.mailbox_enabled = true;
        let mut draft = base.clone();
        draft.language = "en".into();
        latest.apply_changes(&base, &draft);
        assert!(latest.paused && latest.mailbox_enabled && latest.is_english());
    }

    #[test]
    fn review_rejects_production_port_and_colliding_hotkeys() {
        let s = GpuiSettings::from_disk(
            r#"{"syncPort":41842,"screenshotShortcut":"Shift+Ctrl+Alt+V"}"#,
        );
        assert_eq!(s.sync_port, Some(41843));
        assert!(s.screenshot_shortcut.is_none());
    }
    use super::*;

    #[test]
    fn obsolete_mailbox_switch_never_grants_credential_sharing() {
        let s = GpuiSettings::from_disk(r#"{"mailboxSyncConfig":true}"#);
        assert!(!s.mailbox_sync_config);
    }

    #[test]
    fn defaults_strictly_isolate_port_and_shortcut() {
        let s = GpuiSettings::default();
        assert_eq!(s.sync_port, Some(41843));
        assert_ne!(s.sync_port, Some(41842));
        assert_eq!(s.shortcut, "Ctrl+Alt+Shift+V");
        assert_ne!(s.shortcut, "Alt+V");
        assert_eq!(s.edge_dock_size, 60);
        assert!(!s.auto_check_updates);
    }

    #[test]
    fn settings_disk_roundtrip_and_sanitization() {
        let mut s = GpuiSettings {
            theme: ThemeMode::Dark,
            panel_layout: PanelLayout::CenteredList,
            density: DensityMode::Compact,
            language: "en".to_owned(),
            edge_dock_size: 74,
            edge_dock_style: EdgeDockStyle::Minimal,
            max_items: 500,
            max_age_days: 0,
            ignored_apps: vec!["1Password".into(), "KeePassXC".into()],
            ..GpuiSettings::default()
        };
        let raw = serde_json::to_string(&s).unwrap();
        let loaded = GpuiSettings::from_disk(&raw);
        assert_eq!(loaded, s);

        // 非法值自动收敛
        s.edge_dock_size = 73;
        s.sync_port = Some(80);
        let raw_bad = serde_json::to_string(&s).unwrap();
        let sanitized = GpuiSettings::from_disk(&raw_bad);
        assert_eq!(sanitized.edge_dock_size, 72);
        assert_eq!(sanitized.sync_port, None);
    }

    #[test]
    fn hotkey_parsing_and_conflict_detection() {
        let p = parse_hotkey("Ctrl+Alt+Shift+V").unwrap();
        assert!(p.ctrl && p.alt && p.shift && !p.win && p.vk == u32::from(b'V'));
        assert!(parse_hotkey("V").is_none());
        assert!(parse_hotkey("Shift+V").is_none());
        assert!(shortcuts_conflict("Ctrl+Alt+V", "alt+ctrl+v"));
        assert!(!shortcuts_conflict("Ctrl+Alt+V", "Ctrl+Shift+V"));
    }
}
