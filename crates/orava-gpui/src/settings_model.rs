//! 持久化设置模型、实时状态快照与快捷键解析校验。
use orava_core::{CapturePolicy, RetentionPolicy};
use orava_mailbox::{MailboxConfig, MailboxProvider};
use orava_store::SyncMode;
use orava_sync::{PeerConnectionState, RegularPath, SyncConfig, engine::SyncTransportConfig};
use serde::{Deserialize, Serialize};

pub const SETTINGS_KEY: &str = "app_settings_v1";
pub const APP_VERSION: &str = env!("CARGO_PKG_VERSION");

/// 正式版默认主面板快捷键。
pub const DEFAULT_PROD_SHORTCUT: &str = "Alt+V";
/// 开发 / 测试构建默认主面板快捷键（避开正式版 Alt+V）。
pub const DEFAULT_DEV_SHORTCUT: &str = "Ctrl+Alt+Shift+V";
/// 正式版默认 P2P 同步端口。
pub const DEFAULT_PROD_SYNC_PORT: u16 = 41842;
/// 开发 / 测试构建默认 P2P 同步端口（避开正式版 41842）。
pub const DEFAULT_DEV_SYNC_PORT: u16 = 41843;

pub const fn default_shortcut_for(is_dev: bool) -> &'static str {
    if is_dev {
        DEFAULT_DEV_SHORTCUT
    } else {
        DEFAULT_PROD_SHORTCUT
    }
}

pub const fn default_sync_port_for(is_dev: bool) -> u16 {
    if is_dev {
        DEFAULT_DEV_SYNC_PORT
    } else {
        DEFAULT_PROD_SYNC_PORT
    }
}

pub const fn current_default_shortcut() -> &'static str {
    default_shortcut_for(crate::is_dev_build())
}

pub const fn current_default_sync_port() -> u16 {
    default_sync_port_for(crate::is_dev_build())
}

pub const DOCK_SIZE_MIN: u16 = orava_platform::dock::DOCK_SIZE_MIN;
pub const DOCK_SIZE_MAX: u16 = orava_platform::dock::DOCK_SIZE_MAX;
pub const DOCK_SIZE_STEP: u16 = orava_platform::dock::DOCK_SIZE_STEP;
pub const DOCK_SIZE_DEFAULT: u16 = orava_platform::dock::DOCK_SIZE_DEFAULT;

pub const ALLOWED_IMAGE_MAX_MB: [u32; 4] = [5, 16, 32, 0];
pub const ALLOWED_UCB_WINDOW_SECS: [u32; 3] = [15, 30, 60];
pub const ALLOWED_MAILBOX_RETENTION_DAYS: [u16; 3] = [7, 30, 90];
pub const ALLOWED_MAILBOX_POLL_SECS: [u32; 4] = [30, 60, 180, 300];
pub const ALLOWED_RECORD_FPS: [u8; 3] = [10, 12, 15];
pub const ALLOWED_RECORD_SCALE_PCT: [u8; 2] = [75, 100];
pub const DEFAULT_RECORD_FPS: u8 = 12;
pub const DEFAULT_RECORD_SCALE_PCT: u8 = 100;
pub const DEFAULT_RECORDINGS_SUBDIR: &str = "Orava Recordings";

#[derive(Debug, Clone, Copy, Eq, PartialEq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum ThemeMode {
    #[default]
    System,
    Light,
    Dark,
}

#[derive(Debug, Clone, Copy, Eq, PartialEq, Serialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum PanelLayout {
    #[default]
    BottomCards,
    CenteredList,
}

// 未知或新版本的布局值安全回退为 BottomCards，不导致整份设置反序列化失败。
impl<'de> Deserialize<'de> for PanelLayout {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Ok(
            match serde_json::Value::deserialize(deserializer)?.as_str() {
                Some("centered_list") => Self::CenteredList,
                _ => Self::BottomCards,
            },
        )
    }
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
    current_default_shortcut().to_owned()
}

fn default_max_items() -> u32 {
    1_000
}

fn default_max_age_days() -> u32 {
    30
}

fn default_sync_port() -> Option<u16> {
    Some(current_default_sync_port())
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

fn default_record_fps() -> u8 {
    DEFAULT_RECORD_FPS
}

fn default_record_scale_pct() -> u8 {
    DEFAULT_RECORD_SCALE_PCT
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
    pub color_picker_shortcut: Option<String>,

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
    #[serde(default)]
    pub custom_groups: Vec<String>,

    #[serde(default)]
    pub recordings_dir: Option<String>,
    #[serde(default = "default_record_fps")]
    pub record_fps: u8,
    #[serde(default = "default_record_scale_pct")]
    pub record_scale_pct: u8,
    #[serde(default = "default_true")]
    pub record_cursor: bool,
}

impl Default for GpuiSettings {
    fn default() -> Self {
        Self::default_for(crate::is_dev_build())
    }
}

impl GpuiSettings {
    pub fn default_for(is_dev: bool) -> Self {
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
            shortcut: default_shortcut_for(is_dev).to_owned(),
            screenshot_shortcut: None,
            color_picker_shortcut: None,
            paused: false,
            show_sensitive_previews: false,
            max_items: default_max_items(),
            max_age_days: default_max_age_days(),
            ignored_apps: Vec::new(),
            sync_enabled: true,
            relay_mode: RelayModeSetting::Default,
            custom_relay_url: None,
            lan_discovery: true,
            sync_port: Some(default_sync_port_for(is_dev)),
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
            custom_groups: Vec::new(),
            recordings_dir: None,
            record_fps: DEFAULT_RECORD_FPS,
            record_scale_pct: DEFAULT_RECORD_SCALE_PCT,
            record_cursor: true,
        }
    }

    #[cfg(test)]
    pub fn from_disk(raw: &str) -> Self {
        Self::from_disk_for(raw, crate::is_dev_build())
    }

    pub fn from_disk_for(raw: &str, is_dev: bool) -> Self {
        let obj = serde_json::from_str::<serde_json::Value>(raw)
            .ok()
            .and_then(|v| v.as_object().cloned());
        let mut s: Self = serde_json::from_str(raw).unwrap_or_else(|_| Self::default_for(is_dev));
        if let Some(map) = &obj {
            if !map.contains_key("shortcut") {
                s.shortcut = default_shortcut_for(is_dev).to_owned();
            }
            if !map.contains_key("syncPort") {
                s.sync_port = Some(default_sync_port_for(is_dev));
            }
            // 兼容早期 v0.1.x 仅有 allowRelay=false 且尚无 relayMode 的旧配置，避免升级后意外重新开启中继。
            if !map.contains_key("relayMode")
                && map.get("allowRelay").and_then(serde_json::Value::as_bool) == Some(false)
            {
                s.relay_mode = RelayModeSetting::Disabled;
            }
        }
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
            s.shortcut = default_shortcut_for(is_dev).to_owned();
        }
        s.custom_relay_url = s
            .custom_relay_url
            .filter(|url| orava_net::validate_relay_url(url).is_ok());
        s.sync_port = match s.sync_port {
            Some(DEFAULT_PROD_SYNC_PORT) if is_dev => Some(DEFAULT_DEV_SYNC_PORT),
            p => p.filter(|&p| p >= 1024),
        };
        s.screenshot_shortcut = s
            .screenshot_shortcut
            .filter(|key| parse_hotkey(key).is_some() && !shortcuts_conflict(key, &s.shortcut));
        s.color_picker_shortcut = s.color_picker_shortcut.filter(|key| {
            parse_hotkey(key).is_some()
                && !shortcuts_conflict(key, &s.shortcut)
                && !s
                    .screenshot_shortcut
                    .as_deref()
                    .is_some_and(|shot| shortcuts_conflict(key, shot))
        });
        s.custom_groups = normalize_group_list(&s.custom_groups);
        s.recordings_dir = normalize_recordings_dir(s.recordings_dir.as_deref());
        s.record_fps = normalize_record_fps(s.record_fps);
        s.record_scale_pct = normalize_record_scale_pct(s.record_scale_pct);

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
            color_picker_shortcut,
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
            auto_check_updates,
            custom_groups,
            recordings_dir,
            record_fps,
            record_scale_pct,
            record_cursor
        );
    }

    /// 新增自定义分组（自动规范化、去重并保序）；名称无效或已存在时返回 `None`。
    pub fn add_custom_group(&mut self, name: &str) -> Option<String> {
        let normalized = orava_core::normalize_clip_board(Some(name))?;
        if self.custom_groups.contains(&normalized) {
            return None;
        }
        self.custom_groups.push(normalized.clone());
        Some(normalized)
    }

    /// 重命名自定义分组并去重；返回列表是否发生变化。
    pub fn rename_custom_group(&mut self, from: &str, to: &str) -> bool {
        let Some(from_norm) = orava_core::normalize_clip_board(Some(from)) else {
            return false;
        };
        let Some(to_norm) = orava_core::normalize_clip_board(Some(to)) else {
            return false;
        };
        if from_norm == to_norm {
            return false;
        }
        let mut found = false;
        let mut next = Vec::with_capacity(self.custom_groups.len() + 1);
        for item in &self.custom_groups {
            let candidate = if item == &from_norm {
                found = true;
                &to_norm
            } else {
                item
            };
            if !next.contains(candidate) {
                next.push(candidate.clone());
            }
        }
        if !found && !next.contains(&to_norm) {
            next.push(to_norm);
        }
        if next != self.custom_groups {
            self.custom_groups = next;
            true
        } else {
            false
        }
    }

    /// 从配置中删除指定自定义分组（不涉及剪贴板记录本身）；返回是否实际移除。
    pub fn delete_custom_group(&mut self, name: &str) -> bool {
        let Some(norm) = orava_core::normalize_clip_board(Some(name)) else {
            return false;
        };
        let before = self.custom_groups.len();
        self.custom_groups.retain(|g| g != &norm);
        self.custom_groups.len() != before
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

#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub enum UpdateInstallPhase {
    Downloading,
    Verifying,
    Installing,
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
        tag_name: String,
        release_url: String,
        release_notes: Option<String>,
        asset_name: Option<String>,
        asset_size_bytes: Option<u32>,
        checksum_status: ChecksumVerification,
        checksum_sha256: Option<String>,
        can_auto_install: bool,
        install_error: Option<String>,
    },
    Installing {
        latest_version: String,
        phase: UpdateInstallPhase,
        downloaded_bytes: u64,
        total_bytes: Option<u64>,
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

/// 规范化自定义分组列表：逐项应用 `normalize_clip_board` 并保序去重。
pub fn normalize_group_list(groups: &[String]) -> Vec<String> {
    let mut out = Vec::with_capacity(groups.len());
    for raw in groups {
        if let Some(norm) = orava_core::normalize_clip_board(Some(raw))
            && !out.contains(&norm)
        {
            out.push(norm);
        }
    }
    out
}

/// 合并配置中的空分组与当前卡片中实际出现的 `board` 列表，保序去重供「自定义」胶囊条展示。
pub fn merge_visible_groups<'a>(
    configured: &[String],
    card_boards: impl IntoIterator<Item = &'a str>,
) -> Vec<String> {
    let mut out = normalize_group_list(configured);
    let mut extra = Vec::new();
    for raw in card_boards {
        if let Some(norm) = orava_core::normalize_clip_board(Some(raw))
            && !out.contains(&norm)
            && !extra.contains(&norm)
        {
            extra.push(norm);
        }
    }
    extra.sort();
    out.extend(extra);
    out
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

/// 规范化录屏帧率（仅允许 `10 / 12 / 15`，非法值回退 `12`）。
pub fn normalize_record_fps(fps: u8) -> u8 {
    if ALLOWED_RECORD_FPS.contains(&fps) {
        fps
    } else {
        DEFAULT_RECORD_FPS
    }
}

/// 规范化录屏缩放比例（仅允许 `75 / 100`，非法值回退 `100`）。
pub fn normalize_record_scale_pct(pct: u8) -> u8 {
    if ALLOWED_RECORD_SCALE_PCT.contains(&pct) {
        pct
    } else {
        DEFAULT_RECORD_SCALE_PCT
    }
}

/// 规范化自定义录屏保存目录：拒绝空白、相对路径、UNC 网络共享与设备路径。
pub fn normalize_recordings_dir(raw: Option<&str>) -> Option<String> {
    let trimmed = raw?;
    if trimmed.is_empty() {
        return None;
    }
    let path = std::path::Path::new(trimmed);
    if !path.is_absolute() {
        return None;
    }
    #[cfg(windows)]
    {
        use std::path::{Component, Prefix};
        if !matches!(
            path.components().next(),
            Some(Component::Prefix(p)) if matches!(p.kind(), Prefix::Disk(_))
        ) {
            return None;
        }
        for c in path.components().skip(2) {
            let Component::Normal(part) = c else {
                return None;
            };
            let part = part.to_str()?;
            let stem = part.split('.').next()?.trim_end().to_ascii_uppercase();
            if part.ends_with([' ', '.'])
                || part.contains(['<', '>', ':', '"', '|', '?', '*'])
                || part.chars().any(char::is_control)
                || matches!(
                    stem.as_str(),
                    "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
                )
                || ["COM", "LPT"].iter().any(|p| {
                    stem.strip_prefix(p).is_some_and(|n| {
                        matches!(
                            n,
                            "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
                        )
                    })
                })
            {
                return None;
            }
        }
    }
    Some(trimmed.replace('/', r"\"))
}

pub fn safe_recordings_dir(dir: &std::path::Path) -> bool {
    normalize_recordings_dir(dir.to_str()).is_some()
        && crate::native::local_recording_drive(dir)
        && crate::runtime::safe_user_file(dir)
}

pub fn ensure_recordings_dir(dir: &std::path::Path) -> anyhow::Result<()> {
    anyhow::ensure!(safe_recordings_dir(dir), "invalid recording directory");
    std::fs::create_dir_all(dir)?;
    anyhow::ensure!(
        safe_recordings_dir(dir) && dir.is_dir(),
        "unsafe recording directory"
    );
    Ok(())
}

/// 返回系统默认录屏保存目录（`Pictures\Orava Recordings`）。
pub fn default_recordings_dir() -> std::path::PathBuf {
    crate::native::pictures_root()
        .or_else(|_| crate::native::local_data_root())
        .unwrap_or_else(|_| std::env::temp_dir())
        .join(DEFAULT_RECORDINGS_SUBDIR)
}

/// 根据用户设置解析最终录屏保存目录（未配置或非法时回退默认目录）。
pub fn resolve_recordings_dir(configured: Option<&str>) -> std::path::PathBuf {
    normalize_recordings_dir(configured)
        .map(std::path::PathBuf::from)
        .unwrap_or_else(default_recordings_dir)
}

/// 纯函数：在 `dir` 内按 `orava-<timestamp>.gif` 生成不与既有文件重名的输出路径（冲突时依次追加 `-2`、`-3`...）。
pub fn unique_recording_path_in(dir: &std::path::Path, timestamp: &str) -> std::path::PathBuf {
    let first = dir.join(format!("orava-{timestamp}.gif"));
    if !first.exists() {
        return first;
    }
    for n in 2..=999u32 {
        let candidate = dir.join(format!("orava-{timestamp}-{n}.gif"));
        if !candidate.exists() {
            return candidate;
        }
    }
    dir.join(format!(
        "orava-{timestamp}-{}.gif",
        crate::cards::now() % 100_000
    ))
}

/// 自动创建录屏输出目录并分配不重名的 `orava-YYYYMMDD-HHMMSS[-N].gif` 路径。
pub fn allocate_recording_path(
    dir: &std::path::Path,
    now: chrono::DateTime<chrono::Local>,
) -> anyhow::Result<std::path::PathBuf> {
    ensure_recordings_dir(dir)?;
    let ts = now.format("%Y%m%d-%H%M%S").to_string();
    Ok(unique_recording_path_in(dir, &ts))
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
    fn defaults_strictly_separate_prod_and_dev_port_and_shortcut() {
        let prod = GpuiSettings::default_for(false);
        assert_eq!(prod.sync_port, Some(41842));
        assert_eq!(prod.shortcut, "Alt+V");
        assert_eq!(prod.edge_dock_size, 60);
        assert!(!prod.auto_check_updates);

        let dev = GpuiSettings::default_for(true);
        assert_eq!(dev.sync_port, Some(41843));
        assert_ne!(dev.sync_port, Some(41842));
        assert_eq!(dev.shortcut, "Ctrl+Alt+Shift+V");
        assert_ne!(dev.shortcut, "Alt+V");

        // 空 JSON 按模式回退默认热键和端口。
        let prod_empty = GpuiSettings::from_disk_for("{}", false);
        assert_eq!(prod_empty.shortcut, "Alt+V");
        assert_eq!(prod_empty.sync_port, Some(41842));
        let dev_empty = GpuiSettings::from_disk_for("{}", true);
        assert_eq!(dev_empty.shortcut, "Ctrl+Alt+Shift+V");
        assert_eq!(dev_empty.sync_port, Some(41843));
    }

    #[test]
    fn deserializes_v015_tauri_app_settings_v1_losslessly_for_production() {
        let v015_json = r#"{
            "autoCheckUpdates": true,
            "edgeDockEnabled": true,
            "edgeDockEdge": "left",
            "edgeDockStyle": "tab",
            "edgeDockSize": 72,
            "edgeDockHoverDelayMs": 250,
            "edgeDockVerticalPct": 45,
            "edgeDockHideFullscreen": false,
            "edgeDockFloatX": 320,
            "edgeDockFloatY": 640,
            "theme": "dark",
            "glassMaterial": "clear",
            "liquidGlassEffect": true,
            "language": "zh-CN",
            "density": "standard",
            "panelLayout": "centered_list",
            "shortcut": "Alt+V",
            "screenshotShortcut": "Ctrl+Shift+A",
            "paused": true,
            "maxItems": 2500,
            "maxAgeDays": 90,
            "ignoredApps": ["1Password.exe", "KeePassXC.exe"],
            "syncEnabled": true,
            "allowRelay": true,
            "relayMode": "custom",
            "customRelayUrl": "https://relay.example.com",
            "lanDiscovery": false,
            "syncPort": 41842,
            "universalClipboard": true,
            "universalClipboardWindowSecs": 60,
            "autoFetchImageMaxMb": 32,
            "showSensitivePreviews": true,
            "mailboxEnabled": true,
            "mailboxProvider": "r2",
            "mailboxAccountId": "0123456789abcdef0123456789abcdef",
            "mailboxEndpoint": null,
            "mailboxRegion": "auto",
            "mailboxBucket": "orava-prod-bucket",
            "mailboxPrefix": "orava/",
            "mailboxPathStyle": true,
            "mailboxRetentionDays": 90,
            "mailboxPollIntervalSecs": 180,
            "mailboxSyncConfig": true,
            "mailboxConfigHlc": "123456789012345",
            "mailboxEverSyncedConfig": true
        }"#;

        // 严格解析不能报错（旧 Tauri 专属字段被 serde 安全忽略）
        serde_json::from_str::<GpuiSettings>(v015_json).unwrap();

        let loaded = GpuiSettings::from_disk_for(v015_json, false);
        assert!(loaded.auto_check_updates);
        assert!(loaded.edge_dock_enabled);
        assert_eq!(loaded.edge_dock_edge, EdgeDockEdge::Left);
        assert_eq!(loaded.edge_dock_style, EdgeDockStyle::Squirrel);
        assert_eq!(loaded.edge_dock_size, 72);
        assert!(!loaded.edge_dock_hide_fullscreen);
        assert_eq!(loaded.theme, ThemeMode::Dark);
        assert_eq!(loaded.language, "zh-CN");
        assert_eq!(loaded.density, DensityMode::Default);
        assert_eq!(loaded.panel_layout, PanelLayout::CenteredList);
        assert_eq!(loaded.shortcut, "Alt+V");
        assert_eq!(loaded.screenshot_shortcut.as_deref(), Some("Ctrl+Shift+A"));
        assert!(loaded.color_picker_shortcut.is_none());
        assert!(loaded.paused);
        assert_eq!(loaded.max_items, 2500);
        assert_eq!(loaded.max_age_days, 90);
        assert_eq!(loaded.ignored_apps, vec!["1Password.exe", "KeePassXC.exe"]);
        assert!(loaded.sync_enabled);
        assert_eq!(loaded.relay_mode, RelayModeSetting::Custom);
        assert_eq!(
            loaded.custom_relay_url.as_deref(),
            Some("https://relay.example.com")
        );
        assert!(!loaded.lan_discovery);
        assert_eq!(loaded.sync_port, Some(41842));
        assert!(loaded.universal_clipboard);
        assert_eq!(loaded.universal_clipboard_window_secs, 60);
        assert_eq!(loaded.auto_fetch_image_max_mb, 32);
        assert!(loaded.show_sensitive_previews);
        assert!(loaded.mailbox_enabled);
        assert_eq!(loaded.mailbox_provider, MailboxProviderSetting::R2);
        assert_eq!(
            loaded.mailbox_account_id.as_deref(),
            Some("0123456789abcdef0123456789abcdef")
        );
        assert_eq!(loaded.mailbox_bucket.as_deref(), Some("orava-prod-bucket"));
        assert_eq!(loaded.mailbox_prefix, "orava/");
        assert!(loaded.mailbox_path_style);
        assert_eq!(loaded.mailbox_retention_days, 90);
        assert_eq!(loaded.mailbox_poll_interval_secs, 180);
        // 安全不变量：v0.1.5 旧版默认开启的 mailboxSyncConfig 绝不自动授予凭据共享。
        assert!(!loaded.mailbox_sync_config);

        // 早期 v0.1.x 仅有 allowRelay=false 且未写入 relayMode 时，升级后必须保持禁用中继（仅直连）。
        let legacy_no_relay = GpuiSettings::from_disk_for(r#"{"allowRelay": false}"#, false);
        assert_eq!(legacy_no_relay.relay_mode, RelayModeSetting::Disabled);

        // 已显式配置 relayMode 时以 relayMode 为准。
        let explicit_relay = GpuiSettings::from_disk_for(
            r#"{"allowRelay": false, "relayMode": "custom", "customRelayUrl": "https://relay.example.com"}"#,
            false,
        );
        assert_eq!(explicit_relay.relay_mode, RelayModeSetting::Custom);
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

        // 旧版 v0.1.6 配置缺少 colorPickerShortcut 时无损默认 None
        let v016 = GpuiSettings::from_disk_for(
            r#"{"shortcut":"Alt+V","screenshotShortcut":"Ctrl+Shift+A"}"#,
            false,
        );
        assert_eq!(v016.color_picker_shortcut, None);

        // 与主面板热键或截图热键冲突的 colorPickerShortcut 自动丢弃，不冲突时保留
        let conflict_panel = GpuiSettings::from_disk_for(
            r#"{"shortcut":"Alt+V","colorPickerShortcut":"alt+v"}"#,
            false,
        );
        assert_eq!(conflict_panel.color_picker_shortcut, None);

        let conflict_shot = GpuiSettings::from_disk_for(
            r#"{"shortcut":"Alt+V","screenshotShortcut":"Ctrl+Shift+A","colorPickerShortcut":"Shift+Ctrl+A"}"#,
            false,
        );
        assert_eq!(conflict_shot.color_picker_shortcut, None);

        let valid = GpuiSettings::from_disk_for(
            r#"{"shortcut":"Alt+V","screenshotShortcut":"Ctrl+Shift+A","colorPickerShortcut":"Ctrl+Shift+C"}"#,
            false,
        );
        assert_eq!(valid.color_picker_shortcut.as_deref(), Some("Ctrl+Shift+C"));
    }

    #[test]
    fn custom_groups_legacy_compat_normalization_rename_delete_and_merge() {
        // 旧版 v0.1.5 / v0.1.6 / v0.1.7 缺少 customGroups 时无损默认空数组
        let legacy = GpuiSettings::from_disk_for(r#"{"shortcut":"Alt+V"}"#, false);
        assert!(legacy.custom_groups.is_empty());

        // 磁盘加载自动规范化与去重
        let loaded = GpuiSettings::from_disk_for(
            r#"{"customGroups":["  工作  ","","工作","开发\n常用","超长分组名称一二三四五六七八九十甲乙丙丁戊"]}"#,
            false,
        );
        assert_eq!(loaded.custom_groups.len(), 3);
        assert_eq!(loaded.custom_groups[0], "工作");
        assert_eq!(loaded.custom_groups[1], "开发 常用");
        assert_eq!(
            loaded.custom_groups[2].chars().count(),
            orava_core::MAX_CLIP_BOARD_CHARS
        );

        let mut s = GpuiSettings::default();
        assert_eq!(s.add_custom_group("  模板  ").as_deref(), Some("模板"));
        assert_eq!(s.add_custom_group("模板"), None);
        assert_eq!(s.add_custom_group("   "), None);
        assert_eq!(s.add_custom_group("报销").as_deref(), Some("报销"));

        assert!(s.rename_custom_group("模板", "常用模板"));
        assert_eq!(s.custom_groups, vec!["常用模板", "报销"]);
        // 重命名到已有分组名时自动合并去重
        assert!(s.rename_custom_group("报销", "常用模板"));
        assert_eq!(s.custom_groups, vec!["常用模板"]);

        assert!(s.delete_custom_group("常用模板"));
        assert!(s.custom_groups.is_empty());
        assert!(!s.delete_custom_group("不存在"));

        // 合并配置分组与卡片实际 board（保序 + 去重 + 远端新增分组排序追加）
        let merged = merge_visible_groups(
            &["工作".to_owned(), "灵感".to_owned()],
            ["灵感", "代码片段", "  ", "DevOps"],
        );
        assert_eq!(merged, vec!["工作", "灵感", "DevOps", "代码片段"]);
    }

    #[test]
    fn recording_settings_compat_sanitization_and_unique_naming() {
        // 1. 旧版 JSON 缺少录屏字段时无损回退默认值
        let legacy = GpuiSettings::from_disk_for(r#"{"shortcut":"Alt+V"}"#, false);
        assert_eq!(legacy.recordings_dir, None);
        assert_eq!(legacy.record_fps, 12);
        assert_eq!(legacy.record_scale_pct, 100);
        assert!(legacy.record_cursor);

        // 2. 合法字段往返保留
        let valid = GpuiSettings::from_disk_for(
            r#"{"recordingsDir":"D:\\Captures\\Orava","recordFps":15,"recordScalePct":75,"recordCursor":false}"#,
            false,
        );
        assert_eq!(valid.recordings_dir.as_deref(), Some(r"D:\Captures\Orava"));
        assert_eq!(valid.record_fps, 15);
        assert_eq!(valid.record_scale_pct, 75);
        assert!(!valid.record_cursor);

        // 3. 非法值与 UNC/相对路径安全收敛
        let invalid = GpuiSettings::from_disk_for(
            r#"{"recordingsDir":"\\\\server\\share\\rec","recordFps":60,"recordScalePct":50}"#,
            false,
        );
        assert_eq!(invalid.recordings_dir, None);
        assert_eq!(invalid.record_fps, 12);
        assert_eq!(invalid.record_scale_pct, 100);
        assert!(normalize_recordings_dir(Some("relative/path")).is_none());
        assert!(normalize_recordings_dir(Some("   ")).is_none());

        // 4. apply_changes 正确同步录屏配置字段
        let base = GpuiSettings::default();
        let mut latest = base.clone();
        latest.paused = true;
        let mut draft = base.clone();
        draft.record_fps = 10;
        draft.record_scale_pct = 75;
        draft.record_cursor = false;
        draft.recordings_dir = Some(r"D:\Recordings".to_owned());
        latest.apply_changes(&base, &draft);
        assert!(latest.paused);
        assert_eq!(latest.record_fps, 10);
        assert_eq!(latest.record_scale_pct, 75);
        assert!(!latest.record_cursor);
        assert_eq!(latest.recordings_dir.as_deref(), Some(r"D:\Recordings"));

        // 5. 同秒防重名追加 -2 / -3
        let dir = tempfile::tempdir().unwrap();
        let p1 = unique_recording_path_in(dir.path(), "20261229-160000");
        assert_eq!(
            p1.file_name().and_then(|s| s.to_str()),
            Some("orava-20261229-160000.gif")
        );
        std::fs::write(&p1, b"first").unwrap();
        let p2 = unique_recording_path_in(dir.path(), "20261229-160000");
        assert_eq!(
            p2.file_name().and_then(|s| s.to_str()),
            Some("orava-20261229-160000-2.gif")
        );
        std::fs::write(&p2, b"second").unwrap();
        let p3 = unique_recording_path_in(dir.path(), "20261229-160000");
        assert_eq!(
            p3.file_name().and_then(|s| s.to_str()),
            Some("orava-20261229-160000-3.gif")
        );
    }

    #[test]
    fn recording_dir_rejects_win32_aliases_and_invalid_components() {
        for raw in [
            r"C:\temp\NUL.txt",
            r"D:\CON",
            r"C:\temp\bad.",
            r"D:\bad*name",
            r"D:\x:stream",
            r"D:\a\..\b",
            r"\\?\C:\backup",
            r"\\host\share",
            "C:\\bad\nfolder",
        ] {
            assert_eq!(normalize_recordings_dir(Some(raw)), None, "{raw:?}");
        }
    }

    #[test]
    fn recording_dir_creation_is_safe_and_idempotent() -> anyhow::Result<()> {
        let tmp = tempfile::tempdir()?;
        let dir = tmp.path().join(DEFAULT_RECORDINGS_SUBDIR);
        assert!(!dir.exists());
        ensure_recordings_dir(&dir)?;
        ensure_recordings_dir(&dir)?;
        let file = dir.join("not-a-directory");
        std::fs::write(&file, [])?;
        assert!(ensure_recordings_dir(&file).is_err());
        assert!(ensure_recordings_dir(&dir.join("..").join("escape")).is_err());
        Ok(())
    }
}
