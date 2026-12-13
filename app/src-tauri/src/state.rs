//! 应用运行时状态、设置模型与跨 IPC 传输的 DTO 类型定义。

use std::path::PathBuf;
use std::sync::atomic::AtomicU64;
use std::sync::{Arc, Mutex, RwLock};
use std::time::{SystemTime, UNIX_EPOCH};

use orava_core::{
    CaptureContext, CapturePolicy, ClipSummary, ClipboardSink, Kind, Paster, RetentionPolicy,
    WatchHandle,
};
use orava_store::{ClipDetail, Page, PageCursor, Store};
use orava_sync::SyncConfig;
use serde::{Deserialize, Serialize};
use specta::Type;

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

fn default_true() -> bool {
    true
}

/// 持久化在 SQLite `settings` 表中的应用配置。
#[derive(Debug, Clone, Eq, PartialEq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct AppSettings {
    pub theme: ThemeMode,
    #[serde(default)]
    pub glass_material: GlassMaterial,
    /// `"system"` | `"zh-CN"` | `"en"`
    pub language: String,
    pub density: DensityMode,
    pub shortcut: String,
    pub paused: bool,
    pub max_items: u32,
    pub max_age_days: u32,
    pub ignored_apps: Vec<String>,
    #[serde(default = "default_true")]
    pub sync_enabled: bool,
    #[serde(default)]
    pub universal_clipboard: bool,
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            theme: ThemeMode::System,
            glass_material: GlassMaterial::Frosted,
            language: "system".to_owned(),
            density: DensityMode::Auto,
            shortcut: orava_platform::default_toggle_shortcut().to_owned(),
            paused: false,
            max_items: 1_000,
            max_age_days: 30,
            ignored_apps: Vec::new(),
            sync_enabled: true,
            universal_clipboard: false,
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

    pub fn to_sync_config(&self) -> SyncConfig {
        SyncConfig {
            enabled: self.sync_enabled,
            universal_clipboard: self.universal_clipboard,
            ..SyncConfig::default()
        }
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
}

impl From<ClipSummary> for ClipSummaryDto {
    fn from(s: ClipSummary) -> Self {
        Self {
            id: s.id.to_string(),
            kind: s.kind.into(),
            preview_text: s.preview_text,
            source_app: s.source_app,
            created_at_ms: s.created_hlc.physical_ms() as f64,
            sort_at_ms: s.sort_hlc.physical_ms() as f64,
            sort_hlc: s.sort_hlc.to_i64().to_string(),
            total_size: s.total_size as f64,
            pinned: s.pinned,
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
        Self {
            items: page.items.into_iter().map(Into::into).collect(),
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
    pub summary: ClipSummaryDto,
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

/// 应用全局共享状态，由 Tauri `manage` 托管。
pub struct AppState {
    pub store: Store,
    pub clipboard: Arc<dyn ClipboardSink>,
    pub paster: Arc<dyn Paster>,
    pub capture_ctx: Arc<Mutex<CaptureContext>>,
    pub settings: Arc<RwLock<AppSettings>>,
    pub sync: SyncRuntime,
    pub data_dir: PathBuf,
    pub shortcut_error: Arc<RwLock<Option<String>>>,
    pub last_panel_shown_ms: AtomicU64,
    _watch_handle: Mutex<Option<WatchHandle>>,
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
        data_dir: PathBuf,
        watch_handle: Option<WatchHandle>,
    ) -> Self {
        Self {
            store,
            clipboard,
            paster,
            capture_ctx,
            settings,
            sync,
            data_dir,
            shortcut_error: Arc::new(RwLock::new(None)),
            last_panel_shown_ms: AtomicU64::new(0),
            _watch_handle: Mutex::new(watch_handle),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
}
