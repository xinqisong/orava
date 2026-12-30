//! 独立的 1:1 GPUI「Orava 设置」窗口：
//! - 单例管理：已打开时聚焦置顶不重复创建；关闭即销毁释放资源
//! - 自绘一体化标题栏（全彩栗红松鼠图标 + Orava 设置 + 拖动 + 最小化/最大化/关闭）
//! - 左侧磨砂玻璃侧边栏（186 px，5 导航项 + 底部当前版本号）
//! - 右侧独立滚动区（顶部页标题 + 实时保存状态 + 分组玻璃卡片）
//! - 内置清空历史二次确认弹窗与加密备份导出/恢复弹窗

use crate::{
    cards::{self, Action, BackupFeedback, CaptureTrigger, Event},
    icons::*,
    motion::{self, DURATION_BASE_MS, Easing, Tween},
    native,
    settings::{
        self, ButtonVariant, SettingsTab, col, field_box, glass_button, glass_switch_animated, row,
        segmented_item, segmented_rail, svg_icon, tr,
    },
    settings_model::{
        APP_VERSION, AutostartSnapshot, BackupPreviewInfo, DOCK_SIZE_MAX, DOCK_SIZE_MIN,
        DOCK_SIZE_STEP, GpuiSettings, MailboxFormSubmission, MailboxProviderSetting,
        MailboxStatusSnapshot, StorageStats, SyncStatusSnapshot, ThemeMode, UpdateCheckState,
        current_default_shortcut, current_default_sync_port, format_gpui_keystroke,
        shortcuts_conflict,
    },
    theme::*,
};
use gpui::{prelude::*, *};
use gpui_component::{
    Root,
    input::{Input, InputState},
};
use orava_store::BackupScope;
use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    path::PathBuf,
    rc::Rc,
    sync::{Arc, mpsc::Sender},
    time::Instant,
};
use tokio::sync::broadcast;

thread_local! {
    static SETTINGS_HANDLE: RefCell<Option<WindowHandle<Root>>> = const { RefCell::new(None) };
    static SETTINGS_HWND: Cell<isize> = const { Cell::new(0) };
    static SETTINGS_OPENING: Cell<bool> = const { Cell::new(false) };
}

pub fn clear_if_settings_window(id: WindowId) -> bool {
    SETTINGS_HANDLE.with(|cell| {
        let mut slot = cell.borrow_mut();
        if slot.as_ref().is_some_and(|h| h.window_id() == id) {
            *slot = None;
            SETTINGS_HWND.with(|h| h.set(0));
            native::set_settings_modal_open(false);
            true
        } else {
            false
        }
    })
}

pub fn current_hwnd() -> Option<isize> {
    let raw = SETTINGS_HWND.with(Cell::get);
    (raw != 0).then_some(raw)
}

pub fn open_or_focus(
    actions: Sender<Action>,
    bus: broadcast::Sender<Event>,
    initial_settings: GpuiSettings,
    initial_tab: SettingsTab,
    cx: &mut App,
) {
    let existing = SETTINGS_HANDLE.with(|cell| *cell.borrow());
    if let Some(handle) = existing {
        let focused = cx
            .update_window(*handle, |_, window, _| {
                native::bring_to_front(window);
                window.activate_window();
            })
            .is_ok();
        if focused {
            return;
        }
        SETTINGS_HANDLE.with(|cell| {
            *cell.borrow_mut() = None;
        });
    }
    if SETTINGS_OPENING.with(|f| f.replace(true)) {
        return;
    }

    let Some(display) = cx.primary_display() else {
        SETTINGS_OPENING.with(|f| f.set(false));
        return;
    };
    let work = display.visible_bounds();
    let pad = 2. * SETTINGS_SHADOW_INSET;
    let win_size = size(
        px(SETTINGS_WIN_W + pad).min(work.size.width),
        px(SETTINGS_WIN_H + pad).min(work.size.height),
    );
    let bounds = Bounds::new(
        point(
            work.center().x - win_size.width / 2.,
            work.center().y - win_size.height / 2.,
        ),
        win_size,
    );

    let task = cx.open_window(
        WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            window_min_size: Some(size(px(SETTINGS_MIN_W + pad), px(SETTINGS_MIN_H + pad))),
            display_id: Some(display.id()),
            titlebar: None,
            kind: WindowKind::Normal,
            is_resizable: true,
            is_minimizable: true,
            is_movable: true,
            show: true,
            focus: true,
            window_background: WindowBackgroundAppearance::Transparent,
            ..Default::default()
        },
        move |window, cx| {
            window.set_window_title("Orava 设置");
            native::configure_settings_window(window);
            SETTINGS_HWND.with(|h| h.set(native::hwnd_of(window)));
            let view = cx.new(|cx| {
                SettingsWindow::new(actions, bus, initial_settings, initial_tab, window, cx)
            });
            cx.new(|cx| Root::new(view, window, cx).bg(transparent_black()))
        },
    );

    cx.spawn(async move |cx| {
        let opened = task.await;
        SETTINGS_OPENING.with(|f| f.set(false));
        if let Ok(handle) = opened {
            SETTINGS_HANDLE.with(|cell| {
                *cell.borrow_mut() = Some(handle);
            });
            let _ = cx.update_window(handle.into(), |_, window, _| {
                native::bring_to_front(window);
                window.activate_window();
            });
        }
    })
    .detach();
}

#[derive(Clone, Copy, Eq, PartialEq)]
pub enum RecorderTarget {
    Panel,
    Screenshot,
    ColorPicker,
}

#[derive(Clone, Copy, Eq, PartialEq)]
pub enum PairTab {
    Join,
    Create,
}

#[derive(Clone)]
pub enum BackupModal {
    Export { scope: BackupScope },
    RestorePassword { path: PathBuf },
    RestorePreview(BackupPreviewInfo),
}

fn nav_item_top(tab: SettingsTab) -> f32 {
    4.0 + (tab as usize) as f32 * (SETTINGS_NAV_H + 2.0)
}

pub(crate) struct SegmentedLens {
    track_bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    item_bounds: Vec<Rc<Cell<Option<Bounds<Pixels>>>>>,
    x: Tween,
    w: Tween,
    initialized: bool,
    last_active: Option<usize>,
}

impl SegmentedLens {
    fn new(count: usize) -> Self {
        Self {
            track_bounds: Rc::new(Cell::new(None)),
            item_bounds: (0..count).map(|_| Rc::new(Cell::new(None))).collect(),
            x: Tween::settled(0.0),
            w: Tween::settled(0.0),
            initialized: false,
            last_active: None,
        }
    }

    fn reset(&mut self) {
        self.track_bounds.set(None);
        for slot in &self.item_bounds {
            slot.set(None);
        }
        self.initialized = false;
        self.last_active = None;
    }

    fn measure(&self, idx: usize) -> Option<(f32, f32)> {
        let track = self.track_bounds.get()?;
        let item = self.item_bounds.get(idx)?.get()?;
        let width = f32::from(item.size.width);
        if width <= 1.0 {
            return None;
        }
        let left = (f32::from(item.origin.x) - f32::from(track.origin.x)).max(0.0);
        Some((left, width))
    }

    fn sync_and_sample(
        &mut self,
        active: usize,
        now: Instant,
        reduce_motion: bool,
    ) -> (Option<(f32, f32)>, bool) {
        let Some((target_x, target_w)) = self.measure(active) else {
            self.last_active = Some(active);
            return (None, false);
        };
        let dur = if reduce_motion { 0.0 } else { DURATION_BASE_MS };
        if !self.initialized {
            self.initialized = true;
            if let Some(prev) = self.last_active
                && prev != active
                && let Some((prev_x, prev_w)) = self.measure(prev)
            {
                self.x.snap(prev_x);
                self.w.snap(prev_w);
                self.last_active = Some(active);
                self.x.retarget(target_x, now, dur, Easing::Standard);
                self.w.retarget(target_w, now, dur, Easing::Standard);
            } else {
                self.x.snap(target_x);
                self.w.snap(target_w);
                self.last_active = Some(active);
                return (Some((target_x, target_w)), false);
            }
        } else if self.last_active != Some(active) {
            self.last_active = Some(active);
            self.x.retarget(target_x, now, dur, Easing::Standard);
            self.w.retarget(target_w, now, dur, Easing::Standard);
        } else if (self.x.target() - target_x).abs() > 0.5
            || (self.w.target() - target_w).abs() > 0.5
        {
            if self.x.is_active(now) || self.w.is_active(now) {
                self.x.retarget(target_x, now, dur, Easing::Standard);
                self.w.retarget(target_w, now, dur, Easing::Standard);
            } else {
                self.x.snap(target_x);
                self.w.snap(target_w);
            }
        }
        let (x, ax) = self.x.sample(now);
        let (w, aw) = self.w.sample(now);
        (Some((x, w)), ax || aw)
    }
}

pub type SegmentedLensPrep = (
    Rc<Cell<Option<Bounds<Pixels>>>>,
    Vec<Rc<Cell<Option<Bounds<Pixels>>>>>,
    Option<(f32, f32)>,
);

impl Drop for SettingsWindow {
    fn drop(&mut self) {
        let _ = self.actions.send(Action::CancelRestoreBackup);
    }
}

pub struct SettingsWindow {
    _keys: Subscription,
    _events: Task<()>,
    pub actions: Sender<Action>,
    pub settings: GpuiSettings,
    pub tab: SettingsTab,
    pub saving: bool,
    last_write: u64,
    pub feedback: Option<(bool, String)>,
    pub brand_icon: Arc<Image>,
    pub autostart: AutostartSnapshot,
    pub autostart_busy: bool,
    pub storage_stats: StorageStats,
    pub sync_status: SyncStatusSnapshot,
    pub mailbox_status: MailboxStatusSnapshot,
    pub update_state: UpdateCheckState,

    // Motion state（设置窗侧栏滑行胶囊、开关渐变滑动、分段单选胶囊，动画结束立即停帧）
    nav_lens_y: Tween,
    switch_tweens: HashMap<&'static str, Tween>,
    segmented_lenses: HashMap<&'static str, SegmentedLens>,
    any_frame_anim: bool,

    // General: 悬浮红松鼠尺寸滑块拖动
    pub slider_dragging: bool,
    pub dock_slider_bounds: Rc<Cell<Option<Bounds<Pixels>>>>,

    // Shortcuts: 组合键录制
    pub recording_target: Option<RecorderTarget>,
    pub panel_shortcut_draft: Option<String>,
    pub panel_shortcut_error: Option<String>,
    pub screenshot_shortcut_draft: Option<String>,
    pub screenshot_shortcut_error: Option<String>,
    pub color_picker_shortcut_draft: Option<String>,
    pub color_picker_shortcut_error: Option<String>,

    // Privacy: 文本输入框与确认/备份弹窗
    pub max_items_input: Entity<InputState>,
    pub max_age_input: Entity<InputState>,
    pub ignored_app_input: Entity<InputState>,
    pub clearing_history: bool,
    pub confirm_clear_modal: bool,
    pub backup_modal: Option<BackupModal>,
    pub backup_busy: bool,
    pub backup_modal_error: Option<String>,
    pub backup_notice: Option<String>,
    pub backup_notice_is_err: bool,
    pub backup_password_input: Entity<InputState>,
    pub backup_confirm_input: Entity<InputState>,

    // Sync: 配对与网络
    pub pair_panel_open: bool,
    pub pair_tab: PairTab,
    pub invite_token: Option<String>,
    pub pair_error: Option<String>,
    pub pairing_busy: bool,
    pub join_token_input: Entity<InputState>,
    pub custom_relay_input: Entity<InputState>,
    pub relay_test_msg: Option<(bool, String)>,
    pub sync_port_input: Entity<InputState>,

    // Mailbox: 表单状态与密码显隐
    pub mb_editor_open: bool,
    pub mb_clear_confirm: bool,
    pub mb_provider: MailboxProviderSetting,
    pub mb_retention_days: u16,
    pub mb_poll_secs: u32,
    pub mb_sync_config: bool,
    pub mb_show_ak: bool,
    pub mb_show_sk: bool,
    pub mb_busy: bool,
    pub mb_test_msg: Option<(bool, String)>,
    pub mb_account_id_input: Entity<InputState>,
    pub mb_endpoint_input: Entity<InputState>,
    pub mb_region_input: Entity<InputState>,
    pub mb_bucket_input: Entity<InputState>,
    pub mb_prefix_input: Entity<InputState>,
    pub mb_ak_input: Entity<InputState>,
    pub mb_sk_input: Entity<InputState>,

    scroll: ScrollHandle,
    focus: FocusHandle,
}

impl SettingsWindow {
    pub fn new(
        actions: Sender<Action>,
        bus: broadcast::Sender<Event>,
        settings: GpuiSettings,
        initial_tab: SettingsTab,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let dark = resolve_dark(settings.theme);
        sync_component_theme(dark, Some(window), cx);

        let autostart = AutostartSnapshot::default();
        cx.spawn_in(window, async move |weak, cx| {
            let status = cx
                .background_executor()
                .spawn(async { orava_platform::autostart::status() })
                .await;
            let _ = weak.update_in(cx, |this, _, cx| {
                this.autostart = match status {
                    Ok(st) => AutostartSnapshot {
                        supported: st.supported,
                        enabled: st.enabled,
                        blocked_by_system: st.blocked_by_system,
                        read_error: false,
                    },
                    Err(_) => AutostartSnapshot {
                        read_error: true,
                        ..Default::default()
                    },
                };
                cx.notify();
            });
        })
        .detach();

        let max_items_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("1000")
                .default_value(settings.max_items.to_string())
        });
        let max_age_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("30")
                .default_value(settings.max_age_days.to_string())
        });
        let ignored_app_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("例如 1Password、KeePassXC"));
        let backup_password_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("至少 12 个字符")
                .masked(true)
        });
        let backup_confirm_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("再次输入备份密码")
                .masked(true)
        });

        let join_token_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("粘贴 orava-pair:v1:… 邀请码"));
        let custom_relay_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("https://relay.example.com")
                .default_value(settings.custom_relay_url.clone().unwrap_or_default())
        });
        let sync_port_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(current_default_sync_port().to_string())
                .default_value(
                    settings
                        .sync_port
                        .map(|p| p.to_string())
                        .unwrap_or_default(),
                )
        });

        let mb_account_id_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("Cloudflare R2 Account ID")
                .default_value(settings.mailbox_account_id.clone().unwrap_or_default())
        });
        let mb_endpoint_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("https://s3.example.com")
                .default_value(settings.mailbox_endpoint.clone().unwrap_or_default())
        });
        let mb_region_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("auto 或 us-east-1")
                .default_value(settings.mailbox_region.clone())
        });
        let mb_bucket_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("例如 orava-mailbox")
                .default_value(settings.mailbox_bucket.clone().unwrap_or_default())
        });
        let mb_prefix_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("orava/")
                .default_value(settings.mailbox_prefix.clone())
        });
        let mb_ak_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("Access Key ID")
                .masked(true)
        });
        let mb_sk_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("Secret Access Key")
                .masked(true)
        });

        // 订阅后台运行时事件
        let mut rx = bus.subscribe();
        let events_task = cx.spawn_in(window, async move |weak, cx| {
            loop {
                match rx.recv().await {
                    Ok(ev) => {
                        if weak
                            .update_in(cx, |this, w, cx| this.on_runtime_event(ev, w, cx))
                            .is_err()
                        {
                            break;
                        }
                    }
                    Err(broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(broadcast::error::RecvError::Closed) => break,
                }
            }
        });

        // 捕获按键用于快捷键录入
        let weak = cx.weak_entity();
        let target_window_id = window.window_handle().window_id();
        let keys = cx.intercept_keystrokes(move |event, w, cx| {
            if w.window_handle().window_id() != target_window_id {
                return;
            }
            if let Some(win) = weak.upgrade() {
                win.update(cx, |this, cx| this.on_keystroke(event, cx));
            }
        });

        let _ = actions.send(Action::RefreshAutostart);
        let _ = actions.send(Action::RefreshUpdateState);
        let _ = actions.send(Action::RefreshStorageStats);
        let _ = actions.send(Action::RefreshSyncStatus);
        let _ = actions.send(Action::RefreshMailboxStatus);

        let mb_provider = settings.mailbox_provider;
        let mb_retention_days = settings.mailbox_retention_days;
        let mb_poll_secs = settings.mailbox_poll_interval_secs;
        let mb_sync_config = settings.mailbox_sync_config;

        Self {
            _keys: keys,
            _events: events_task,
            actions,
            settings,
            tab: initial_tab,
            saving: false,
            last_write: 0,
            feedback: None,
            brand_icon: cards::png(cards::ICON.to_vec()),
            autostart,
            autostart_busy: false,
            storage_stats: StorageStats::default(),
            sync_status: SyncStatusSnapshot::default(),
            mailbox_status: MailboxStatusSnapshot::default(),
            update_state: UpdateCheckState::Idle,
            nav_lens_y: Tween::settled(nav_item_top(initial_tab)),
            switch_tweens: HashMap::new(),
            segmented_lenses: HashMap::new(),
            any_frame_anim: false,
            slider_dragging: false,
            dock_slider_bounds: Rc::new(Cell::new(None)),
            recording_target: None,
            panel_shortcut_draft: None,
            panel_shortcut_error: None,
            screenshot_shortcut_draft: None,
            screenshot_shortcut_error: None,
            color_picker_shortcut_draft: None,
            color_picker_shortcut_error: None,
            max_items_input,
            max_age_input,
            ignored_app_input,
            clearing_history: false,
            confirm_clear_modal: false,
            backup_modal: None,
            backup_busy: false,
            backup_modal_error: None,
            backup_notice: None,
            backup_notice_is_err: false,
            backup_password_input,
            backup_confirm_input,
            pair_panel_open: false,
            pair_tab: PairTab::Join,
            invite_token: None,
            pair_error: None,
            pairing_busy: false,
            join_token_input,
            custom_relay_input,
            relay_test_msg: None,
            sync_port_input,
            mb_editor_open: false,
            mb_clear_confirm: false,
            mb_provider,
            mb_retention_days,
            mb_poll_secs,
            mb_sync_config,
            mb_show_ak: false,
            mb_show_sk: false,
            mb_busy: false,
            mb_test_msg: None,
            mb_account_id_input,
            mb_endpoint_input,
            mb_region_input,
            mb_bucket_input,
            mb_prefix_input,
            mb_ak_input,
            mb_sk_input,
            scroll: ScrollHandle::new(),
            focus: cx.focus_handle(),
        }
    }

    /// 公共设置开关渲染：180ms `ease_standard` 滑块滑动 + `lerp_rgba(p.track, p.brand, t)` 轨道渐变，完成即停帧。
    pub fn render_animated_switch(
        &mut self,
        id: &'static str,
        checked: bool,
        disabled: bool,
        p: Palette,
        cx: &App,
    ) -> Stateful<Div> {
        let target = if checked { 1.0 } else { 0.0 };
        let now = Instant::now();
        let reduce = motion::should_reduce_motion(cx);
        let dur = if reduce { 0.0 } else { DURATION_BASE_MS };
        let tw = self
            .switch_tweens
            .entry(id)
            .or_insert_with(|| Tween::settled(target));
        if (tw.target() - target).abs() > 1e-4 {
            tw.retarget(target, now, dur, Easing::Standard);
        }
        let (t, active) = tw.sample(now);
        if active {
            self.any_frame_anim = true;
        }
        glass_switch_animated(id, t, disabled, p)
    }

    /// 通用页分段单选滑行胶囊状态准备（180ms `ease_standard`）。
    pub fn prepare_segmented_lens(
        &mut self,
        group_id: &'static str,
        count: usize,
        active_idx: usize,
        cx: &App,
    ) -> SegmentedLensPrep {
        let now = Instant::now();
        let reduce = motion::should_reduce_motion(cx);
        let lens = self
            .segmented_lenses
            .entry(group_id)
            .or_insert_with(|| SegmentedLens::new(count));
        if lens.item_bounds.len() != count {
            *lens = SegmentedLens::new(count);
        }
        let (rect, active) = lens.sync_and_sample(active_idx, now, reduce);
        if active {
            self.any_frame_anim = true;
        }
        (lens.track_bounds.clone(), lens.item_bounds.clone(), rect)
    }

    pub fn update_settings(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        mutate: impl FnOnce(&mut GpuiSettings),
    ) {
        let mut next = self.settings.clone();
        mutate(&mut next);
        if next.is_english() != self.settings.is_english() {
            for lens in self.segmented_lenses.values_mut() {
                lens.reset();
            }
        }
        self.apply_live_ui_effects(&next, window, cx);
        let previous = std::mem::replace(&mut self.settings, next.clone());
        self.saving = true;
        self.feedback = None;
        static REQUEST: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        self.last_write = REQUEST.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let _ = self.actions.send(Action::SaveSettings(
            Box::new((previous, next)),
            self.last_write,
        ));
        cx.notify();
    }

    fn apply_live_ui_effects(
        &self,
        next: &GpuiSettings,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let dark = resolve_dark(next.theme);
        native::dark(dark);
        sync_component_theme(dark, Some(window), cx);
        if next.edge_dock_enabled != self.settings.edge_dock_enabled {
            native::set_dock_enabled(next.edge_dock_enabled);
        }
        if next.edge_dock_style != self.settings.edge_dock_style {
            native::set_dock_style(next.edge_dock_style);
        }
        if next.edge_dock_size != self.settings.edge_dock_size {
            native::set_dock_size(i32::from(next.edge_dock_size));
        }
        if next.edge_dock_edge != self.settings.edge_dock_edge {
            native::set_dock_edge(next.edge_dock_edge);
        }
        if next.edge_dock_hide_fullscreen != self.settings.edge_dock_hide_fullscreen {
            native::set_dock_hide_fullscreen(next.edge_dock_hide_fullscreen);
        }
    }

    pub fn set_feedback_ok(&mut self, msg: impl Into<String>, cx: &mut Context<Self>) {
        self.feedback = Some((false, msg.into()));
        cx.notify();
    }

    pub fn set_feedback_err(&mut self, msg: impl Into<String>, cx: &mut Context<Self>) {
        self.feedback = Some((true, msg.into()));
        cx.notify();
    }

    pub fn toggle_autostart(&mut self, cx: &mut Context<Self>) {
        if crate::is_dev_build()
            || !self.autostart.supported
            || self.autostart.read_error
            || self.autostart_busy
        {
            return;
        }
        let target = !(self.autostart.enabled && !self.autostart.blocked_by_system);
        self.autostart_busy = true;
        self.feedback = None;
        let _ = self.actions.send(Action::SetAutostart(target));
        cx.notify();
    }

    pub fn launch_screenshot(&mut self, cx: &mut Context<Self>) {
        let _ = self.actions.send(Action::StartScreenshot {
            trigger: CaptureTrigger::SettingsButton,
        });
        cx.notify();
    }

    pub fn launch_color_picker(&mut self, cx: &mut Context<Self>) {
        let _ = self.actions.send(Action::StartColorPicker {
            trigger: CaptureTrigger::SettingsButton,
        });
        cx.notify();
    }

    pub fn render_feedback(&self, p: Palette) -> Div {
        let en = self.settings.is_english();
        if self.saving {
            div()
                .px(px(10.))
                .py(px(3.))
                .rounded_full()
                .bg(p.paper)
                .border_1()
                .border_color(p.line)
                .text_size(px(12.))
                .font_weight(FontWeight::MEDIUM)
                .text_color(p.brand)
                .child(tr(en, "保存中…", "Saving…"))
        } else if let Some((is_err, text)) = &self.feedback {
            div()
                .px(px(10.))
                .py(px(3.))
                .rounded_full()
                .bg(p.paper)
                .border_1()
                .border_color(if *is_err { p.danger } else { p.line })
                .text_size(px(12.))
                .font_weight(FontWeight::MEDIUM)
                .text_color(if *is_err { p.danger } else { p.brand })
                .child(text.clone())
        } else {
            div()
        }
    }

    pub fn apply_dock_slider_x(&mut self, x: Pixels, window: &mut Window, cx: &mut Context<Self>) {
        let Some(bounds) = self.dock_slider_bounds.get() else {
            return;
        };
        let w = f32::from(bounds.size.width).max(1.0);
        let ratio = ((f32::from(x) - f32::from(bounds.origin.x)) / w).clamp(0.0, 1.0);
        let raw = f32::from(DOCK_SIZE_MIN) + ratio * f32::from(DOCK_SIZE_MAX - DOCK_SIZE_MIN);
        let snapped = (((raw - f32::from(DOCK_SIZE_MIN)) / f32::from(DOCK_SIZE_STEP)).round()
            as u16)
            * DOCK_SIZE_STEP
            + DOCK_SIZE_MIN;
        let clamped = snapped.clamp(DOCK_SIZE_MIN, DOCK_SIZE_MAX);
        if clamped != self.settings.edge_dock_size {
            self.update_settings(window, cx, |s| s.edge_dock_size = clamped);
        }
    }

    // ===== Shortcuts 录制与注册 =====
    pub fn toggle_recording(
        &mut self,
        target: RecorderTarget,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match target {
            RecorderTarget::Panel => self.panel_shortcut_draft = None,
            RecorderTarget::Screenshot => self.screenshot_shortcut_draft = None,
            RecorderTarget::ColorPicker => self.color_picker_shortcut_draft = None,
        }
        if self.recording_target == Some(target) {
            self.recording_target = None;
        } else {
            self.recording_target = Some(target);
            self.focus.focus(window, cx);
            match target {
                RecorderTarget::Panel => self.panel_shortcut_error = None,
                RecorderTarget::Screenshot => self.screenshot_shortcut_error = None,
                RecorderTarget::ColorPicker => self.color_picker_shortcut_error = None,
            }
        }
        cx.notify();
    }

    fn on_keystroke(&mut self, event: &KeystrokeEvent, cx: &mut Context<Self>) {
        let Some(target) = self.recording_target else {
            return;
        };
        if event.keystroke.key == "escape" {
            self.recording_target = None;
            cx.stop_propagation();
            cx.notify();
            return;
        }
        cx.stop_propagation();
        match format_gpui_keystroke(&event.keystroke) {
            Ok(chord) => {
                // 检查与其余两项功能是否冲突
                if self.has_shortcut_conflict(target, &chord) {
                    let msg = self.shortcut_conflict_msg();
                    match target {
                        RecorderTarget::Panel => self.panel_shortcut_error = Some(msg),
                        RecorderTarget::Screenshot => self.screenshot_shortcut_error = Some(msg),
                        RecorderTarget::ColorPicker => self.color_picker_shortcut_error = Some(msg),
                    }
                    cx.notify();
                    return;
                }
                match target {
                    RecorderTarget::Panel => {
                        self.panel_shortcut_draft = Some(chord);
                        self.panel_shortcut_error = None;
                    }
                    RecorderTarget::Screenshot => {
                        self.screenshot_shortcut_draft = Some(chord);
                        self.screenshot_shortcut_error = None;
                    }
                    RecorderTarget::ColorPicker => {
                        self.color_picker_shortcut_draft = Some(chord);
                        self.color_picker_shortcut_error = None;
                    }
                }
                self.recording_target = None;
                cx.notify();
            }
            Err("modifier_only") => {}
            Err("invalid") => {
                let msg = "请搭配 Ctrl 或 Alt，不能只按单键或仅用 Shift。".to_owned();
                match target {
                    RecorderTarget::Panel => self.panel_shortcut_error = Some(msg),
                    RecorderTarget::Screenshot => self.screenshot_shortcut_error = Some(msg),
                    RecorderTarget::ColorPicker => self.color_picker_shortcut_error = Some(msg),
                }
                cx.notify();
            }
            Err(_) => {
                let msg = "该组合键为系统或面板保留键，请更换其他组合。".to_owned();
                match target {
                    RecorderTarget::Panel => self.panel_shortcut_error = Some(msg),
                    RecorderTarget::Screenshot => self.screenshot_shortcut_error = Some(msg),
                    RecorderTarget::ColorPicker => self.color_picker_shortcut_error = Some(msg),
                }
                cx.notify();
            }
        }
    }

    fn has_shortcut_conflict(&self, target: RecorderTarget, chord: &str) -> bool {
        match target {
            RecorderTarget::Panel => {
                self.settings
                    .screenshot_shortcut
                    .as_deref()
                    .is_some_and(|other| shortcuts_conflict(chord, other))
                    || self
                        .settings
                        .color_picker_shortcut
                        .as_deref()
                        .is_some_and(|other| shortcuts_conflict(chord, other))
            }
            RecorderTarget::Screenshot => {
                shortcuts_conflict(chord, &self.settings.shortcut)
                    || self
                        .settings
                        .color_picker_shortcut
                        .as_deref()
                        .is_some_and(|other| shortcuts_conflict(chord, other))
            }
            RecorderTarget::ColorPicker => {
                shortcuts_conflict(chord, &self.settings.shortcut)
                    || self
                        .settings
                        .screenshot_shortcut
                        .as_deref()
                        .is_some_and(|other| shortcuts_conflict(chord, other))
            }
        }
    }

    fn shortcut_conflict_msg(&self) -> String {
        tr(
            self.settings.is_english(),
            "该快捷键与已绑定的快捷键冲突",
            "Conflicts with another shortcut",
        )
        .to_owned()
    }

    pub fn apply_panel_shortcut(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(draft) = self.panel_shortcut_draft.clone() else {
            return;
        };
        if self.has_shortcut_conflict(RecorderTarget::Panel, &draft) {
            let msg = self.shortcut_conflict_msg();
            self.panel_shortcut_error = Some(msg.clone());
            self.set_feedback_err(msg, cx);
            return;
        }
        if let Err(err) = native::update_panel_hotkey(&draft) {
            self.panel_shortcut_error = Some(err.clone());
            self.set_feedback_err(err, cx);
            return;
        }
        self.panel_shortcut_draft = None;
        self.panel_shortcut_error = None;
        self.update_settings(window, cx, |s| s.shortcut = draft);
    }

    pub fn reset_panel_shortcut(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let default_chord = current_default_shortcut();
        if self.has_shortcut_conflict(RecorderTarget::Panel, default_chord) {
            let msg = self.shortcut_conflict_msg();
            self.panel_shortcut_error = Some(msg.clone());
            self.set_feedback_err(msg, cx);
            return;
        }
        if let Err(err) = native::update_panel_hotkey(default_chord) {
            self.panel_shortcut_error = Some(err.clone());
            self.set_feedback_err(err, cx);
            return;
        }
        self.panel_shortcut_draft = None;
        self.panel_shortcut_error = None;
        self.update_settings(window, cx, |s| {
            s.shortcut = default_chord.to_owned();
        });
    }

    pub fn apply_screenshot_shortcut(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(draft) = self.screenshot_shortcut_draft.clone() else {
            return;
        };
        if self.has_shortcut_conflict(RecorderTarget::Screenshot, &draft) {
            let msg = self.shortcut_conflict_msg();
            self.screenshot_shortcut_error = Some(msg.clone());
            self.set_feedback_err(msg, cx);
            return;
        }
        if let Err(err) = native::update_screenshot_hotkey(Some(&draft)) {
            self.screenshot_shortcut_error = Some(err.clone());
            self.set_feedback_err(err, cx);
            return;
        }
        self.screenshot_shortcut_draft = None;
        self.screenshot_shortcut_error = None;
        self.update_settings(window, cx, |s| s.screenshot_shortcut = Some(draft));
    }

    pub fn remove_screenshot_shortcut(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Err(err) = native::update_screenshot_hotkey(None) {
            self.set_feedback_err(err, cx);
            return;
        }
        self.screenshot_shortcut_draft = None;
        self.screenshot_shortcut_error = None;
        self.update_settings(window, cx, |s| s.screenshot_shortcut = None);
    }

    pub fn apply_color_picker_shortcut(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(draft) = self.color_picker_shortcut_draft.clone() else {
            return;
        };
        if self.has_shortcut_conflict(RecorderTarget::ColorPicker, &draft) {
            let msg = self.shortcut_conflict_msg();
            self.color_picker_shortcut_error = Some(msg.clone());
            self.set_feedback_err(msg, cx);
            return;
        }
        if let Err(err) = native::update_color_picker_hotkey(Some(&draft)) {
            self.color_picker_shortcut_error = Some(err.clone());
            self.set_feedback_err(err, cx);
            return;
        }
        self.color_picker_shortcut_draft = None;
        self.color_picker_shortcut_error = None;
        self.update_settings(window, cx, |s| s.color_picker_shortcut = Some(draft));
    }

    pub fn remove_color_picker_shortcut(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Err(err) = native::update_color_picker_hotkey(None) {
            self.set_feedback_err(err, cx);
            return;
        }
        self.color_picker_shortcut_draft = None;
        self.color_picker_shortcut_error = None;
        self.update_settings(window, cx, |s| s.color_picker_shortcut = None);
    }

    // ===== Privacy: 保留上限、忽略应用、备份 =====
    pub fn add_ignored_app(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let raw = self.ignored_app_input.read(cx).value().trim().to_owned();
        if raw.is_empty() {
            return;
        }
        self.ignored_app_input
            .update(cx, |inp, cx| inp.set_value("", window, cx));
        if self
            .settings
            .ignored_apps
            .iter()
            .any(|a| a.eq_ignore_ascii_case(&raw))
        {
            return;
        }
        self.update_settings(window, cx, |s| s.ignored_apps.push(raw));
    }

    pub fn save_retention_limits(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let items_raw = self.max_items_input.read(cx).value().trim().to_owned();
        let age_raw = self.max_age_input.read(cx).value().trim().to_owned();
        let max_items = if items_raw.is_empty() {
            0
        } else {
            match items_raw.parse::<u32>() {
                Ok(n) if n <= 100_000 => n,
                _ => {
                    self.set_feedback_err("最大保留条数请输入 0–100000 之间的整数", cx);
                    return;
                }
            }
        };
        let max_age_days = if age_raw.is_empty() {
            0
        } else {
            match age_raw.parse::<u32>() {
                Ok(n) if n <= 3650 => n,
                _ => {
                    self.set_feedback_err("最大保留天数请输入 0–3650 之间的整数", cx);
                    return;
                }
            }
        };
        self.update_settings(window, cx, |s| {
            s.max_items = max_items;
            s.max_age_days = max_age_days;
        });
    }

    pub fn open_backup_export(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.backup_password_input
            .update(cx, |inp, cx| inp.set_value("", window, cx));
        self.backup_confirm_input
            .update(cx, |inp, cx| inp.set_value("", window, cx));
        self.backup_modal_error = None;
        self.backup_notice = None;
        self.backup_modal = Some(BackupModal::Export {
            scope: BackupScope::All,
        });
        cx.notify();
    }

    pub fn choose_recordings_dir(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let owner_hwnd = native::hwnd_of(window);
        let configured = self.settings.recordings_dir.clone();
        let en = self.settings.is_english();
        let title = if en {
            "Choose recordings folder"
        } else {
            "选择录屏保存目录"
        };
        cx.spawn_in(window, async move |weak, cx| {
            let picked = cx
                .background_executor()
                .spawn(async move {
                    let dir = crate::settings_model::resolve_recordings_dir(configured.as_deref());
                    native::pick_folder_dialog(owner_hwnd, Some(&dir), title)
                })
                .await;
            let _ = weak.update_in(cx, |this, w, cx| match picked {
                Ok(Some(path)) => this.update_settings(w, cx, |s| {
                    s.recordings_dir = path.to_str().map(str::to_owned)
                }),
                Ok(None) => {}
                Err(_) => crate::toast_window::show_global_toast(
                    if en {
                        "Choose an accessible local folder"
                    } else {
                        "请选择可访问的本地目录"
                    },
                    true,
                    resolve_dark(this.settings.theme),
                    cx,
                ),
            });
        })
        .detach();
    }

    pub fn open_recordings_dir(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let configured = self.settings.recordings_dir.clone();
        cx.spawn_in(window, async move |weak, cx| {
            let ok = cx
                .background_executor()
                .spawn(async move {
                    let dir = crate::settings_model::resolve_recordings_dir(configured.as_deref());
                    native::open_directory_in_explorer(&dir)
                })
                .await;
            if !ok {
                let _ = weak.update_in(cx, |this, _, cx| {
                    crate::toast_window::show_global_toast(
                        if this.settings.is_english() {
                            "Cannot open recordings folder"
                        } else {
                            "无法打开录屏目录"
                        },
                        true,
                        resolve_dark(this.settings.theme),
                        cx,
                    )
                });
            }
        })
        .detach();
    }

    pub fn reset_recordings_dir(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.settings.recordings_dir.is_none() {
            return;
        }
        self.update_settings(window, cx, |s| s.recordings_dir = None);
    }

    pub fn start_backup_restore_choose(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.backup_busy = true;
        self.backup_notice = None;
        self.backup_modal_error = None;
        let owner_hwnd = native::hwnd_of(window);
        let _ = self
            .actions
            .send(Action::ChooseRestoreBackup { owner_hwnd });
        cx.notify();
    }

    fn submit_backup_export(
        &mut self,
        scope: BackupScope,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let pw = self.backup_password_input.read(cx).value().to_string();
        let confirm = self.backup_confirm_input.read(cx).value().to_string();
        if let Err(err) = crate::backup::validate_export_password(&pw) {
            self.backup_modal_error = Some(err.to_owned());
            cx.notify();
            return;
        }
        if pw != confirm {
            self.backup_modal_error = Some("两次输入的备份密码不一致，请重新输入".to_owned());
            cx.notify();
            return;
        }
        self.backup_password_input
            .update(cx, |inp, cx| inp.set_value("", window, cx));
        self.backup_confirm_input
            .update(cx, |inp, cx| inp.set_value("", window, cx));
        self.backup_busy = true;
        self.backup_modal_error = None;
        let owner_hwnd = native::hwnd_of(window);
        let _ = self.actions.send(Action::ExportBackup {
            scope,
            password: pw,
            owner_hwnd,
        });
        cx.notify();
    }

    fn submit_backup_preview(
        &mut self,
        path: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let pw = self.backup_password_input.read(cx).value().to_string();
        if pw.is_empty() {
            self.backup_modal_error = Some("请输入备份密码".to_owned());
            cx.notify();
            return;
        }
        self.backup_password_input
            .update(cx, |inp, cx| inp.set_value("", window, cx));
        self.backup_busy = true;
        self.backup_modal_error = None;
        let _ = self
            .actions
            .send(Action::PreviewRestoreBackup { path, password: pw });
        cx.notify();
    }

    // ===== Sync & Mailbox 提交 =====
    pub fn submit_pair_token(&mut self, cx: &mut Context<Self>) {
        let token = self.join_token_input.read(cx).value().trim().to_owned();
        if token.is_empty() {
            return;
        }
        self.pair_error = None;
        self.pairing_busy = true;
        let _ = self.actions.send(Action::SyncPairWithToken(token));
        cx.notify();
    }

    pub fn save_sync_port(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let raw = self.sync_port_input.read(cx).value().trim().to_owned();
        let is_dev = crate::is_dev_build();
        let next_port = if raw.is_empty() {
            None
        } else {
            match raw.parse::<u16>() {
                Ok(p) if p >= 1024 && (!is_dev || p != 41842) => Some(p),
                _ => {
                    let msg = if is_dev {
                        tr(
                            self.settings.is_english(),
                            "端口范围 1024–65535，开发模式保留正式版 41842，留空随机分配",
                            "Use 1024–65535 except reserved port 41842 in dev mode, or leave blank.",
                        )
                    } else {
                        tr(
                            self.settings.is_english(),
                            "端口范围 1024–65535，留空由系统随机分配",
                            "Use a port in 1024–65535, or leave blank for automatic.",
                        )
                    };
                    self.set_feedback_err(msg, cx);
                    return;
                }
            }
        };
        self.update_settings(window, cx, |s| s.sync_port = next_port);
    }

    fn build_mailbox_submission(&self, cx: &App) -> MailboxFormSubmission {
        let clean = |s: SharedString| {
            let t = s.trim();
            (!t.is_empty()).then(|| t.to_owned())
        };
        MailboxFormSubmission {
            provider: self.mb_provider,
            account_id: clean(self.mb_account_id_input.read(cx).value())
                .filter(|_| self.mb_provider == MailboxProviderSetting::R2),
            endpoint: clean(self.mb_endpoint_input.read(cx).value())
                .filter(|_| self.mb_provider == MailboxProviderSetting::CustomS3),
            region: self.mb_region_input.read(cx).value().trim().to_owned(),
            bucket: self.mb_bucket_input.read(cx).value().trim().to_owned(),
            prefix: self.mb_prefix_input.read(cx).value().to_string(),
            path_style: self.mb_provider == MailboxProviderSetting::R2
                || self.settings.mailbox_path_style,
            retention_days: self.mb_retention_days,
            poll_interval_secs: self.mb_poll_secs,
            sync_config: self.mb_sync_config,
            access_key_id: clean(self.mb_ak_input.read(cx).value()),
            secret_access_key: clean(self.mb_sk_input.read(cx).value()),
        }
    }

    pub fn submit_mailbox_test(&mut self, cx: &mut Context<Self>) {
        let form = self.build_mailbox_submission(cx);
        self.mb_busy = true;
        self.mb_test_msg = None;
        let _ = self
            .actions
            .send(Action::MailboxTestConnection(Box::new(form)));
        cx.notify();
    }

    pub fn submit_mailbox_save(&mut self, cx: &mut Context<Self>) {
        let form = self.build_mailbox_submission(cx);
        self.mb_busy = true;
        self.mb_test_msg = None;
        let _ = self
            .actions
            .send(Action::MailboxSaveAndEnable(Box::new(form)));
        cx.notify();
    }

    pub fn reset_mailbox_editor_from_settings(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        self.mb_provider = self.settings.mailbox_provider;
        self.mb_retention_days = self.settings.mailbox_retention_days;
        self.mb_poll_secs = self.settings.mailbox_poll_interval_secs;
        self.mb_sync_config = self.settings.mailbox_sync_config;
        self.mb_show_ak = false;
        self.mb_show_sk = false;
        self.mb_test_msg = None;
        for (input, value) in [
            (
                &self.mb_bucket_input,
                self.settings.mailbox_bucket.as_deref().unwrap_or_default(),
            ),
            (
                &self.mb_account_id_input,
                self.settings
                    .mailbox_account_id
                    .as_deref()
                    .unwrap_or_default(),
            ),
            (
                &self.mb_endpoint_input,
                self.settings
                    .mailbox_endpoint
                    .as_deref()
                    .unwrap_or_default(),
            ),
            (&self.mb_region_input, self.settings.mailbox_region.as_str()),
            (&self.mb_prefix_input, self.settings.mailbox_prefix.as_str()),
        ] {
            input.update(cx, |inp, cx| inp.set_value(value.to_owned(), w, cx));
        }
        self.mb_ak_input
            .update(cx, |inp, cx| inp.set_masked(true, w, cx));
        self.mb_sk_input
            .update(cx, |inp, cx| inp.set_masked(true, w, cx));
        self.mb_ak_input
            .update(cx, |inp, cx| inp.set_value("", w, cx));
        self.mb_sk_input
            .update(cx, |inp, cx| inp.set_value("", w, cx));
        cx.notify();
    }

    // ===== 接收后台运行时事件 =====
    fn on_runtime_event(&mut self, ev: Event, window: &mut Window, cx: &mut Context<Self>) {
        let en = self.settings.is_english();
        // 远端配置与清除操作也要刷新表单，禁止旧端点和新凭据错配。
        if let Event::SettingsSaved(Ok(s)) = &ev
            && self.settings.mailbox_version != s.mailbox_version
        {
            self.mb_provider = s.mailbox_provider;
            self.mb_sync_config = s.mailbox_sync_config;
            self.mb_retention_days = s.mailbox_retention_days;
            self.mb_poll_secs = s.mailbox_poll_interval_secs;
            for (input, value) in [
                (
                    &self.mb_bucket_input,
                    s.mailbox_bucket.as_deref().unwrap_or_default(),
                ),
                (
                    &self.mb_account_id_input,
                    s.mailbox_account_id.as_deref().unwrap_or_default(),
                ),
                (
                    &self.mb_endpoint_input,
                    s.mailbox_endpoint.as_deref().unwrap_or_default(),
                ),
                (&self.mb_region_input, s.mailbox_region.as_str()),
                (&self.mb_prefix_input, s.mailbox_prefix.as_str()),
            ] {
                input.update(cx, |input, cx| {
                    input.set_value(value.to_owned(), window, cx)
                });
            }
        }
        match ev {
            Event::SettingsAck(seq, s) if seq == self.last_write => {
                self.saving = false;
                self.apply_live_ui_effects(&s, window, cx);
                self.settings = s;
                if self.feedback.is_none() {
                    self.feedback = Some((
                        false,
                        tr(self.settings.is_english(), "已保存", "Saved").into(),
                    ));
                }
            }
            Event::SettingsLoaded(_) | Event::SettingsSaved(Ok(_)) if self.saving => return,
            Event::SettingsLoaded(s) => {
                self.settings = s;
            }
            Event::SettingsSaved(Ok(s)) => {
                self.saving = false;
                self.settings = s;
                self.feedback = Some((
                    false,
                    tr(self.settings.is_english(), "已保存", "Saved").to_owned(),
                ));
            }
            Event::SettingsSaved(Err(err)) => {
                self.feedback = Some((true, err));
            }
            Event::SettingsTextCopied(ok) => {
                let en = self.settings.is_english();
                self.feedback = Some((
                    !ok,
                    if ok {
                        tr(en, "已复制", "Copied")
                    } else {
                        tr(en, "复制失败", "Copy failed")
                    }
                    .to_owned(),
                ));
            }
            Event::StorageStats(st) => {
                self.storage_stats = st;
            }
            Event::HistoryCleared(res) => {
                self.clearing_history = false;
                match res {
                    Ok(count) => {
                        self.feedback = Some((
                            false,
                            if en {
                                format!("Cleared {count} items")
                            } else {
                                format!("已清空 {count} 条历史记录")
                            },
                        ))
                    }
                    Err(err) => self.feedback = Some((true, err)),
                }
            }
            Event::Backup(fb) => {
                self.backup_busy = false;
                match fb {
                    BackupFeedback::Exported { count, excluded } => {
                        self.backup_modal = None;
                        self.backup_notice_is_err = false;
                        self.backup_notice = Some(if en {
                            format!("Saved {count} items. Excluded {excluded}.")
                        } else if excluded > 0 {
                            format!("备份已保存，包含 {count} 条记录（已排除 {excluded} 条）")
                        } else {
                            format!("备份已保存，包含 {count} 条记录")
                        });
                    }
                    BackupFeedback::Cancelled => {
                        if matches!(self.backup_modal, Some(BackupModal::Export { .. })) {
                            self.backup_modal = None;
                        }
                    }
                    BackupFeedback::RestoreFileSelected(path) => {
                        self.backup_password_input
                            .update(cx, |inp, cx| inp.set_value("", window, cx));
                        self.backup_modal_error = None;
                        self.backup_modal = Some(BackupModal::RestorePassword { path });
                    }
                    BackupFeedback::PreviewReady(info) => {
                        self.backup_modal_error = None;
                        self.backup_modal = Some(BackupModal::RestorePreview(info));
                    }
                    BackupFeedback::Restored {
                        imported,
                        duplicates,
                    } => {
                        self.backup_modal = None;
                        self.backup_notice_is_err = false;
                        self.backup_notice = Some(if en {
                            format!(
                                "Imported {imported} items and skipped {duplicates} duplicates."
                            )
                        } else {
                            format!("已追加导入 {imported} 条记录，跳过 {duplicates} 条重复记录")
                        });
                    }
                    BackupFeedback::Error(msg) => {
                        if self.backup_modal.is_some() {
                            self.backup_modal_error = Some(msg);
                        } else {
                            self.backup_notice_is_err = true;
                            self.backup_notice = Some(msg);
                        }
                    }
                }
            }
            Event::SyncStatus(st) => {
                self.sync_status = st;
            }
            Event::SyncInvite(res) => match res {
                Ok(token) => {
                    self.invite_token = Some(token);
                    self.pair_error = None;
                }
                Err(err) => self.pair_error = Some(err),
            },
            Event::SyncPaired(res) => {
                self.pairing_busy = false;
                match res {
                    Ok(name) => {
                        self.join_token_input
                            .update(cx, |inp, cx| inp.set_value("", window, cx));
                        self.pair_error = None;
                        self.feedback = Some((
                            false,
                            if en {
                                format!("Paired with {name}")
                            } else {
                                format!("已成功配对 {name}")
                            },
                        ));
                    }
                    Err(err) => self.pair_error = Some(err),
                }
            }
            Event::SyncManualResult(res) => match res {
                Ok((attempted, exchanged)) => {
                    self.feedback = Some((
                        false,
                        if en {
                            format!("Sync complete. {exchanged}/{attempted} devices confirmed.")
                        } else {
                            format!("手动同步完成：已收到 {exchanged}/{attempted} 台设备确认")
                        },
                    ));
                }
                Err(err) => self.feedback = Some((true, err)),
            },
            Event::SyncRelayTest(res) => match res {
                Ok(rtt) => {
                    self.relay_test_msg = Some((
                        false,
                        if en {
                            format!("Relay reachable · {rtt} ms")
                        } else {
                            format!("中继可达 · {rtt} ms")
                        },
                    ))
                }
                Err(err) => self.relay_test_msg = Some((true, err)),
            },
            Event::SyncError(err) => {
                self.feedback = Some((true, err));
            }
            Event::MailboxStatus(st) => {
                if !self.settings.sync_enabled {
                    self.mb_busy = false;
                }
                self.mailbox_status = st;
            }
            Event::MailboxTest(res) => {
                self.mb_busy = false;
                match res {
                    Ok(ms) => {
                        self.mb_test_msg = Some((
                            false,
                            if en {
                                format!("Read/write test passed ({ms} ms).")
                            } else {
                                format!("连接测试通过（{ms} ms），读写校验正常。")
                            },
                        ));
                    }
                    Err(code) => {
                        self.mb_test_msg = Some((
                            true,
                            if en {
                                format!("Connection test failed ({code})")
                            } else {
                                format!("连接测试失败：{code}")
                            },
                        ));
                    }
                }
            }
            Event::MailboxAction(res) => {
                self.mb_busy = false;
                match res {
                    Ok(msg) => {
                        self.mb_editor_open = false;
                        self.mb_clear_confirm = false;
                        self.mb_show_ak = false;
                        self.mb_show_sk = false;
                        self.mb_ak_input
                            .update(cx, |inp, cx| inp.set_masked(true, window, cx));
                        self.mb_sk_input
                            .update(cx, |inp, cx| inp.set_masked(true, window, cx));
                        self.mb_ak_input
                            .update(cx, |inp, cx| inp.set_value("", window, cx));
                        self.mb_sk_input
                            .update(cx, |inp, cx| inp.set_value("", window, cx));
                        self.mb_test_msg = Some((false, msg.clone()));
                        self.feedback = Some((false, msg));
                    }
                    Err(code) => {
                        if matches!(
                            code.as_str(),
                            "mailbox_invalid_config"
                                | "mailbox_auth_failed"
                                | "mailbox_bucket_not_found"
                        ) {
                            self.mb_editor_open = true;
                        }
                        self.mb_test_msg = Some((
                            true,
                            if en {
                                format!("Operation failed ({code})")
                            } else {
                                format!("操作失败：{code}")
                            },
                        ));
                        self.feedback = Some((
                            true,
                            if en {
                                format!("Mailbox operation failed ({code})")
                            } else {
                                format!("信箱操作失败：{code}")
                            },
                        ));
                    }
                }
            }
            Event::Autostart(st, err) => {
                self.autostart = st;
                self.autostart_busy = false;
                if let Some(msg) = err {
                    self.feedback = Some((true, msg));
                }
            }
            Event::UpdateState(st) => {
                self.update_state = st;
            }
            _ => return,
        }
        cx.notify();
    }

    // ===== 标题栏、侧边栏与弹窗渲染 =====
    fn render_titlebar(&self, p: Palette, window: &Window, cx: &mut Context<Self>) -> Div {
        let en = self.settings.is_english();
        let maximized = window.is_maximized();
        // §5.2.1：非最大化态关闭按钮右上角紧贴外壳 1px 描边内侧（R=20, B=0, d=1 => 同心弧 19px），最大化态直角
        let close_tr = if maximized {
            0.0
        } else {
            nested_corner_radius(
                SETTINGS_RADIUS,
                0.0,
                1.0,
                SETTINGS_CAPTION_W.min(SETTINGS_TITLE_H),
            )
        };
        let close_hover_fg = if p.dark { p.switch_fg } else { rgb(0xffffff) };
        let cap_btn = |id: &'static str, glyph: &'static [u8], is_close: bool| {
            row()
                .id(id)
                .when(is_close, |v| v.group("win-close"))
                .w(px(SETTINGS_CAPTION_W))
                .h_full()
                .justify_center()
                .cursor_pointer()
                .text_color(p.ink)
                .when(is_close && close_tr > 0.0, |v| v.rounded_tr(px(close_tr)))
                .hover(move |s| {
                    if is_close {
                        s.bg(p.danger).text_color(close_hover_fg)
                    } else {
                        s.bg(p.caption_hover)
                    }
                })
                .active(move |s| {
                    if is_close {
                        s.bg(p.danger).opacity(0.84)
                    } else {
                        s.bg(p.pressed)
                    }
                })
                .child(svg_icon(glyph, 14.).text_color(p.ink).when(is_close, |v| {
                    v.group_hover("win-close", move |s| s.text_color(close_hover_fg))
                }))
        };

        row()
            .w_full()
            .h(px(SETTINGS_TITLE_H))
            .flex_none()
            .pl(px(16.))
            .justify_between()
            .child(
                row()
                    .id("settings-drag-region")
                    .flex_1()
                    .h_full()
                    .gap(px(8.))
                    .window_control_area(WindowControlArea::Drag)
                    .child(img(self.brand_icon.clone()).size(px(20.)).rounded(px(4.)))
                    .child(
                        div()
                            .text_size(px(BASE))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(p.ink)
                            .child(tr(en, "Orava 设置", "Orava Settings")),
                    ),
            )
            .child(
                row()
                    .h_full()
                    .flex_none()
                    .child(
                        cap_btn("win-min", MINUSSIGN, false).on_click(|_, window, _| {
                            window.minimize_window();
                        }),
                    )
                    .child(
                        cap_btn("win-max", if maximized { COPY01 } else { SQUARE }, false)
                            .on_click(|_, window, _| {
                                native::toggle_maximize(window);
                            }),
                    )
                    .child(cap_btn("win-close", CANCEL01, true).on_click(cx.listener(
                        |_, _, window, _| {
                            window.remove_window();
                        },
                    ))),
            )
    }

    fn render_sidebar(&self, nav_y: f32, p: Palette, cx: &mut Context<Self>) -> Div {
        let en = self.settings.is_english();
        col()
            .flex_none()
            .w(px(SETTINGS_SIDEBAR_W))
            .h_full()
            .rounded(px(CARD_RADIUS))
            .bg(p.sidebar_bg)
            .border_1()
            .border_color(p.divider)
            .shadow(vec![p.settings_shadow()])
            .px(px(8.))
            .py(px(10.))
            .justify_between()
            .child(
                col()
                    .relative()
                    .w_full()
                    .p(px(4.))
                    .gap(px(2.))
                    .rounded(px(SETTINGS_NAV_H / 2. + 4.))
                    .bg(p.nav_track)
                    .child(
                        div()
                            .absolute()
                            .left(px(4.))
                            .right(px(4.))
                            .top(px(nav_y))
                            .h(px(SETTINGS_NAV_H))
                            .rounded_full()
                            .bg(p.nav_active)
                            .shadow(vec![p.shadow()]),
                    )
                    .children(SettingsTab::ALL.into_iter().map(|tab| {
                        let active = self.tab == tab;
                        row()
                            .id(("nav-tab", tab as usize))
                            .relative()
                            .w_full()
                            .h(px(SETTINGS_NAV_H))
                            .px(px(10.))
                            .gap(px(8.))
                            .rounded_full()
                            .cursor_pointer()
                            .text_size(px(BASE))
                            .font_weight(if active {
                                FontWeight::SEMIBOLD
                            } else {
                                FontWeight::NORMAL
                            })
                            .text_color(if active { p.brand } else { p.ink })
                            .hover(move |s| s.text_color(p.brand))
                            .active(move |s| s.opacity(0.86))
                            .child(svg_icon(tab.icon(), 16.).text_color(if active {
                                p.brand
                            } else {
                                p.muted
                            }))
                            .child(tab.label(en))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.tab = tab;
                                let target_y = nav_item_top(tab);
                                let dur = if motion::should_reduce_motion(cx) {
                                    0.0
                                } else {
                                    DURATION_BASE_MS
                                };
                                this.nav_lens_y.retarget(
                                    target_y,
                                    Instant::now(),
                                    dur,
                                    Easing::Standard,
                                );
                                this.feedback = None;
                                this.recording_target = None;
                                this.scroll.set_offset(Point::default());
                                if tab == SettingsTab::Privacy {
                                    let _ = this.actions.send(Action::RefreshStorageStats);
                                } else if tab == SettingsTab::Sync {
                                    let _ = this.actions.send(Action::RefreshSyncStatus);
                                    let _ = this.actions.send(Action::RefreshMailboxStatus);
                                }
                                cx.notify();
                            }))
                    })),
            )
            .child(
                div()
                    .px(px(12.))
                    .pb(px(4.))
                    .text_size(px(SMALL))
                    .text_color(p.muted)
                    .child(format!("{} v{APP_VERSION}", tr(en, "版本", "Version"))),
            )
    }

    fn render_clear_modal(
        &self,
        maximized: bool,
        p: Palette,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let en = self.settings.is_english();
        // §5.2.1：非最大化态弹窗遮罩贴合外壳 1px 描边内侧（R=20, B=0, d=1 => 19px）
        let scrim_r = if maximized {
            0.0
        } else {
            nested_corner_radius(SETTINGS_RADIUS, 0.0, 1.0, SETTINGS_MIN_H)
        };
        row()
            .id("clear-modal-scrim")
            .absolute()
            .inset_0()
            .when(scrim_r > 0.0, |v| v.rounded(px(scrim_r)))
            .justify_center()
            .bg(rgba(0x00000073))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    this.confirm_clear_modal = false;
                    cx.notify();
                }),
            )
            .child(
                col()
                    .id("clear-modal-card")
                    .w(px(380.))
                    .p(px(20.))
                    .gap(px(12.))
                    .rounded(px(CARD_RADIUS))
                    .bg(p.card)
                    .border_1()
                    .border_color(p.line)
                    .shadow(vec![p.popover_shadow()])
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(
                        div()
                            .text_size(px(16.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(p.ink)
                            .child(tr(en, "确认清空全部历史？", "Clear all clipboard history?")),
                    )
                    .child(
                        div()
                            .text_size(px(12.))
                            .line_height(px(18.))
                            .text_color(p.muted)
                            .child(tr(
                                en,
                                "此操作将彻底清空本地全部剪贴记录（含置顶项）并立即同步刷新主面板与抽屉，不可撤销。",
                                "This permanently deletes all clips (including pinned) in local storage.",
                            )),
                    )
                    .child(
                        row()
                            .w_full()
                            .justify_end()
                            .gap(px(8.))
                            .pt(px(4.))
                            .child(
                                glass_button(
                                    "modal-clear-cancel",
                                    tr(en, "取消", "Cancel"),
                                    ButtonVariant::Secondary,
                                    false,
                                    p,
                                )
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.confirm_clear_modal = false;
                                    cx.notify();
                                })),
                            )
                            .child(
                                glass_button(
                                    "modal-clear-confirm",
                                    tr(en, "确认清空全部", "Clear all"),
                                    ButtonVariant::Destructive,
                                    self.clearing_history,
                                    p,
                                )
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.confirm_clear_modal = false;
                                    this.clearing_history = true;
                                    let _ = this.actions.send(Action::ClearAllHistory);
                                    cx.notify();
                                })),
                            ),
                    ),
            )
    }

    fn render_backup_modal(
        &self,
        modal: &BackupModal,
        maximized: bool,
        p: Palette,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let en = self.settings.is_english();
        let title = match modal {
            BackupModal::Export { .. } => tr(en, "导出加密备份", "Export encrypted backup"),
            BackupModal::RestorePassword { .. } => tr(en, "输入备份密码", "Unlock backup"),
            BackupModal::RestorePreview(_) => tr(en, "恢复预览", "Restore preview"),
        };

        let body = match modal {
            BackupModal::Export { scope } => {
                let current_scope = *scope;
                col()
                    .w_full()
                    .gap(px(10.))
                    .child(
                        div()
                            .text_size(px(12.))
                            .text_color(p.muted)
                            .child(tr(
                                en,
                                "备份使用 PBKDF2-HMAC-SHA256 + AES-256-GCM 加密。请选择范围并设置至少 12 位密码。",
                                "Encrypted with PBKDF2 + AES-256-GCM. Password must be at least 12 characters.",
                            )),
                    )
                    .child(
                        row()
                            .justify_between()
                            .child(
                                div()
                                    .text_size(px(12.))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(p.ink)
                                    .child(tr(en, "备份范围", "Scope")),
                            )
                            .child(
                                segmented_rail(p)
                                    .child(
                                        segmented_item(
                                            "bk-scope-all",
                                            tr(en, "全部记录", "All items"),
                                            current_scope == BackupScope::All,
                                            self.backup_busy,
                                            p,
                                        )
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.backup_modal = Some(BackupModal::Export {
                                                scope: BackupScope::All,
                                            });
                                            cx.notify();
                                        })),
                                    )
                                    .child(
                                        segmented_item(
                                            "bk-scope-pinned",
                                            tr(en, "仅置顶", "Pinned only"),
                                            current_scope == BackupScope::Pinned,
                                            self.backup_busy,
                                            p,
                                        )
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.backup_modal = Some(BackupModal::Export {
                                                scope: BackupScope::Pinned,
                                            });
                                            cx.notify();
                                        })),
                                    ),
                            ),
                    )
                    .child(
                        field_box(p).w_full().child(
                            div().flex_1().min_w_0().child(
                                Input::new(&self.backup_password_input)
                                    .appearance(false)
                                    .bordered(false)
                                    .text_size(px(12.)),
                            ),
                        ),
                    )
                    .child(
                        field_box(p).w_full().child(
                            div().flex_1().min_w_0().child(
                                Input::new(&self.backup_confirm_input)
                                    .appearance(false)
                                    .bordered(false)
                                    .text_size(px(12.)),
                            ),
                        ),
                    )
                    .child(
                        row()
                            .w_full()
                            .justify_end()
                            .gap(px(8.))
                            .pt(px(4.))
                            .child(
                                glass_button(
                                    "bk-exp-cancel",
                                    tr(en, "取消", "Cancel"),
                                    ButtonVariant::Secondary,
                                    self.backup_busy,
                                    p,
                                )
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.backup_modal = None;
                                    cx.notify();
                                })),
                            )
                            .child(
                                glass_button(
                                    "bk-exp-go",
                                    if self.backup_busy {
                                        tr(en, "正在导出…", "Exporting…")
                                    } else {
                                        tr(en, "选择位置并导出", "Choose location & export")
                                    },
                                    ButtonVariant::Primary,
                                    self.backup_busy,
                                    p,
                                )
                                .on_click(cx.listener(move |this, _, w, cx| {
                                    this.submit_backup_export(current_scope, w, cx);
                                })),
                            ),
                    )
            }
            BackupModal::RestorePassword { path } => {
                let p_clone = path.clone();
                let name = path
                    .file_name()
                    .map(|n| n.to_string_lossy().to_string())
                    .unwrap_or_else(|| path.display().to_string());
                col()
                    .w_full()
                    .gap(px(10.))
                    .child(
                        div()
                            .text_size(px(12.))
                            .text_color(p.muted)
                            .child(format!("已选择：{name}。输入密码以验证并预览恢复内容。")),
                    )
                    .child(
                        field_box(p).w_full().child(
                            div().flex_1().min_w_0().child(
                                Input::new(&self.backup_password_input)
                                    .appearance(false)
                                    .bordered(false)
                                    .text_size(px(12.)),
                            ),
                        ),
                    )
                    .child(
                        row()
                            .w_full()
                            .justify_end()
                            .gap(px(8.))
                            .pt(px(4.))
                            .child(
                                glass_button(
                                    "bk-pw-cancel",
                                    tr(en, "取消", "Cancel"),
                                    ButtonVariant::Secondary,
                                    self.backup_busy,
                                    p,
                                )
                                .on_click(cx.listener(
                                    |this, _, _, cx| {
                                        this.backup_modal = None;
                                        let _ = this.actions.send(Action::CancelRestoreBackup);
                                        cx.notify();
                                    },
                                )),
                            )
                            .child(
                                glass_button(
                                    "bk-pw-unlock",
                                    if self.backup_busy {
                                        tr(en, "验证中…", "Unlocking…")
                                    } else {
                                        tr(en, "验证并预览", "Unlock & preview")
                                    },
                                    ButtonVariant::Primary,
                                    self.backup_busy,
                                    p,
                                )
                                .on_click(cx.listener(
                                    move |this, _, w, cx| {
                                        this.submit_backup_preview(p_clone.clone(), w, cx);
                                    },
                                )),
                            ),
                    )
            }
            BackupModal::RestorePreview(info) => col()
                .w_full()
                .gap(px(8.))
                .child(div().text_size(px(12.)).text_color(p.muted).child(tr(
                    en,
                    "只追加新记录，自动跳过重复项，不会覆盖当前历史。",
                    "Only adds new items and skips duplicates.",
                )))
                .child(settings::detail_row(
                    tr(en, "备份范围", "Scope"),
                    if info.scope == BackupScope::Pinned {
                        tr(en, "仅置顶记录", "Pinned only")
                    } else {
                        tr(en, "全部可备份记录", "All items")
                    },
                    p,
                ))
                .child(settings::detail_row(
                    tr(en, "备份记录数", "Backup items"),
                    info.item_count.to_string(),
                    p,
                ))
                .child(settings::detail_row(
                    tr(en, "置顶记录", "Pinned items"),
                    info.pinned_count.to_string(),
                    p,
                ))
                .child(settings::detail_row(
                    tr(en, "预计重复跳过", "Duplicates skipped"),
                    info.duplicate_count.to_string(),
                    p,
                ))
                .child(settings::detail_row(
                    tr(en, "预计新增导入", "New items to add"),
                    info.would_import_count.to_string(),
                    p,
                ))
                .child(
                    row()
                        .w_full()
                        .justify_end()
                        .gap(px(8.))
                        .pt(px(6.))
                        .child(
                            glass_button(
                                "bk-prev-cancel",
                                tr(en, "取消", "Cancel"),
                                ButtonVariant::Secondary,
                                self.backup_busy,
                                p,
                            )
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.backup_modal = None;
                                let _ = this.actions.send(Action::CancelRestoreBackup);
                                cx.notify();
                            })),
                        )
                        .child(
                            glass_button(
                                "bk-prev-import",
                                tr(en, "追加导入", "Import"),
                                ButtonVariant::Primary,
                                self.backup_busy || info.would_import_count == 0,
                                p,
                            )
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.backup_busy = true;
                                let _ = this.actions.send(Action::CommitRestoreBackup);
                                cx.notify();
                            })),
                        ),
                ),
        };

        let scrim_r = if maximized {
            0.0
        } else {
            nested_corner_radius(SETTINGS_RADIUS, 0.0, 1.0, SETTINGS_MIN_H)
        };
        row()
            .id("backup-modal-scrim")
            .absolute()
            .inset_0()
            .when(scrim_r > 0.0, |v| v.rounded(px(scrim_r)))
            .justify_center()
            .bg(rgba(0x00000073))
            .child(
                col()
                    .id("backup-modal-card")
                    .w(px(420.))
                    .p(px(20.))
                    .gap(px(12.))
                    .rounded(px(CARD_RADIUS))
                    .bg(p.card)
                    .border_1()
                    .border_color(p.line)
                    .shadow(vec![p.popover_shadow()])
                    .child(
                        div()
                            .text_size(px(16.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(p.ink)
                            .child(title),
                    )
                    .child(body)
                    .when_some(self.backup_modal_error.clone(), |v, err| {
                        v.child(div().text_size(px(12.)).text_color(p.danger).child(err))
                    }),
            )
    }
}

pub fn resolve_dark(mode: ThemeMode) -> bool {
    match mode {
        ThemeMode::Light => false,
        ThemeMode::Dark => true,
        ThemeMode::System => native::system_prefers_dark(),
    }
}

impl Render for SettingsWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        native::set_settings_modal_open(self.confirm_clear_modal || self.backup_modal.is_some());
        let now = Instant::now();
        self.any_frame_anim = false;
        let (nav_y, nav_active) = self.nav_lens_y.sample(now);
        if nav_active {
            self.any_frame_anim = true;
        }
        let dark = resolve_dark(self.settings.theme);
        let p = Palette::new(dark);
        let en = self.settings.is_english();

        let tab_body = match self.tab {
            SettingsTab::General => settings::general::render(self, p, cx),
            SettingsTab::Shortcuts => settings::shortcuts::render(self, p, cx),
            SettingsTab::Privacy => settings::privacy::render(self, p, cx),
            SettingsTab::Sync => settings::sync::render(self, p, cx),
            SettingsTab::About => settings::about::render(self, p, cx),
        };

        if self.any_frame_anim {
            window.request_animation_frame();
        }

        let content = col()
            .w_full()
            .max_w(px(SETTINGS_MAX_W))
            .mx_auto()
            .gap(px(12.))
            .when(self.tab != SettingsTab::Sync, |v| {
                v.child(
                    row()
                        .w_full()
                        .justify_between()
                        .gap(px(8.))
                        .child(
                            div()
                                .text_size(px(20.))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(p.ink)
                                .child(self.tab.label(en)),
                        )
                        .child(self.render_feedback(p)),
                )
            })
            .child(tab_body);

        let main_scroll = div()
            .id("settings-main-scroll")
            .flex_1()
            .min_w_0()
            .min_h_0()
            .h_full()
            .overflow_y_scroll()
            .track_scroll(&self.scroll)
            .pl(px(20.))
            .pr(px(16.))
            .pt(px(14.))
            .pb(px(24.))
            .child(content);

        let maximized = window.is_maximized();
        let shell = col()
            .relative()
            .size_full()
            .overflow_hidden()
            .when(!maximized, |v| {
                v.rounded(px(SETTINGS_RADIUS))
                    .border_1()
                    .border_color(p.shell_border())
                    .shadow(p.shell_shadows())
            })
            .bg(p.frost)
            .font(ui_font())
            .text_size(px(BASE))
            .text_color(p.ink)
            .track_focus(&self.focus)
            .on_mouse_move(cx.listener(|this, e: &MouseMoveEvent, w, cx| {
                if !this.slider_dragging {
                    return;
                }
                if e.pressed_button != Some(MouseButton::Left) {
                    this.slider_dragging = false;
                    return;
                }
                this.apply_dock_slider_x(e.position.x, w, cx);
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _, _, _| {
                    this.slider_dragging = false;
                }),
            )
            .child(self.render_titlebar(p, window, cx))
            .child(
                row()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .px(px(12.))
                    .pb(px(12.))
                    .items_stretch()
                    .child(self.render_sidebar(nav_y, p, cx))
                    .child(main_scroll),
            )
            .when(self.confirm_clear_modal, |v| {
                v.child(self.render_clear_modal(maximized, p, cx))
            })
            .when_some(self.backup_modal.clone(), |v, modal| {
                v.child(self.render_backup_modal(&modal, maximized, p, cx))
            });

        div()
            .size_full()
            .when(!maximized, |v| v.p(px(SETTINGS_SHADOW_INSET)))
            .child(shell)
    }
}

#[cfg(test)]
mod tests {
    use super::SegmentedLens;
    use gpui::{Bounds, point, px, size};
    use std::time::{Duration, Instant};

    #[test]
    fn segmented_lens_animates_on_first_click_after_initial_render_and_stops() {
        let t0 = Instant::now();
        let mut lens = SegmentedLens::new(3);

        // 首帧 render 尚未完成 canvas paint 测量，记录当前选中索引 0
        let (r0, a0) = lens.sync_and_sample(0, t0, false);
        assert!(r0.is_none());
        assert!(!a0);

        // 首帧 paint 写入边界
        lens.track_bounds.set(Some(Bounds::new(
            point(px(20.0), px(0.0)),
            size(px(210.0), px(32.0)),
        )));
        lens.item_bounds[0].set(Some(Bounds::new(
            point(px(23.0), px(0.0)),
            size(px(64.0), px(26.0)),
        )));
        lens.item_bounds[2].set(Some(Bounds::new(
            point(px(155.0), px(0.0)),
            size(px(72.0), px(26.0)),
        )));

        // 用户首次点击第 3 项（index=2），应从 index=0 滑向 index=2 而非瞬移
        let (r1, a1) = lens.sync_and_sample(2, t0, false);
        assert!(a1);
        let (x1, w1) = r1.expect("first click must glide from previous slot");
        assert!((x1 - 3.0).abs() < 0.1);
        assert!((w1 - 64.0).abs() < 0.1);

        // 180ms 后精准停帧
        let t_done = t0 + Duration::from_millis(200);
        let (r_done, a_done) = lens.sync_and_sample(2, t_done, false);
        assert!(!a_done);
        let (xd, wd) = r_done.expect("settled segmented lens");
        assert!((xd - 135.0).abs() < 0.1);
        assert!((wd - 72.0).abs() < 0.1);

        // reset 后重新初始化不跨布局乱飞
        lens.reset();
        let (r_reset, a_reset) = lens.sync_and_sample(2, t_done, false);
        assert!(r_reset.is_none());
        assert!(!a_reset);
    }
}
