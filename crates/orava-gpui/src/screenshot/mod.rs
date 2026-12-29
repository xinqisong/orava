//! GPUI 截图子系统入口：
//! - 协调隐藏主面板与设置窗，等待合成器刷新后通过 `orava-platform` 定格当前显示器画面
//! - 收集可见窗口候选矩形与原前台焦点提示，打开全屏置顶 GPUI 编辑覆盖窗
//! - 编辑器关闭或取消后自动恢复先前开启的设置窗/主面板并释放全部帧内存

pub mod editor;
pub mod geometry;
pub mod model;
pub mod render;

use crate::{
    cards::{Action, CaptureTrigger, Event, Events},
    native,
    screenshot::{editor::ScreenshotEditor, geometry::PixelRect, model::CaptureMode},
    settings_model::GpuiSettings,
    settings_window,
};
use gpui::{prelude::*, *};
use gpui_component::Root;
use image::{Frame, RgbaImage};
use orava_platform::{
    capture_placement::park_capture_panel,
    screenshot::{ScreenFrame, ScreenRect, capture_cursor_monitor},
    window_selection::WindowTarget,
};
use std::{
    cell::{Cell, RefCell},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::Sender,
    },
};

thread_local! {
    static EDITOR_WINDOW: Cell<Option<WindowId>> = const { Cell::new(None) };
    static OPENING: Cell<bool> = const { Cell::new(false) };
}

// 所有权从采集任务移交到编辑器。打开失败、系统关窗和正常取消都只恢复一次。
pub(super) struct Restore(Option<Box<dyn FnOnce()>>);
impl Restore {
    pub(super) fn suppress(&mut self) {
        self.0 = None;
    }
}
impl Drop for Restore {
    fn drop(&mut self) {
        if let Some(cb) = self.0.take() {
            cb();
        }
    }
}

pub fn clear_if_editor_window(id: WindowId) -> bool {
    EDITOR_WINDOW.with(|slot| {
        if slot.get() != Some(id) {
            return false;
        }
        slot.set(None);
        native::refresh_dock();
        true
    })
}

/// 仅代表全屏截图/取色覆盖窗活跃（不含录屏就绪/录制/编码态）。
pub fn is_capture_busy() -> bool {
    OPENING.with(Cell::get) || EDITOR_WINDOW.with(|c| c.get().is_some())
}

pub fn is_busy() -> bool {
    is_capture_busy() || crate::recording_overlay::is_active() || crate::scroll_overlay::is_active()
}

/// 将 `ScreenFrame.bmp`（32bpp BGRA）零重编码转换为 GPUI `RenderImage`（原生 BGRA）及标准 `RgbaImage`。
fn decode_frame_pair(frame: &ScreenFrame) -> anyhow::Result<(Arc<RgbaImage>, Arc<RenderImage>)> {
    let rgba = render::decode_screen_bmp(&frame.bmp)?;
    let (w, h) = (rgba.width(), rgba.height());
    // GPUI RenderImage 期望 BGRA 顺序，直接由 rgba 交换 R/B 构造单帧 RenderImage（零 PNG 编解码）
    let mut bgra = rgba.as_raw().clone();
    for px in bgra.as_chunks_mut::<4>().0 {
        px.swap(0, 2);
    }
    let bgra_img = RgbaImage::from_raw(w, h, bgra)
        .ok_or_else(|| anyhow::anyhow!("failed to build BGRA RenderImage buffer"))?;
    let render_img = Arc::new(RenderImage::new(vec![Frame::new(bgra_img)]));
    Ok((Arc::new(rgba), render_img))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CapturePolicy {
    pub hide_panel: bool,
    pub hide_settings: bool,
    pub restore_panel: bool,
    pub restore_settings: bool,
    pub include_own_windows: bool,
}

/// 纯函数：按截图触发入口决定是否隐藏主面板/设置窗、结束后是否恢复以及是否允许自动框选 Orava 自家窗口。
/// 无论正常完成还是按 Esc 取消，主面板一律不再多余弹回；仅设置页按钮触发时恢复设置窗。
pub const fn capture_policy(trigger: CaptureTrigger) -> CapturePolicy {
    match trigger {
        CaptureTrigger::GlobalHotkey => CapturePolicy {
            hide_panel: false,
            hide_settings: false,
            restore_panel: false,
            restore_settings: false,
            include_own_windows: true,
        },
        CaptureTrigger::SettingsButton => CapturePolicy {
            hide_panel: true,
            hide_settings: true,
            restore_panel: false,
            restore_settings: true,
            include_own_windows: false,
        },
        CaptureTrigger::PanelButton | CaptureTrigger::TrayMenu => CapturePolicy {
            hide_panel: true,
            hide_settings: false,
            restore_panel: false,
            restore_settings: false,
            include_own_windows: false,
        },
    }
}

/// 启动一次本地截图流程：按触发入口决定隐藏范围，完成后仅恢复本次实际隐藏的窗口。
pub fn start_capture(
    actions: Sender<Action>,
    events: Events,
    settings: GpuiSettings,
    trigger: CaptureTrigger,
    view: crate::cards::View,
    cx: &mut App,
) {
    start_capture_with_mode(
        actions,
        events,
        settings,
        trigger,
        view,
        CaptureMode::Screenshot,
        cx,
    );
}

/// 启动独立轻量「屏幕取色（吸管）」模式：复用屏幕定格、多屏光标采集与 5 秒超时守卫。
pub fn start_color_picker(
    actions: Sender<Action>,
    events: Events,
    settings: GpuiSettings,
    trigger: CaptureTrigger,
    view: crate::cards::View,
    cx: &mut App,
) {
    start_capture_with_mode(
        actions,
        events,
        settings,
        trigger,
        view,
        CaptureMode::ColorPicker,
        cx,
    );
}

fn start_capture_with_mode(
    actions: Sender<Action>,
    events: Events,
    settings: GpuiSettings,
    trigger: CaptureTrigger,
    view: crate::cards::View,
    mode: CaptureMode,
    cx: &mut App,
) {
    if is_busy() {
        return;
    }
    OPENING.with(|f| f.set(true));

    let policy = capture_policy(trigger);
    let from_tray = trigger == CaptureTrigger::TrayMenu;
    let target = native::resolve_foreground_target(from_tray);
    let panel_hwnd = native::panel_hwnd();
    let panel_was_visible = policy.hide_panel && native::is_hwnd_visible(panel_hwnd);
    let settings_hwnd = settings_window::current_hwnd();
    let settings_was_visible =
        policy.hide_settings && settings_hwnd.is_some_and(native::is_hwnd_visible);

    // 仅在策略要求隐藏主面板/设置窗时移出或隐藏，全局快捷键保留 Orava 自家窗口供直接截图。
    let parked = if policy.hide_panel && panel_hwnd != 0 {
        park_capture_panel(panel_hwnd).ok()
    } else {
        None
    };
    if panel_was_visible {
        native::hide_hwnd(panel_hwnd);
    }
    if let Some(sh) = settings_hwnd
        && settings_was_visible
    {
        native::hide_hwnd(sh);
    }

    let dark = settings_window::resolve_dark(settings.theme);
    let en = settings.is_english();
    let permit = Arc::new(AtomicBool::new(true));
    let bg_permit = Arc::clone(&permit);

    let restore = Restore(Some(Box::new(move || {
        OPENING.with(|f| f.set(false));
        let panel = policy.restore_panel && panel_was_visible && view == crate::cards::View::Panel;
        let settings = settings_hwnd.filter(|_| policy.restore_settings && settings_was_visible);
        let _ = events.send(Event::RestoreWindows { panel, settings });
    })));
    let restore = std::rc::Rc::new(RefCell::new(Some(restore)));
    native::refresh_dock();
    let timeout_restore = restore.clone();
    let timeout = cx.spawn(async move |cx| {
        cx.background_executor()
            .timer(std::time::Duration::from_secs(5))
            .await;
        permit.store(false, Ordering::Release);
        timeout_restore.borrow_mut().take();
    });

    cx.spawn(async move |cx| {
        let capture_res = cx
            .background_executor()
            .spawn(async move {
                let before = target.and_then(WindowTarget::bounds);
                if policy.hide_settings && settings_hwnd.is_some_and(native::is_hwnd_visible) {
                    anyhow::bail!("settings window still visible");
                }
                let excluded = if policy.hide_panel {
                    let parked = parked.ok_or_else(|| anyhow::anyhow!("panel unavailable"))?;
                    parked
                        .wait_for_scanout(|| bg_permit.load(Ordering::Acquire))
                        .map_err(|_| anyhow::anyhow!("scanout failed"))?;
                    Some(parked.owner())
                } else {
                    // 等待 1 帧合成器刷新，确保贴边小红松鼠已完全隐藏，同时保留 Orava 主面板/抽屉/设置窗。
                    std::thread::sleep(std::time::Duration::from_millis(20));
                    if !bg_permit.load(Ordering::Acquire) {
                        anyhow::bail!("capture cancelled");
                    }
                    None
                };
                let frame = capture_cursor_monitor(excluded, || bg_permit.load(Ordering::Acquire))
                    .map_err(|_| anyhow::anyhow!("capture_cursor_monitor failed"))?;
                if policy.hide_settings && settings_hwnd.is_some_and(native::is_hwnd_visible) {
                    anyhow::bail!("settings window reappeared");
                }
                let (candidates, initial_suggestion) = if mode == CaptureMode::Screenshot {
                    let initial_suggestion = before
                        .filter(|b| Some(*b) == target.and_then(WindowTarget::bounds))
                        .and_then(|b| b.relative_to(frame.rect))
                        .and_then(PixelRect::from_screen_rect);
                    let mut candidates =
                        native::enumerate_window_candidates(frame.rect, policy.include_own_windows);
                    if let Some(sug) = initial_suggestion
                        && !candidates.contains(&sug)
                    {
                        candidates.insert(0, sug);
                    }
                    (candidates, initial_suggestion)
                } else {
                    (Vec::new(), None)
                };
                let (source_rgba, base_render) = decode_frame_pair(&frame)?;
                Ok::<_, anyhow::Error>((
                    frame.rect,
                    source_rgba,
                    base_render,
                    candidates,
                    initial_suggestion,
                ))
            })
            .await;

        drop(timeout);
        let Some(restore) = restore.borrow_mut().take() else {
            return;
        };
        let Ok((monitor_rect, source_rgba, base_render, candidates, initial_suggestion)) =
            capture_res
        else {
            return;
        };

        let opened = cx.update(|cx| {
            open_overlay_window(
                actions,
                mode,
                monitor_rect,
                source_rgba,
                base_render,
                candidates,
                initial_suggestion,
                settings,
                dark,
                en,
                restore,
                cx,
            )
        });

        if let Some(task) = opened
            && task.await.is_err()
        {
            tracing::warn!("screenshot overlay creation failed");
        }
    })
    .detach();
}

#[allow(clippy::too_many_arguments)]
fn open_overlay_window(
    actions: Sender<Action>,
    mode: CaptureMode,
    monitor_rect: ScreenRect,
    source_rgba: Arc<RgbaImage>,
    base_render: Arc<RenderImage>,
    candidates: Vec<PixelRect>,
    initial_suggestion: Option<PixelRect>,
    settings: GpuiSettings,
    dark: bool,
    en: bool,
    restore: Restore,
    cx: &mut App,
) -> Option<Task<anyhow::Result<WindowHandle<Root>>>> {
    let bounds = Bounds::new(
        point(px(monitor_rect.x as f32), px(monitor_rect.y as f32)),
        size(
            px(monitor_rect.width as f32),
            px(monitor_rect.height as f32),
        ),
    );
    Some(cx.open_window(
        WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            titlebar: None,
            kind: WindowKind::PopUp,
            is_resizable: false,
            is_minimizable: false,
            is_movable: false,
            show: false,
            focus: true,
            window_background: WindowBackgroundAppearance::Transparent,
            ..Default::default()
        },
        move |window, cx| {
            EDITOR_WINDOW.with(|slot| slot.set(Some(window.window_handle().window_id())));
            OPENING.with(|f| f.set(false));
            window.set_window_title(if mode == CaptureMode::ColorPicker {
                "Orava · Color Picker"
            } else {
                "Orava · Screenshot"
            });
            native::configure_screenshot_overlay(window, monitor_rect);
            let view = cx.new(|cx| {
                ScreenshotEditor::new(
                    actions,
                    mode,
                    monitor_rect,
                    source_rgba,
                    base_render,
                    candidates,
                    initial_suggestion,
                    settings,
                    dark,
                    en,
                    restore,
                    window,
                    cx,
                )
            });
            cx.new(|cx| Root::new(view, window, cx).bg(transparent_black()))
        },
    ))
}

#[cfg(test)]
mod tests {
    use super::{CapturePolicy, CaptureTrigger, Restore, WindowId, capture_policy};

    #[test]
    fn restore_every_visible_window_once_even_on_drop() {
        let count = std::rc::Rc::new(std::cell::Cell::new(0));
        let callback = count.clone();
        let restore = Restore(Some(Box::new(move || callback.set(callback.get() + 1))));
        drop(restore);
        assert_eq!(count.get(), 1);
        let id = WindowId::from(41);
        super::EDITOR_WINDOW.with(|slot| slot.set(Some(id)));
        assert!(super::is_capture_busy());
        assert!(super::is_busy());
        assert!(!super::clear_if_editor_window(WindowId::from(42)));
        assert!(super::clear_if_editor_window(id));
        assert!(!super::is_capture_busy());
        assert!(!super::is_busy());
    }

    #[test]
    fn capture_policy_matrix_matches_trigger_semantics() {
        assert_eq!(
            capture_policy(CaptureTrigger::GlobalHotkey),
            CapturePolicy {
                hide_panel: false,
                hide_settings: false,
                restore_panel: false,
                restore_settings: false,
                include_own_windows: true,
            }
        );
        assert_eq!(
            capture_policy(CaptureTrigger::SettingsButton),
            CapturePolicy {
                hide_panel: true,
                hide_settings: true,
                restore_panel: false,
                restore_settings: true,
                include_own_windows: false,
            }
        );
        assert_eq!(
            capture_policy(CaptureTrigger::PanelButton),
            CapturePolicy {
                hide_panel: true,
                hide_settings: false,
                restore_panel: false,
                restore_settings: false,
                include_own_windows: false,
            }
        );
        assert_eq!(
            capture_policy(CaptureTrigger::TrayMenu),
            CapturePolicy {
                hide_panel: true,
                hide_settings: false,
                restore_panel: false,
                restore_settings: false,
                include_own_windows: false,
            }
        );
    }
}
