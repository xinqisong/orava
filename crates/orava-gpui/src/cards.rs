//! 剪贴板摘要、演示数据与事件类型定义。
use crate::settings_model::{
    AutostartSnapshot, BackupPreviewInfo, GpuiSettings, MailboxFormSubmission,
    MailboxStatusSnapshot, StorageStats, SyncStatusSnapshot, UpdateCheckState,
};
use chrono::{Duration, Local, NaiveTime, TimeZone};
use gpui::{Image, ImageFormat};
use orava_core::*;
use orava_store::{BackupScope, Store, SyncMode};
use std::{io::Cursor, path::PathBuf, sync::Arc, time::SystemTime};
use tokio::sync::mpsc::UnboundedSender;

pub const MASCOT: &[u8] = include_bytes!("../assets/mascot-squirrel.png");
pub const EMPTY: &[u8] = include_bytes!("../assets/empty-history.png");
pub const MISS: &[u8] = include_bytes!("../assets/no-results.png");
pub const ICON: &[u8] = include_bytes!("../assets/app-icon-128.png");
pub const TABS: [&str; 7] = ["全部", "文本", "图片", "链接", "代码", "颜色", "置顶"];
pub const TABS_EN: [&str; 7] = ["All", "Text", "Image", "Link", "Code", "Color", "Pinned"];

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

#[derive(Clone)]
pub enum Event {
    Show(View),
    Toggle,
    DismissOutside,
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
    Preview(ClipId, Option<Arc<Image>>),
    Failed,
    Copied,
    CopiedOnly,
    Toast {
        message: String,
        #[allow(dead_code)] // 供第 2 棒 UI 层区分错误轻提示样式
        is_error: bool,
    },
    #[allow(dead_code)] // 供第 2 棒全文查看与编辑弹层消费
    ClipTextLoaded {
        id: ClipId,
        text: String,
    },
    PinImageReady {
        #[allow(dead_code)] // 供第 2 棒按需关联来源卡片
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
}

pub type Events = UnboundedSender<Event>;

pub enum Action {
    Capture(RawClip),
    Pin(ClipId, bool),
    Delete(ClipId),
    Copy(ClipId),
    CopyPlainText(ClipId),
    CopyOnly(ClipId),
    #[allow(dead_code)] // 供第 2 棒 UI 层对接使用
    OcrClip(ClipId),
    #[allow(dead_code)] // 供第 2 棒截图/钉图离线 OCR 入口对接使用
    OcrRgba {
        width: u32,
        height: u32,
        rgba: Vec<u8>,
    },
    #[allow(dead_code)] // 供第 2 棒图片卡右键「钉到桌面」对接使用
    PinImageClip(ClipId),
    #[allow(dead_code)] // 供第 2 棒图片卡右键「另存为 PNG」对接使用
    SaveImageClip(ClipId),
    #[allow(dead_code)] // 供第 2 棒链接卡高频图标/右键打开对接使用
    OpenLink(ClipId),
    #[allow(dead_code)] // 供第 2 棒颜色切换/JSON/去空白/全文编辑 2A 保存对接使用
    CopyTextDirect {
        text: String,
        paste: bool,
        toast: Option<String>,
    },
    #[allow(dead_code)] // 供第 2 棒全文查看与编辑弹层加载完整正文对接使用
    LoadClipText(ClipId),
    #[allow(dead_code)] // 供第 2 棒「编辑备注与分组」弹层对接使用
    UpdateClipMeta {
        id: ClipId,
        title: Option<String>,
        board: Option<String>,
        pin: Option<bool>,
    },
    #[allow(dead_code)] // 供第 2 棒「自定义」标签「+ 新建分组」对接使用
    AddGroup(String),
    #[allow(dead_code)] // 供第 2 棒分组胶囊右键「重命名」对接使用
    RenameGroup {
        from: String,
        to: String,
    },
    #[allow(dead_code)] // 供第 2 棒分组胶囊右键「删除分组」对接使用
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

pub fn thumbnail(bytes: &[u8]) -> Option<Arc<Image>> {
    let mut decoder = image::ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .ok()?;
    let mut limits = image::Limits::default();
    limits.max_alloc = Some(128 * 1024 * 1024);
    decoder.limits(limits);
    let image = decoder.decode().ok()?.thumbnail(420, 240);
    let mut output = Cursor::new(Vec::new());
    image.write_to(&mut output, image::ImageFormat::Png).ok()?;
    Some(png(output.into_inner()))
}
