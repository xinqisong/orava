//! 应用运行时状态、设置模型与跨 IPC 传输的 DTO 类型定义。

use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use orava_core::{
    CaptureContext, CapturePolicy, ClipId, ClipSummary, ClipboardSink, Kind, Paster,
    RetentionPolicy, WatchHandle,
};
use orava_mailbox::{MailboxConfig, MailboxProvider};
use orava_store::{ClipDetail, Page, PageCursor, Store};
use orava_sync::SyncConfig;
use serde::{Deserialize, Serialize};
use specta::Type;

use crate::mailbox_runtime::MailboxRuntime;
use crate::sync_runtime::SyncRuntime;

pub const SETTINGS_KEY: &str = "app_settings_v1";

/// 获取当前 Unix 毫秒时间戳。
pub fn current_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|d| u64::try_from(d.as_millis()).ok())
        .unwrap_or(0)
}

#[derive(Debug, Clone, Copy, Eq, PartialEq, Serialize, Deserialize, Type, Default)]
#[serde(rename_all = "lowercase")]
pub enum ThemeMode {
    #[default]
    System,
    Light,
    Dark,
}

#[derive(Debug, Clone, Copy, Eq, PartialEq, Serialize, Deserialize, Type, Default)]
#[serde(rename_all = "lowercase")]
pub enum DensityMode {
    #[default]
    Auto,
    Standard,
    Compact,
}

#[derive(Debug, Clone, Copy, Eq, PartialEq, Serialize, Deserialize, Type, Default)]
#[serde(rename_all = "lowercase")]
pub enum GlassMaterial {
    #[default]
    Frosted,
    Clear,
}

/// 面板呈现是本机偏好，不随剪贴历史或同步策略传播。
#[derive(Debug, Clone, Copy, Eq, PartialEq, Serialize, Type, Default)]
#[serde(rename_all = "snake_case")]
pub enum PanelLayout {
    #[default]
    BottomCards,
    CenteredList,
}

// 新版本或损坏的布局值只影响这一项，不应丢失快捷键、主题和同步配置。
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

#[derive(Debug, Clone, Copy, Default, Eq, PartialEq, Serialize, Deserialize, Type)]
#[serde(rename_all = "lowercase")]
pub enum EdgeDockEdge {
    Left,
    #[default]
    Right,
}
#[derive(Debug, Clone, Copy, Default, Eq, PartialEq, Serialize, Deserialize, Type)]
#[serde(rename_all = "lowercase")]
pub enum EdgeDockStyle {
    #[default]
    Squirrel,
    Tab,
    Minimal,
}

const ALLOWED_DOCK_HOVER_DELAY_MS: [u32; 3] = [150, 250, 400];
const DOCK_VERTICAL_PCT_MIN: u8 = 15;
const DOCK_VERTICAL_PCT_MAX: u8 = 85;
pub const DOCK_FLOAT_PERMILLE_MAX: u16 = orava_platform::dock::FLOAT_PERMILLE_MAX;

pub(crate) fn is_valid_dock_hover_delay(ms: u32) -> bool {
    ALLOWED_DOCK_HOVER_DELAY_MS.contains(&ms)
}

pub(crate) fn is_valid_dock_vertical_pct(pct: u8) -> bool {
    (DOCK_VERTICAL_PCT_MIN..=DOCK_VERTICAL_PCT_MAX).contains(&pct)
}

pub(crate) fn is_valid_dock_float_pos(x: Option<u16>, y: Option<u16>) -> bool {
    match (x, y) {
        (None, None) => true,
        (Some(x), Some(y)) => x <= DOCK_FLOAT_PERMILLE_MAX && y <= DOCK_FLOAT_PERMILLE_MAX,
        _ => false,
    }
}

fn parse_disk_float_coord(value: Option<&serde_json::Value>) -> Result<Option<u16>, ()> {
    match value {
        None => Ok(None),
        Some(v) if v.is_null() => Ok(None),
        Some(v) => v
            .as_u64()
            .and_then(|n| u16::try_from(n).ok())
            .filter(|&n| n <= DOCK_FLOAT_PERMILLE_MAX)
            .map(Some)
            .ok_or(()),
    }
}

fn default_edge_dock_size() -> u16 {
    orava_platform::dock::DOCK_SIZE_DEFAULT
}

pub(crate) fn is_valid_dock_size(size: u16) -> bool {
    use orava_platform::dock::{DOCK_SIZE_MAX, DOCK_SIZE_MIN, DOCK_SIZE_STEP};
    (DOCK_SIZE_MIN..=DOCK_SIZE_MAX).contains(&size)
        && (size - DOCK_SIZE_MIN).is_multiple_of(DOCK_SIZE_STEP)
}

fn dock_delay() -> u32 {
    250
}
fn dock_height() -> u8 {
    50
}

fn default_true() -> bool {
    true
}

/// 持久化在 SQLite `settings` 表中的应用配置。
#[derive(Debug, Clone, Copy, Default, Eq, PartialEq, Serialize, Deserialize, Type)]
#[serde(rename_all = "lowercase")]
pub enum RelayModeSetting {
    #[default]
    Default,
    Custom,
    Disabled,
}

pub const ALLOWED_AUTO_FETCH_IMAGE_MAX_MB: [u32; 4] = [0, 5, 16, 32];
pub const DEFAULT_AUTO_FETCH_IMAGE_MAX_MB: u32 = 16;
pub const ALLOWED_UNIVERSAL_CLIPBOARD_WINDOW_SECS: [u32; 3] = [15, 30, 60];
pub const DEFAULT_UNIVERSAL_CLIPBOARD_WINDOW_SECS: u32 = 30;
pub const ALLOWED_MAILBOX_RETENTION_DAYS: [u16; 3] = orava_mailbox::ALLOWED_RETENTION_DAYS;
pub const DEFAULT_MAILBOX_RETENTION_DAYS: u16 = orava_mailbox::DEFAULT_RETENTION_DAYS;
pub const ALLOWED_MAILBOX_POLL_INTERVAL_SECS: [u32; 4] = [30, 60, 180, 300];
pub const DEFAULT_MAILBOX_POLL_INTERVAL_SECS: u32 = 60;

/// 离线加密信箱后端预设类型（对应规格 §7.1）。
#[derive(Debug, Clone, Copy, Default, Eq, PartialEq, Serialize, Deserialize, Type)]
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

impl From<MailboxProvider> for MailboxProviderSetting {
    fn from(value: MailboxProvider) -> Self {
        match value {
            MailboxProvider::R2 => Self::R2,
            MailboxProvider::CustomS3 => Self::CustomS3,
        }
    }
}

fn default_sync_port() -> Option<u16> {
    Some(41842)
}

fn default_auto_fetch_image_max_mb() -> u32 {
    DEFAULT_AUTO_FETCH_IMAGE_MAX_MB
}

fn default_universal_clipboard_window_secs() -> u32 {
    DEFAULT_UNIVERSAL_CLIPBOARD_WINDOW_SECS
}

fn default_mailbox_region() -> String {
    "auto".to_owned()
}

fn default_mailbox_prefix() -> String {
    orava_mailbox::DEFAULT_PREFIX.to_owned()
}

fn default_mailbox_retention_days() -> u16 {
    DEFAULT_MAILBOX_RETENTION_DAYS
}

fn default_mailbox_poll_interval_secs() -> u32 {
    DEFAULT_MAILBOX_POLL_INTERVAL_SECS
}

/// 序列化 63 位 HLC 为十进制字符串，避免 JS `Number` 超过 53 位精度导致往返截断。
fn serialize_optional_hlc<S: serde::Serializer>(
    value: &Option<i64>,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    match value {
        Some(v) => serializer.serialize_some(&v.to_string()),
        None => serializer.serialize_none(),
    }
}

/// 兼容反序列化 JSON 整数、十进制字符串或 `null` 形式的 HLC。
fn deserialize_optional_hlc<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<i64>, D::Error> {
    let raw = Option::<serde_json::Value>::deserialize(deserializer)?;
    match raw {
        None | Some(serde_json::Value::Null) => Ok(None),
        Some(serde_json::Value::Number(n)) => n
            .as_i64()
            .filter(|&v| v >= 0)
            .map(Some)
            .ok_or_else(|| serde::de::Error::custom("invalid mailboxConfigHlc integer")),
        Some(serde_json::Value::String(s)) => {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                return Ok(None);
            }
            trimmed
                .parse::<i64>()
                .ok()
                .filter(|&v| v >= 0)
                .map(Some)
                .ok_or_else(|| serde::de::Error::custom("invalid mailboxConfigHlc string"))
        }
        Some(_) => Err(serde::de::Error::custom("invalid mailboxConfigHlc type")),
    }
}

#[derive(Debug, Clone, Eq, PartialEq, Serialize, Deserialize, Type)]
#[serde(remote = "Self", rename_all = "camelCase")]
pub struct AppSettings {
    #[serde(default)]
    pub auto_check_updates: bool,
    #[serde(default = "default_true")]
    pub edge_dock_enabled: bool,
    #[serde(default)]
    pub edge_dock_edge: EdgeDockEdge,
    #[serde(default)]
    pub edge_dock_style: EdgeDockStyle,
    #[serde(default = "default_edge_dock_size")]
    pub edge_dock_size: u16,
    #[serde(default = "dock_delay")]
    pub edge_dock_hover_delay_ms: u32,
    #[serde(default = "dock_height")]
    pub edge_dock_vertical_pct: u8,
    #[serde(default = "default_true")]
    pub edge_dock_hide_fullscreen: bool,
    #[serde(default)]
    pub edge_dock_float_x: Option<u16>,
    #[serde(default)]
    pub edge_dock_float_y: Option<u16>,
    pub theme: ThemeMode,
    #[serde(default)]
    pub glass_material: GlassMaterial,
    #[serde(default)]
    pub liquid_glass_effect: bool,
    /// `"system"` | `"zh-CN"` | `"en"`
    pub language: String,
    pub density: DensityMode,
    #[serde(default)]
    pub panel_layout: PanelLayout,
    pub shortcut: String,
    #[serde(default)]
    pub screenshot_shortcut: Option<String>,
    pub paused: bool,
    pub max_items: u32,
    pub max_age_days: u32,
    pub ignored_apps: Vec<String>,
    #[serde(default = "default_true")]
    pub sync_enabled: bool,
    #[serde(default = "default_true")]
    pub allow_relay: bool,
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
    #[serde(default = "default_universal_clipboard_window_secs")]
    pub universal_clipboard_window_secs: u32,
    #[serde(default = "default_auto_fetch_image_max_mb")]
    pub auto_fetch_image_max_mb: u32,
    #[serde(default)]
    pub show_sensitive_previews: bool,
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
    #[serde(default = "default_mailbox_poll_interval_secs")]
    pub mailbox_poll_interval_secs: u32,
    #[serde(default = "default_true")]
    pub mailbox_sync_config: bool,
    #[serde(
        default,
        serialize_with = "serialize_optional_hlc",
        deserialize_with = "deserialize_optional_hlc"
    )]
    #[specta(type = Option<String>)]
    pub mailbox_config_hlc: Option<i64>,
    #[serde(default)]
    pub mailbox_ever_synced_config: bool,
}

// serde 对 Option 默认把 null 和缺失都解成 None。仅当键存在才调用此函数，
// 外层 Some 表示修改，内层 T 可以是 Option（显式清空）。
fn present<'de, D: serde::Deserializer<'de>, T: Deserialize<'de>>(
    d: D,
) -> Result<Option<T>, D::Error> {
    T::deserialize(d).map(Some)
}

/// 仅供 `SettingsPatch` IPC 反序列化使用：严格拒绝未知或非字符串 `panelLayout`，
/// 同时保留 `AppSettings` 读盘反序列化对旧/新版本布局值的容错回退。
#[derive(Debug)]
pub struct StrictPanelLayout(PanelLayout);

impl From<StrictPanelLayout> for PanelLayout {
    fn from(value: StrictPanelLayout) -> Self {
        value.0
    }
}

impl<'de> Deserialize<'de> for StrictPanelLayout {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        match String::deserialize(deserializer)?.as_str() {
            "bottom_cards" => Ok(Self(PanelLayout::BottomCards)),
            "centered_list" => Ok(Self(PanelLayout::CenteredList)),
            _ => Err(serde::de::Error::custom("invalid panel layout")),
        }
    }
}

// 白名单同时定义反序列化、IPC 类型与合并，信箱字段不能通过普通补丁修改。
macro_rules! settings_patch_fields {
    ($($name:ident: $de_ty:ty => $ipc_ty:ty,)* ) => {
        #[derive(Debug, Default, Deserialize, Type)]
        #[serde(rename_all = "camelCase", deny_unknown_fields)]
        pub struct SettingsPatch {
            $(
                #[serde(default, deserialize_with = "present")]
                #[specta(optional, type = $ipc_ty)]
                pub $name: Option<$de_ty>,
            )*
            #[serde(default, deserialize_with = "present")]
            #[specta(optional, type = Option<u32>)]
            pub max_items: Option<Option<u32>>,
            #[serde(default, deserialize_with = "present")]
            #[specta(optional, type = Option<u32>)]
            pub max_age_days: Option<Option<u32>>,
        }

        impl SettingsPatch {
            pub fn merge(self, prev: &AppSettings) -> AppSettings {
                let mut next = prev.clone();
                $(if let Some(value) = self.$name { next.$name = value.into(); })*
                if let Some(limit) = self.max_items { next.max_items = limit.unwrap_or_default(); }
                if let Some(limit) = self.max_age_days { next.max_age_days = limit.unwrap_or_default(); }
                next
            }
        }
    }
}

settings_patch_fields! {
    auto_check_updates: bool => bool,
    edge_dock_enabled: bool => bool,
    edge_dock_edge: EdgeDockEdge => EdgeDockEdge,
    edge_dock_style: EdgeDockStyle => EdgeDockStyle,
    edge_dock_size: u16 => u16,
    edge_dock_hover_delay_ms: u32 => u32,
    edge_dock_vertical_pct: u8 => u8,
    edge_dock_hide_fullscreen: bool => bool,
    edge_dock_float_x: Option<u16> => Option<u16>,
    edge_dock_float_y: Option<u16> => Option<u16>,
    theme: ThemeMode => ThemeMode,
    glass_material: GlassMaterial => GlassMaterial,
    liquid_glass_effect: bool => bool,
    language: String => String,
    density: DensityMode => DensityMode,
    panel_layout: StrictPanelLayout => PanelLayout,
    shortcut: String => String,
    screenshot_shortcut: Option<String> => Option<String>,
    paused: bool => bool,
    ignored_apps: Vec<String> => Vec<String>,
    sync_enabled: bool => bool,
    allow_relay: bool => bool,
    relay_mode: RelayModeSetting => RelayModeSetting,
    custom_relay_url: Option<String> => Option<String>,
    lan_discovery: bool => bool,
    sync_port: Option<u16> => Option<u16>,
    universal_clipboard: bool => bool,
    universal_clipboard_window_secs: u32 => u32,
    auto_fetch_image_max_mb: u32 => u32,
    show_sensitive_previews: bool => bool,
}

impl Serialize for AppSettings {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        AppSettings::serialize(self, serializer)
    }
}

impl<'de> Deserialize<'de> for AppSettings {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = serde_json::Value::deserialize(deserializer)?;
        let legacy_relay = value.get("relayMode").is_none();
        let legacy_flag_missing = value.get("allowRelay").is_none();
        let mut settings = AppSettings::deserialize(value)
            .map_err(|_| serde::de::Error::custom("invalid application settings"))?;
        if !is_valid_dock_hover_delay(settings.edge_dock_hover_delay_ms)
            || !is_valid_dock_vertical_pct(settings.edge_dock_vertical_pct)
            || !is_valid_dock_float_pos(settings.edge_dock_float_x, settings.edge_dock_float_y)
        {
            return Err(serde::de::Error::custom("invalid dock settings"));
        }
        if !ALLOWED_MAILBOX_RETENTION_DAYS.contains(&settings.mailbox_retention_days)
            || !ALLOWED_MAILBOX_POLL_INTERVAL_SECS.contains(&settings.mailbox_poll_interval_secs)
        {
            return Err(serde::de::Error::custom("invalid mailbox settings"));
        }
        settings.sync_port = settings.sync_port.filter(|port| *port != 0);
        if legacy_relay && !settings.allow_relay {
            settings.relay_mode = RelayModeSetting::Disabled;
        } else if legacy_flag_missing {
            settings.allow_relay = settings.relay_mode != RelayModeSetting::Disabled;
        }
        Ok(settings)
    }
}

impl AppSettings {
    // 本地旧版本/损坏数据逐字段恢复，IPC 仍严格拒绝非法输入。
    pub(crate) fn from_disk(raw: &str) -> Option<Self> {
        let mut value: serde_json::Value = serde_json::from_str(raw).ok()?;
        let obj = value.as_object_mut()?;
        for key in [
            "autoCheckUpdates",
            "edgeDockEnabled",
            "edgeDockHideFullscreen",
            "edgeDockEdge",
            "edgeDockStyle",
            "edgeDockSize",
            "edgeDockHoverDelayMs",
            "edgeDockVerticalPct",
        ] {
            if let Some(v) = obj.get(key) {
                let valid = match key {
                    "edgeDockEdge" => serde_json::from_value::<EdgeDockEdge>(v.clone()).is_ok(),
                    "edgeDockStyle" => serde_json::from_value::<EdgeDockStyle>(v.clone()).is_ok(),
                    "edgeDockSize" => v
                        .as_u64()
                        .and_then(|n| u16::try_from(n).ok())
                        .is_some_and(is_valid_dock_size),
                    "edgeDockHoverDelayMs" => v
                        .as_u64()
                        .and_then(|n| u32::try_from(n).ok())
                        .is_some_and(is_valid_dock_hover_delay),
                    "edgeDockVerticalPct" => v
                        .as_u64()
                        .and_then(|n| u8::try_from(n).ok())
                        .is_some_and(is_valid_dock_vertical_pct),
                    _ => v.is_boolean(),
                };
                if !valid {
                    obj.remove(key);
                }
            }
        }
        let valid_float = match (
            parse_disk_float_coord(obj.get("edgeDockFloatX")),
            parse_disk_float_coord(obj.get("edgeDockFloatY")),
        ) {
            (Ok(x), Ok(y)) => is_valid_dock_float_pos(x, y),
            _ => false,
        };
        if !valid_float {
            obj.remove("edgeDockFloatX");
            obj.remove("edgeDockFloatY");
        }
        for key in [
            "mailboxEnabled",
            "mailboxProvider",
            "mailboxAccountId",
            "mailboxEndpoint",
            "mailboxRegion",
            "mailboxBucket",
            "mailboxPrefix",
            "mailboxPathStyle",
            "mailboxRetentionDays",
            "mailboxPollIntervalSecs",
            "mailboxSyncConfig",
            "mailboxConfigHlc",
            "mailboxEverSyncedConfig",
        ] {
            if let Some(v) = obj.get(key) {
                let valid = match key {
                    "mailboxEnabled"
                    | "mailboxPathStyle"
                    | "mailboxSyncConfig"
                    | "mailboxEverSyncedConfig" => v.is_boolean(),
                    "mailboxProvider" => {
                        serde_json::from_value::<MailboxProviderSetting>(v.clone()).is_ok()
                    }
                    "mailboxAccountId" | "mailboxEndpoint" | "mailboxBucket" => {
                        v.is_null() || v.is_string()
                    }
                    "mailboxRegion" | "mailboxPrefix" => v.is_string(),
                    "mailboxRetentionDays" => v
                        .as_u64()
                        .and_then(|n| u16::try_from(n).ok())
                        .is_some_and(|d| ALLOWED_MAILBOX_RETENTION_DAYS.contains(&d)),
                    "mailboxPollIntervalSecs" => v
                        .as_u64()
                        .and_then(|n| u32::try_from(n).ok())
                        .is_some_and(|s| ALLOWED_MAILBOX_POLL_INTERVAL_SECS.contains(&s)),
                    "mailboxConfigHlc" => {
                        v.is_null()
                            || v.as_i64().is_some_and(|n| n >= 0)
                            || v.as_str()
                                .is_some_and(|s| s.trim().parse::<i64>().is_ok_and(|n| n >= 0))
                    }
                    _ => true,
                };
                if !valid {
                    obj.remove(key);
                    // 旧版缺省仍走默认值。已存在但损坏的字段不得导致自动外发。
                    obj.insert("mailboxSyncConfig".into(), false.into());
                    if !matches!(key, "mailboxRetentionDays" | "mailboxPollIntervalSecs") {
                        obj.insert("mailboxEnabled".into(), false.into());
                    }
                    if key == "mailboxEverSyncedConfig" {
                        obj.insert(key.into(), true.into());
                    }
                }
            }
        }
        let mut settings: Self = serde_json::from_value(value).ok()?;
        if settings.mailbox_enabled || settings.mailbox_config_hlc.is_some() {
            let valid = settings.mailbox_config_hlc.is_some()
                && settings
                    .to_mailbox_config()
                    .is_some_and(|c| c.validate().is_ok());
            if !valid {
                settings.mailbox_enabled = false;
                settings.mailbox_sync_config = false;
                settings.mailbox_config_hlc = None;
                settings.mailbox_endpoint = None;
                settings.mailbox_account_id = None;
                settings.mailbox_bucket = None;
            }
        }
        Some(settings)
    }

    pub fn edge_dock_float_pos(&self) -> Option<(u16, u16)> {
        match (self.edge_dock_float_x, self.edge_dock_float_y) {
            (Some(x), Some(y)) if x <= DOCK_FLOAT_PERMILLE_MAX && y <= DOCK_FLOAT_PERMILLE_MAX => {
                Some((x, y))
            }
            _ => None,
        }
    }
}
impl Default for AppSettings {
    fn default() -> Self {
        Self {
            auto_check_updates: false,
            edge_dock_enabled: true,
            edge_dock_edge: Default::default(),
            edge_dock_style: Default::default(),
            edge_dock_size: default_edge_dock_size(),
            edge_dock_hover_delay_ms: dock_delay(),
            edge_dock_vertical_pct: dock_height(),
            edge_dock_hide_fullscreen: true,
            edge_dock_float_x: None,
            edge_dock_float_y: None,
            theme: ThemeMode::System,
            glass_material: GlassMaterial::Frosted,
            liquid_glass_effect: false,
            language: "system".to_owned(),
            density: DensityMode::Auto,
            panel_layout: PanelLayout::default(),
            shortcut: orava_platform::default_toggle_shortcut().to_owned(),
            screenshot_shortcut: None,
            paused: false,
            max_items: 1_000,
            max_age_days: 30,
            ignored_apps: Vec::new(),
            sync_enabled: true,
            allow_relay: true,
            relay_mode: RelayModeSetting::default(),
            custom_relay_url: None,
            lan_discovery: true,
            sync_port: default_sync_port(),
            universal_clipboard: false,
            universal_clipboard_window_secs: default_universal_clipboard_window_secs(),
            auto_fetch_image_max_mb: default_auto_fetch_image_max_mb(),
            show_sensitive_previews: false,
            mailbox_enabled: false,
            mailbox_provider: MailboxProviderSetting::default(),
            mailbox_account_id: None,
            mailbox_endpoint: None,
            mailbox_region: default_mailbox_region(),
            mailbox_bucket: None,
            mailbox_prefix: default_mailbox_prefix(),
            mailbox_path_style: true,
            mailbox_retention_days: default_mailbox_retention_days(),
            mailbox_poll_interval_secs: default_mailbox_poll_interval_secs(),
            mailbox_sync_config: true,
            mailbox_config_hlc: None,
            mailbox_ever_synced_config: false,
        }
    }
}

impl AppSettings {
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

    pub fn to_sync_transport_config(&self) -> orava_sync::engine::SyncTransportConfig {
        orava_sync::engine::SyncTransportConfig {
            allow_relay: self.relay_mode != RelayModeSetting::Disabled,
            custom_relay_url: self
                .custom_relay_url
                .clone()
                .filter(|_| self.relay_mode == RelayModeSetting::Custom),
            lan_discovery: self.lan_discovery,
            preferred_port: self.sync_port.filter(|port| *port != 0),
        }
    }

    pub fn to_sync_config(&self) -> SyncConfig {
        let auto_fetch_mb =
            if ALLOWED_AUTO_FETCH_IMAGE_MAX_MB.contains(&self.auto_fetch_image_max_mb) {
                self.auto_fetch_image_max_mb
            } else {
                DEFAULT_AUTO_FETCH_IMAGE_MAX_MB
            };
        let window_secs = if ALLOWED_UNIVERSAL_CLIPBOARD_WINDOW_SECS
            .contains(&self.universal_clipboard_window_secs)
        {
            self.universal_clipboard_window_secs
        } else {
            DEFAULT_UNIVERSAL_CLIPBOARD_WINDOW_SECS
        };
        SyncConfig {
            enabled: self.sync_enabled,
            universal_clipboard: self.universal_clipboard,
            universal_clipboard_window_ms: u64::from(window_secs) * 1_000,
            auto_fetch_blob_max_bytes: u64::from(auto_fetch_mb) * 1024 * 1024,
        }
    }

    pub(crate) fn copy_mailbox_from(&mut self, source: &Self) {
        self.mailbox_enabled = source.mailbox_enabled;
        self.mailbox_provider = source.mailbox_provider;
        self.mailbox_account_id
            .clone_from(&source.mailbox_account_id);
        self.mailbox_endpoint.clone_from(&source.mailbox_endpoint);
        self.mailbox_region.clone_from(&source.mailbox_region);
        self.mailbox_bucket.clone_from(&source.mailbox_bucket);
        self.mailbox_prefix.clone_from(&source.mailbox_prefix);
        self.mailbox_path_style = source.mailbox_path_style;
        self.mailbox_retention_days = source.mailbox_retention_days;
        self.mailbox_poll_interval_secs = source.mailbox_poll_interval_secs;
        self.mailbox_sync_config = source.mailbox_sync_config;
        self.mailbox_config_hlc = source.mailbox_config_hlc;
        self.mailbox_ever_synced_config = source.mailbox_ever_synced_config;
    }

    /// 构造非敏感的 `MailboxConfig`（若未配置 Bucket 则返回 `None`）。
    pub fn to_mailbox_config(&self) -> Option<MailboxConfig> {
        let bucket = self
            .mailbox_bucket
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())?
            .to_owned();
        let auto_fetch_mb =
            if ALLOWED_AUTO_FETCH_IMAGE_MAX_MB.contains(&self.auto_fetch_image_max_mb) {
                self.auto_fetch_image_max_mb
            } else {
                DEFAULT_AUTO_FETCH_IMAGE_MAX_MB
            };
        Some(MailboxConfig {
            provider: self.mailbox_provider.into(),
            account_id: self.mailbox_account_id.clone(),
            endpoint: self.mailbox_endpoint.clone(),
            region: self.mailbox_region.clone(),
            bucket,
            prefix: self.mailbox_prefix.clone(),
            path_style: self.mailbox_path_style,
            retention_days: self.mailbox_retention_days,
            auto_fetch_blob_max_bytes: u64::from(auto_fetch_mb) * 1024 * 1024,
        })
    }
}

/// 跨 IPC 的剪贴内容类型枚举。
#[derive(Debug, Clone, Copy, Eq, PartialEq, Serialize, Deserialize, Type)]
#[serde(rename_all = "snake_case")]
pub enum ClipKindDto {
    Text,
    RichText,
    Link,
    Image,
    Files,
    Color,
    Code,
}

impl From<Kind> for ClipKindDto {
    fn from(value: Kind) -> Self {
        match value {
            Kind::Text => Self::Text,
            Kind::RichText => Self::RichText,
            Kind::Link => Self::Link,
            Kind::Image => Self::Image,
            Kind::Files => Self::Files,
            Kind::Color => Self::Color,
            Kind::Code => Self::Code,
        }
    }
}

impl From<ClipKindDto> for Kind {
    fn from(value: ClipKindDto) -> Self {
        match value {
            ClipKindDto::Text => Self::Text,
            ClipKindDto::RichText => Self::RichText,
            ClipKindDto::Link => Self::Link,
            ClipKindDto::Image => Self::Image,
            ClipKindDto::Files => Self::Files,
            ClipKindDto::Color => Self::Color,
            ClipKindDto::Code => Self::Code,
        }
    }
}

/// 卡片列表摘要 DTO（HLC 用字符串传递以保留完整 63 位精度，时间毫秒用 f64 供前端格式化）。
#[derive(Debug, Clone, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct ClipSummaryDto {
    pub id: String,
    pub kind: ClipKindDto,
    pub preview_text: String,
    pub source_app: Option<String>,
    pub created_at_ms: f64,
    pub sort_at_ms: f64,
    pub sort_hlc: String,
    pub total_size: f64,
    pub pinned: bool,
    pub sensitive: bool,
}

impl From<ClipSummary> for ClipSummaryDto {
    fn from(s: ClipSummary) -> Self {
        Self::for_preview(s, false)
    }
}

impl ClipSummaryDto {
    pub(crate) fn for_preview(s: ClipSummary, show_sensitive: bool) -> Self {
        Self {
            id: s.id.to_string(),
            kind: s.kind.into(),
            preview_text: if s.sensitive && (!show_sensitive || s.kind == orava_core::Kind::Image) {
                String::new()
            } else {
                s.preview_text
            },
            source_app: if s.sensitive { None } else { s.source_app },
            created_at_ms: s.created_hlc.physical_ms() as f64,
            sort_at_ms: s.sort_hlc.physical_ms() as f64,
            sort_hlc: s.sort_hlc.to_i64().to_string(),
            total_size: s.total_size as f64,
            pinned: s.pinned,
            sensitive: s.sensitive,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct PageCursorDto {
    pub sort_hlc: String,
    pub id: String,
}

impl From<PageCursor> for PageCursorDto {
    fn from(c: PageCursor) -> Self {
        Self {
            sort_hlc: c.sort_hlc.to_i64().to_string(),
            id: c.id.to_string(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct ClipsPageDto {
    pub items: Vec<ClipSummaryDto>,
    pub next_cursor: Option<PageCursorDto>,
}

impl From<Page<ClipSummary>> for ClipsPageDto {
    fn from(page: Page<ClipSummary>) -> Self {
        Self::for_preview(page, false)
    }
}

impl ClipsPageDto {
    pub(crate) fn for_preview(page: Page<ClipSummary>, show_sensitive: bool) -> Self {
        Self {
            items: page
                .items
                .into_iter()
                .map(|s| ClipSummaryDto::for_preview(s, show_sensitive))
                .collect(),
            next_cursor: page.next_cursor.map(Into::into),
        }
    }
}

/// 单条记录的详情 DTO：图片等大对象只传 Blob 哈希（前端通过 `orava://blob/{hash}` 流式加载，禁止 base64 走 IPC）。
#[derive(Debug, Clone, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct ClipDetailDto {
    pub summary: ClipSummaryDto,
    pub plain_text: Option<String>,
    pub image_blob_hash: Option<String>,
    pub image_mime: Option<String>,
    pub formats: Vec<String>,
}

impl From<ClipDetail> for ClipDetailDto {
    fn from(detail: ClipDetail) -> Self {
        Self::for_preview(detail, false)
    }
}

impl ClipDetailDto {
    pub(crate) fn for_preview(detail: ClipDetail, show_sensitive: bool) -> Self {
        if detail.summary.sensitive {
            return Self {
                summary: ClipSummaryDto::for_preview(detail.summary, show_sensitive),
                plain_text: None,
                image_blob_hash: None,
                image_mime: None,
                formats: Vec::new(),
            };
        }
        let plain_text = detail
            .formats
            .iter()
            .find(|f| f.normalized_mime() == "text/plain")
            .map(|f| String::from_utf8_lossy(&f.bytes).into_owned());
        let image_meta = detail
            .formats_meta
            .iter()
            .find(|m| m.mime.to_ascii_lowercase().starts_with("image/"));
        let image_blob_hash = image_meta.and_then(|m| m.blob_hash).map(|h| h.to_hex());
        let image_mime = image_meta.map(|m| m.mime.clone());
        let formats = detail.formats_meta.into_iter().map(|m| m.mime).collect();

        Self {
            summary: detail.summary.into(),
            plain_text,
            image_blob_hash,
            image_mime,
            formats,
        }
    }
}

/// 粘贴操作结果：当平台不支持或缺少辅助功能权限时降级为仅复制，由前端明确提示。
#[derive(Debug, Clone, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct PasteResultDto {
    pub copied: bool,
    pub pasted: bool,
}

#[derive(Debug, Clone, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct StorageStatsDto {
    pub count: u32,
    pub total_bytes: f64,
    pub data_dir: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ClipsChangedEvent {
    pub id: String,
    pub deduped: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ClipsUpdatedEvent {
    pub id: String,
    pub pinned: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ClipsRemovedEvent {
    pub id: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ClipBlobArrivedEvent {
    pub clip_ids: Vec<String>,
}

/// Low bit is the policy; higher bits invalidate queries across toggles, even
/// when the preference returns to the same value while an old query is pending.
pub(crate) struct SensitivePreviewPolicy(AtomicU64);

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct SensitivePreviewSnapshot(u64);

impl SensitivePreviewSnapshot {
    pub(crate) fn allows_preview(self) -> bool {
        self.0 & 1 != 0
    }
}

impl SensitivePreviewPolicy {
    pub(crate) fn new(enabled: bool) -> Self {
        Self(AtomicU64::new(u64::from(enabled)))
    }

    pub(crate) fn snapshot(&self) -> SensitivePreviewSnapshot {
        SensitivePreviewSnapshot(self.0.load(Ordering::Acquire))
    }

    pub(crate) fn publish(&self, enabled: bool) {
        // Settings writers are already serialized. Release at native apply, before
        // sending settings_changed or returning the setting change to the caller.
        let value = self.0.load(Ordering::Relaxed);
        if (value & 1 != 0) != enabled {
            self.0.store(
                (value & !1).wrapping_add(2) | u64::from(enabled),
                Ordering::Release,
            );
        }
    }

    pub(crate) fn still_allows(&self, snapshot: SensitivePreviewSnapshot) -> bool {
        snapshot.allows_preview() && self.snapshot().0 == snapshot.0
    }
}

/// 应用全局共享状态，由 Tauri `manage` 托管。
pub struct AppState {
    pub store: Store,
    pub clipboard: Arc<dyn ClipboardSink>,
    pub paster: Arc<dyn Paster>,
    pub capture_ctx: Arc<Mutex<CaptureContext>>,
    pub settings: Arc<RwLock<AppSettings>>,
    pub sync: SyncRuntime,
    pub mailbox: MailboxRuntime,
    pub data_dir: PathBuf,
    pub shortcut_error: Arc<RwLock<Option<String>>>,
    pub screenshot_shortcut_error: Arc<RwLock<Option<String>>>,
    pub last_panel_shown_ms: AtomicU64,
    pub(crate) sensitive_previews: SensitivePreviewPolicy,
    pub(crate) image_previews: crate::image_preview::ImagePreviews,
    watch_handle: Arc<Mutex<Option<WatchHandle>>>,
}

impl AppState {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        store: Store,
        clipboard: Arc<dyn ClipboardSink>,
        paster: Arc<dyn Paster>,
        capture_ctx: Arc<Mutex<CaptureContext>>,
        settings: Arc<RwLock<AppSettings>>,
        sync: SyncRuntime,
        mailbox: MailboxRuntime,
        data_dir: PathBuf,
        watch_handle: Option<WatchHandle>,
    ) -> Self {
        let show_sensitive_previews = settings
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .show_sensitive_previews;
        Self {
            store,
            clipboard,
            paster,
            capture_ctx,
            settings,
            sync,
            mailbox,
            data_dir,
            shortcut_error: Arc::new(RwLock::new(None)),
            screenshot_shortcut_error: Arc::new(RwLock::new(None)),
            last_panel_shown_ms: AtomicU64::new(0),
            sensitive_previews: SensitivePreviewPolicy::new(show_sensitive_previews),
            image_previews: crate::image_preview::ImagePreviews::default(),
            watch_handle: Arc::new(Mutex::new(watch_handle)),
        }
    }

    pub(crate) fn watch_handle_slot(&self) -> Arc<Mutex<Option<WatchHandle>>> {
        Arc::clone(&self.watch_handle)
    }

    /// 按需拉取缺失大图片附件：「P2P `orava-blob/1` 优先 + 离线加密信箱自动回退」。
    pub async fn fetch_clip_missing_blobs_with_fallback(
        &self,
        clip_id: ClipId,
        p2p_timeout: Duration,
    ) -> bool {
        match self
            .sync
            .fetch_clip_missing_blobs(clip_id, p2p_timeout)
            .await
        {
            Ok(true) => return true,
            Ok(false) => {}
            Err(_) => tracing::warn!("P2P attachment fetch failed, trying mailbox"),
        }
        self.mailbox.fetch_clip_missing_blobs(clip_id).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dock_size_recovers_independently_from_disk() {
        let mut value = serde_json::to_value(AppSettings {
            paused: true,
            ..Default::default()
        })
        .unwrap();
        assert_eq!(value["edgeDockSize"], 60);
        value.as_object_mut().unwrap().remove("edgeDockSize");
        assert_eq!(
            AppSettings::from_disk(&value.to_string())
                .unwrap()
                .edge_dock_size,
            60
        );
        for invalid in serde_json::json!([null, "60", -1, 39, 41, 61, 95, 97, 65536, 50.5])
            .as_array()
            .unwrap()
        {
            value["edgeDockSize"] = invalid.clone();
            let recovered = AppSettings::from_disk(&value.to_string()).unwrap();
            assert!(recovered.paused);
            assert_eq!(recovered.edge_dock_size, 60);
        }
        for size in [40, 42, 60, 94, 96] {
            value["edgeDockSize"] = serde_json::json!(size);
            assert_eq!(
                AppSettings::from_disk(&value.to_string())
                    .unwrap()
                    .edge_dock_size,
                size
            );
        }
    }

    #[test]
    fn edge_dock_settings() {
        let defaults = AppSettings::default();
        let mut json = serde_json::to_value(&defaults).unwrap();
        json.as_object_mut()
            .unwrap()
            .retain(|k, _| !k.starts_with("edgeDock"));
        assert_eq!(
            serde_json::from_value::<AppSettings>(json.clone()).unwrap(),
            defaults
        );
        for (key, bad) in [
            ("edgeDockEnabled", "1"),
            ("edgeDockEdge", "top"),
            ("edgeDockStyle", "cat"),
            ("edgeDockHideFullscreen", "yes"),
            ("edgeDockHoverDelayMs", "200"),
            ("edgeDockVerticalPct", "86"),
        ] {
            let mut value = json.clone();
            value["paused"] = true.into();
            value[key] = bad
                .parse::<u64>()
                .map(Into::into)
                .unwrap_or_else(|_| bad.into());
            assert!(serde_json::from_value::<AppSettings>(value.clone()).is_err());
            assert!(AppSettings::from_disk(&value.to_string()).unwrap().paused);
        }
        for delay in [150, 250, 400] {
            for pct in [15, 50, 85] {
                let s = AppSettings {
                    edge_dock_enabled: false,
                    edge_dock_hide_fullscreen: false,
                    edge_dock_style: EdgeDockStyle::Minimal,
                    edge_dock_edge: EdgeDockEdge::Left,
                    edge_dock_hover_delay_ms: delay,
                    edge_dock_vertical_pct: pct,
                    ..defaults.clone()
                };
                assert_eq!(
                    AppSettings::from_disk(&serde_json::to_string(&s).unwrap()).unwrap(),
                    s
                );
            }
        }
    }
    #[test]
    fn liquid_glass_is_opt_in_and_round_trips() {
        let mut settings = AppSettings::default();
        assert!(!settings.liquid_glass_effect);
        let mut legacy = serde_json::to_value(&settings).unwrap();
        assert_eq!(
            legacy.as_object_mut().unwrap().remove("liquidGlassEffect"),
            Some(serde_json::json!(false))
        );
        assert_eq!(
            serde_json::from_value::<AppSettings>(legacy).unwrap(),
            settings
        );
        settings.liquid_glass_effect = true;
        let saved = serde_json::to_value(&settings).unwrap();
        assert_eq!(saved["liquidGlassEffect"], true);
        assert_eq!(
            serde_json::from_value::<AppSettings>(saved).unwrap(),
            settings
        );
    }

    #[tokio::test]
    async fn default_sensitive_preview_is_off_and_opt_in_roundtrips() {
        let default = AppSettings::default();
        assert!(!default.show_sensitive_previews);
        let mut legacy = serde_json::to_value(default).unwrap();
        legacy
            .as_object_mut()
            .unwrap()
            .remove("showSensitivePreviews");
        assert!(
            !serde_json::from_value::<AppSettings>(legacy.clone())
                .unwrap()
                .show_sensitive_previews
        );

        let sandbox = tempfile::tempdir().unwrap();
        let store = Store::open(sandbox.path()).unwrap();
        for show in [true, false] {
            legacy["showSensitivePreviews"] = serde_json::json!(show);
            store
                .set_setting(SETTINGS_KEY, legacy.to_string())
                .await
                .unwrap();
            let settings = serde_json::from_str::<AppSettings>(
                &store.get_setting(SETTINGS_KEY).await.unwrap().unwrap(),
            )
            .unwrap();
            assert_eq!(settings.show_sensitive_previews, show);
        }
    }

    #[test]
    fn disabling_preview_invalidates_pending_reads_even_if_opted_in_again() {
        let policy = SensitivePreviewPolicy::new(false);
        let initial = policy.snapshot();
        assert!(!initial.allows_preview());
        policy.publish(true);
        let pending = policy.snapshot();
        assert!(policy.still_allows(pending));
        assert!(!policy.still_allows(initial));
        policy.publish(false);
        assert!(!policy.still_allows(pending));
        policy.publish(true);
        assert!(!policy.still_allows(pending));
        let now = policy.snapshot();
        assert!(policy.still_allows(now));
        policy.publish(true);
        assert!(policy.still_allows(now));
    }

    #[test]
    fn masked_display_dto_has_no_payload_even_from_internal_full_detail() {
        let bytes = b"masked-fixture-value";
        let hash = orava_core::ContentHash::compute(bytes);
        let summary = ClipSummary {
            id: orava_core::ClipId::new_v7(1000),
            kind: Kind::Text,
            preview_text: "masked-fixture-value".to_owned(),
            source_app: Some("hidden-fixture-source".to_owned()),
            created_hlc: orava_core::Hlc::new(1000, 0).unwrap(),
            sort_hlc: orava_core::Hlc::new(1000, 0).unwrap(),
            total_size: bytes.len() as u64,
            pinned: false,
            sensitive: true,
        };
        let internal = ClipDetail {
            summary,
            content_hash: hash,
            formats: vec![orava_core::Format::text("masked-fixture-value")],
            formats_meta: vec![orava_store::FormatMeta {
                mime: "image/png".to_owned(),
                size: bytes.len() as u64,
                blob_hash: Some(hash),
            }],
        };
        let visible =
            serde_json::to_value(ClipDetailDto::for_preview(internal.clone(), true)).unwrap();
        assert_eq!(visible["summary"]["previewText"], "masked-fixture-value");
        assert!(visible["summary"]["sourceApp"].is_null());
        assert!(visible["plainText"].is_null());
        assert!(visible["imageBlobHash"].is_null());
        assert_eq!(visible["formats"], serde_json::json!([]));
        let dto = serde_json::to_value(ClipDetailDto::from(internal)).unwrap();
        assert_eq!(dto["summary"]["sensitive"], true);
        assert_eq!(dto["summary"]["previewText"], "");
        assert!(dto["summary"]["sourceApp"].is_null());
        assert!(dto["plainText"].is_null());
        assert!(dto["imageBlobHash"].is_null());
        assert!(dto["imageMime"].is_null());
        assert_eq!(dto["formats"], serde_json::json!([]));
        let changed = serde_json::to_value(ClipsChangedEvent {
            id: "fixture-id".to_owned(),
            deduped: false,
        })
        .unwrap();
        assert_eq!(
            changed,
            serde_json::json!({"id": "fixture-id", "deduped": false})
        );
    }

    #[test]
    fn legacy_manual_sensitive_setting_is_ignored_and_not_written_back() {
        let mut json = serde_json::to_value(AppSettings::default()).unwrap();
        json["manualSensitiveEnabled"] = serde_json::json!(true);
        json["allowRelay"] = serde_json::json!(false);
        let loaded: AppSettings = serde_json::from_value(json).unwrap();
        let stored = serde_json::to_value(loaded).unwrap();
        assert!(stored.get("manualSensitiveEnabled").is_none());
        assert_eq!(stored["allowRelay"], false);
    }

    #[test]
    fn sync_port_zero_and_null_select_random_but_missing_keeps_default() {
        let mut json = serde_json::to_value(AppSettings::default()).unwrap();
        for port in [serde_json::json!(null), serde_json::json!(0)] {
            json["syncPort"] = port;
            let saved: AppSettings = serde_json::from_value(json.clone()).unwrap();
            assert_eq!(saved.to_sync_transport_config().preferred_port, None);
            assert_eq!(
                serde_json::to_value(saved).unwrap()["syncPort"],
                serde_json::Value::Null
            );
        }
        json.as_object_mut().unwrap().remove("syncPort");
        assert_eq!(
            serde_json::from_value::<AppSettings>(json)
                .unwrap()
                .sync_port,
            Some(41842)
        );
    }

    #[test]
    fn relay_preference_is_backward_compatible_and_explicit_off_round_trips() {
        let mut legacy = serde_json::to_value(AppSettings::default()).unwrap();
        legacy.as_object_mut().unwrap().remove("allowRelay");
        for key in ["relayMode", "customRelayUrl", "lanDiscovery", "syncPort"] {
            legacy.as_object_mut().unwrap().remove(key);
        }
        assert!(
            serde_json::from_value::<AppSettings>(legacy.clone())
                .unwrap()
                .allow_relay
        );
        legacy["allowRelay"] = serde_json::json!(false);
        let saved: AppSettings = serde_json::from_value(legacy).unwrap();
        assert!(!saved.allow_relay);
        assert_eq!(saved.relay_mode, RelayModeSetting::Disabled);
        assert!(saved.lan_discovery);
        assert_eq!(saved.sync_port, Some(41842));
        let json = serde_json::to_value(saved).unwrap();
        assert_eq!(json["allowRelay"], false);
        assert_eq!(json["relayMode"], "disabled");
    }
    #[test]
    fn legacy_preferences_keep_theme_and_default_to_frosted() {
        let mut legacy = serde_json::to_value(AppSettings::default()).unwrap();
        legacy.as_object_mut().unwrap().remove("glassMaterial");
        legacy["theme"] = serde_json::json!("dark");
        legacy["density"] = serde_json::json!("compact");
        let loaded: AppSettings = serde_json::from_value(legacy).unwrap();
        assert_eq!(loaded.glass_material, GlassMaterial::Frosted);
        assert_eq!(loaded.theme, ThemeMode::Dark);
        assert_eq!(loaded.density, DensityMode::Compact);
    }

    #[test]
    fn legacy_tray_color_field_is_ignored_without_losing_other_preferences() {
        let expected = AppSettings {
            theme: ThemeMode::Dark,
            shortcut: "Ctrl+Shift+K".into(),
            sync_enabled: false,
            ..AppSettings::default()
        };
        let mut legacy = serde_json::to_value(&expected).unwrap();
        legacy["trayColor"] = serde_json::json!([196, 85, 67]);
        let loaded: AppSettings = serde_json::from_value(legacy).unwrap();
        assert_eq!(loaded, expected);
    }

    #[tokio::test]
    async fn legacy_tray_color_json_loads_from_store_and_drops_field_on_save() {
        let dir = tempfile::tempdir().unwrap();
        let expected = AppSettings {
            theme: ThemeMode::Dark,
            shortcut: "Ctrl+Shift+K".into(),
            sync_enabled: false,
            ..AppSettings::default()
        };
        let mut legacy = serde_json::to_value(&expected).unwrap();
        legacy["trayColor"] = serde_json::json!([196, 85, 67]);
        {
            let db = Store::open(dir.path()).unwrap();
            db.set_setting(SETTINGS_KEY, legacy.to_string())
                .await
                .unwrap();
        }
        let db = Store::open(dir.path()).unwrap();
        let raw = db.get_setting(SETTINGS_KEY).await.unwrap().unwrap();
        let loaded: AppSettings = serde_json::from_str(&raw).unwrap();
        assert_eq!(loaded, expected);
        let reencoded = serde_json::to_value(&loaded).unwrap();
        assert!(reencoded.get("trayColor").is_none());
    }

    #[test]
    fn old_and_unknown_panel_layout_keep_all_other_preferences() {
        let expected = AppSettings {
            density: DensityMode::Compact,
            shortcut: "Ctrl+Shift+K".into(),
            sync_enabled: false,
            ..AppSettings::default()
        };
        let mut json = serde_json::to_value(&expected).unwrap();
        assert_eq!(json["panelLayout"], "bottom_cards");
        json.as_object_mut().unwrap().remove("panelLayout");
        assert_eq!(
            serde_json::from_value::<AppSettings>(json.clone()).unwrap(),
            expected
        );
        for future in [
            serde_json::json!("other"),
            serde_json::json!(null),
            serde_json::json!(59),
        ] {
            json["panelLayout"] = future;
            assert_eq!(
                serde_json::from_value::<AppSettings>(json.clone()).unwrap(),
                expected
            );
        }
    }

    #[tokio::test]
    async fn panel_layout_survives_reopen_without_changing_sync_or_history() {
        let dir = tempfile::tempdir().unwrap();
        for panel_layout in [PanelLayout::CenteredList, PanelLayout::BottomCards] {
            let expected = AppSettings {
                panel_layout,
                theme: ThemeMode::Dark,
                sync_enabled: false,
                ..AppSettings::default()
            };
            {
                let db = Store::open(dir.path()).unwrap();
                db.set_setting(SETTINGS_KEY, serde_json::to_string(&expected).unwrap())
                    .await
                    .unwrap();
            }
            let db = Store::open(dir.path()).unwrap();
            let json = db.get_setting(SETTINGS_KEY).await.unwrap().unwrap();
            let actual = serde_json::from_str::<AppSettings>(&json).unwrap();
            assert_eq!(actual, expected);
            assert_eq!(db.count().await.unwrap(), 0);
            assert!(!actual.to_sync_config().enabled);
        }
    }

    #[tokio::test]
    async fn material_survives_reopening_the_settings_store() {
        let dir = tempfile::tempdir().unwrap();
        for material in [GlassMaterial::Clear, GlassMaterial::Frosted] {
            let settings = AppSettings {
                glass_material: material,
                theme: ThemeMode::Dark,
                ..AppSettings::default()
            };
            {
                let store = Store::open(dir.path()).unwrap();
                store
                    .set_setting(SETTINGS_KEY, serde_json::to_string(&settings).unwrap())
                    .await
                    .unwrap();
            }
            let store = Store::open(dir.path()).unwrap();
            let raw = store.get_setting(SETTINGS_KEY).await.unwrap().unwrap();
            assert_eq!(serde_json::from_str::<AppSettings>(&raw).unwrap(), settings);
        }
    }

    #[tokio::test]
    async fn sync_content_limits_defaults_legacy_json_and_mapping() {
        let default = AppSettings::default();
        assert_eq!(default.auto_fetch_image_max_mb, 16);
        assert_eq!(default.universal_clipboard_window_secs, 30);
        assert_eq!(
            default.to_sync_config().auto_fetch_blob_max_bytes,
            16 * 1024 * 1024
        );
        assert_eq!(
            default.to_sync_config().universal_clipboard_window_ms,
            30_000
        );

        let mut legacy = serde_json::to_value(&default).unwrap();
        legacy
            .as_object_mut()
            .unwrap()
            .remove("autoFetchImageMaxMb");
        legacy
            .as_object_mut()
            .unwrap()
            .remove("universalClipboardWindowSecs");
        let loaded: AppSettings = serde_json::from_value(legacy).unwrap();
        assert_eq!(loaded.auto_fetch_image_max_mb, 16);
        assert_eq!(loaded.universal_clipboard_window_secs, 30);

        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path()).unwrap();
        for (mb, secs) in [(0, 15), (5, 30), (16, 60), (32, 15)] {
            let next = AppSettings {
                auto_fetch_image_max_mb: mb,
                universal_clipboard_window_secs: secs,
                ..AppSettings::default()
            };
            store
                .set_setting(SETTINGS_KEY, serde_json::to_string(&next).unwrap())
                .await
                .unwrap();
            let raw = store.get_setting(SETTINGS_KEY).await.unwrap().unwrap();
            let persisted: AppSettings = serde_json::from_str(&raw).unwrap();
            assert_eq!(persisted.auto_fetch_image_max_mb, mb);
            assert_eq!(persisted.universal_clipboard_window_secs, secs);
            let cfg = persisted.to_sync_config();
            assert_eq!(cfg.auto_fetch_blob_max_bytes, u64::from(mb) * 1024 * 1024);
            assert_eq!(cfg.universal_clipboard_window_ms, u64::from(secs) * 1_000);
        }

        let unvalidated = AppSettings {
            auto_fetch_image_max_mb: 99,
            universal_clipboard_window_secs: 45,
            ..AppSettings::default()
        };
        let fallback_cfg = unvalidated.to_sync_config();
        assert_eq!(fallback_cfg.auto_fetch_blob_max_bytes, 16 * 1024 * 1024);
        assert_eq!(fallback_cfg.universal_clipboard_window_ms, 30_000);
    }

    #[test]
    fn edge_dock_float_coords_validate_roundtrip_and_recover_legacy_json() {
        let default = AppSettings::default();
        assert_eq!(default.edge_dock_float_x, None);
        assert_eq!(default.edge_dock_float_y, None);
        assert_eq!(default.edge_dock_float_pos(), None);

        // 旧 JSON 缺少自由坐标字段：兼容回退为 (None, None)
        let mut legacy = serde_json::to_value(&default).unwrap();
        legacy.as_object_mut().unwrap().remove("edgeDockFloatX");
        legacy.as_object_mut().unwrap().remove("edgeDockFloatY");
        let loaded: AppSettings = serde_json::from_value(legacy.clone()).unwrap();
        assert_eq!(loaded.edge_dock_float_pos(), None);

        // 合法成对坐标 (0..=1000) 正常往返
        let mut floating = legacy.clone();
        floating["edgeDockFloatX"] = serde_json::json!(625);
        floating["edgeDockFloatY"] = serde_json::json!(1000);
        let parsed: AppSettings = serde_json::from_value(floating).unwrap();
        assert_eq!(parsed.edge_dock_float_pos(), Some((625, 1000)));

        // 半残值或越界值：IPC 严格反序列化失败，from_disk 容错回退为 (None, None) 且保留其余设置
        for (x, y) in [
            (serde_json::json!(500), serde_json::json!(null)),
            (serde_json::json!(null), serde_json::json!(500)),
            (serde_json::json!(1001), serde_json::json!(500)),
            (serde_json::json!(500), serde_json::json!(1001)),
            (serde_json::json!(-1), serde_json::json!(500)),
            (serde_json::json!("bad"), serde_json::json!(500)),
        ] {
            let mut bad = legacy.clone();
            bad["theme"] = serde_json::json!("dark");
            bad["edgeDockFloatX"] = x;
            bad["edgeDockFloatY"] = y;
            assert!(serde_json::from_value::<AppSettings>(bad.clone()).is_err());
            let recovered = AppSettings::from_disk(&bad.to_string()).unwrap();
            assert_eq!(recovered.theme, ThemeMode::Dark);
            assert_eq!(recovered.edge_dock_float_pos(), None);
        }
    }

    #[test]
    fn mailbox_settings_compatibility_hlc_precision_and_recovery() {
        let defaults = AppSettings::default();
        assert!(!defaults.mailbox_enabled);
        assert_eq!(defaults.mailbox_provider, MailboxProviderSetting::R2);
        assert_eq!(defaults.mailbox_account_id, None);
        assert_eq!(defaults.mailbox_endpoint, None);
        assert_eq!(defaults.mailbox_region, "auto");
        assert_eq!(defaults.mailbox_bucket, None);
        assert_eq!(defaults.mailbox_prefix, "orava/");
        assert!(defaults.mailbox_path_style);
        assert_eq!(defaults.mailbox_retention_days, 30);
        assert_eq!(defaults.mailbox_poll_interval_secs, 60);
        assert!(defaults.mailbox_sync_config);
        assert_eq!(defaults.mailbox_config_hlc, None);
        assert!(!defaults.mailbox_ever_synced_config);

        // 旧 settings.json 完全不含 13 个 mailbox* 字段时平滑补齐默认值
        let mut legacy = serde_json::to_value(&defaults).unwrap();
        legacy
            .as_object_mut()
            .unwrap()
            .retain(|k, _| !k.starts_with("mailbox"));
        assert_eq!(
            serde_json::from_value::<AppSettings>(legacy.clone()).unwrap(),
            defaults
        );

        // 超过 JS 53 位安全整数的 63 位 HLC 序列化为字符串且整数/字符串两种格式均可无损反序列化
        let hlc_63bit: i64 = (1_797_000_000_000_i64 << 15) | 12345;
        let with_hlc = AppSettings {
            mailbox_enabled: true,
            mailbox_provider: MailboxProviderSetting::CustomS3,
            mailbox_endpoint: Some("https://s3.example.com".into()),
            mailbox_region: "us-east-1".into(),
            mailbox_bucket: Some("orava-box".into()),
            mailbox_prefix: "team/".into(),
            mailbox_path_style: false,
            mailbox_retention_days: 90,
            mailbox_poll_interval_secs: 180,
            mailbox_sync_config: false,
            mailbox_config_hlc: Some(hlc_63bit),
            mailbox_ever_synced_config: true,
            ..defaults.clone()
        };
        let encoded = serde_json::to_value(&with_hlc).unwrap();
        assert_eq!(encoded["mailboxConfigHlc"], hlc_63bit.to_string());
        assert_eq!(
            serde_json::from_value::<AppSettings>(encoded).unwrap(),
            with_hlc
        );

        let mut int_hlc = legacy.clone();
        int_hlc["mailboxConfigHlc"] = serde_json::json!(hlc_63bit);
        assert_eq!(
            serde_json::from_value::<AppSettings>(int_hlc)
                .unwrap()
                .mailbox_config_hlc,
            Some(hlc_63bit)
        );

        let mut damaged = serde_json::to_value(&with_hlc).unwrap();
        damaged["mailboxSyncConfig"] = serde_json::json!("false");
        assert!(
            !AppSettings::from_disk(&damaged.to_string())
                .unwrap()
                .mailbox_sync_config
        );

        // 非法保留天数或轮询间隔：IPC 拒绝，from_disk 容错恢复且不丢失其他设置
        for (key, bad) in [
            ("mailboxRetentionDays", serde_json::json!(14)),
            ("mailboxPollIntervalSecs", serde_json::json!(45)),
            ("mailboxProvider", serde_json::json!("dropbox")),
            ("mailboxConfigHlc", serde_json::json!(-5)),
        ] {
            let mut corrupted = legacy.clone();
            corrupted["paused"] = serde_json::json!(true);
            corrupted[key] = bad;
            assert!(serde_json::from_value::<AppSettings>(corrupted.clone()).is_err());
            let recovered = AppSettings::from_disk(&corrupted.to_string()).unwrap();
            assert!(recovered.paused);
            assert_eq!(recovered.mailbox_retention_days, 30);
            assert_eq!(recovered.mailbox_poll_interval_secs, 60);
        }
    }
}
