//! 剪贴板摘要、演示数据与事件类型定义。
use crate::settings_model::{
    AutostartSnapshot, BackupPreviewInfo, GpuiSettings, MailboxFormSubmission,
    MailboxStatusSnapshot, StorageStats, SyncStatusSnapshot, UpdateCheckState,
};
use chrono::{Duration, Local, NaiveTime, TimeZone};
use gpui::{Image, ImageFormat};
use orava_core::*;
use orava_store::{BackupScope, Store, SyncMode};
use std::{path::PathBuf, sync::Arc, time::SystemTime};
use tokio::sync::mpsc::UnboundedSender;

pub const MASCOT: &[u8] = include_bytes!("../assets/mascot-squirrel.png");
pub const EMPTY: &[u8] = include_bytes!("../assets/empty-history.png");
pub const MISS: &[u8] = include_bytes!("../assets/no-results.png");
pub const ICON: &[u8] = include_bytes!("../assets/app-icon-128.png");
pub const TABS: [&str; 7] = ["全部", "文本", "图片", "链接", "代码", "颜色", "自定义"];
pub const TABS_EN: [&str; 7] = ["All", "Text", "Image", "Link", "Code", "Color", "Custom"];

pub fn tab_labels(en: bool) -> &'static [&'static str; 7] {
    if en { &TABS_EN } else { &TABS }
}

pub fn png(bytes: Vec<u8>) -> Arc<Image> {
    Arc::new(Image::from_bytes(ImageFormat::Png, bytes))
}

pub fn now() -> u64 {
    SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

#[derive(Clone)]
pub struct Card {
    pub clip: ClipSummary,
    pub preview: Option<Arc<Image>>,
    pub dims: Option<(u32, u32)>,
    /// 单张本地图片文件的真实磁盘字节数（后台读取时回填，UI 主线程零磁盘 I/O）。
    pub file_size: Option<u64>,
    /// 单张本地图片文件已被移动、删除或超限不可读，供 UI 优雅回退为清晰路径展示。
    pub image_unavailable: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RenderPreviewTarget {
    HoverBubble(u64),
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum View {
    Panel,
    Drawer,
    Menu,
    Tray,
}

#[derive(Clone)]
pub enum BackupFeedback {
    Exported { count: u32, excluded: u32 },
    Cancelled,
    RestoreFileSelected(PathBuf),
    PreviewReady(BackupPreviewInfo),
    Restored { imported: u32, duplicates: u32 },
    Error(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CaptureTrigger {
    GlobalHotkey,
    SettingsButton,
    PanelButton,
    TrayMenu,
}

/// 滚动长截图 1A 一步直出交付目标。
#[allow(dead_code)] // 第 2 棒滚动长截图控制条 UI 接入
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScrollFinishTarget {
    Copy,
    Pin,
    SavePng,
}

#[derive(Clone)]
pub enum Event {
    Show(View),
    Toggle,
    DismissOutside,
    DismissPanelImmediate,
    DockHidden,
    SystemThemeChanged,
    RestoreWindows {
        panel: bool,
        settings: Option<isize>,
    },
    SettingsTextCopied(bool),
    ScreenshotHotkey,
    ColorPickerHotkey,
    StartScreenshot {
        trigger: CaptureTrigger,
    },
    StartColorPicker {
        trigger: CaptureTrigger,
    },
    ScreenshotCopied,
    ColorPicked(String),
    Cards(Vec<Card>),
    Preview(ClipId, Option<Arc<Image>>, Option<(u32, u32)>, Option<u64>),
    Failed,
    Copied,
    CopiedOnly,
    Toast {
        message: String,
        is_error: bool,
    },
    OcrReady {
        text: String,
    },
    ClipTextLoaded {
        id: ClipId,
        text: String,
    },
    ClipImageLoaded {
        req_gen: u64,
        id: ClipId,
        media: crate::image_files::PreviewMedia,
        width: u32,
        height: u32,
        title: Option<String>,
        is_gif_file: bool,
    },
    ClipRenderImageLoaded {
        id: ClipId,
        target: RenderPreviewTarget,
        media: crate::image_files::PreviewMedia,
        width: u32,
        height: u32,
        file_size: Option<u64>,
        title: Option<String>,
        #[allow(dead_code)] // 第 2 棒悬停动图浮标 UI 接入
        is_gif_file: bool,
    },
    ClipRenderImageFailed {
        id: ClipId,
        target: RenderPreviewTarget,
    },
    PinImageReady {
        #[allow(dead_code)] // 保留来源卡片 ID 供后续扩展
        clip_id: ClipId,
        png: Vec<u8>,
    },
    SettingsLoaded(GpuiSettings),
    SettingsAck(u64, GpuiSettings),
    SettingsSaved(Result<GpuiSettings, String>),
    StorageStats(StorageStats),
    HistoryCleared(Result<u32, String>),
    Backup(BackupFeedback),
    SyncStatus(SyncStatusSnapshot),
    SyncInvite(Result<String, String>),
    SyncPaired(Result<String, String>),
    SyncManualResult(Result<(u32, u32), String>),
    SyncRelayTest(Result<u32, String>),
    SyncError(String),
    MailboxStatus(MailboxStatusSnapshot),
    MailboxTest(Result<u64, String>),
    MailboxAction(Result<String, String>),
    Autostart(AutostartSnapshot, Option<String>),
    UpdateState(UpdateCheckState),
    QuitForUpdate,
    RecordingTick(orava_platform::recording::RecordSnapshot),
    RecordingEncoding {
        progress: f32,
    },
    RecordingFinished(orava_platform::recording::RecordOutput),
    RecordingSavedOnly(orava_platform::recording::RecordOutput),
    RecordingFailed(String),
    RecordingCancelled,
    ScrollCaptureProgress {
        width: u32,
        height: u32,
        segments: u32,
        direction: Option<orava_platform::scroll_capture::ScrollDirection>,
        auto_scroll_direction: orava_platform::scroll_capture::ScrollDirection,
        auto_scrolling: bool,
        super_long: bool,
        limit_reached: bool,
        stalled_hint: bool,
        preview_png: Option<Vec<u8>>,
    },
    #[allow(dead_code)] // 第 2 棒滚动长截图控制条 UI 接入
    ScrollCaptureFinished {
        target: ScrollFinishTarget,
        width: u32,
        height: u32,
    },
    #[allow(dead_code)] // 第 2 棒滚动长截图控制条 UI 接入
    ScrollCaptureFailed(String),
    #[allow(dead_code)] // 第 2 棒滚动长截图控制条 UI 接入
    ScrollCaptureCancelled,
}

pub type Events = UnboundedSender<Event>;

pub enum Action {
    Capture(RawClip),
    Pin(ClipId, bool),
    Delete(ClipId),
    Copy(ClipId),
    CopyPlainText(ClipId),
    CopyOnly(ClipId),
    OcrClip {
        id: ClipId,
        silent_copy: bool,
    },
    OcrRgba {
        width: u32,
        height: u32,
        rgba: Vec<u8>,
        silent_copy: bool,
    },
    PinImageClip(ClipId),
    SaveImageClip(ClipId),
    OpenLink(ClipId),
    CopyPlainLink(ClipId),
    FormatJsonCopy(ClipId),
    TrimAndPaste(ClipId),
    CopyTextDirect {
        text: String,
        paste: bool,
        toast: Option<String>,
        record_in_history: bool,
    },
    LoadClipText(ClipId),
    LoadClipImage {
        id: ClipId,
        req_gen: u64,
    },
    LoadClipRenderImage {
        id: ClipId,
        target: RenderPreviewTarget,
        max_w: u32,
        max_h: u32,
    },
    UpdateClipMeta {
        id: ClipId,
        title: Option<String>,
        board: Option<String>,
        pin: Option<bool>,
    },
    AddGroup(String),
    RenameGroup {
        from: String,
        to: String,
    },
    DeleteGroup(String),
    PublishScreenshot {
        png: Vec<u8>,
        owner_hwnd: isize,
        done: tokio::sync::oneshot::Sender<bool>,
    },
    PublishPickedColor {
        text: String,
        done: tokio::sync::oneshot::Sender<bool>,
    },
    CopyRawPng {
        png: Arc<[u8]>,
        owner_hwnd: isize,
        done: tokio::sync::oneshot::Sender<bool>,
    },
    StartScreenshot {
        trigger: CaptureTrigger,
    },
    StartColorPicker {
        trigger: CaptureTrigger,
    },
    StartGifRecording {
        region: orava_platform::screenshot::ScreenRect,
        fps: u8,
        scale_pct: u8,
        capture_cursor: bool,
    },
    PauseGifRecording,
    ResumeGifRecording,
    StopGifRecording,
    CancelGifRecording,
    SaveRecordedFileAs {
        source_path: PathBuf,
        owner_hwnd: isize,
    },
    RevealRecordedFile(PathBuf),
    StartScrollCapture {
        region: orava_platform::screenshot::ScreenRect,
    },
    SetScrollAutoScroll(bool),
    SetScrollAutoScrollDirection(orava_platform::scroll_capture::ScrollDirection),
    UndoScrollCapture,
    FinishScrollCapture(ScrollFinishTarget),
    CancelScrollCapture,
    Preview(ClipId),
    Pause(bool),
    SaveSettings(Box<(GpuiSettings, GpuiSettings)>, u64),
    CopySettingsText(String),
    RefreshStorageStats,
    ClearAllHistory,
    ExportBackup {
        scope: BackupScope,
        password: String,
        owner_hwnd: isize,
    },
    ChooseRestoreBackup {
        owner_hwnd: isize,
    },
    PreviewRestoreBackup {
        path: PathBuf,
        password: String,
    },
    CommitRestoreBackup,
    CancelRestoreBackup,
    RefreshSyncStatus,
    SyncCreateInvite,
    SyncPairWithToken(String),
    SyncPaired(
        Box<(
            orava_sync::SyncPermit,
            orava_sync::PairingInvite,
            orava_net::PairingResult,
        )>,
    ),
    SyncNow,
    SyncSetDeviceMode {
        device_id: String,
        mode: SyncMode,
    },
    SyncRemoveDevice(String),
    SyncTestRelay(String),
    RefreshMailboxStatus,
    MailboxTestConnection(Box<MailboxFormSubmission>),
    MailboxSaveAndEnable(Box<MailboxFormSubmission>),
    MailboxProbed(
        u64,
        Box<MailboxFormSubmission>,
        Box<orava_mailbox::MailboxConfig>,
        orava_mailbox::MailboxCredentials,
        bool,
    ),
    MailboxIncoming(DeviceId, Vec<u8>),
    MailboxDisable,
    MailboxClearCredentials,
    MailboxSyncNow,
    RefreshAutostart,
    SetAutostart(bool),
    CheckUpdates,
    RefreshUpdateState,
    InstallUpdate {
        expected_version: String,
    },
    Stop,
}

fn local_day_ms(days_ago: i64, hour: u32, min: u32) -> u64 {
    let today = Local::now().date_naive();
    let date = today - Duration::days(days_ago);
    let time = NaiveTime::from_hms_opt(hour, min, 0).unwrap_or(NaiveTime::MIN);
    let naive = date.and_time(time);
    let dt = Local
        .from_local_datetime(&naive)
        .earliest()
        .or_else(|| Local.from_local_datetime(&naive).latest())
        .unwrap_or_else(Local::now);
    dt.timestamp_millis().max(0) as u64
}

/// 首次初始化隔离库时写入 16 条跨时间段演示记录。
pub async fn seed_demo_clips(store: &Store, capture: &mut CaptureContext) -> anyhow::Result<()> {
    let now_ms = now();
    let today_start = local_day_ms(0, 0, 5);
    let clamp_today = |mins_ago: u64| now_ms.saturating_sub(mins_ago * 60_000).max(today_start);

    let examples: [(&str, u64, Format); 16] = [
        (
            "Word",
            local_day_ms(38, 10, 15),
            Format::text("季度性能目标\n空闲内存 ≤ 60 MB，热键呼出 < 100 ms，1 万条搜索 < 16 ms。"),
        ),
        ("Figma", local_day_ms(38, 15, 30), Format::text("#6A5699")),
        (
            "记事本",
            local_day_ms(10, 9, 50),
            Format::text(
                "端到端加密同步备忘\n仅同步文本、链接与获准的图片附件，密钥留在系统钥匙串。",
            ),
        ),
        (
            "VS Code",
            local_day_ms(10, 13, 20),
            Format::text("cargo clippy -p orava-gpui --all-targets -- -D warnings"),
        ),
        (
            "Microsoft Edge",
            local_day_ms(10, 16, 45),
            Format::text("https://gpui.rs/docs/layout"),
        ),
        (
            "Word",
            local_day_ms(3, 11, 30),
            Format::text("灵感随手记\n把今天的想法先收好，明天继续整理时间轴交互细节。"),
        ),
        ("Figma", local_day_ms(3, 15, 15), Format::text("#24738A")),
        (
            "截图",
            local_day_ms(3, 17, 40),
            Format::new("image/png", ICON),
        ),
        (
            "VS Code",
            local_day_ms(1, 10, 5),
            Format::text(
                "pub fn position_for_index(idx: f32, span: f32) -> f32 {\n    (idx / span.max(1.0)).clamp(0.0, 1.0)\n}",
            ),
        ),
        (
            "Chrome",
            local_day_ms(1, 14, 10),
            Format::text("https://github.com/zed-industries/zed"),
        ),
        (
            "记事本",
            local_day_ms(1, 18, 20),
            Format::text(
                "当你在不同的窗口间切换时，Orava 会在这里保存最近复制的文字、链接和图片。用左右方向键浏览，回车将选中的记录粘贴回原来的窗口。",
            ),
        ),
        (
            "VS Code",
            clamp_today(95),
            Format::text("fn main() {\n    println!(\"你好，Orava！\");\n}"),
        ),
        ("Figma", clamp_today(42), Format::text("#A54623")),
        (
            "Microsoft Edge",
            clamp_today(18),
            Format::text("https://www.rust-lang.org/zh-CN/learn"),
        ),
        ("截图", clamp_today(6), Format::new("image/png", MASCOT)),
        (
            "Orava",
            clamp_today(1),
            Format::text(
                "周五 14:30 设计评审\n- [x] 对齐顶栏靠左布局\n- [ ] 检查时间轴刻度与气泡\n- [ ] 核对明暗主题对比度",
            ),
        ),
    ];

    let last_index = examples.len() - 1;
    for (i, (app, ts, format)) in examples.into_iter().enumerate() {
        let raw = RawClip {
            formats: vec![format],
            source_app: Some(app.into()),
            is_sensitive: false,
            captured_at_ms: ts,
        };
        if let CaptureOutcome::New(clip) = prepare(raw, capture) {
            let id = store.insert(clip).await?.summary.id;
            if i == last_index {
                let stamp = capture
                    .clock
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .tick(now())?;
                store.set_pinned(id, true, stamp, capture.device_id).await?;
            }
        }
    }
    Ok(())
}

pub fn thumbnail_with_dims(bytes: &[u8]) -> Option<(Arc<Image>, (u32, u32))> {
    let (thumb_png, w, h) = crate::image_files::decode_scaled_png_with_dims(bytes, 420, 240)?;
    Some((png(thumb_png), (w, h)))
}
