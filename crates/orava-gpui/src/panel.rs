use crate::{
    cards::{self, Action, CaptureTrigger, Card, Event, Events, View, tab_labels},
    icons::*,
    native::{self, Anchor},
    settings::{SettingsTab, tr},
    settings_model::{GpuiSettings, PanelLayout},
    settings_window,
    theme::*,
    timeline::{self, SNAP_RADIUS, Tier, TimelineModel},
};
use chrono::{Datelike, Local, TimeZone, Timelike};
use gpui::{prelude::*, *};
use gpui_component::{
    input::{Input, InputEvent, InputState},
    tooltip::Tooltip,
};
use orava_core::{Kind, Paster};
use std::{
    cell::Cell,
    rc::Rc,
    sync::{Arc, mpsc::Sender},
    time::Instant,
};
use tokio::sync::{broadcast, mpsc::UnboundedReceiver};

pub(crate) const DEACTIVATE_GRACE_MS: u64 = 180;
const KIND_POPOVER_W: f32 = 138.;

/// 纯函数：判定窗口失焦或窗外点击时是否应自动关闭悬浮面板/抽屉（保护刚呼出瞬间、IME 组合态、窗口拖动中、截图流程中与固定抽屉绝不误关）。
pub(crate) fn should_dismiss_on_deactivate(
    elapsed_since_open_ms: Option<u64>,
    is_composing: bool,
    dragging_window: bool,
    screenshot_busy: bool,
    drawer_pinned: bool,
) -> bool {
    if is_composing || dragging_window || screenshot_busy || drawer_pinned {
        return false;
    }
    if elapsed_since_open_ms.is_some_and(|ms| ms < DEACTIVATE_GRACE_MS) {
        return false;
    }
    true
}

/// 纯函数：判定透明留白 backdrop 点击是否应关闭当前悬浮窗（固定态抽屉忽略误点）。
pub(crate) const fn should_dismiss_on_backdrop_click(view: View, drawer_pinned: bool) -> bool {
    !(matches!(view, View::Drawer) && drawer_pinned)
}

/// 纯函数：判定粘贴后是否应自动收起悬浮窗（固定态抽屉保持打开，便于连续粘贴）。
pub(crate) const fn should_dismiss_after_copy(view: View, drawer_pinned: bool) -> bool {
    !(matches!(view, View::Drawer) && drawer_pinned)
}

/// 纯函数：从任何悬浮视图打开设置窗口前，必须隐藏当前置顶悬浮窗口，防止遮盖设置窗。
pub(crate) const fn should_hide_floating_on_open_settings(_view: View) -> bool {
    true
}

/// 纯函数：首次就绪时决定是否自动弹出主面板。
/// 携带 `--autostart` 登录静默启动或 `--open-settings` 时不弹出主面板。
pub(crate) const fn should_show_panel_on_startup(is_autostart: bool, open_settings: bool) -> bool {
    !is_autostart && !open_settings
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct BottomToolbarGeometry {
    pub search_w: f32,
    pub tab_px: f32,
    pub tab_gap: f32,
    pub collapsed: bool,
    pub btn_size: f32,
}

/// 纯函数：底部卡片模式三栏居中工具栏在不同壳宽下的自适应尺寸（保证 3 卡窄宽与满屏宽均不重叠、不裁切）。
pub(crate) fn bottom_toolbar_geometry(
    shell_w: f32,
    compact: bool,
    en: bool,
) -> BottomToolbarGeometry {
    let inner_w = (shell_w - 2. * (PAD + 1.)).max(320.);
    let collapsed = compact || shell_w <= 924.;
    let tight = compact || shell_w <= 700.;
    let search_w = if tight {
        let min_w = if shell_w <= 580. { 104. } else { 116. };
        (inner_w * 0.22 - SEARCH * 0.5).clamp(min_w, 140.)
    } else {
        (inner_w * 0.24 - SEARCH).clamp(128., 160.)
    };
    let tab_px = if tight {
        if en { 4. } else { 5. }
    } else if en {
        6.
    } else {
        8.
    };
    let tab_gap = if tight { 1. } else { 3. };
    let btn_size = if compact || shell_w <= 600. {
        34.
    } else {
        FIELD
    };
    BottomToolbarGeometry {
        search_w,
        tab_px,
        tab_gap,
        collapsed,
        btn_size,
    }
}

/// 纯函数：计算 CenteredList 分类下拉弹层相对面板壳体左上角的锚点坐标（紧贴分类按钮正下方左对齐，并在窄宽下避免右侧溢出）。
pub(crate) fn kind_popover_anchor(
    trigger: Option<Bounds<Pixels>>,
    shell: Option<Bounds<Pixels>>,
    popover_w: f32,
    fallback_shell_w: f32,
) -> (f32, f32) {
    if let (Some(trigger), Some(shell)) = (trigger, shell) {
        let shell_w = f32::from(shell.size.width).max(fallback_shell_w);
        let max_left = (shell_w - PAD - popover_w).max(PAD);
        let left = f32::from(trigger.origin.x - shell.origin.x).clamp(PAD, max_left);
        let top = f32::from(trigger.bottom() - shell.origin.y) + 4.0;
        return (left, top);
    }
    let max_left = (fallback_shell_w - PAD - popover_w).max(PAD);
    let fallback_left = (fallback_shell_w - PAD - 128.0 - 8.0 - 116.0).clamp(PAD, max_left);
    let fallback_top = 12.0 + (SEARCH + FIELD) * 0.5 + 4.0;
    (fallback_left, fallback_top)
}

pub struct Panel {
    input: Entity<InputState>,
    actions: Sender<Action>,
    events: Events,
    bus: broadcast::Sender<Event>,
    settings: GpuiSettings,
    paster: Arc<orava_platform::SystemPaster>,
    cards: Vec<Card>,
    requested: std::collections::HashSet<orava_core::ClipId>,
    seeking: bool,
    timeline_hover: bool,
    kind_menu_open: bool,
    kind_trigger_bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    shell_bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    opened_at: Option<Instant>,
    toast: Option<(u64, SharedString)>,
    toast_seq: u64,
    tab: usize,
    dock_tab: usize,
    selected: usize,
    scroll: ScrollHandle,
    drag: Option<(Pixels, Pixels)>,
    moved: bool,
    dark: bool,
    paused: bool,
    drawer_pinned: bool,
    view: View,
    anchor: Anchor,
    ready: bool,
    failed: bool,
    width: f32,
    transition: Option<(Instant, f32, f32)>,
    images: [Arc<Image>; 3],
    focus: FocusHandle,
}

fn icon(data: &'static [u8], size: f32) -> Svg {
    svg().data(data).size(px(size)).flex_none()
}

fn row() -> Div {
    div().flex().items_center()
}

fn col() -> Div {
    div().flex().flex_col()
}

fn icon_button(
    id: impl Into<ElementId>,
    data: &'static [u8],
    size: f32,
    glyph_size: f32,
    active: bool,
    danger: bool,
    p: Palette,
) -> Stateful<Div> {
    let base_color = if active { p.brand } else { p.muted };
    let hover_color = if danger { p.danger } else { p.brand };
    row()
        .id(id)
        .flex_none()
        .size(px(size))
        .justify_center()
        .rounded_full()
        .cursor_pointer()
        .text_color(base_color)
        .when(size > ACTION, |v| {
            v.bg(p.card)
                .border_1()
                .border_color(if active { p.brand } else { p.line })
                .shadow(vec![p.shadow()])
        })
        .hover(move |v| {
            v.bg(if size > ACTION { p.hover } else { p.track })
                .text_color(hover_color)
        })
        .child(icon(data, glyph_size).text_color(base_color))
}

impl Panel {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        actions: Sender<Action>,
        events: Events,
        mut inbox: UnboundedReceiver<Event>,
        bus: broadcast::Sender<Event>,
        initial_settings: GpuiSettings,
        paster: orava_platform::SystemPaster,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let dark = settings_window::resolve_dark(initial_settings.theme);
        let paster = Arc::new(paster);
        if let Err(err) = native::register(
            window,
            events.clone(),
            &initial_settings,
            dark,
            paster.clone(),
        ) {
            eprintln!("Windows integration: {err}");
        }
        sync_component_theme(dark, Some(window), cx);
        let en = initial_settings.is_english();
        let input = cx.new(|cx| {
            InputState::new(window, cx).placeholder(tr(en, "搜索剪贴历史", "Search clipboard"))
        });
        // 输入框的 Delete 绑定早于普通按键捕获，面板快捷键必须先于组件动作分派。
        let weak = cx.weak_entity();
        let panel_window_id = window.window_handle().window_id();
        cx.intercept_keystrokes(move |event, w, cx| {
            if w.window_handle().window_id() != panel_window_id {
                return;
            }
            if let Some(panel) = weak.upgrade() {
                panel.update(cx, |this, cx| this.key(event, w, cx));
            }
        })
        .detach();
        cx.subscribe(&input, |this, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                this.reset(cx)
            }
        })
        .detach();
        cx.observe_window_activation(window, |this, w, cx| {
            if w.is_window_active() {
                this.focus(w, cx)
            } else if native::visible(w) {
                let elapsed = this.opened_at.map(|t| t.elapsed().as_millis() as u64);
                let composing = this.view == View::Panel && this.input.read(cx).is_composing();
                if should_dismiss_on_deactivate(
                    elapsed,
                    composing,
                    native::is_dragging_window(),
                    crate::screenshot::is_busy(),
                    this.is_drawer_pinned(),
                ) {
                    this.dismiss_window(w, cx);
                }
            }
        })
        .detach();
        cx.spawn_in(window, async move |weak, cx| {
            while let Some(event) = inbox.recv().await {
                if weak
                    .update_in(cx, |this, w, cx| this.event(event, w, cx))
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();
        let paused = initial_settings.paused;
        Self {
            actions,
            events,
            bus,
            settings: initial_settings,
            input,
            paster,
            cards: vec![],
            requested: Default::default(),
            seeking: false,
            timeline_hover: false,
            kind_menu_open: false,
            kind_trigger_bounds: Rc::new(Cell::new(None)),
            shell_bounds: Rc::new(Cell::new(None)),
            opened_at: None,
            toast: None,
            toast_seq: 0,
            tab: 0,
            dock_tab: 0,
            selected: 0,
            scroll: ScrollHandle::new(),
            drag: None,
            moved: false,
            dark,
            paused,
            drawer_pinned: false,
            view: View::Panel,
            anchor: Anchor::new(View::Panel),
            ready: false,
            failed: false,
            width: 0.,
            transition: None,
            images: [cards::MASCOT, cards::EMPTY, cards::MISS].map(|b| cards::png(b.to_vec())),
            focus: cx.focus_handle(),
        }
    }

    fn is_drawer_pinned(&self) -> bool {
        self.view == View::Drawer && self.drawer_pinned
    }

    fn dismiss_window(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        self.kind_menu_open = false;
        self.drawer_pinned = false;
        self.opened_at = None;
        self.drag = None;
        self.seeking = false;
        native::set_outside_click_watch(false);
        native::hide(w);
        native::set_drawer_open(false);
        cx.notify();
    }

    fn open_settings_window(&mut self, tab: SettingsTab, w: &mut Window, cx: &mut Context<Self>) {
        if should_hide_floating_on_open_settings(self.view) {
            self.dismiss_window(w, cx);
        }
        settings_window::open_or_focus(
            self.actions.clone(),
            self.bus.clone(),
            self.settings.clone(),
            tab,
            cx,
        );
    }

    fn show_toast(&mut self, msg: impl Into<SharedString>, w: &mut Window, cx: &mut Context<Self>) {
        self.toast_seq = self.toast_seq.wrapping_add(1);
        let seq = self.toast_seq;
        self.toast = Some((seq, msg.into()));
        cx.notify();
        cx.spawn_in(w, async move |weak, cx| {
            cx.background_executor()
                .timer(std::time::Duration::from_millis(2600))
                .await;
            let _ = weak.update_in(cx, |this, _, cx| {
                if this.toast.as_ref().is_some_and(|(id, _)| *id == seq) {
                    this.toast = None;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn focus(&self, w: &mut Window, cx: &mut Context<Self>) {
        if self.view == View::Panel {
            self.input.update(cx, |input, cx| input.focus(w, cx));
        } else {
            self.focus.focus(w, cx);
        }
    }

    fn launch_screenshot(&mut self, trigger: CaptureTrigger, cx: &mut Context<Self>) {
        if trigger != CaptureTrigger::GlobalHotkey {
            self.kind_menu_open = false;
            self.drawer_pinned = false;
            self.opened_at = None;
            native::set_drawer_open(false);
        }
        crate::screenshot::start_capture(
            self.actions.clone(),
            self.events.clone(),
            self.settings.clone(),
            trigger,
            self.view,
            cx,
        );
    }

    fn is_list(&self) -> bool {
        self.settings.panel_layout == PanelLayout::CenteredList
    }

    fn en(&self) -> bool {
        self.settings.is_english()
    }

    fn event(&mut self, event: Event, w: &mut Window, cx: &mut Context<Self>) {
        match event {
            Event::RestoreWindows { panel, settings } => {
                native::refresh_dock();
                if crate::screenshot::is_busy() {
                    return;
                }
                if panel {
                    self.open(View::Panel, w, cx);
                }
                if let Some(sh) = settings
                    && settings_window::current_hwnd() == Some(sh)
                {
                    native::show_hwnd(sh);
                }
            }
            Event::SystemThemeChanged => {
                cx.spawn_in(w, async move |weak, cx| {
                    cx.background_executor()
                        .spawn(async {
                            native::refresh_system_theme();
                        })
                        .await;
                    let _ = weak.update_in(cx, |this, w, cx| {
                        this.set_dark(settings_window::resolve_dark(this.settings.theme), w, cx);
                        cx.refresh_windows();
                    });
                })
                .detach();
            }
            Event::DockHidden => self.change_dock(false),
            Event::DismissOutside => {
                if native::visible(w) {
                    let elapsed = self.opened_at.map(|t| t.elapsed().as_millis() as u64);
                    let composing = self.view == View::Panel && self.input.read(cx).is_composing();
                    if should_dismiss_on_deactivate(
                        elapsed,
                        composing,
                        native::is_dragging_window(),
                        crate::screenshot::is_busy(),
                        self.is_drawer_pinned(),
                    ) {
                        self.dismiss_window(w, cx);
                    }
                }
            }
            Event::Toggle | Event::Show(_) if crate::screenshot::is_busy() => return,
            Event::Toggle if self.view == View::Panel && native::visible(w) => {
                self.dismiss_window(w, cx);
            }
            Event::Toggle => self.open(View::Panel, w, cx),
            Event::Show(view) => self.open(view, w, cx),
            Event::ScreenshotHotkey => {
                self.launch_screenshot(CaptureTrigger::GlobalHotkey, cx);
            }
            Event::StartScreenshot { trigger } => {
                self.launch_screenshot(trigger, cx);
            }
            Event::ScreenshotCopied => {
                let msg = tr(self.en(), "已复制截图", "Screenshot copied");
                self.show_toast(msg, w, cx);
            }
            Event::SettingsLoaded(s) | Event::SettingsSaved(Ok(s)) => {
                let dark = settings_window::resolve_dark(s.theme);
                let layout_changed = self.settings.panel_layout != s.panel_layout
                    || self.settings.density != s.density;
                let lang_changed = self.settings.is_english() != s.is_english();
                if self.settings.show_sensitive_previews != s.show_sensitive_previews {
                    self.requested.clear();
                    for card in &mut self.cards {
                        card.preview = None;
                    }
                }
                self.paused = s.paused;
                self.settings = s;
                self.set_dark(dark, w, cx);
                if lang_changed {
                    gpui_component::set_locale(if self.en() { "en" } else { "zh-CN" });
                    let placeholder = tr(self.en(), "搜索剪贴历史", "Search clipboard");
                    self.input
                        .update(cx, |inp, cx| inp.set_placeholder(placeholder, w, cx));
                }
                if layout_changed {
                    self.kind_menu_open = false;
                    self.scroll.set_offset(Point::default());
                    self.transition = None;
                    if self.view == View::Panel && self.ready {
                        self.width = self
                            .anchor
                            .limit(self.metrics().panel(self.filtered(cx).len()));
                        self.anchor.fit(
                            w,
                            self.view,
                            self.settings.panel_layout,
                            self.settings.density,
                            self.width,
                            false,
                        );
                    }
                }
            }
            Event::Preview(id, image) => {
                if self.requested.contains(&id)
                    && let Some(c) = self.cards.iter_mut().find(|c| c.clip.id == id)
                {
                    c.preview = image
                }
            }
            Event::Cards(mut cards) => {
                let mut images: std::collections::HashMap<_, _> = self
                    .cards
                    .drain(..)
                    .filter_map(|c| Some((c.clip.id, c.preview?)))
                    .collect();
                for card in &mut cards {
                    card.preview = images.remove(&card.clip.id);
                }
                self.cards = cards;
                self.failed = false;
                if !self.ready {
                    self.ready = true;
                    let is_autostart = crate::has_autostart_arg(std::env::args());
                    let open_settings = std::env::args().any(|a| a == "--open-settings");
                    if open_settings {
                        let tab = std::env::args()
                            .find_map(|a| {
                                a.strip_prefix("--settings-tab=")
                                    .and_then(SettingsTab::from_arg)
                            })
                            .unwrap_or(SettingsTab::General);
                        self.open_settings_window(tab, w, cx);
                    } else if should_show_panel_on_startup(is_autostart, open_settings) {
                        self.open(View::Panel, w, cx);
                    }
                }
            }
            Event::QuitForUpdate => {
                native::quit(w);
                cx.quit();
                return;
            }
            Event::SettingsSaved(Err(_)) => {
                let _ = native::update_panel_hotkey(&self.settings.shortcut);
                let _ =
                    native::update_screenshot_hotkey(self.settings.screenshot_shortcut.as_deref());
                native::set_dock_enabled(self.settings.edge_dock_enabled);
                native::set_dock_style(self.settings.edge_dock_style);
                native::set_dock_edge(self.settings.edge_dock_edge);
                native::set_dock_size(self.settings.edge_dock_size.into());
                native::set_dock_hide_fullscreen(self.settings.edge_dock_hide_fullscreen);
                self.show_toast(
                    tr(self.en(), "保存设置失败", "Settings could not be saved"),
                    w,
                    cx,
                );
            }
            Event::Failed => {
                self.failed = true;
                if !self.ready {
                    self.ready = true;
                    let is_autostart = crate::has_autostart_arg(std::env::args());
                    if should_show_panel_on_startup(is_autostart, false) {
                        self.open(View::Panel, w, cx);
                    }
                }
            }
            Event::Copied => {
                if should_dismiss_after_copy(self.view, self.drawer_pinned) {
                    self.dismiss_window(w, cx);
                } else {
                    self.show_toast(tr(self.en(), "已粘贴", "Pasted"), w, cx);
                }
                let target = self.paster.clone();
                cx.background_spawn(async move {
                    if target.paste_into_target().is_err() {
                        eprintln!("Paste unavailable, copied to clipboard");
                    }
                })
                .detach();
            }
            Event::CopiedOnly => {
                let msg = tr(self.en(), "已复制", "Copied");
                self.show_toast(msg, w, cx);
            }
            _ => return,
        }
        cx.notify();
    }

    fn open(&mut self, view: View, w: &mut Window, cx: &mut Context<Self>) {
        if !w.is_window_active() {
            self.paster.remember_target();
            native::remember_foreground();
        }
        self.view = view;
        self.drawer_pinned = false;
        self.kind_menu_open = false;
        self.opened_at = Some(Instant::now());
        self.anchor = Anchor::new(view);
        native::set_drawer_open(view == View::Drawer);
        native::set_outside_click_watch(true);
        self.transition = None;
        self.width = self
            .anchor
            .limit(self.metrics().panel(self.filtered(cx).len()));
        self.anchor.fit(
            w,
            view,
            self.settings.panel_layout,
            self.settings.density,
            self.width,
            true,
        );
        self.focus(w, cx);
        self.reset(cx);
    }

    fn metrics(&self) -> Metrics {
        Metrics::for_density(self.settings.density, self.anchor.compact)
    }

    fn reset(&mut self, cx: &mut Context<Self>) {
        self.selected = 0;
        self.scroll.set_offset(Point::default());
        self.drag = None;
        self.seeking = false;
        self.moved = false;
        cx.notify()
    }

    fn filtered(&self, cx: &App) -> Vec<usize> {
        let q = self.input.read(cx).value().trim().to_lowercase();
        self.cards
            .iter()
            .enumerate()
            .filter(|(_, card)| {
                let c = &card.clip;
                if self.view == View::Drawer {
                    return match self.dock_tab {
                        1 => c.pinned,
                        2 => c.kind == Kind::Image,
                        _ => true,
                    };
                }
                let kind = match self.tab {
                    1 => matches!(c.kind, Kind::Text | Kind::RichText),
                    2 => c.kind == Kind::Image,
                    3 => c.kind == Kind::Link,
                    4 => c.kind == Kind::Code,
                    5 => c.kind == Kind::Color,
                    6 => c.pinned,
                    _ => true,
                };
                kind && (q.is_empty()
                    || c.preview_text.to_lowercase().contains(&q)
                    || c.source_app
                        .as_ref()
                        .is_some_and(|a| a.to_lowercase().contains(&q)))
            })
            .map(|(i, _)| i)
            .take(if self.view == View::Drawer {
                20
            } else {
                usize::MAX
            })
            .collect()
    }

    fn timeline_model(&self, ids: &[usize]) -> TimelineModel {
        let times: Vec<Option<u64>> = ids
            .iter()
            .map(|&i| Some(self.cards[i].clip.sort_hlc.physical_ms()))
            .collect();
        timeline::build_timeline(&times, Local::now().date_naive())
    }

    fn shell_width(&self, w: &Window) -> f32 {
        let vp_w = f32::from(w.viewport_size().width);
        let max_shell_w = (vp_w - 2. * SHELL_SHADOW_INSET).max(320.);
        if self.view == View::Panel && !self.is_list() {
            let target = if self.width > 0. {
                self.width
            } else {
                self.metrics().panel(0)
            };
            target.min(max_shell_w)
        } else if self.view == View::Panel {
            max_shell_w
        } else {
            vp_w
        }
    }

    fn shell_height(&self, w: &Window) -> f32 {
        let vp_h = f32::from(w.viewport_size().height);
        if self.view == View::Panel {
            (vp_h - 2. * SHELL_SHADOW_INSET).max(120.)
        } else {
            vp_h
        }
    }

    fn horizontal_track_origin_x(&self, w: &Window) -> f32 {
        let vp_w = f32::from(w.viewport_size().width);
        let shell_left = ((vp_w - self.shell_width(w)) * 0.5).max(0.0);
        shell_left + TRACK_OFFSET_X
    }

    fn max_scroll_for(&self, count: usize, w: &Window) -> f32 {
        let m = self.metrics();
        if self.is_list() {
            let list_h = (self.shell_height(w) - 24. - SEARCH - 8. - 12.).max(0.);
            let content_h = if count == 0 {
                0.
            } else {
                (m.list_row + ROW_GAP) * count as f32 - ROW_GAP
            };
            (content_h - list_h).max(0.)
        } else {
            let inner_w = (self.shell_width(w) - 2. * (PAD + 1.)).max(0.);
            let content_w = if count == 0 {
                0.
            } else {
                (m.width + m.gap) * count as f32 - m.gap
            };
            (content_w - inner_w).max(0.)
        }
    }

    fn rail_length(&self, w: &Window) -> f32 {
        if self.is_list() {
            (self.shell_height(w) - 24. - SEARCH - 8. - 24.).max(1.)
        } else {
            (self.shell_width(w) - 2. * TRACK_OFFSET_X).max(1.)
        }
    }

    fn vertical_track_origin_y(&self) -> f32 {
        SHELL_SHADOW_INSET + 12. + 1. + SEARCH + 8. + 12.
    }

    fn set_timeline_position(
        &mut self,
        model: &TimelineModel,
        position: f32,
        max_scroll: f32,
        cx: &mut Context<Self>,
    ) {
        if model.count <= 1 || max_scroll <= 0. {
            return;
        }
        let idx = model.index_at(position);
        let distance = (idx / (model.count - 1) as f32) * max_scroll;
        if self.is_list() {
            self.shift_y_with_max(px(-distance), px(max_scroll), cx);
        } else {
            self.shift_with_max(px(-distance), px(max_scroll), cx);
        }
    }

    fn change_dock(&mut self, enabled: bool) {
        native::set_dock_enabled(enabled);
        let mut next = self.settings.clone();
        next.edge_dock_enabled = enabled;
        let _ = self.actions.send(Action::SaveSettings(
            Box::new((self.settings.clone(), next)),
            0,
        ));
    }

    fn set_paused(&mut self, paused: bool, cx: &mut Context<Self>) {
        if self.paused == paused {
            return;
        }
        self.paused = paused;
        let _ = self.actions.send(Action::Pause(self.paused));
        cx.notify();
    }

    fn set_dark(&mut self, dark: bool, w: &mut Window, cx: &mut Context<Self>) {
        if self.dark == dark {
            return;
        }
        self.dark = dark;
        native::dark(self.dark);
        sync_component_theme(self.dark, Some(w), cx);
        cx.notify();
    }

    fn scroll_selected_into_view(&mut self, count: usize, w: &Window, cx: &mut Context<Self>) {
        let m = self.metrics();
        let max_s = px(self.max_scroll_for(count, w));
        if self.is_list() {
            let start = px((m.list_row + ROW_GAP) * self.selected as f32);
            let list_h = (self.shell_height(w) - 24. - SEARCH - 8. - 12.).max(0.);
            let room = px((list_h - m.list_row).max(0.));
            self.shift_y_with_max(
                self.scroll.offset().y.clamp(-start, room - start),
                max_s,
                cx,
            );
        } else {
            let start = px((m.width + m.gap) * self.selected as f32);
            let room = (self.scroll.bounds().size.width - px(m.width)).max(px(0.));
            self.shift_with_max(
                self.scroll.offset().x.clamp(-start, room - start),
                max_s,
                cx,
            );
        }
    }

    fn key(&mut self, event: &KeystrokeEvent, w: &mut Window, cx: &mut Context<Self>) {
        if self.view == View::Panel && self.input.read(cx).is_composing() {
            return;
        }
        let key = event.keystroke.key.as_str();
        let mods = event.keystroke.modifiers;
        if key == "escape" {
            if self.kind_menu_open {
                self.kind_menu_open = false;
                cx.notify();
            } else {
                self.dismiss_window(w, cx);
            }
            cx.stop_propagation();
            return;
        }
        if self.view == View::Panel && key == "f8" {
            self.launch_screenshot(CaptureTrigger::PanelButton, cx);
            cx.stop_propagation();
            return;
        }
        if self.view == View::Panel && mods.control && !mods.alt {
            if let Ok(n @ 1..=9) = key.parse::<usize>()
                && let Some(&i) = self.filtered(cx).get(n - 1)
            {
                let _ = self.actions.send(Action::Copy(self.cards[i].clip.id));
                cx.stop_propagation();
                return;
            }
            let ids = self.filtered(cx);
            if let Some(&idx) = ids.get(self.selected) {
                let c = &self.cards[idx].clip;
                match key {
                    "c" if self.input.read(cx).value().is_empty() => {
                        let _ = self.actions.send(Action::CopyOnly(c.id));
                        cx.stop_propagation();
                        return;
                    }
                    "p" => {
                        let _ = self.actions.send(Action::Pin(c.id, !c.pinned));
                        cx.stop_propagation();
                        return;
                    }
                    "backspace" => {
                        let _ = self.actions.send(Action::Delete(c.id));
                        cx.stop_propagation();
                        return;
                    }
                    _ => {}
                }
            }
            return;
        }
        if self.view != View::Panel || mods.control || mods.alt {
            return;
        }
        let ids = self.filtered(cx);
        let Some(&idx) = ids.get(self.selected) else {
            return;
        };
        let c = &self.cards[idx].clip;
        let is_list = self.is_list();
        match key {
            "left" | "right" if !is_list => {
                self.selected = if key == "left" {
                    self.selected.saturating_sub(1)
                } else {
                    (self.selected + 1).min(ids.len() - 1)
                };
                self.scroll_selected_into_view(ids.len(), w, cx);
            }
            "up" | "down" if is_list => {
                self.selected = if key == "up" {
                    self.selected.saturating_sub(1)
                } else {
                    (self.selected + 1).min(ids.len() - 1)
                };
                self.scroll_selected_into_view(ids.len(), w, cx);
            }
            "home" if self.input.read(cx).value().is_empty() => {
                self.selected = 0;
                self.scroll_selected_into_view(ids.len(), w, cx);
            }
            "end" if self.input.read(cx).value().is_empty() => {
                self.selected = ids.len().saturating_sub(1);
                self.scroll_selected_into_view(ids.len(), w, cx);
            }
            "enter" => {
                if mods.shift {
                    let _ = self.actions.send(Action::CopyPlainText(c.id));
                } else {
                    let _ = self.actions.send(Action::Copy(c.id));
                }
            }
            "delete" => {
                let _ = self.actions.send(Action::Delete(c.id));
            }
            "p" if self.input.read(cx).value().is_empty() => {
                native::consume_pin_key();
                let _ = self.actions.send(Action::Pin(c.id, !c.pinned));
            }
            _ => return,
        }
        cx.stop_propagation();
        cx.notify();
    }

    fn tabs(&self, tab_px: f32, tab_gap: f32, p: Palette, cx: &Context<Self>) -> Div {
        let dock = self.view == View::Drawer;
        let en = self.en();
        let dock_labels: [&str; 3] = if en {
            ["Recent", "Pinned", "Images"]
        } else {
            ["最近", "已置顶", "图片"]
        };
        let labels: &[&str] = if dock { &dock_labels } else { tab_labels(en) };
        row()
            .min_w_0()
            .overflow_hidden()
            .when(dock, |v| v.w_full())
            .flex_none()
            .p(px(4.))
            .gap(px(if dock { 4. } else { tab_gap }))
            .rounded_full()
            .bg(p.track)
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .children(labels.iter().enumerate().map(|(i, &label)| {
                let active = i == if dock { self.dock_tab } else { self.tab };
                row()
                    .id(("tab", i))
                    .justify_center()
                    .h(px(TAB))
                    .px(px(if dock { 8. } else { tab_px }))
                    .when(dock, |v| v.flex_1())
                    .cursor_pointer()
                    .rounded_full()
                    .whitespace_nowrap()
                    .text_size(px(if dock { 12. } else { BASE }))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(if active { p.brand } else { p.muted })
                    .when(active, |v| v.bg(p.card).shadow(vec![p.shadow()]))
                    .hover(move |v| v.text_color(p.brand))
                    .child(label)
                    .on_click(cx.listener(move |this, _, w, cx| {
                        if dock {
                            this.dock_tab = i
                        } else {
                            this.tab = i
                        };
                        this.focus(w, cx);
                        this.reset(cx)
                    }))
            }))
    }

    fn kind_select(&self, p: Palette, cx: &Context<Self>) -> Stateful<Div> {
        let en = self.en();
        let labels = tab_labels(en);
        let current = labels[self.tab.min(labels.len() - 1)];
        let filtered = self.tab != 0;
        let trigger_slot = self.kind_trigger_bounds.clone();
        row()
            .id("panel-kind-select")
            .relative()
            .flex_none()
            .h(px(FIELD))
            .w(px(116.))
            .px(px(12.))
            .justify_between()
            .gap(px(6.))
            .rounded_full()
            .bg(p.card)
            .border_1()
            .border_color(if self.kind_menu_open || filtered {
                p.brand
            } else {
                p.line
            })
            .shadow(vec![p.shadow()])
            .cursor_pointer()
            .hover(move |s| s.bg(p.hover))
            .child(
                canvas(
                    move |bounds, _, _| {
                        trigger_slot.set(Some(bounds));
                    },
                    |_, _, _, _| {},
                )
                .absolute()
                .inset_0()
                .size_full(),
            )
            .child(
                div()
                    .truncate()
                    .text_size(px(BASE))
                    .font_weight(if filtered {
                        FontWeight::SEMIBOLD
                    } else {
                        FontWeight::MEDIUM
                    })
                    .text_color(if filtered { p.brand } else { p.ink })
                    .child(current),
            )
            .child(icon(CHEVRON_DOWN, 14.).text_color(p.muted))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(cx.listener(|this, _, _, cx| {
                this.kind_menu_open = !this.kind_menu_open;
                cx.notify();
            }))
    }

    fn kind_dropdown_popover(&self, shell_w: f32, p: Palette, cx: &Context<Self>) -> Stateful<Div> {
        let en = self.en();
        let labels = tab_labels(en);
        let (left, top) = kind_popover_anchor(
            self.kind_trigger_bounds.get(),
            self.shell_bounds.get(),
            KIND_POPOVER_W,
            shell_w,
        );
        let item_h = 30.0;
        let last_idx = labels.len().saturating_sub(1);
        // §5.2.1：父容器 R=14、s=1、p=6 => d=7，仅首项上两角与末项下两角按公式匹配
        let end_r = nested_corner_radius(CARD_RADIUS, CONTROL, 7.0, item_h);
        col()
            .id("panel-kind-popover")
            .absolute()
            .top(px(top))
            .left(px(left))
            .w(px(KIND_POPOVER_W))
            .p(px(6.))
            .gap(px(2.))
            .rounded(px(CARD_RADIUS))
            .bg(p.card)
            .border_1()
            .border_color(p.line)
            .shadow(vec![p.popover_shadow()])
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .children(labels.iter().enumerate().map(|(i, &label)| {
                let active = self.tab == i;
                let top_r = if i == 0 { end_r } else { CONTROL };
                let bot_r = if i == last_idx { end_r } else { CONTROL };
                row()
                    .id(("kind-opt", i))
                    .h(px(item_h))
                    .px(px(10.))
                    .justify_between()
                    .rounded_tl(px(top_r))
                    .rounded_tr(px(top_r))
                    .rounded_bl(px(bot_r))
                    .rounded_br(px(bot_r))
                    .cursor_pointer()
                    .text_size(px(12.))
                    .font_weight(if active {
                        FontWeight::SEMIBOLD
                    } else {
                        FontWeight::NORMAL
                    })
                    .text_color(if active { p.brand } else { p.ink })
                    .when(active, |v| v.bg(p.nav_active))
                    .hover(move |s| s.bg(p.hover).text_color(p.brand))
                    .child(label)
                    .when(active, |v| v.child(icon(TICK02, 12.).text_color(p.brand)))
                    .on_click(cx.listener(move |this, _, w, cx| {
                        this.tab = i;
                        this.kind_menu_open = false;
                        this.focus(w, cx);
                        this.reset(cx);
                    }))
            }))
    }

    /// 严格对齐 app/src/windows/panel/Panel.tsx & panel.css (84-97)：
    /// 横卡模式采用三栏等权居中（左 flex-1 占位 | 中间 SearchBox + 7 类 KindFilter | 右 flex-1 靠右状态区）；
    /// 居中列表模式采用 SearchBox(flex-1) + KindSelect + 右状态区；
    /// 顶栏空白区域（含顶部留白、控件间隙、左右留白与计数标签）支持原生拖动，所有交互控件独立阻断冒泡不误拖。
    fn header(&self, count: usize, p: Palette, w: &Window, cx: &Context<Self>) -> Stateful<Div> {
        let en = self.en();
        let is_list = self.is_list();
        let compact = self.anchor.compact;
        let shell_w = self.shell_width(w);
        let geom = bottom_toolbar_geometry(shell_w, compact, en);
        let collapsed = geom.collapsed;
        let filled = !self.input.read(cx).value().is_empty();

        let search_box = row()
            .h(px(SEARCH))
            .when(is_list, |v| v.flex_1().min_w(px(160.)))
            .when(!is_list, |v| v.w(px(geom.search_w)).flex_none())
            .px(px(12.))
            .gap(px(6.))
            .rounded_full()
            .bg(p.card)
            .border_1()
            .border_color(p.line)
            .shadow(vec![p.shadow()])
            .text_color(p.muted)
            .cursor_text()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(icon(SEARCH01, 16.).text_color(p.muted))
            .child(
                div().min_w_0().flex_1().child(
                    Input::new(&self.input)
                        .appearance(false)
                        .bordered(false)
                        .text_size(px(BASE)),
                ),
            )
            .when(filled, |v| {
                v.child(
                    icon_button("clear", CANCEL01, ACTION, 13., false, false, p)
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_click(cx.listener(|this, _, w, cx| {
                            this.input.update(cx, |input, cx| {
                                input.set_value("", w, cx);
                                input.focus(w, cx)
                            })
                        })),
                )
            });

        let primary = row()
            .min_w_0()
            .when(is_list, |v| v.flex_1())
            .when(!is_list, |v| v.flex_none())
            .gap(px(8.))
            .child(search_box)
            .when(!is_list, |v| {
                v.child(self.tabs(geom.tab_px, geom.tab_gap, p, cx))
            })
            .when(is_list, |v| v.child(self.kind_select(p, cx)));

        let btn_size = geom.btn_size;
        let count_text = if en {
            format!("{count} items")
        } else {
            format!("{count} 条")
        };
        let resume_tip = tr(en, "恢复记录", "Resume recording");
        let paused_text = tr(en, "已暂停", "Paused");
        let shot_tip = tr(en, "开始截图 · F8", "Start screenshot · F8");
        let settings_tip = tr(en, "Orava 设置", "Orava Settings");

        let status = row()
            .flex_none()
            .gap(px(8.))
            .when((!collapsed || is_list) && count > 0, |v| {
                v.child(
                    div()
                        .text_size(px(SMALL))
                        .text_color(p.muted)
                        .whitespace_nowrap()
                        .child(count_text),
                )
            })
            .when(self.paused, |v| {
                v.child(
                    row()
                        .id("panel-paused")
                        .flex_none()
                        .h(px(FILTER_H))
                        .px(px(if collapsed { 8. } else { 10. }))
                        .gap(px(4.))
                        .rounded_full()
                        .bg(p.card)
                        .border_1()
                        .border_color(p.line)
                        .shadow(vec![p.shadow()])
                        .cursor_pointer()
                        .text_size(px(SMALL))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(p.warning)
                        .hover(move |s| s.bg(p.hover))
                        .tooltip(move |w, cx| Tooltip::new(resume_tip).build(w, cx))
                        .child(icon(PAUSE, 12.).text_color(p.warning))
                        .when(!collapsed, |s| s.child(paused_text))
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_click(cx.listener(|this, _, _, cx| this.set_paused(false, cx))),
                )
            })
            .child(
                icon_button("panel-screenshot", CROP, btn_size, 17., false, false, p)
                    .tooltip(move |w, cx| Tooltip::new(shot_tip).build(w, cx))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.launch_screenshot(CaptureTrigger::PanelButton, cx);
                    })),
            )
            .child(
                icon_button("panel-settings", SETTINGS01, btn_size, 17., false, false, p)
                    .tooltip(move |w, cx| Tooltip::new(settings_tip).build(w, cx))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(cx.listener(|this, _, w, cx| {
                        this.open_settings_window(SettingsTab::General, w, cx);
                    })),
            );

        let bar = row()
            .id("panel-header-drag")
            .w_full()
            .pt(px(12.))
            .pb(px(8.))
            .gap(px(8.))
            .flex_none()
            .cursor_grab()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, w, cx| {
                    cx.stop_propagation();
                    if this.kind_menu_open {
                        this.kind_menu_open = false;
                        cx.notify();
                    }
                    native::start_window_drag(w);
                }),
            );

        if is_list {
            bar.justify_between().child(primary).child(status)
        } else {
            bar.child(div().flex_1().min_w_0().h(px(SEARCH)))
                .child(primary)
                .child(row().flex_1().h(px(SEARCH)).justify_end().child(status))
        }
    }

    fn menu(&self, p: Palette, cx: &Context<Self>) -> Div {
        let tray = self.view == View::Tray;
        let en = self.en();
        let labels = [
            tr(en, "打开完整面板", "Open full panel"),
            tr(en, "截图", "Screenshot"),
            tr(en, "设置", "Settings"),
            if self.paused {
                tr(en, "恢复记录", "Resume recording")
            } else {
                tr(en, "暂停记录", "Pause recording")
            },
            if self.dark {
                tr(en, "切换亮色主题", "Switch to Light")
            } else {
                tr(en, "切换暗色主题", "Switch to Dark")
            },
            if native::dock_visible() {
                tr(en, "隐藏悬浮红松鼠", "Hide desktop dock")
            } else {
                tr(en, "显示悬浮红松鼠", "Show desktop dock")
            },
            tr(en, "退出", "Quit"),
        ];
        let items: Vec<(usize, &str)> = labels
            .into_iter()
            .enumerate()
            .filter(|(i, _)| !tray || !matches!(i, 3 | 4))
            .collect();
        let last_pos = items.len().saturating_sub(1);
        // §5.2.1：父菜单壳体 R=16、s=1、p=8 => d=9，首项上两角与末项下两角按公式匹配
        let end_r = nested_corner_radius(16.0, CONTROL, 9.0, TAB);
        col()
            .p(px(8.))
            .gap(px(4.))
            .children(items.into_iter().enumerate().map(|(pos, (i, label))| {
                let top_r = if pos == 0 { end_r } else { CONTROL };
                let bot_r = if pos == last_pos { end_r } else { CONTROL };
                row()
                    .id(("menu", i))
                    .h(px(TAB))
                    .px(px(12.))
                    .rounded_tl(px(top_r))
                    .rounded_tr(px(top_r))
                    .rounded_bl(px(bot_r))
                    .rounded_br(px(bot_r))
                    .text_size(px(12.))
                    .cursor_pointer()
                    .hover(move |v| v.bg(p.card).text_color(p.brand))
                    .child(label)
                    .on_click(cx.listener(move |this, _, w, cx| {
                        if i == 0 {
                            this.open(View::Panel, w, cx);
                            return;
                        }
                        if i == 1 {
                            this.dismiss_window(w, cx);
                            let trigger = if tray {
                                CaptureTrigger::TrayMenu
                            } else {
                                CaptureTrigger::PanelButton
                            };
                            this.launch_screenshot(trigger, cx);
                            return;
                        }
                        if i == 2 {
                            this.open_settings_window(SettingsTab::General, w, cx);
                            return;
                        }
                        this.dismiss_window(w, cx);
                        match i {
                            3 => this.set_paused(!this.paused, cx),
                            4 => {
                                let next_dark = !this.dark;
                                this.set_dark(next_dark, w, cx);
                                let mut next = this.settings.clone();
                                next.theme = if next_dark {
                                    crate::settings_model::ThemeMode::Dark
                                } else {
                                    crate::settings_model::ThemeMode::Light
                                };
                                let _ = this.actions.send(Action::SaveSettings(
                                    Box::new((this.settings.clone(), next)),
                                    0,
                                ));
                            }
                            5 => this.change_dock(!native::dock_visible()),
                            _ => {
                                native::quit(w);
                                cx.quit();
                            }
                        }
                    }))
            }))
    }

    fn drawer(&self, ids: &[usize], p: Palette, cx: &Context<Self>) -> Div {
        let en = self.en();
        let pin_tip = if self.drawer_pinned {
            tr(en, "取消固定", "Unpin drawer")
        } else {
            tr(en, "固定窗口", "Pin drawer")
        };
        let expand_tip = tr(en, "打开完整面板", "Open full panel");
        let settings_tip = tr(en, "Orava 设置", "Orava Settings");
        let collapse_tip = tr(en, "收起抽屉", "Collapse drawer");
        let bar = row()
            .flex_none()
            .gap(px(4.))
            .child(
                row()
                    .id("drawer-drag-bar")
                    .flex_1()
                    .h(px(TAB))
                    .gap(px(6.))
                    .cursor_grab()
                    .on_mouse_down(MouseButton::Left, |_, w, cx| {
                        cx.stop_propagation();
                        native::start_window_drag(w);
                    })
                    .child(img(self.images[0].clone()).size(px(24.)))
                    .child(
                        div()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_size(px(15.))
                            .child("Orava"),
                    )
                    .child(div().flex_1()),
            )
            .child(
                icon_button("drawer-pin", PIN, TAB, 15., self.drawer_pinned, false, p)
                    .tooltip(move |w, cx| Tooltip::new(pin_tip).build(w, cx))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(cx.listener(|this, _, w, cx| {
                        this.drawer_pinned = !this.drawer_pinned;
                        let watch = !this.drawer_pinned && native::visible(w);
                        native::set_outside_click_watch(watch);
                        cx.notify();
                    })),
            )
            .child(
                icon_button("expand", ARROWEXPAND01, TAB, 15., false, false, p)
                    .tooltip(move |w, cx| Tooltip::new(expand_tip).build(w, cx))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(cx.listener(|this, _, w, cx| this.open(View::Panel, w, cx))),
            )
            .child(
                icon_button("drawer-settings", SETTINGS01, TAB, 15., false, false, p)
                    .tooltip(move |w, cx| Tooltip::new(settings_tip).build(w, cx))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(cx.listener(|this, _, w, cx| {
                        this.open_settings_window(SettingsTab::General, w, cx);
                    })),
            )
            .child(
                icon_button("collapse", CANCEL01, TAB, 15., false, false, p)
                    .tooltip(move |w, cx| Tooltip::new(collapse_tip).build(w, cx))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(cx.listener(|this, _, w, cx| this.dismiss_window(w, cx))),
            );
        col()
            .size_full()
            .p(px(12.))
            .gap(px(8.))
            .child(bar)
            .child(self.tabs(8., 4., p, cx))
            .child(
                col()
                    .id("drawer")
                    .flex_1()
                    .min_h_0()
                    .gap(px(ROW_GAP))
                    .overflow_y_scroll()
                    .when(ids.is_empty(), |v| {
                        v.child(tr(en, "暂无记录", "No clips yet"))
                    })
                    .children(ids.iter().map(|&i| self.card(i, None, p, cx))),
            )
    }
}

// tokens.css: cubic-bezier(0.22,1,0.36,1)
fn ease_width(x: f32) -> f32 {
    let (mut lo, mut hi) = (0., 1.);
    for _ in 0..12 {
        let t = (lo + hi) * 0.5;
        let v = 3. * (1. - t) * (1. - t) * t * 0.22 + 3. * (1. - t) * t * t * 0.36 + t * t * t;
        if v < x { lo = t } else { hi = t }
    }
    1. - (1. - lo).powi(3)
}

fn format_relative_time(ms: u64, en: bool) -> String {
    let diff = cards::now().saturating_sub(ms) / 1000;
    if diff < 45 {
        return tr(en, "刚刚", "Just now").into();
    }
    if diff < 3600 {
        let m = (diff + 30) / 60;
        return if en {
            format!("{m}m ago")
        } else {
            format!("{m}分钟前")
        };
    }
    if let Some(dt) = i64::try_from(ms)
        .ok()
        .and_then(|v| Local.timestamp_millis_opt(v).single())
    {
        let cal_days = (Local::now().date_naive() - dt.date_naive()).num_days();
        if cal_days <= 0 {
            let h = (diff + 1800) / 3600;
            return if en {
                format!("{h}h ago")
            } else {
                format!("{h}小时前")
            };
        }
        if cal_days == 1 {
            return tr(en, "昨天", "Yesterday").into();
        }
        if cal_days < 7 {
            return if en {
                format!("{cal_days}d ago")
            } else {
                format!("{cal_days}天前")
            };
        }
        return if en {
            format!(
                "{:02}/{:02} {:02}:{:02}",
                dt.month(),
                dt.day(),
                dt.hour(),
                dt.minute()
            )
        } else {
            format!(
                "{}月{}日 {:02}:{:02}",
                dt.month(),
                dt.day(),
                dt.hour(),
                dt.minute()
            )
        };
    }
    let h = (diff + 1800) / 3600;
    if en {
        format!("{h}h ago")
    } else {
        format!("{h}小时前")
    }
}

fn format_bytes(bytes: u64) -> String {
    if bytes < 1024 {
        format!("{bytes} B")
    } else if bytes < 1024 * 1024 {
        format!("{:.1} KB", bytes as f64 / 1024.0)
    } else {
        format!("{:.2} MB", bytes as f64 / (1024.0 * 1024.0))
    }
}

fn parse_link(raw: &str) -> (String, String) {
    let trimmed = raw.trim();
    let without_scheme = trimmed.split_once("://").map_or(trimmed, |(_, v)| v);
    let split_at = without_scheme
        .find(['/', '?', '#'])
        .unwrap_or(without_scheme.len());
    let (host, rest) = without_scheme.split_at(split_at);
    let domain = host
        .strip_prefix("www.")
        .or_else(|| host.strip_prefix("WWW."))
        .unwrap_or(host)
        .to_owned();
    let path = rest.trim_end_matches('/').to_owned();
    (
        if domain.is_empty() {
            trimmed.to_owned()
        } else {
            domain
        },
        path,
    )
}

fn parse_task_line(line: &str) -> Option<(bool, &str)> {
    let trimmed = line.trim_start();
    let after_bullet = trimmed
        .strip_prefix("- ")
        .or_else(|| trimmed.strip_prefix("* "))
        .unwrap_or(trimmed);
    if let Some(rest) = after_bullet.strip_prefix("[ ] ") {
        Some((false, rest))
    } else if let Some(rest) = after_bullet
        .strip_prefix("[x] ")
        .or_else(|| after_bullet.strip_prefix("[X] "))
    {
        Some((true, rest))
    } else {
        None
    }
}

fn swatch(value: &str) -> Option<Rgba> {
    let v = value.trim();
    if v.starts_with('#') {
        return Rgba::try_from(v).ok();
    }
    let (name, parts) = v.strip_suffix(')')?.split_once('(')?;
    let nums = parts
        .split([',', ' ', '/'])
        .filter(|v| !v.is_empty())
        .map(|n| {
            n.trim_end_matches("deg")
                .trim_end_matches('%')
                .parse::<f32>()
                .ok()
        })
        .collect::<Option<Vec<_>>>()?;
    let [a, b, c, ..] = nums[..] else { return None };
    let alpha = nums.get(3).copied().unwrap_or(1.).clamp(0., 1.);
    match name.to_ascii_lowercase().as_str() {
        "rgb" | "rgba" => Some(Rgba {
            r: a / 255.,
            g: b / 255.,
            b: c / 255.,
            a: alpha,
        }),
        "hsl" | "hsla" => Some(hsla(a / 360., b / 100., c / 100., alpha).into()),
        _ => None,
    }
}

fn body(card: &Card, dock: bool, p: Palette, m: Metrics) -> Div {
    let c = &card.clip;
    let value = c.preview_text.trim();
    let body = col()
        .w_full()
        .min_h_0()
        .overflow_hidden()
        .text_size(px(if dock { 12. } else { m.text }))
        .line_height(px(if dock { 16. } else { m.line }))
        .when(!dock, |v| v.flex_1().py(px(8.)));
    let title = |s: String| {
        div()
            .truncate()
            .font_weight(FontWeight::SEMIBOLD)
            .text_size(px(if dock { 12. } else { m.title }))
            .child(s)
    };
    match c.kind {
        Kind::Image => {
            let size = format_bytes(c.total_size);
            let preview_w = if dock {
                40.
            } else {
                m.width - 2. * (m.pad + 1.)
            };
            let preview_h = if dock {
                40.
            } else {
                m.height - HEAD - m.foot - 38.
            };
            let img_r = nested_corner_radius(CONTROL, 0., 0., preview_w.min(preview_h));
            let preview = row()
                .justify_center()
                .rounded(px(CONTROL))
                .overflow_hidden()
                .bg(p.inset)
                .when(dock, |v| v.size(px(40.)))
                .when(!dock, |v| v.flex_1().min_h_0().w_full())
                .when_some(card.preview.clone(), |v, image| {
                    v.child(
                        img(image)
                            .flex_none()
                            .w(px(preview_w))
                            .aspect_ratio(if dock { 1. } else { preview_w / preview_h })
                            .h(px(preview_h))
                            .rounded(px(img_r))
                            .object_fit(ObjectFit::Contain),
                    )
                });
            body.when(dock, |v| v.flex_row().items_center())
                .gap(px(4.))
                .child(preview)
                .child(
                    div()
                        .text_color(p.muted)
                        .text_size(px(SMALL))
                        .line_height(px(14.))
                        .child(size),
                )
        }
        Kind::Color => body
            .gap(px(4.))
            .when(dock, |v| v.flex_row().items_center())
            .child(
                div()
                    .bg(swatch(value).unwrap_or(p.inset))
                    .rounded(px(CONTROL))
                    .when(dock, |v| v.size(px(24.)))
                    .when(!dock, |v| v.flex_1()),
            )
            .child(
                div()
                    .truncate()
                    .font(code_font())
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_size(px(if dock { SMALL } else { m.value }))
                    .line_height(px(22.))
                    .child(value.to_owned()),
            ),
        Kind::Link => {
            let (domain, path) = parse_link(value);
            body.gap(px(4.))
                .child(title(domain))
                .when(!path.is_empty(), |v| {
                    v.child(
                        div()
                            .text_color(p.muted)
                            .line_clamp(if dock { 1 } else { 3 })
                            .child(path),
                    )
                })
        }
        Kind::Code => body.font(code_font()).text_color(p.code).child(
            div()
                .line_clamp(if dock { 2 } else { 4 })
                .child(value.to_owned()),
        ),
        _ => {
            let mut lines = value.lines();
            let first = lines.next().unwrap_or_default();
            let rest: Vec<&str> = lines.collect();
            if !dock && !rest.is_empty() && first.chars().count() <= 36 {
                body.gap(px(2.))
                    .child(title(first.to_string()).mb(px(2.)))
                    .children(rest.into_iter().take(4).map(|line| {
                        if let Some((checked, task)) = parse_task_line(line) {
                            row()
                                .gap(px(6.))
                                .child(
                                    row()
                                        .size(px(10.))
                                        .flex_none()
                                        .justify_center()
                                        .rounded(px(2.))
                                        .border_1()
                                        .border_color(p.border_strong)
                                        .when(checked, |v| {
                                            v.child(icon(TICK02, 8.).text_color(p.brand))
                                        }),
                                )
                                .child(div().min_w_0().truncate().child(task.to_owned()))
                        } else {
                            div().truncate().child(line.to_owned())
                        }
                    }))
            } else {
                body.when(dock, |v| v.max_h(px(32.))).child(
                    div()
                        .line_clamp(if dock { 2 } else { 4 })
                        .child(value.to_owned()),
                )
            }
        }
    }
}

impl Panel {
    fn card(
        &self,
        i: usize,
        index: Option<usize>,
        p: Palette,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let selected = index == Some(self.selected);
        let card = &self.cards[i];
        let c = &card.clip;
        let id = c.id;
        let en = self.en();
        let pinned = c.pinned;
        let (glyph, color, label) = p.kind_localized(c.kind, en);
        let m = self.metrics();
        let dock = self.view == View::Drawer;
        let app = c
            .source_app
            .as_deref()
            .unwrap_or(tr(en, "系统剪贴板", "System Clipboard"))
            .rsplit(['/', '\\'])
            .next()
            .unwrap_or_default()
            .trim_end_matches(".exe")
            .to_owned();
        let rel_time = format_relative_time(c.sort_hlc.physical_ms(), en);

        let source_badge = row()
            .flex_none()
            .size(px(16.))
            .justify_center()
            .rounded(px(4.))
            .bg(source_color(&app))
            .text_color(rgb(0xffffff))
            .text_size(px(10.))
            .font_weight(FontWeight::SEMIBOLD)
            .child(source_initial(&app));

        let head = if dock {
            let copy_tip = tr(en, "复制", "Copy");
            let pin_tip = if pinned {
                tr(en, "取消置顶", "Unpin")
            } else {
                tr(en, "置顶", "Pin")
            };
            row()
                .relative()
                .h(px(ACTION))
                .flex_none()
                .gap(px(6.))
                .text_color(p.muted)
                .text_size(px(SMALL))
                .line_height(px(14.))
                .child(icon(glyph, 14.).text_color(color))
                .child(div().min_w_0().flex_1().truncate().child(app.clone()))
                .child(
                    row()
                        .flex_none()
                        .gap(px(4.))
                        .group_hover("clip", |v| v.opacity(0.))
                        .when(pinned, |v| v.child(icon(PIN, 13.).text_color(p.brand)))
                        .child(div().whitespace_nowrap().child(rel_time.clone())),
                )
                .child(
                    row()
                        .absolute()
                        .right_0()
                        .top_0()
                        .gap(px(2.))
                        .bg(p.card)
                        .rounded_full()
                        .opacity(0.)
                        .group_hover("clip", |v| v.opacity(1.))
                        .child(
                            icon_button(("dock-copy", i), COPY01, ACTION, 14., false, false, p)
                                .tooltip(move |w, cx| Tooltip::new(copy_tip).build(w, cx))
                                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    let _ = this.actions.send(Action::CopyOnly(id));
                                })),
                        )
                        .child(
                            icon_button(("dock-pin", i), PIN, ACTION, 14., pinned, false, p)
                                .tooltip(move |w, cx| Tooltip::new(pin_tip).build(w, cx))
                                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    let _ = this.actions.send(Action::Pin(id, !pinned));
                                })),
                        ),
                )
        } else {
            row()
                .relative()
                .h(px(HEAD))
                .flex_none()
                .gap(px(6.))
                .text_color(p.muted)
                .text_size(px(SMALL))
                .line_height(px(14.))
                .border_b_1()
                .border_color(p.line)
                .child(icon(glyph, 14.).text_color(color))
                .when(c.source_app.is_some(), |v| v.child(source_badge))
                .child(div().min_w_0().flex_1().truncate().child(app.clone()))
                .child(
                    row()
                        .flex_none()
                        .gap(px(4.))
                        .text_color(p.brand)
                        .group_hover("clip", |v| v.opacity(0.))
                        .when(pinned, |v| v.child(icon(PIN, 14.).text_color(p.brand)))
                        .when(selected, |v| {
                            v.child(
                                row()
                                    .size(px(16.))
                                    .justify_center()
                                    .rounded_full()
                                    .child(icon(TICK02, 12.).text_color(p.brand)),
                            )
                        }),
                )
                .child(
                    row()
                        .absolute()
                        .right_0()
                        .top(px((HEAD - ACTION) / 2.))
                        .gap(px(2.))
                        .bg(p.card)
                        .rounded_full()
                        .opacity(0.)
                        .group_hover("clip", |v| v.opacity(1.))
                        .child(
                            icon_button(("pin", i), PIN, ACTION, 14., pinned, false, p).on_click(
                                cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    if !this.moved {
                                        let _ = this.actions.send(Action::Pin(id, !pinned));
                                    }
                                }),
                            ),
                        )
                        .child(
                            icon_button(("copy", i), COPY01, ACTION, 14., false, false, p)
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    if !this.moved {
                                        let _ = this.actions.send(Action::CopyOnly(id));
                                    }
                                })),
                        )
                        .child(
                            icon_button(("delete", i), DELETE02, ACTION, 14., false, true, p)
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    if !this.moved {
                                        let _ = this.actions.send(Action::Delete(id));
                                    }
                                })),
                        ),
                )
        };

        let foot = row()
            .h(px(m.foot))
            .flex_none()
            .justify_between()
            .gap(px(6.))
            .text_size(px(SMALL))
            .line_height(px(14.))
            .text_color(p.muted)
            .border_t_1()
            .border_color(p.line)
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .child(format!("{label} · {rel_time}")),
            )
            .when_some(index.filter(|&n| n < 9), |v, n| {
                v.child(
                    div()
                        .flex_none()
                        .rounded(px(6.))
                        .px(px(6.))
                        .py(px(2.))
                        .bg(p.paper)
                        .border_1()
                        .border_color(if selected { p.brand } else { p.line })
                        .text_color(if selected { p.brand } else { p.muted })
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(format!("Ctrl+{}", n + 1)),
                )
            });

        col()
            .id(("clip", i))
            .group("clip")
            .flex_none()
            .rounded(px(CARD_RADIUS))
            .bg(p.card)
            .border_1()
            .border_color(p.line)
            .shadow(vec![p.shadow()])
            .cursor_pointer()
            .when(!dock, |v| v.w(px(m.width)).h(px(m.height)).px(px(m.pad)))
            .when(dock, |v| v.w_full().py(px(8.)).px(px(12.)).gap(px(4.)))
            .when(selected, |v| {
                v.border_2().border_color(p.brand).px(px(m.pad - 1.))
            })
            .hover(move |v| {
                v.border_color(if selected { p.brand } else { p.muted })
                    .relative()
                    .top(px(if dock { 0. } else { -2. }))
                    .shadow(vec![p.hover_shadow()])
            })
            .child(head)
            .child(body(card, dock, p, m))
            .when(!dock, |v| v.child(foot))
            .on_click(cx.listener(move |this, e: &ClickEvent, _, cx| {
                if this.moved {
                    return;
                }
                if dock || e.click_count() >= 2 {
                    let _ = this.actions.send(Action::Copy(id));
                } else if let Some(slot) = index {
                    this.selected = slot;
                    cx.notify();
                }
            }))
    }

    /// 居中列表单行条目（对齐 `panel.css` `.clip-list .clip-card`）：
    /// 左侧 32×32 类型图标/缩略图/色块 + 中间首行主内容与次级来源/时间 + 右侧快捷键角标与悬停快捷按钮。
    fn list_row(&self, i: usize, slot: usize, p: Palette, cx: &Context<Self>) -> Stateful<Div> {
        let en = self.en();
        let selected = slot == self.selected;
        let card = &self.cards[i];
        let c = &card.clip;
        let id = c.id;
        let pinned = c.pinned;
        let (glyph, color, label) = p.kind_localized(c.kind, en);
        let m = self.metrics();
        let app = c
            .source_app
            .as_deref()
            .unwrap_or(tr(en, "系统剪贴板", "System Clipboard"))
            .rsplit(['/', '\\'])
            .next()
            .unwrap_or_default()
            .trim_end_matches(".exe")
            .to_owned();
        let rel_time = format_relative_time(c.sort_hlc.physical_ms(), en);
        let value = c.preview_text.trim();

        let leading = match c.kind {
            Kind::Image => row()
                .flex_none()
                .size(px(32.))
                .justify_center()
                .rounded(px(CONTROL))
                .overflow_hidden()
                .bg(p.paper)
                .when_some(card.preview.clone(), |v, image| {
                    let thumb_r = nested_corner_radius(CONTROL, 0., 0., 32.);
                    v.child(
                        img(image)
                            .size(px(32.))
                            .rounded(px(thumb_r))
                            .object_fit(ObjectFit::Cover),
                    )
                })
                .when(card.preview.is_none(), |v| {
                    v.child(icon(glyph, 16.).text_color(color))
                }),
            Kind::Color => div()
                .flex_none()
                .size(px(32.))
                .rounded(px(CONTROL))
                .bg(swatch(value).unwrap_or(p.paper))
                .border_1()
                .border_color(p.line),
            _ => row()
                .flex_none()
                .size(px(32.))
                .justify_center()
                .rounded(px(CONTROL))
                .bg(p.paper)
                .child(icon(glyph, 16.).text_color(color)),
        };

        let primary_text = match c.kind {
            Kind::Image => format!("{} · {}", label, format_bytes(c.total_size)),
            Kind::Link => {
                let (domain, path) = parse_link(value);
                if path.is_empty() {
                    domain
                } else {
                    format!("{domain}{path}")
                }
            }
            _ => value
                .lines()
                .find(|l| !l.trim().is_empty())
                .unwrap_or(value)
                .trim()
                .to_owned(),
        };

        row()
            .id(("list-clip", i))
            .group("list-clip")
            .relative()
            .flex_none()
            .w_full()
            .h(px(m.list_row))
            .px(px(12.))
            .gap(px(10.))
            .rounded(px(CARD_RADIUS))
            .bg(if selected { p.nav_active } else { p.card })
            .border_1()
            .border_color(if selected { p.brand } else { p.line })
            .shadow(vec![p.shadow()])
            .cursor_pointer()
            .hover(move |v| {
                v.border_color(if selected { p.brand } else { p.muted })
                    .bg(if selected { p.nav_active } else { p.hover })
            })
            .child(leading)
            .child(
                col()
                    .flex_1()
                    .min_w_0()
                    .gap(px(2.))
                    .child(
                        div()
                            .truncate()
                            .when(matches!(c.kind, Kind::Code | Kind::Color), |v| {
                                v.font(code_font())
                            })
                            .text_size(px(BASE))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(if selected { p.brand } else { p.ink })
                            .child(primary_text),
                    )
                    .child(
                        div()
                            .truncate()
                            .text_size(px(SMALL))
                            .text_color(p.muted)
                            .child(format!("{app} · {label} · {rel_time}")),
                    ),
            )
            .child(
                row()
                    .flex_none()
                    .gap(px(6.))
                    .group_hover("list-clip", |v| v.opacity(0.))
                    .when(pinned, |v| v.child(icon(PIN, 13.).text_color(p.brand)))
                    .when(slot < 9, |v| {
                        v.child(
                            div()
                                .rounded(px(6.))
                                .px(px(6.))
                                .py(px(2.))
                                .bg(p.paper)
                                .border_1()
                                .border_color(if selected { p.brand } else { p.line })
                                .text_size(px(SMALL))
                                .text_color(if selected { p.brand } else { p.muted })
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(format!("Ctrl+{}", slot + 1)),
                        )
                    }),
            )
            .child(
                row()
                    .absolute()
                    .right(px(10.))
                    .top(px((m.list_row - ACTION) / 2.))
                    .gap(px(2.))
                    .bg(if selected { p.nav_active } else { p.card })
                    .rounded_full()
                    .opacity(0.)
                    .group_hover("list-clip", |v| v.opacity(1.))
                    .child(
                        icon_button(("lpin", i), PIN, ACTION, 14., pinned, false, p).on_click(
                            cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                let _ = this.actions.send(Action::Pin(id, !pinned));
                            }),
                        ),
                    )
                    .child(
                        icon_button(("lcopy", i), COPY01, ACTION, 14., false, false, p).on_click(
                            cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                let _ = this.actions.send(Action::CopyOnly(id));
                            }),
                        ),
                    )
                    .child(
                        icon_button(("ldel", i), DELETE02, ACTION, 14., false, true, p).on_click(
                            cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                let _ = this.actions.send(Action::Delete(id));
                            }),
                        ),
                    ),
            )
            .on_click(cx.listener(move |this, e: &ClickEvent, _, cx| {
                this.kind_menu_open = false;
                if e.click_count() >= 2 {
                    let _ = this.actions.send(Action::Copy(id));
                } else {
                    this.selected = slot;
                    cx.notify();
                }
            }))
    }

    fn empty(&self, p: Palette, cx: &Context<Self>) -> Div {
        let en = self.en();
        let query = self.input.read(cx).value();
        let filtered = !query.is_empty() || self.tab != 0;
        let labels = tab_labels(en);
        let text = if self.failed {
            tr(en, "操作失败，请重试", "Action failed, please retry").into()
        } else if filtered {
            let term = if query.is_empty() {
                labels[self.tab.min(labels.len() - 1)]
            } else {
                query.as_ref()
            };
            if en {
                format!("No clips matching \"{term}\"")
            } else {
                format!("没找到「{term}」相关的内容")
            }
        } else {
            tr(
                en,
                "复制点什么，Orava 会帮你收好",
                "Copy anything and Orava will keep it here",
            )
            .into()
        };
        let hint = if filtered {
            tr(en, "清除筛选", "Clear filters").to_owned()
        } else if en {
            format!("Press {} anytime to toggle panel", self.settings.shortcut)
        } else {
            format!("按下 {} 随时呼出或隐藏面板", self.settings.shortcut)
        };
        col()
            .size_full()
            .items_center()
            .justify_center()
            .gap(px(8.))
            .child(img(self.images[if filtered { 2 } else { 1 }].clone()).size(px(64.)))
            .child(div().text_size(px(15.)).truncate().child(text))
            .child(
                div()
                    .id("clear-filters")
                    .text_size(px(12.))
                    .text_color(p.muted)
                    .cursor_pointer()
                    .child(hint)
                    .on_click(cx.listener(|this, _, w, cx| {
                        this.tab = 0;
                        this.input.update(cx, |input, cx| {
                            input.set_value("", w, cx);
                            input.focus(w, cx)
                        });
                        this.reset(cx)
                    })),
            )
    }

    fn shift_with_max(&mut self, x: Pixels, max_scroll: Pixels, cx: &mut Context<Self>) {
        let bound = self.scroll.max_offset().x.max(max_scroll);
        self.scroll
            .set_offset(point(x.clamp(-bound, px(0.)), px(0.)));
        cx.notify();
    }

    fn shift_y_with_max(&mut self, y: Pixels, max_scroll: Pixels, cx: &mut Context<Self>) {
        let bound = self.scroll.max_offset().y.max(max_scroll);
        self.scroll
            .set_offset(point(px(0.), y.clamp(-bound, px(0.))));
        cx.notify();
    }

    // 左右/上下占位保持滚动范围不变，仅创建可视卡片及相邻的两个缓冲卡位。
    fn visible_range(&self, count: usize, w: &Window) -> std::ops::Range<usize> {
        let m = self.metrics();
        if self.is_list() {
            let list_h = (self.shell_height(w) - 24. - SEARCH - 8. - 12.).max(1.);
            vertical_visible_range(
                count,
                m.list_row + ROW_GAP,
                -f32::from(self.scroll.offset().y),
                list_h,
            )
        } else {
            let step = px(m.width + m.gap);
            let left = -self.scroll.offset().x;
            let start = ((left / step).floor() as usize)
                .saturating_sub(2)
                .min(count);
            let end = (((left + px(self.shell_width(w))) / step).ceil() as usize + 2).min(count);
            start..end
        }
    }

    fn previews(&mut self, ids: &[usize]) {
        let mut needed = std::collections::HashSet::new();
        for &i in ids {
            let clip = &self.cards[i].clip;
            if clip.kind == Kind::Image
                && (!clip.sensitive || self.settings.show_sensitive_previews)
            {
                needed.insert(clip.id);
                if !self.requested.contains(&clip.id) {
                    let _ = self.actions.send(Action::Preview(clip.id));
                }
            }
        }
        if self.requested != needed {
            for card in &mut self.cards {
                if !needed.contains(&card.clip.id) {
                    card.preview = None;
                }
            }
            self.requested = needed;
        }
    }

    fn strip(
        &self,
        ids: &[usize],
        range: std::ops::Range<usize>,
        max_scroll: f32,
        p: Palette,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let m = self.metrics();
        let blank = |slots: usize| {
            div()
                .flex_none()
                .w(px((m.width + m.gap) * slots as f32 - m.gap))
        };
        row()
            .id("history")
            .flex_none()
            .w_full()
            .h(px(m.height + 16.))
            .gap(px(m.gap))
            .track_scroll(&self.scroll)
            .overflow_x_scroll()
            .on_scroll(cx.listener(move |this, e: &ScrollEvent, _, cx| {
                let d = e.delta.pixel_delta(px(48.));
                cx.stop_propagation();
                this.shift_with_max(
                    this.scroll.offset().x + if d.y.abs() > d.x.abs() { d.y } else { d.x },
                    px(max_scroll),
                    cx,
                )
            }))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, e: &MouseDownEvent, _, _| {
                    this.drag = Some((e.position.x, this.scroll.offset().x));
                    this.moved = false;
                }),
            )
            .when(ids.is_empty(), |v| v.child(self.empty(p, cx)))
            .when(range.start > 0, |v| v.child(blank(range.start)))
            .children(range.clone().map(|n| self.card(ids[n], Some(n), p, cx)))
            .when(range.end < ids.len(), |v| {
                v.child(blank(ids.len() - range.end))
            })
    }

    fn list_strip(
        &self,
        ids: &[usize],
        range: std::ops::Range<usize>,
        max_scroll: f32,
        p: Palette,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let m = self.metrics();
        let blank = |slots: usize| {
            div()
                .flex_none()
                .h(px((m.list_row + ROW_GAP) * slots as f32 - ROW_GAP))
        };
        col()
            .id("list-history")
            .flex_1()
            .min_w_0()
            .min_h_0()
            .h_full()
            .gap(px(ROW_GAP))
            .track_scroll(&self.scroll)
            .overflow_y_scroll()
            .on_scroll(cx.listener(move |this, e: &ScrollEvent, _, cx| {
                let d = e.delta.pixel_delta(px(48.));
                cx.stop_propagation();
                this.shift_y_with_max(this.scroll.offset().y + d.y, px(max_scroll), cx);
            }))
            .when(ids.is_empty(), |v| v.child(self.empty(p, cx)))
            .when(range.start > 0, |v| v.child(blank(range.start)))
            .children(range.clone().map(|n| self.list_row(ids[n], n, p, cx)))
            .when(range.end < ids.len(), |v| {
                v.child(blank(ids.len() - range.end))
            })
    }

    /// 居中列表右侧竖向时间轴（严格对照 `timeline.css` `[data-orientation='vertical']`）。
    fn vertical_timeline(
        &self,
        model: &TimelineModel,
        max_scroll: f32,
        p: Palette,
        w: &Window,
        cx: &Context<Self>,
    ) -> Div {
        let en = self.en();
        let enabled = model.count > 1 && max_scroll > 1.0;
        let rail = self.rail_length(w);
        let origin_y = self.vertical_track_origin_y();
        let offset = (-f32::from(self.scroll.offset().y)).clamp(0., max_scroll);
        let position = if enabled {
            model.position_for_index((offset / max_scroll) * (model.count - 1) as f32)
        } else {
            0.0
        };
        let span = model.span().max(1) as f32;
        let tick_gap = model.tick_gap(rail);
        let label_gap = model.vertical_label_gap(rail);
        let thumb_y = rail * position;
        let (thumb_w, thumb_h) = if self.seeking {
            (10.0, 24.0)
        } else {
            (8.0, 20.0)
        };
        let show_bubble = enabled && (self.seeking || self.timeline_hover);
        let bubble_text = model.bubble_text_lang(position, en);

        let mut marks = Vec::new();
        let mut labels = Vec::new();
        if enabled {
            for (idx, bucket) in model.buckets.iter().enumerate() {
                if idx % tick_gap != 0 {
                    continue;
                }
                let frac = (idx as f32 / span).clamp(0.0, 1.0);
                let my = rail * frac;
                let is_month = bucket.tier == Tier::Month;
                let ring = if is_month { 7.0 } else { 6.0 };
                marks.push(
                    div()
                        .absolute()
                        .left(px(2.0 - ring / 2.0))
                        .top(px(my - ring / 2.0))
                        .size(px(ring))
                        .rounded_full()
                        .bg(if is_month { p.code } else { p.edge })
                        .border_1()
                        .border_color(p.solid),
                );
                if idx % label_gap == 0 && (frac < 0.96 || idx == 0) {
                    let short = model.short_label_lang(bucket, en);
                    labels.push(
                        div()
                            .absolute()
                            .right(px(16.))
                            .top(px((12. + my - 7.).clamp(2., (rail + 4.).max(2.))))
                            .text_size(px(10.))
                            .line_height(px(14.))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(p.muted)
                            .whitespace_nowrap()
                            .child(short),
                    );
                }
            }
        }

        let track = div()
            .relative()
            .ml(px(TIMELINE_SIDE_W - 12.))
            .my(px(12.))
            .w(px(4.))
            .h(px(rail))
            .rounded_full()
            .bg(p.track)
            .border_1()
            .border_color(p.line)
            .child(
                div()
                    .absolute()
                    .top_0()
                    .left_0()
                    .right_0()
                    .h(px(thumb_y))
                    .rounded_full()
                    .bg(p.brand)
                    .opacity(0.72),
            )
            .children(marks)
            .child(
                col()
                    .absolute()
                    .left(px(2.0 - thumb_w / 2.0))
                    .top(px(thumb_y - thumb_h / 2.0))
                    .w(px(thumb_w))
                    .h(px(thumb_h))
                    .rounded_full()
                    .bg(if self.seeking { p.pressed } else { p.card })
                    .border_1()
                    .border_color(p.edge)
                    .shadow(vec![p.shadow()])
                    .items_center()
                    .justify_center()
                    .gap(px(2.))
                    .children((0..3).map(|_| div().w(px(4.)).h(px(1.)).bg(p.brand))),
            );

        let model_click = model.clone();
        div()
            .relative()
            .flex_none()
            .w(px(TIMELINE_SIDE_W))
            .h_full()
            .when(enabled, |v| {
                v.child(
                    div()
                        .id("vertical-timeline")
                        .relative()
                        .size_full()
                        .when(self.seeking, |s| s.cursor_grabbing())
                        .when(!self.seeking, |s| s.cursor_grab())
                        .on_hover(cx.listener(|this, hovered: &bool, _, cx| {
                            if this.timeline_hover != *hovered {
                                this.timeline_hover = *hovered;
                                cx.notify();
                            }
                        }))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, e: &MouseDownEvent, _, cx| {
                                cx.stop_propagation();
                                this.seeking = true;
                                let raw =
                                    ((f32::from(e.position.y) - origin_y) / rail).clamp(0.0, 1.0);
                                this.set_timeline_position(&model_click, raw, max_scroll, cx);
                            }),
                        )
                        .child(track)
                        .children(labels)
                        .when(show_bubble, |s| {
                            s.child(
                                div()
                                    .absolute()
                                    .right(px(TIMELINE_SIDE_W + 4.))
                                    .top(px((12. + thumb_y - 14.).clamp(4., (rail - 16.).max(4.))))
                                    .px(px(12.))
                                    .py(px(4.))
                                    .rounded_full()
                                    .bg(p.card)
                                    .border_1()
                                    .border_color(p.line)
                                    .shadow(vec![p.popover_shadow()])
                                    .text_size(px(12.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(p.ink)
                                    .whitespace_nowrap()
                                    .child(bubble_text),
                            )
                        }),
                )
            })
    }

    /// 严格对照 ClipTimeline.tsx / timelineScale.ts / timeline.css：保留固定 32px 高度，渲染轨道、进度填充、日期刻度、日期标签、抓手滑块及上方气泡。
    fn timeline(
        &self,
        model: &TimelineModel,
        max_scroll: f32,
        p: Palette,
        w: &Window,
        cx: &Context<Self>,
    ) -> Div {
        let enabled = model.count > 1 && max_scroll > 1.0;
        let rail = self.rail_length(w);
        let track_origin_x = self.horizontal_track_origin_x(w);
        let offset = (-f32::from(self.scroll.offset().x)).clamp(0., max_scroll);
        let position = if enabled {
            model.position_for_index((offset / max_scroll) * (model.count - 1) as f32)
        } else {
            0.0
        };
        let span = model.span().max(1) as f32;
        let tick_gap = model.tick_gap(rail);
        let label_gap = model.label_gap(rail);
        let thumb_x = rail * position;
        let (thumb_w, thumb_h) = if self.seeking {
            (29.28, 14.64)
        } else {
            (24.0, 12.0)
        };
        let grip_h = if self.seeking { 7.5 } else { 6.0 };
        let en = self.en();
        let show_bubble = enabled && (self.seeking || self.timeline_hover);
        let bubble_text = model.bubble_text_lang(position, en);
        let row_w = rail + 24.;
        let bubble_center_x = (12. + thumb_x).clamp(96., (row_w - 96.).max(96.));

        let mut marks = Vec::new();
        let mut labels = Vec::new();
        if enabled {
            for (idx, bucket) in model.buckets.iter().enumerate() {
                if idx % tick_gap != 0 {
                    continue;
                }
                let frac = (idx as f32 / span).clamp(0.0, 1.0);
                let mx = rail * frac;
                let is_month = bucket.tier == Tier::Month;
                let dot = if is_month { 5.0 } else { 4.0 };
                let ring = dot + 2.0;
                marks.push(
                    div()
                        .absolute()
                        .left(px(mx - ring / 2.0))
                        .top(px(2.0 - ring / 2.0))
                        .size(px(ring))
                        .rounded_full()
                        .bg(if is_month { p.code } else { p.edge })
                        .border_1()
                        .border_color(p.solid),
                );
                let show_label = idx % label_gap == 0 && (frac < 0.96 || idx == 0);
                if show_label {
                    let short = model.short_label_lang(bucket, en);
                    let label_el = if idx == 0 {
                        div()
                            .absolute()
                            .left(px(12. + mx))
                            .top(px(16.))
                            .text_size(px(SMALL))
                            .line_height(px(14.))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(p.muted)
                            .whitespace_nowrap()
                            .child(short)
                    } else {
                        row()
                            .absolute()
                            .left(px((12. + mx - 32.).clamp(12., (row_w - 76.).max(12.))))
                            .top(px(16.))
                            .w(px(64.))
                            .justify_center()
                            .text_size(px(SMALL))
                            .line_height(px(14.))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(p.muted)
                            .whitespace_nowrap()
                            .child(short)
                    };
                    labels.push(label_el);
                }
            }
        }

        let track = div()
            .relative()
            .mx(px(12.))
            .mt(px(8.))
            .h(px(4.))
            .rounded_full()
            .bg(p.track)
            .border_1()
            .border_color(p.line)
            .child(
                div()
                    .absolute()
                    .top_0()
                    .bottom_0()
                    .left_0()
                    .w(px(thumb_x))
                    .rounded_full()
                    .bg(p.brand)
                    .opacity(0.72),
            )
            .children(marks)
            .child(
                row()
                    .absolute()
                    .left(px(thumb_x - thumb_w / 2.0))
                    .top(px(2.0 - thumb_h / 2.0))
                    .w(px(thumb_w))
                    .h(px(thumb_h))
                    .rounded_full()
                    .bg(if self.seeking { p.pressed } else { p.card })
                    .border_1()
                    .border_color(p.edge)
                    .shadow(vec![p.shadow()])
                    .justify_center()
                    .gap(px(2.))
                    .children((0..3).map(|_| div().w(px(1.)).h(px(grip_h)).bg(p.brand))),
            );

        let model_click = model.clone();
        div()
            .relative()
            .h(px(TIMELINE))
            .flex_none()
            .mx(px(8.))
            .when(enabled, |v| {
                v.child(
                    div()
                        .id("timeline")
                        .relative()
                        .size_full()
                        .when(self.seeking, |s| s.cursor_grabbing())
                        .when(!self.seeking, |s| s.cursor_grab())
                        .on_hover(cx.listener(|this, hovered: &bool, _, cx| {
                            if this.timeline_hover != *hovered {
                                this.timeline_hover = *hovered;
                                cx.notify();
                            }
                        }))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, e: &MouseDownEvent, _, cx| {
                                cx.stop_propagation();
                                this.seeking = true;
                                let raw = ((f32::from(e.position.x) - track_origin_x) / rail)
                                    .clamp(0.0, 1.0);
                                this.set_timeline_position(&model_click, raw, max_scroll, cx);
                            }),
                        )
                        .child(track)
                        .children(labels)
                        .when(show_bubble, |s| {
                            s.child(
                                row()
                                    .absolute()
                                    .bottom(px(TIMELINE + 2.))
                                    .left(px(bubble_center_x - 120.))
                                    .w(px(240.))
                                    .justify_center()
                                    .child(
                                        div()
                                            .px(px(12.))
                                            .py(px(4.))
                                            .rounded_full()
                                            .bg(p.card)
                                            .border_1()
                                            .border_color(p.line)
                                            .shadow(vec![p.popover_shadow()])
                                            .text_size(px(12.))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(p.ink)
                                            .whitespace_nowrap()
                                            .child(bubble_text),
                                    ),
                            )
                        }),
                )
            })
    }
}

impl Render for Panel {
    fn render(&mut self, w: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = Palette::new(self.dark);
        let ids = self.filtered(cx);
        self.selected = self.selected.min(ids.len().saturating_sub(1));
        let range = self.visible_range(ids.len(), w);
        match self.view {
            View::Panel => self.previews(&ids[range.clone()]),
            View::Drawer => self.previews(&ids),
            _ => {}
        }
        let is_list = self.is_list();
        let target = self.anchor.limit(self.metrics().panel(ids.len()));
        if self.view == View::Panel && self.ready && !is_list {
            if self.transition.map_or(self.width, |t| t.2) != target {
                self.transition = Some((Instant::now(), self.width, target));
            }
            if let Some((start, from, to)) = self.transition {
                let t = start.elapsed().as_secs_f32() / 0.220;
                if t >= 1. || !native::visible(w) {
                    self.transition = None;
                    self.width = to;
                } else {
                    self.width = from + (to - from) * ease_width(t);
                    w.request_animation_frame();
                }
            }
        }
        let max_scroll = self.max_scroll_for(ids.len(), w);
        let rail = self.rail_length(w);
        let h_origin_x = self.horizontal_track_origin_x(w);
        let v_origin_y = self.vertical_track_origin_y();
        let timeline_model = if self.view == View::Panel {
            Some(self.timeline_model(&ids))
        } else {
            None
        };
        let move_model = timeline_model.clone();
        let up_model = timeline_model.clone();
        let shell_w = self.shell_width(w);
        let shell_h = height_for(self.settings.density, self.anchor.compact);
        let shell_bounds_slot = self.shell_bounds.clone();

        let backdrop = div()
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .font(ui_font())
            .text_size(px(BASE))
            .text_color(p.ink)
            .track_focus(&self.focus)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, w, cx| {
                    if should_dismiss_on_backdrop_click(this.view, this.drawer_pinned) {
                        this.dismiss_window(w, cx);
                    }
                }),
            )
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|this, _, w, cx| {
                    if should_dismiss_on_backdrop_click(this.view, this.drawer_pinned) {
                        this.dismiss_window(w, cx);
                    }
                }),
            )
            .on_mouse_move(cx.listener(move |this, e: &MouseMoveEvent, _, cx| {
                if e.pressed_button != Some(MouseButton::Left) {
                    this.drag = None;
                    if this.seeking {
                        this.seeking = false;
                        cx.notify();
                    }
                }
                if this.seeking
                    && let Some(ref model) = move_model
                {
                    let raw = if is_list {
                        ((f32::from(e.position.y) - v_origin_y) / rail).clamp(0.0, 1.0)
                    } else {
                        ((f32::from(e.position.x) - h_origin_x) / rail).clamp(0.0, 1.0)
                    };
                    this.set_timeline_position(model, raw, max_scroll, cx);
                }
                if !is_list && let Some((start, offset)) = this.drag {
                    let d = e.position.x - start;
                    if this.moved || d.abs() > px(4.) {
                        this.moved = true;
                        this.shift_with_max(offset + d, px(max_scroll), cx);
                    }
                }
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(move |this, e: &MouseUpEvent, _, cx| {
                    this.drag = None;
                    if this.seeking {
                        this.seeking = false;
                        if let Some(ref model) = up_model {
                            let raw = if is_list {
                                ((f32::from(e.position.y) - v_origin_y) / rail).clamp(0.0, 1.0)
                            } else {
                                ((f32::from(e.position.x) - h_origin_x) / rail).clamp(0.0, 1.0)
                            };
                            let settled = model.settled_position(raw, SNAP_RADIUS / rail);
                            this.set_timeline_position(model, settled, max_scroll, cx);
                            if model.count > 0 {
                                this.selected =
                                    (model.index_at(settled).round() as usize).min(model.count - 1);
                            }
                        }
                        cx.notify();
                    }
                }),
            );

        let is_menu = matches!(self.view, View::Menu | View::Tray);
        let shell_radius = if is_menu { 16. } else { RADIUS };
        let shell_base = col()
            .relative()
            .overflow_hidden()
            .rounded(px(shell_radius))
            .border_1()
            .border_color(p.shell_border())
            .bg(p.frost)
            .shadow(if is_menu {
                p.compact_shell_shadows()
            } else {
                p.shell_shadows()
            })
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    cx.stop_propagation();
                    if this.kind_menu_open {
                        this.kind_menu_open = false;
                        cx.notify();
                    }
                }),
            )
            .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation());

        match self.view {
            View::Panel => {
                let model = timeline_model.unwrap_or(TimelineModel {
                    count: 0,
                    today: Local::now().date_naive(),
                    buckets: Vec::new(),
                });
                let shell = shell_base
                    .when(is_list, |v| v.size_full())
                    .when(!is_list, |v| v.w(px(shell_w)).h(px(shell_h)).flex_none())
                    .px(px(PAD))
                    .pb(px(12.))
                    .child(
                        canvas(
                            move |bounds, _, _| {
                                shell_bounds_slot.set(Some(bounds));
                            },
                            |_, _, _, _| {},
                        )
                        .absolute()
                        .inset_0()
                        .size_full(),
                    )
                    .child(self.header(ids.len(), p, w, cx));
                let shell = if is_list {
                    shell.child(
                        row()
                            .flex_1()
                            .min_h_0()
                            .w_full()
                            .gap(px(6.))
                            .items_stretch()
                            .child(self.list_strip(&ids, range, max_scroll, p, cx))
                            .when(ids.len() > 1 && max_scroll > 1.0, |v| {
                                v.child(self.vertical_timeline(&model, max_scroll, p, w, cx))
                            }),
                    )
                } else {
                    shell
                        .child(self.strip(&ids, range, max_scroll, p, cx))
                        .child(self.timeline(&model, max_scroll, p, w, cx))
                };
                let shell = shell
                    .when(is_list && self.kind_menu_open, |v| {
                        v.child(self.kind_dropdown_popover(shell_w, p, cx))
                    })
                    .when_some(self.toast.as_ref().map(|(_, t)| t.clone()), |v, msg| {
                        v.child(
                            div()
                                .absolute()
                                .right(px(PAD))
                                .bottom(px(12.))
                                .px(px(12.))
                                .py(px(4.))
                                .rounded_full()
                                .bg(p.card)
                                .border_1()
                                .border_color(p.line)
                                .shadow(vec![p.popover_shadow()])
                                .text_size(px(SMALL))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(p.ink)
                                .child(msg),
                        )
                    });
                if is_list {
                    backdrop.p(px(SHELL_SHADOW_INSET)).child(shell)
                } else {
                    backdrop
                        .justify_end()
                        .items_center()
                        .py(px(SHELL_SHADOW_INSET))
                        .child(shell)
                }
            }
            View::Drawer => backdrop.p(px(SHELL_SHADOW_INSET)).child(
                shell_base
                    .size_full()
                    .child(self.drawer(&ids, p, cx))
                    .when_some(self.toast.as_ref().map(|(_, t)| t.clone()), |v, msg| {
                        v.child(
                            div()
                                .absolute()
                                .right(px(12.))
                                .bottom(px(12.))
                                .px(px(12.))
                                .py(px(4.))
                                .rounded_full()
                                .bg(p.card)
                                .border_1()
                                .border_color(p.line)
                                .shadow(vec![p.popover_shadow()])
                                .text_size(px(SMALL))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(p.ink)
                                .child(msg),
                        )
                    }),
            ),
            _ => backdrop
                .p(px(MENU_SHADOW_INSET))
                .child(shell_base.size_full().child(self.menu(p, cx))),
        }
    }
}

/// 居中列表虚拟化可见行区间计算（纯函数，含前后 2 行缓冲）。
pub(crate) fn vertical_visible_range(
    count: usize,
    row_stride: f32,
    scroll_top: f32,
    viewport_height: f32,
) -> std::ops::Range<usize> {
    if count == 0 || row_stride <= 0.0 {
        return 0..0;
    }
    let top = scroll_top.max(0.0);
    let start = ((top / row_stride).floor() as usize)
        .saturating_sub(2)
        .min(count);
    let end = (((top + viewport_height.max(0.0)) / row_stride).ceil() as usize + 2).min(count);
    start..end
}

#[cfg(test)]
mod tests {
    use super::{
        DEACTIVATE_GRACE_MS, KIND_POPOVER_W, bottom_toolbar_geometry, format_relative_time,
        kind_popover_anchor, should_dismiss_after_copy, should_dismiss_on_backdrop_click,
        should_dismiss_on_deactivate, should_hide_floating_on_open_settings,
        vertical_visible_range,
    };
    use crate::{
        cards::{self, View, tab_labels},
        settings_model::DensityMode,
        theme::{Metrics, PAD, ROW_GAP},
    };
    use gpui::{Bounds, point, px, size};

    #[test]
    fn centered_list_virtualization_and_density_stride() {
        let compact = Metrics::for_density(DensityMode::Compact, false);
        let default = Metrics::for_density(DensityMode::Default, false);
        let comfortable = Metrics::for_density(DensityMode::Comfortable, false);
        assert_eq!(compact.list_row, 52.0);
        assert_eq!(default.list_row, 60.0);
        assert_eq!(comfortable.list_row, 68.0);

        let stride = default.list_row + ROW_GAP; // 66px
        let r0 = vertical_visible_range(100, stride, 0.0, 480.0);
        assert_eq!(r0.start, 0);
        assert!(r0.end <= 12 && r0.end >= 8);

        let r_mid = vertical_visible_range(100, stride, 660.0, 480.0);
        assert_eq!(r_mid.start, 8); // 10 - 2 buffer
        assert_eq!(r_mid.end, 20); // ceil(1140/66)=18 + 2 buffer
    }

    #[test]
    fn bilingual_relative_time_and_tabs_localize_cleanly() {
        let now_ms = cards::now();
        assert_eq!(format_relative_time(now_ms, false), "刚刚");
        assert_eq!(format_relative_time(now_ms, true), "Just now");
        assert_eq!(format_relative_time(now_ms - 180_000, false), "3分钟前");
        assert_eq!(format_relative_time(now_ms - 180_000, true), "3m ago");
        assert_eq!(tab_labels(false)[0], "全部");
        assert_eq!(tab_labels(true)[0], "All");
    }

    #[test]
    fn centered_list_kind_popover_aligns_below_trigger_and_clamps_right_edge() {
        let shell = Bounds::new(point(px(16.), px(16.)), size(px(640.), px(580.)));
        let trigger = Bounds::new(point(px(386.), px(32.)), size(px(116.), px(40.)));
        let (left, top) = kind_popover_anchor(Some(trigger), Some(shell), KIND_POPOVER_W, 640.);
        // 相对壳体左上角：386 - 16 = 370，正下方 4px：(32 + 40 - 16) + 4 = 60
        assert!((left - 370.0).abs() < 0.01, "expected left=370, got {left}");
        assert!((top - 60.0).abs() < 0.01, "expected top=60, got {top}");

        // 触发按钮靠近右边界时，弹层右边界绝不超出壳体内边距
        let right_trigger = Bounds::new(point(px(560.), px(32.)), size(px(116.), px(40.)));
        let (clamped_left, _) =
            kind_popover_anchor(Some(right_trigger), Some(shell), KIND_POPOVER_W, 640.);
        assert!((clamped_left - (640.0 - PAD - KIND_POPOVER_W)).abs() < 0.01);
    }

    #[test]
    fn opening_settings_always_hides_floating_panel_drawer_and_menus() {
        assert!(should_hide_floating_on_open_settings(View::Panel));
        assert!(should_hide_floating_on_open_settings(View::Drawer));
        assert!(should_hide_floating_on_open_settings(View::Menu));
        assert!(should_hide_floating_on_open_settings(View::Tray));
    }

    #[test]
    fn deactivate_dismiss_respects_grace_ime_drag_screenshot_and_pin_guards() {
        assert!(!should_dismiss_on_deactivate(
            Some(DEACTIVATE_GRACE_MS.saturating_sub(1)),
            false,
            false,
            false,
            false
        ));
        assert!(should_dismiss_on_deactivate(
            Some(DEACTIVATE_GRACE_MS),
            false,
            false,
            false,
            false
        ));
        assert!(!should_dismiss_on_deactivate(
            Some(500),
            true,
            false,
            false,
            false
        ));
        assert!(!should_dismiss_on_deactivate(
            Some(500),
            false,
            true,
            false,
            false
        ));
        assert!(!should_dismiss_on_deactivate(
            Some(500),
            false,
            false,
            true,
            false
        ));
        assert!(!should_dismiss_on_deactivate(
            Some(500),
            false,
            false,
            false,
            true
        ));
        assert!(should_dismiss_on_deactivate(
            None, false, false, false, false
        ));
    }

    #[test]
    fn pinned_drawer_keeps_open_on_backdrop_and_copy() {
        // 固定抽屉下点击留白与粘贴后均保持打开
        assert!(!should_dismiss_on_backdrop_click(View::Drawer, true));
        assert!(!should_dismiss_after_copy(View::Drawer, true));

        // 取消固定后恢复自动收起
        assert!(should_dismiss_on_backdrop_click(View::Drawer, false));
        assert!(should_dismiss_after_copy(View::Drawer, false));

        // 主面板即使残留 pinned 标志也不受影响
        assert!(should_dismiss_on_backdrop_click(View::Panel, true));
        assert!(should_dismiss_after_copy(View::Panel, true));
    }

    #[test]
    fn bottom_toolbar_geometry_adapts_from_narrow_three_cards_to_wide() {
        let narrow = bottom_toolbar_geometry(682., false, false);
        assert!(narrow.collapsed);
        assert!(narrow.search_w >= 116. && narrow.search_w <= 140.);
        assert!(narrow.tab_px <= 5.);

        let compact3 = bottom_toolbar_geometry(550., true, true);
        assert!(compact3.collapsed);
        assert!(compact3.search_w >= 104. && compact3.search_w <= 140.);
        assert_eq!(compact3.btn_size, 34.);

        let wide = bottom_toolbar_geometry(1600., false, false);
        assert!(!wide.collapsed);
        assert_eq!(wide.search_w, 160.);
        assert_eq!(wide.tab_px, 8.);
        assert_eq!(wide.btn_size, 40.);
    }

    #[test]
    fn autostart_launch_keeps_panel_hidden_in_tray() {
        use super::should_show_panel_on_startup;
        assert!(!should_show_panel_on_startup(true, false));
        assert!(!should_show_panel_on_startup(true, true));
        assert!(!should_show_panel_on_startup(false, true));
        assert!(should_show_panel_on_startup(false, false));
    }
}
