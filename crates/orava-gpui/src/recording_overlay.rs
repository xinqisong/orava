//! 选区录屏独立 GPUI 覆盖层子系统（v0.1.11 纯画面 GIF 第一期）：
//! - 单例状态机（`Idle` / `Ready` / `Recording` / `Encoding`），防止并发打开多份录屏会话
//! - ① `RecordingFrameWindow`：点击穿透细边框窗（外扩选区 `3px` 避免入画，默认不启用 `WDA_EXCLUDEFROMCAPTURE` 以兼容远程桌面与会议投屏）
//! - ② `RecordingBarWindow`：框外迷你控制条（位于选区外 `10px`，空白区可拖动，支持就绪/录制/编码三态，远程桌面与投屏始终可见）
//! - ③ `RecordingDoneToast`：1A 极简可交互 4.5 秒结果轻条（不抢焦点、悬停暂停倒计时、「另存为...」与「打开目录」）
//! - 严格遵守 `docs/ui-design.md` §3.1 暖灰 `R >= B`、§5.2.1 嵌套圆角、§9 未录制时零定时器与 0% 空闲 CPU。

use crate::{
    cards::Action,
    icons::{CANCEL01, DOWNLOAD01, FOLDER_OPEN, PAUSE, RECORD_CIRCLE},
    native,
    settings_model::{ALLOWED_RECORD_FPS, ALLOWED_RECORD_SCALE_PCT, GpuiSettings, format_bytes},
    theme::{BASE, CONTROL, Palette, SMALL, code_font, nested_corner_radius, ui_font},
    toast_window,
};
use gpui::{prelude::*, *};
use gpui_component::{Root, tooltip::Tooltip};
use orava_platform::{
    recording::{
        MAX_RECORD_DURATION_SECS, RecordOutput, RecordScale, RecordSnapshot,
        compute_scaled_dimensions,
    },
    screenshot::ScreenRect,
};
use std::{cell::RefCell, path::PathBuf, sync::mpsc::Sender, time::Duration};

/// 选区隐身边框宽度（逻辑 px），外扩在选区外缘，不侵占录屏像素。
pub const FRAME_BORDER_LOGICAL_PX: f32 = 3.0;
/// 控制条与选区外缘之间的逻辑间距（px）。
pub const BAR_GAP_LOGICAL_PX: f32 = 10.0;
/// 控制条窗口透明阴影内边距（逻辑 px）。
const BAR_SHADOW_INSET: f32 = 8.0;
/// 控制条内壳外圆角（逻辑 px，与卡片圆角一致）。
pub const BAR_OUTER_RADIUS: f32 = 14.0;
/// 控制条内边距（逻辑 px）。
const BAR_INNER_PAD: f32 = 6.0;

const BAR_READY_W_ZH: f32 = 696.0;
const BAR_READY_W_EN: f32 = 744.0;
const BAR_READY_H: f32 = 60.0;
const BAR_READY_H_HINT: f32 = 86.0;

const BAR_RECORDING_W_ZH: f32 = 436.0;
const BAR_RECORDING_W_EN: f32 = 468.0;
const BAR_RECORDING_H: f32 = 58.0;

const BAR_ENCODING_W: f32 = 340.0;
const BAR_ENCODING_H: f32 = 58.0;

const DONE_TOAST_W_ZH: f32 = 540.0;
const DONE_TOAST_W_EN: f32 = 580.0;
const DONE_TOAST_H: f32 = 72.0;
const DONE_TOAST_SHADOW_INSET: f32 = 12.0;
const DONE_TOAST_BOTTOM_MARGIN: f32 = 24.0;
const DONE_TOAST_DURATION_MS: u64 = 4500;
const DONE_TOAST_TICK_MS: u64 = 150;

/// 录制态柔和暖红（严格满足 R >= B 无冷蓝偏移）。
pub const RECORD_RED_DARK: u32 = 0xf0655d;
pub const RECORD_RED_LIGHT: u32 = 0xd63b36;
/// 选区就绪态暖橙边框色（与截图编辑器选区高亮一致）。
pub const READY_ORANGE_RGB: u32 = 0xf1824c;
/// 暂停态暖琥珀边框色（R >= B）。
pub const PAUSED_AMBER_RGB: u32 = 0xf2b149;

/// 录屏覆盖层单例状态机相位。
#[derive(Clone, Debug, PartialEq)]
pub enum RecordingPhase {
    Idle,
    Ready {
        region: ScreenRect,
        fps: u8,
        scale_pct: u8,
        capture_cursor: bool,
        mp4_hint: bool,
    },
    Recording {
        region: ScreenRect,
        fps: u8,
        scale_pct: u8,
        capture_cursor: bool,
        snapshot: RecordSnapshot,
        dash_phase: u32,
    },
    Encoding {
        region: ScreenRect,
        progress: f32,
    },
}

impl RecordingPhase {
    pub fn is_active(&self) -> bool {
        !matches!(self, Self::Idle)
    }

    pub fn is_backend_active(&self) -> bool {
        matches!(self, Self::Recording { .. } | Self::Encoding { .. })
    }

    pub fn enter_ready(
        &mut self,
        region: ScreenRect,
        fps: u8,
        scale_pct: u8,
        capture_cursor: bool,
    ) -> bool {
        if self.is_active() {
            return false;
        }
        *self = Self::Ready {
            region,
            fps,
            scale_pct,
            capture_cursor,
            mp4_hint: false,
        };
        true
    }

    pub fn start_recording(&mut self) -> Option<(ScreenRect, u8, u8, bool)> {
        let Self::Ready {
            region,
            fps,
            scale_pct,
            capture_cursor,
            ..
        } = *self
        else {
            return None;
        };
        *self = Self::Recording {
            region,
            fps,
            scale_pct,
            capture_cursor,
            snapshot: RecordSnapshot {
                elapsed_ms: 0,
                frames: 0,
                paused: false,
                estimated_bytes: 0,
                encoding_progress: None,
            },
            dash_phase: 0,
        };
        Some((region, fps, scale_pct, capture_cursor))
    }

    pub fn apply_tick(&mut self, snapshot: RecordSnapshot) -> bool {
        match self {
            Self::Recording {
                snapshot: cur,
                dash_phase,
                ..
            } => {
                *cur = snapshot;
                if !cur.paused {
                    *dash_phase = dash_phase.wrapping_add(1);
                }
                true
            }
            _ => false,
        }
    }

    pub fn enter_encoding(&mut self, progress: f32) -> bool {
        let clamped = progress.clamp(0.0, 1.0);
        match *self {
            Self::Recording { region, .. } => {
                *self = Self::Encoding {
                    region,
                    progress: clamped,
                };
                true
            }
            Self::Encoding {
                progress: ref mut cur,
                ..
            } => {
                *cur = clamped.max(*cur);
                true
            }
            Self::Idle | Self::Ready { .. } => false,
        }
    }

    pub fn reset_idle(&mut self) {
        *self = Self::Idle;
    }
}

/// 纯函数：计算隐身边框窗口的物理像素矩形，精准外扩 `border_phys` 像素，绝不侵占选区内容。
pub fn compute_recording_frame_rect(region: ScreenRect, border_phys: i32) -> ScreenRect {
    let b = border_phys.max(1);
    let pad = (b as u32).saturating_mul(2);
    ScreenRect {
        x: region.x.saturating_sub(b),
        y: region.y.saturating_sub(b),
        width: region.width.max(1).saturating_add(pad),
        height: region.height.max(1).saturating_add(pad),
    }
}

/// 纯函数：计算框外迷你控制条的精确物理像素矩形。
/// - 水平优先相对选区居中，并安全钳位在屏幕工作区内；
/// - 垂直优先放在选区正下方留 `10px` 间距，下方越界时翻转至选区正上方，再不足时安全钳位在工作区内；
/// - 完整支持多屏异 DPI 与左侧/上方副屏负坐标。
pub fn compute_recording_bar_rect(
    region: ScreenRect,
    work: ScreenRect,
    bar_logical_w: f32,
    bar_logical_h: f32,
    scale: f32,
) -> ScreenRect {
    let s = scale.clamp(1.0, 4.0);
    let phys_w = ((bar_logical_w * s).round() as u32)
        .max(1)
        .min(work.width.max(1));
    let phys_h = ((bar_logical_h * s).round() as u32)
        .max(1)
        .min(work.height.max(1));
    let gap = (BAR_GAP_LOGICAL_PX * s).round() as i32;
    let margin = (8.0 * s).round() as i32;

    let work_right = work.x.saturating_add(work.width as i32);
    let work_bottom = work.y.saturating_add(work.height as i32);

    let min_x = work.x.saturating_add(margin);
    let max_x = work_right.saturating_sub(phys_w as i32 + margin);
    let region_center_x = region.x.saturating_add((region.width as i32) / 2);
    let desired_x = region_center_x.saturating_sub((phys_w as i32) / 2);
    let mut x = if min_x <= max_x {
        desired_x.clamp(min_x, max_x)
    } else {
        work.x
            .saturating_add(((work.width as i32 - phys_w as i32) / 2).max(0))
    };

    let below_y = region
        .y
        .saturating_add(region.height as i32)
        .saturating_add(gap);
    let above_y = region.y.saturating_sub(gap).saturating_sub(phys_h as i32);

    let max_y = work_bottom.saturating_sub(phys_h as i32);
    let y = if below_y.saturating_add(phys_h as i32) <= work_bottom {
        below_y.max(work.y)
    } else if above_y >= work.y {
        above_y.min(max_y.max(work.y))
    } else if let Some(side) = [
        region
            .x
            .saturating_add(region.width as i32)
            .saturating_add(gap),
        region.x.saturating_sub(gap).saturating_sub(phys_w as i32),
    ]
    .into_iter()
    .find(|&left| left >= work.x && left.saturating_add(phys_w as i32) <= work_right)
    {
        x = side;
        region
            .y
            .saturating_add(region.height as i32 / 2)
            .saturating_sub(phys_h as i32 / 2)
            .clamp(work.y, max_y.max(work.y))
    } else {
        let fallback = work_bottom
            .saturating_sub(phys_h as i32)
            .saturating_sub(margin);
        fallback.clamp(work.y, max_y.max(work.y))
    };

    ScreenRect {
        x,
        y,
        width: phys_w,
        height: phys_h,
    }
}

/// 纯函数：计算 1A 极简结果轻条在屏幕底部居中的物理像素矩形。
pub fn compute_done_toast_rect(work: ScreenRect, logical_w: f32, scale: f32) -> ScreenRect {
    let s = scale.clamp(1.0, 4.0);
    let phys_w = ((logical_w * s).round() as u32)
        .max(1)
        .min(work.width.max(1));
    let phys_h = ((DONE_TOAST_H * s).round() as u32)
        .max(1)
        .min(work.height.max(1));
    let margin_x = (8.0 * s).round() as i32;
    let margin_bottom = (DONE_TOAST_BOTTOM_MARGIN * s).round() as i32;

    let max_x = work.x.saturating_add(work.width as i32 - phys_w as i32);
    let max_y = work.y.saturating_add(work.height as i32 - phys_h as i32);
    let centered_x = work
        .x
        .saturating_add(((work.width as i32 - phys_w as i32) / 2).max(0));
    let target_y = work
        .y
        .saturating_add(work.height as i32 - phys_h as i32 - margin_bottom);

    let x = centered_x.clamp(
        work.x.saturating_add(margin_x).min(max_x),
        max_x.max(work.x),
    );
    let y = target_y.clamp(work.y, max_y.max(work.y));
    ScreenRect {
        x,
        y,
        width: phys_w,
        height: phys_h,
    }
}

/// 格式化录制活跃计时为 `MM:SS`。
pub fn format_elapsed_mmss(elapsed_ms: u64) -> String {
    let total_secs = elapsed_ms / 1000;
    let mins = total_secs / 60;
    let secs = total_secs % 60;
    format!("{mins:02}:{secs:02}")
}

/// 格式化结果轻条中的短时长（例如 `4.2s` / `1m 02s`）。
pub fn format_duration_short(duration_ms: u64, en: bool) -> String {
    if duration_ms < 60_000 {
        let secs = (duration_ms as f64 / 1000.0).max(0.1);
        if en {
            format!("{secs:.1}s")
        } else {
            format!("{secs:.1} 秒")
        }
    } else {
        let total = duration_ms / 1000;
        let m = total / 60;
        let s = total % 60;
        if en {
            format!("{m}m {s:02}s")
        } else {
            format!("{m} 分 {s:02} 秒")
        }
    }
}

/// 格式化 1A 极简结果轻条主文案。
pub fn format_recording_done_message(output: &RecordOutput, en: bool) -> String {
    let size = format_bytes(output.bytes);
    let dur = format_duration_short(output.duration_ms, en);
    if en {
        format!("GIF copied ({size} · {dur}) — Ctrl+V to paste")
    } else {
        format!("已生成并复制 GIF（{size} · {dur}）— Ctrl+V 即可发送")
    }
}

/// 控制条嵌套按钮圆角（遵循 `docs/ui-design.md` §5.2.1）。
pub fn bar_button_radius(button_height: f32) -> f32 {
    // 父容器外圆角 BAR_OUTER_RADIUS(14)、内描边 1px + 内边距 6px => d = 7px
    nested_corner_radius(
        BAR_OUTER_RADIUS,
        CONTROL,
        1.0 + BAR_INNER_PAD,
        button_height,
    )
}

fn record_red(dark: bool) -> Rgba {
    rgb(if dark {
        RECORD_RED_DARK
    } else {
        RECORD_RED_LIGHT
    })
}

fn bar_logical_size(phase: &RecordingPhase, en: bool) -> (f32, f32) {
    match phase {
        RecordingPhase::Ready { mp4_hint, .. } => {
            let w = if en { BAR_READY_W_EN } else { BAR_READY_W_ZH };
            let h = if *mp4_hint {
                BAR_READY_H_HINT
            } else {
                BAR_READY_H
            };
            (w, h)
        }
        RecordingPhase::Recording { .. } => {
            let w = if en {
                BAR_RECORDING_W_EN
            } else {
                BAR_RECORDING_W_ZH
            };
            (w, BAR_RECORDING_H)
        }
        RecordingPhase::Encoding { .. } => (BAR_ENCODING_W, BAR_ENCODING_H),
        RecordingPhase::Idle => (BAR_ENCODING_W, BAR_ENCODING_H),
    }
}

struct OverlaySession {
    phase: RecordingPhase,
    frame_window: Option<WindowHandle<Root>>,
    frame_view: Option<Entity<RecordingFrameView>>,
    bar_window: Option<WindowHandle<Root>>,
    bar_view: Option<Entity<RecordingBarView>>,
    done_window: Option<(u64, WindowHandle<Root>)>,
    done_seq: u64,
    done_timer: Option<Task<()>>,
    cancelling: bool,
    actions: Option<Sender<Action>>,
    settings: GpuiSettings,
    dark: bool,
    en: bool,
}

impl Default for OverlaySession {
    fn default() -> Self {
        Self {
            phase: RecordingPhase::Idle,
            frame_window: None,
            frame_view: None,
            bar_window: None,
            bar_view: None,
            done_window: None,
            done_seq: 0,
            done_timer: None,
            cancelling: false,
            actions: None,
            settings: GpuiSettings::default(),
            dark: true,
            en: false,
        }
    }
}

thread_local! {
    static SESSION: RefCell<OverlaySession> = RefCell::new(OverlaySession::default());
}

/// 当前是否处于录屏就绪、录制中或编码中（用于阻止重复启动或快捷键重入）。
pub fn is_active() -> bool {
    SESSION.with(|s| {
        let st = s.borrow();
        st.cancelling || st.phase.is_active()
    })
}

/// 当前是否正处于实际录制中（`RecordingPhase::Recording`）。
pub fn is_recording() -> bool {
    SESSION.with(|s| matches!(s.borrow().phase, RecordingPhase::Recording { .. }))
}

/// 极端异常兜底：当控制条句柄缺失或失效时，取消后台录屏（若活跃）并重置状态机回 `Idle`，返回待关闭的残留窗口句柄。
fn recover_missing_bar() -> (Option<WindowHandle<Root>>, Option<WindowHandle<Root>>) {
    SESSION.with(|s| {
        let mut st = s.borrow_mut();
        if st.phase.is_backend_active()
            && let Some(tx) = st.actions.as_ref()
        {
            let _ = tx.send(Action::CancelGifRecording);
        }
        st.cancelling = false;
        st.phase.reset_idle();
        st.frame_view = None;
        st.bar_view = None;
        (st.frame_window.take(), st.bar_window.take())
    })
}

/// 若控制条窗口存在，调用 `native::bring_to_front` 将其拉回最前并返回 `true`；
/// 若异常丢失控制条窗口句柄或窗口已失效，则自动安全清理并重置回 `Idle` 返回 `false`（防止永久卡死）。
pub fn focus_bar(cx: &mut App) -> bool {
    let bar = SESSION.with(|s| s.borrow().bar_window);
    if let Some(h) = bar
        && h.update(cx, |_, window, _| native::bring_to_front(window))
            .is_ok()
    {
        return true;
    }
    let (frame, stale_bar) = recover_missing_bar();
    if let Some(h) = frame {
        let _ = h.update(cx, |_, w, _| w.remove_window());
    }
    if let Some(h) = stale_bar {
        let _ = h.update(cx, |_, w, _| w.remove_window());
    }
    native::refresh_dock();
    false
}

/// 外部入口（如托盘菜单）停止并保存录屏：仅在 `Recording` 态发送 `Action::StopGifRecording` 并切入编码态。
pub fn stop_from_external(cx: &mut App) {
    let sent = SESSION.with(|s| {
        let st = s.borrow();
        if !matches!(st.phase, RecordingPhase::Recording { .. }) {
            return false;
        }
        st.actions
            .as_ref()
            .is_some_and(|tx| tx.send(Action::StopGifRecording).is_ok())
    });
    if sent {
        on_encoding(0.0, cx);
    }
}

/// 外部入口（如托盘菜单或应用退出）在任意活跃录屏态取消并关闭录屏窗口：
/// - `Ready` 态直接关窗并重置回 `Idle`；
/// - `Recording` / `Encoding` 态走 `cancel_windows(cx)` 通知后台中止并清理。
pub fn cancel_from_external(cx: &mut App) {
    let kind = SESSION.with(|s| {
        let st = s.borrow();
        if st.phase.is_backend_active() {
            2
        } else if st.phase.is_active() || st.cancelling {
            1
        } else {
            0
        }
    });
    match kind {
        2 => cancel_windows(cx),
        1 => {
            SESSION.with(|s| s.borrow_mut().cancelling = false);
            close_recording_windows(cx);
        }
        _ => {}
    }
}

/// 只同步语言与主题。就绪态的草稿由 open_ready 初始化，旧保存回执不能覆盖连续点击的基线。
pub fn sync_settings(settings: &GpuiSettings, dark: bool) {
    SESSION.with(|s| {
        let mut st = s.borrow_mut();
        st.en = settings.is_english();
        st.dark = dark;
    });
}

/// `main.rs` 的 `on_window_closed` 退出守卫：
/// 匹配边框窗、控制条窗或结果轻条窗时清理句柄并返回 `true`（绝不退出主进程）。
/// 若用户在录制/编码途中意外强关控制条窗，自动发送 `Action::CancelGifRecording` 并同步销毁残留边框窗。
pub fn clear_if_recording_window(id: WindowId, cx: &mut App) -> bool {
    let (matched, unexpected) = SESSION.with(|s| {
        let mut st = s.borrow_mut();
        if st.done_window.is_some_and(|(_, h)| h.window_id() == id) {
            st.done_timer = None;
            st.done_window = None;
            return (true, false);
        }
        let bar = st.bar_window.is_some_and(|h| h.window_id() == id);
        let frame = st.frame_window.is_some_and(|h| h.window_id() == id);
        if bar {
            st.bar_window = None;
        }
        if frame {
            st.frame_window = None;
        }
        (bar || frame, (bar || frame) && st.phase.is_active())
    });
    if unexpected {
        cancel_windows(cx);
    }
    matched
}

// 关闭句柄先从注册表取出，所以程序主动关闭不会再次取消。后台确认前阻止再次截图。
fn cancel_windows(cx: &mut App) {
    SESSION.with(|s| {
        let mut st = s.borrow_mut();
        if st.phase.is_backend_active() {
            st.cancelling = st
                .actions
                .as_ref()
                .is_some_and(|tx| tx.send(Action::CancelGifRecording).is_ok());
        }
    });
    close_recording_windows(cx);
}

/// 关闭隐身边框窗（进入编码态或结束录屏时调用）。
fn close_frame_window(cx: &mut App) {
    let handle = SESSION.with(|s| {
        let mut st = s.borrow_mut();
        st.frame_view = None;
        st.frame_window.take()
    });
    if let Some(h) = handle {
        let _ = h.update(cx, |_, w, _| w.remove_window());
    }
}

/// 关闭边框窗与控制条窗并重置状态机至 `Idle`。
fn close_recording_windows(cx: &mut App) {
    let (frame, bar) = SESSION.with(|s| {
        let mut st = s.borrow_mut();
        st.phase.reset_idle();
        st.frame_view = None;
        st.bar_view = None;
        (st.frame_window.take(), st.bar_window.take())
    });
    if let Some(h) = frame {
        let _ = h.update(cx, |_, w, _| w.remove_window());
    }
    if let Some(h) = bar {
        let _ = h.update(cx, |_, w, _| w.remove_window());
    }
    native::refresh_dock();
}

fn dismiss_done_toast(cx: &mut App) {
    let handle = SESSION.with(|s| {
        let mut st = s.borrow_mut();
        st.done_seq = st.done_seq.wrapping_add(1).max(1);
        st.done_timer = None;
        st.done_window.take().map(|(_, h)| h)
    });
    if let Some(h) = handle {
        let _ = h.update(cx, |_, w, _| w.remove_window());
    }
}

fn persist_recording_settings(actions: &Sender<Action>, mutate: impl FnOnce(&mut GpuiSettings)) {
    SESSION.with(|s| {
        let mut st = s.borrow_mut();
        let base = st.settings.clone();
        mutate(&mut st.settings);
        // 0 表示无需设置窗口确认，避免与该窗口的写入序号冲突。
        let _ = actions.send(Action::SaveSettings(
            Box::new((base, st.settings.clone())),
            0,
        ));
    });
}

fn notify_frame_and_bar(cx: &mut App) {
    let (frame_view, bar_view, bar_win, phase, en) = SESSION.with(|s| {
        let st = s.borrow();
        (
            st.frame_view.clone(),
            st.bar_view.clone(),
            st.bar_window,
            st.phase.clone(),
            st.en,
        )
    });
    if let Some(fv) = frame_view {
        fv.update(cx, |view, cx| {
            view.phase = phase.clone();
            cx.notify();
        });
    }
    if let Some(bv) = bar_view {
        bv.update(cx, |view, cx| {
            view.phase = phase.clone();
            cx.notify();
        });
    }
    if let Some(bw) = bar_win {
        let region = match phase {
            RecordingPhase::Ready { region, .. }
            | RecordingPhase::Recording { region, .. }
            | RecordingPhase::Encoding { region, .. } => Some(region),
            RecordingPhase::Idle => None,
        };
        if let Some(region) = region {
            let (bw_log, bh_log) = bar_logical_size(&phase, en);
            let center_x = region.x.saturating_add(region.width as i32 / 2);
            let center_y = region.y.saturating_add(region.height as i32 / 2);
            let (work, dpi) = native::monitor_work_area_for_point(center_x, center_y);
            let next_rect = compute_recording_bar_rect(region, work, bw_log, bh_log, dpi);
            let _ = bw.update(cx, |_, window, _| {
                native::schedule_recording_bar_bounds(window, next_rect);
            });
        }
    }
}

/// 从截图编辑器进入录屏就绪态：打开点击穿透隐身细框 + 框外迷你控制条。
/// 返回 `false` 表示当前已有录屏会话在进行中。
pub fn open_ready(
    actions: Sender<Action>,
    region: ScreenRect,
    settings: GpuiSettings,
    dark: bool,
    en: bool,
    cx: &mut App,
) -> bool {
    if crate::scroll_overlay::is_active() {
        return false;
    }
    let fps = settings.record_fps;
    let scale_pct = settings.record_scale_pct;
    let capture_cursor = settings.record_cursor;

    let entered = SESSION.with(|s| {
        let mut st = s.borrow_mut();
        if st.cancelling || !st.phase.enter_ready(region, fps, scale_pct, capture_cursor) {
            return false;
        }
        st.actions = Some(actions.clone());
        st.settings = settings;
        st.dark = dark;
        st.en = en;
        true
    });
    if !entered {
        return false;
    }

    dismiss_done_toast(cx);
    toast_window::dismiss_active_toast(cx);

    let center_x = region.x.saturating_add(region.width as i32 / 2);
    let center_y = region.y.saturating_add(region.height as i32 / 2);
    let (work, dpi) = native::monitor_work_area_for_point(center_x, center_y);
    let scale = dpi.clamp(1.0, 4.0);
    let border_phys = (FRAME_BORDER_LOGICAL_PX * scale).round().max(3.0) as i32;
    let frame_rect = compute_recording_frame_rect(region, border_phys);

    let phase_snapshot = SESSION.with(|s| s.borrow().phase.clone());
    let (bar_w_log, bar_h_log) = bar_logical_size(&phase_snapshot, en);
    let bar_rect = compute_recording_bar_rect(region, work, bar_w_log, bar_h_log, scale);

    // 1. 打开点击穿透隐身细边框窗
    let frame_bounds = Bounds::new(
        point(
            px(frame_rect.x as f32 / scale),
            px(frame_rect.y as f32 / scale),
        ),
        size(
            px(frame_rect.width as f32 / scale),
            px(frame_rect.height as f32 / scale),
        ),
    );
    let frame_phase = phase_snapshot.clone();
    let frame_task = cx.open_window(
        WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(frame_bounds)),
            titlebar: None,
            kind: WindowKind::PopUp,
            is_resizable: false,
            is_minimizable: false,
            is_movable: false,
            show: false,
            focus: false,
            window_background: WindowBackgroundAppearance::Transparent,
            ..Default::default()
        },
        move |window, cx| {
            window.set_window_title("Orava · Recording Frame");
            if !SESSION.with(|s| s.borrow().phase.is_active()) {
                window.remove_window();
            } else if !native::configure_recording_frame_window(window, frame_rect, border_phys) {
                window.remove_window();
                cx.defer(move |cx| {
                    if is_active() {
                        cancel_windows(cx);
                        toast_window::show_global_toast(
                            if en {
                                "Could not initialize recording controls"
                            } else {
                                "录屏窗口初始化失败"
                            },
                            true,
                            dark,
                            cx,
                        );
                    }
                });
            }
            let view = cx.new(|_| RecordingFrameView {
                phase: frame_phase,
                dark,
            });
            let view_clone = view.clone();
            SESSION.with(|s| {
                let mut st = s.borrow_mut();
                st.frame_window = window.window_handle().downcast::<Root>();
                st.frame_view = Some(view_clone);
            });
            cx.new(|cx| Root::new(view, window, cx).bg(transparent_black()))
        },
    );

    // 2. 打开框外隐身迷你控制条窗
    let bar_bounds = Bounds::new(
        point(px(bar_rect.x as f32 / scale), px(bar_rect.y as f32 / scale)),
        size(px(bar_w_log), px(bar_h_log)),
    );
    let bar_phase = phase_snapshot;
    let bar_actions = actions;
    let bar_task = cx.open_window(
        WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bar_bounds)),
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
            window.set_window_title("Orava · Recording Controls");
            if !SESSION.with(|s| s.borrow().phase.is_active()) {
                window.remove_window();
            } else if !native::configure_recording_bar_window(window, bar_rect) {
                window.remove_window();
                cx.defer(move |cx| {
                    if is_active() {
                        cancel_windows(cx);
                        toast_window::show_global_toast(
                            if en {
                                "Could not initialize recording controls"
                            } else {
                                "录屏窗口初始化失败"
                            },
                            true,
                            dark,
                            cx,
                        );
                    }
                });
            }
            let view =
                cx.new(|cx| RecordingBarView::new(bar_actions, bar_phase, dark, en, window, cx));
            let view_clone = view.clone();
            SESSION.with(|s| {
                let mut st = s.borrow_mut();
                st.bar_window = window.window_handle().downcast::<Root>();
                st.bar_view = Some(view_clone);
            });
            cx.new(|cx| Root::new(view, window, cx).bg(transparent_black()))
        },
    );

    cx.spawn(async move |cx| {
        let frame = frame_task.await;
        let bar = bar_task.await;
        if frame.is_err() || bar.is_err() {
            cx.update(|cx| {
                cancel_windows(cx);
                toast_window::show_global_toast(
                    if en {
                        "Could not open recording controls"
                    } else {
                        "无法打开录屏窗口"
                    },
                    true,
                    dark,
                    cx,
                );
            });
        }
    })
    .detach();

    true
}

/// 收到后台 `Event::RecordingTick`：更新计时、帧数、估算体积与边框状态。
pub fn on_tick(snapshot: RecordSnapshot, cx: &mut App) {
    let changed = SESSION.with(|s| s.borrow_mut().phase.apply_tick(snapshot));
    if changed {
        let (frame_view, bar_view, phase) = SESSION.with(|s| {
            let st = s.borrow();
            (st.frame_view.clone(), st.bar_view.clone(), st.phase.clone())
        });
        if let Some(fv) = frame_view {
            fv.update(cx, |view, cx| {
                view.phase = phase.clone();
                cx.notify();
            });
        }
        if let Some(bv) = bar_view {
            bv.update(cx, |view, cx| {
                view.phase = phase;
                cx.notify();
            });
        }
    }
}

/// 收到后台 `Event::RecordingEncoding`：立刻关闭边框窗，控制条切为编码进度条。
pub fn on_encoding(progress: f32, cx: &mut App) {
    let first_encoding = SESSION.with(|s| {
        let mut st = s.borrow_mut();
        let was_encoding = matches!(st.phase, RecordingPhase::Encoding { .. });
        let ok = st.phase.enter_encoding(progress);
        ok && !was_encoding
    });
    if first_encoding {
        close_frame_window(cx);
        notify_frame_and_bar(cx);
    } else {
        let (bar_view, phase) = SESSION.with(|s| {
            let st = s.borrow();
            (st.bar_view.clone(), st.phase.clone())
        });
        if let Some(bv) = bar_view {
            bv.update(cx, |view, cx| {
                view.phase = phase;
                cx.notify();
            });
        }
    }
}

/// 收到后台 `Event::RecordingFinished`：关闭边框与控制条，弹出 4.5 秒 1A 极简可交互结果轻条。
pub fn on_finished(
    output: RecordOutput,
    copied: bool,
    actions: Sender<Action>,
    dark: bool,
    en: bool,
    cx: &mut App,
) {
    let cancelled = SESSION.with(|s| std::mem::take(&mut s.borrow_mut().cancelling));
    close_recording_windows(cx);
    if !cancelled {
        show_done_toast(output, copied, actions, dark, en, cx);
    }
}

/// 收到后台 `Event::RecordingFailed`：关闭边框与控制条，并弹出错误轻提示。
pub fn on_failed(msg: String, dark: bool, _en: bool, cx: &mut App) {
    let cancelled = SESSION.with(|s| std::mem::take(&mut s.borrow_mut().cancelling));
    close_recording_windows(cx);
    if !cancelled {
        toast_window::show_global_toast(msg, true, dark, cx);
    }
}

/// 收到后台 `Event::RecordingCancelled`：静默清理边框与控制条。
pub fn on_cancelled(cx: &mut App) {
    SESSION.with(|s| s.borrow_mut().cancelling = false);
    close_recording_windows(cx);
}

fn show_done_toast(
    output: RecordOutput,
    copied: bool,
    actions: Sender<Action>,
    dark: bool,
    en: bool,
    cx: &mut App,
) {
    dismiss_done_toast(cx);
    let seq = SESSION.with(|s| {
        let mut st = s.borrow_mut();
        st.done_seq = st.done_seq.wrapping_add(1).max(1);
        st.done_seq
    });

    let logical_w = if en { DONE_TOAST_W_EN } else { DONE_TOAST_W_ZH };
    let (cx_pos, cy_pos) = native::cursor_physical_pos();
    let (work, dpi) = native::monitor_work_area_for_point(cx_pos, cy_pos);
    let scale = dpi.clamp(1.0, 4.0);
    let phys_rect = compute_done_toast_rect(work, logical_w, scale);

    let bounds = Bounds::new(
        point(
            px(phys_rect.x as f32 / scale),
            px(phys_rect.y as f32 / scale),
        ),
        size(px(logical_w), px(DONE_TOAST_H)),
    );
    let message: SharedString = if copied {
        format_recording_done_message(&output, en).into()
    } else if en {
        "GIF saved · Copy failed".into()
    } else {
        "GIF 已保存，复制失败".into()
    };
    let file_path = output.path.clone();

    let task = cx.open_window(
        WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            titlebar: None,
            kind: WindowKind::PopUp,
            is_resizable: false,
            is_minimizable: false,
            is_movable: false,
            show: false,
            focus: false,
            window_background: WindowBackgroundAppearance::Transparent,
            ..Default::default()
        },
        move |window, cx| {
            let still_current = SESSION.with(|s| s.borrow().done_seq == seq);
            if still_current {
                window.set_window_title("Orava · Recording Saved");
                native::configure_recording_done_toast_window(window, phys_rect);
            } else {
                window.remove_window();
            }
            let view = cx.new(|_| RecordingDoneView {
                actions,
                file_path,
                message,
                dark,
                en,
            });
            cx.new(|cx| Root::new(view, window, cx).bg(transparent_black()))
        },
    );

    cx.spawn(async move |cx| {
        let Ok(handle) = task.await else {
            return;
        };
        let is_current = SESSION.with(|s| {
            let mut st = s.borrow_mut();
            if st.done_seq == seq {
                st.done_window = Some((seq, handle));
                true
            } else {
                false
            }
        });
        if !is_current {
            let _ = handle.update(cx, |_, w, _| w.remove_window());
            return;
        }

        let timer = cx.spawn(async move |cx| {
            // 4.5 秒倒计时：鼠标悬停在轻条上时暂停倒计时，移出后继续；关闭即立即退出循环（零残留定时器）。
            let mut remaining = DONE_TOAST_DURATION_MS;
            while remaining > 0 {
                cx.background_executor()
                    .timer(Duration::from_millis(DONE_TOAST_TICK_MS))
                    .await;
                let still_alive = SESSION.with(|s| {
                    s.borrow()
                        .done_window
                        .as_ref()
                        .is_some_and(|(id, _)| *id == seq)
                });
                if !still_alive {
                    return;
                }
                if !native::recording_done_hovered() {
                    remaining = remaining.saturating_sub(DONE_TOAST_TICK_MS);
                }
            }

            let to_close = SESSION.with(|s| {
                let mut st = s.borrow_mut();
                if st.done_window.as_ref().is_some_and(|(id, _)| *id == seq) {
                    if let Some(task) = st.done_timer.take() {
                        task.detach();
                    }
                    st.done_window.take().map(|(_, h)| h)
                } else {
                    None
                }
            });
            if let Some(h) = to_close {
                let _ = h.update(cx, |_, w, _| w.remove_window());
            }
        });
        SESSION.with(|s| s.borrow_mut().done_timer = Some(timer));
    })
    .detach();
}

// ---------------------------------------------------------------------------
// ① 选区隐身细边框视图（RecordingFrameView）
// ---------------------------------------------------------------------------

struct RecordingFrameView {
    phase: RecordingPhase,
    dark: bool,
}

impl Render for RecordingFrameView {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        let (border_col, dashed) = match &self.phase {
            RecordingPhase::Ready { .. } => (rgb(READY_ORANGE_RGB), false),
            RecordingPhase::Recording {
                snapshot,
                dash_phase,
                ..
            } => {
                if snapshot.paused {
                    (rgb(PAUSED_AMBER_RGB), false)
                } else {
                    let col =
                        if native::prefers_reduced_motion() || (dash_phase / 4).is_multiple_of(2) {
                            record_red(self.dark)
                        } else {
                            rgba(if self.dark { 0xf0655dcc } else { 0xd63b36cc })
                        };
                    (col, true)
                }
            }
            RecordingPhase::Encoding { .. } | RecordingPhase::Idle => {
                return div().size_full();
            }
        };

        let border_canvas = canvas(
            |_, _, _| {},
            move |bounds, _, window, _| {
                let sw = FRAME_BORDER_LOGICAL_PX;
                let half = sw * 0.5;
                let x0 = f32::from(bounds.origin.x) + half;
                let y0 = f32::from(bounds.origin.y) + half;
                let x1 = (f32::from(bounds.origin.x) + f32::from(bounds.size.width) - half).max(x0);
                let y1 =
                    (f32::from(bounds.origin.y) + f32::from(bounds.size.height) - half).max(y0);

                let mut pb = PathBuilder::stroke(px(sw));
                if dashed {
                    pb = pb.dash_array(&[px(8.0), px(5.0)]);
                }
                pb.move_to(point(px(x0), px(y0)));
                pb.line_to(point(px(x1), px(y0)));
                pb.line_to(point(px(x1), px(y1)));
                pb.line_to(point(px(x0), px(y1)));
                pb.close();
                if let Ok(path) = pb.build() {
                    window.paint_path(path, border_col);
                }
            },
        )
        .absolute()
        .inset_0();

        div().relative().size_full().child(border_canvas)
    }
}

// ---------------------------------------------------------------------------
// ② 框外迷你控制条视图（RecordingBarView）
// ---------------------------------------------------------------------------

struct RecordingBarView {
    actions: Sender<Action>,
    phase: RecordingPhase,
    dark: bool,
    en: bool,
    focus: FocusHandle,
}

impl RecordingBarView {
    fn new(
        actions: Sender<Action>,
        phase: RecordingPhase,
        dark: bool,
        en: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let focus = cx.focus_handle();
        focus.focus(window, cx);
        Self {
            actions,
            phase,
            dark,
            en,
            focus,
        }
    }

    fn handle_keystroke(&mut self, event: &KeyDownEvent, _w: &mut Window, cx: &mut Context<Self>) {
        let lower = event.keystroke.key.to_ascii_lowercase();
        let mods = event.keystroke.modifiers;
        if event.is_held || mods.shift || mods.control || mods.alt || mods.platform {
            return;
        }
        match &self.phase {
            RecordingPhase::Ready { .. } => {
                if lower == "enter" {
                    cx.stop_propagation();
                    self.start_recording(cx);
                } else if lower == "escape" {
                    cx.stop_propagation();
                    self.cancel_ready(cx);
                }
            }
            RecordingPhase::Recording { .. } => {
                if lower == "enter" {
                    cx.stop_propagation();
                    self.stop_recording(cx);
                } else if lower == "escape" {
                    cx.stop_propagation();
                    self.cancel_recording(cx);
                }
            }
            RecordingPhase::Encoding { .. } if lower == "escape" => {
                cx.stop_propagation();
                self.cancel_recording(cx);
            }
            RecordingPhase::Encoding { .. } | RecordingPhase::Idle => {}
        }
    }

    fn set_fps(&mut self, fps: u8, cx: &mut Context<Self>) {
        if let RecordingPhase::Ready { fps: ref mut f, .. } = self.phase {
            *f = fps;
        }
        SESSION.with(|s| {
            if let RecordingPhase::Ready { fps: ref mut f, .. } = s.borrow_mut().phase {
                *f = fps;
            }
        });
        persist_recording_settings(&self.actions, |s| s.record_fps = fps);
        cx.notify();
    }

    fn set_scale(&mut self, scale_pct: u8, cx: &mut Context<Self>) {
        if let RecordingPhase::Ready {
            scale_pct: ref mut sc,
            ..
        } = self.phase
        {
            *sc = scale_pct;
        }
        SESSION.with(|s| {
            if let RecordingPhase::Ready {
                scale_pct: ref mut sc,
                ..
            } = s.borrow_mut().phase
            {
                *sc = scale_pct;
            }
        });
        persist_recording_settings(&self.actions, |s| s.record_scale_pct = scale_pct);
        cx.notify();
    }

    fn toggle_cursor(&mut self, cx: &mut Context<Self>) {
        let mut next = true;
        if let RecordingPhase::Ready {
            capture_cursor: ref mut c,
            ..
        } = self.phase
        {
            *c = !*c;
            next = *c;
        }
        SESSION.with(|s| {
            if let RecordingPhase::Ready {
                capture_cursor: ref mut c,
                ..
            } = s.borrow_mut().phase
            {
                *c = next;
            }
        });
        persist_recording_settings(&self.actions, |s| s.record_cursor = next);
        cx.notify();
    }

    fn toggle_mp4_hint(&mut self, cx: &mut Context<Self>) {
        let mut next = false;
        if let RecordingPhase::Ready {
            mp4_hint: ref mut h,
            ..
        } = self.phase
        {
            *h = !*h;
            next = *h;
        }
        SESSION.with(|s| {
            if let RecordingPhase::Ready {
                mp4_hint: ref mut h,
                ..
            } = s.borrow_mut().phase
            {
                *h = next;
            }
        });
        cx.defer(notify_frame_and_bar);
    }

    fn start_recording(&mut self, cx: &mut Context<Self>) {
        let started = SESSION.with(|s| s.borrow_mut().phase.start_recording());
        let Some((region, fps, scale_pct, capture_cursor)) = started else {
            return;
        };
        let _ = self.actions.send(Action::StartGifRecording {
            region,
            fps,
            scale_pct,
            capture_cursor,
        });
        cx.defer(notify_frame_and_bar);
    }

    fn toggle_pause(&mut self, cx: &mut Context<Self>) {
        let paused = match &self.phase {
            RecordingPhase::Recording { snapshot, .. } => snapshot.paused,
            _ => return,
        };
        if paused {
            let _ = self.actions.send(Action::ResumeGifRecording);
        } else {
            let _ = self.actions.send(Action::PauseGifRecording);
        }
        cx.notify();
    }

    fn stop_recording(&mut self, cx: &mut Context<Self>) {
        if !matches!(self.phase, RecordingPhase::Recording { .. }) {
            return;
        }
        let _ = self.actions.send(Action::StopGifRecording);
        cx.defer(|cx| on_encoding(0., cx));
    }

    fn cancel_ready(&mut self, cx: &mut Context<Self>) {
        cx.defer(close_recording_windows);
    }

    fn cancel_recording(&mut self, cx: &mut Context<Self>) {
        cx.defer(cancel_windows);
    }
}

impl Render for RecordingBarView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = Palette::new(self.dark);
        let en = self.en;
        let outer_r = bar_button_radius(28.0);
        let btn_r = CONTROL;
        let segment_r = nested_corner_radius(outer_r, CONTROL, 2., 24.);
        let inner_r = nested_corner_radius(btn_r, CONTROL, 2., 24.);
        let red = record_red(self.dark);

        let divider = || div().w(px(1.)).h(px(16.)).mx(px(2.)).bg(p.line);

        let content: Div = match &self.phase {
            RecordingPhase::Ready {
                region,
                fps,
                scale_pct,
                capture_cursor,
                mp4_hint,
            } => {
                let (out_w, out_h) = compute_scaled_dimensions(
                    region.width,
                    region.height,
                    RecordScale::from_u8(*scale_pct),
                );
                let mp4_tip: SharedString = if en {
                    "MP4 / audio will unlock in a future version via on-demand FFmpeg".into()
                } else {
                    "MP4 / 音视频将在后续版本通过按需下载 FFmpeg 解锁".into()
                };
                let cur_fps = *fps;
                let cur_scale = *scale_pct;
                let cur_cursor = *capture_cursor;

                let mut top_row = div()
                    .w_full()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    // 格式胶囊：GIF（高亮） + MP4（灰态预留）
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(2.))
                            .p(px(2.))
                            .rounded(px(outer_r))
                            .bg(p.track)
                            .child(
                                div()
                                    .h(px(24.))
                                    .px(px(8.))
                                    .flex()
                                    .items_center()
                                    .rounded(px(segment_r))
                                    .bg(p.nav_active)
                                    .border_1()
                                    .border_color(p.brand)
                                    .font(code_font())
                                    .text_size(px(11.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(p.brand)
                                    .child("GIF"),
                            )
                            .child(
                                div()
                                    .id("rec-mp4-pill")
                                    .h(px(24.))
                                    .px(px(7.))
                                    .flex()
                                    .items_center()
                                    .rounded(px(segment_r))
                                    .font(code_font())
                                    .text_size(px(11.))
                                    .text_color(p.muted)
                                    .opacity(0.62)
                                    .cursor_pointer()
                                    .hover(move |s| s.opacity(0.9))
                                    .tooltip(move |w, cx| {
                                        Tooltip::new(mp4_tip.clone()).build(w, cx)
                                    })
                                    .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                        cx.stop_propagation()
                                    })
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.toggle_mp4_hint(cx);
                                    }))
                                    .child("MP4"),
                            ),
                    )
                    .child(divider())
                    // 帧率分段切换：10 / 12 / 15 fps
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(2.))
                            .p(px(2.))
                            .rounded(px(btn_r))
                            .bg(p.track)
                            .children(ALLOWED_RECORD_FPS.into_iter().map(|val| {
                                let active = cur_fps == val;
                                div()
                                    .id(("rec-fps", val as usize))
                                    .h(px(24.))
                                    .px(px(7.))
                                    .flex()
                                    .items_center()
                                    .rounded(px(inner_r))
                                    .font(code_font())
                                    .text_size(px(11.))
                                    .font_weight(if active {
                                        FontWeight::SEMIBOLD
                                    } else {
                                        FontWeight::NORMAL
                                    })
                                    .text_color(if active { p.brand } else { p.muted })
                                    .when(active, |v| v.bg(p.card).border_1().border_color(p.line))
                                    .cursor_pointer()
                                    .hover(move |s| s.text_color(p.ink))
                                    .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                        cx.stop_propagation()
                                    })
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.set_fps(val, cx);
                                    }))
                                    .child(format!("{val}fps"))
                            })),
                    )
                    .child(divider())
                    // 缩放分段切换：100% / 75% + 实时输出尺寸
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(4.))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(2.))
                                    .p(px(2.))
                                    .rounded(px(btn_r))
                                    .bg(p.track)
                                    .children(ALLOWED_RECORD_SCALE_PCT.into_iter().rev().map(
                                        |val| {
                                            let active = cur_scale == val;
                                            div()
                                                .id(("rec-scale", val as usize))
                                                .h(px(24.))
                                                .px(px(6.))
                                                .flex()
                                                .items_center()
                                                .rounded(px(inner_r))
                                                .font(code_font())
                                                .text_size(px(11.))
                                                .font_weight(if active {
                                                    FontWeight::SEMIBOLD
                                                } else {
                                                    FontWeight::NORMAL
                                                })
                                                .text_color(if active { p.brand } else { p.muted })
                                                .when(active, |v| {
                                                    v.bg(p.card).border_1().border_color(p.line)
                                                })
                                                .cursor_pointer()
                                                .hover(move |s| s.text_color(p.ink))
                                                .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                                    cx.stop_propagation()
                                                })
                                                .on_click(cx.listener(move |this, _, _, cx| {
                                                    this.set_scale(val, cx);
                                                }))
                                                .child(format!("{val}%"))
                                        },
                                    )),
                            )
                            .child(
                                div()
                                    .font(code_font())
                                    .text_size(px(10.5))
                                    .text_color(p.muted)
                                    .whitespace_nowrap()
                                    .child(format!("{out_w}×{out_h}")),
                            ),
                    )
                    .child(divider())
                    // 光标开关
                    .child(
                        div()
                            .id("rec-cursor-toggle")
                            .h(px(28.))
                            .px(px(8.))
                            .flex()
                            .items_center()
                            .rounded(px(btn_r))
                            .bg(if cur_cursor { p.nav_active } else { p.track })
                            .border_1()
                            .border_color(if cur_cursor { p.brand } else { p.line })
                            .text_size(px(11.5))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(if cur_cursor { p.brand } else { p.muted })
                            .cursor_pointer()
                            .whitespace_nowrap()
                            .hover(move |s| s.bg(p.hover))
                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                            .on_click(cx.listener(|this, _, _, cx| this.toggle_cursor(cx)))
                            .child(if cur_cursor {
                                if en { "Cursor ✓" } else { "光标 ✓" }
                            } else if en {
                                "No cursor"
                            } else {
                                "不录光标"
                            }),
                    )
                    .child(div().flex_1())
                    // 开始录制 (Enter)
                    .child(
                        div()
                            .id("rec-start-btn")
                            .h(px(28.))
                            .px(px(10.))
                            .flex()
                            .items_center()
                            .gap(px(5.))
                            .rounded(px(btn_r))
                            .bg(red)
                            .text_size(px(12.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(0xffffff))
                            .cursor_pointer()
                            .whitespace_nowrap()
                            .hover(|s| s.opacity(0.92))
                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                            .on_click(cx.listener(|this, _, _, cx| this.start_recording(cx)))
                            .child(
                                svg()
                                    .data(RECORD_CIRCLE)
                                    .size(px(14.))
                                    .text_color(rgb(0xffffff)),
                            )
                            .child(if en { "Record" } else { "开始录制" }),
                    )
                    // 取消 (Esc)
                    .child(
                        div()
                            .id("rec-cancel-ready")
                            .h(px(28.))
                            .px(px(8.))
                            .flex()
                            .items_center()
                            .rounded(px(outer_r))
                            .bg(p.track)
                            .text_size(px(11.5))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(p.muted)
                            .cursor_pointer()
                            .whitespace_nowrap()
                            .hover(move |s| s.bg(p.hover).text_color(p.danger))
                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                            .on_click(cx.listener(|this, _, _, cx| this.cancel_ready(cx)))
                            .child(if en { "Cancel" } else { "取消" }),
                    );

                if *mp4_hint {
                    top_row = div()
                        .w_full()
                        .flex()
                        .flex_col()
                        .gap(px(5.))
                        .child(top_row)
                        .child(
                        div()
                            .w_full()
                            .px(px(6.))
                            .py(px(3.))
                            .rounded(px(6.))
                            .bg(p.track)
                            .text_size(px(11.))
                            .text_color(p.muted)
                            .child(if en {
                                "MP4 / audio will unlock in a future version via on-demand FFmpeg."
                            } else {
                                "MP4 / 音视频将在后续版本通过按需下载 FFmpeg 解锁"
                            }),
                    );
                }
                top_row
            }
            RecordingPhase::Recording { snapshot, .. } => {
                let paused = snapshot.paused;
                let near_limit = snapshot.elapsed_ms
                    >= (MAX_RECORD_DURATION_SECS.saturating_sub(10) as u64) * 1000;
                let timer_text = format_elapsed_mmss(snapshot.elapsed_ms);
                let stats_text = if en {
                    format!(
                        "{}f · {}",
                        snapshot.frames,
                        format_bytes(snapshot.estimated_bytes)
                    )
                } else {
                    format!(
                        "{} 帧 · {}",
                        snapshot.frames,
                        format_bytes(snapshot.estimated_bytes)
                    )
                };
                let dot_col = if paused { rgb(PAUSED_AMBER_RGB) } else { red };
                let timer_col = if near_limit {
                    red
                } else if paused {
                    p.warning
                } else {
                    p.ink
                };

                div()
                    .w_full()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(
                        div()
                            .flex_none()
                            .size(px(9.))
                            .rounded_full()
                            .bg(dot_col)
                            .when(
                                !paused
                                    && !native::prefers_reduced_motion()
                                    && snapshot.elapsed_ms / 500 % 2 == 1,
                                |v| v.opacity(0.45),
                            ),
                    )
                    .child(
                        div()
                            .font(code_font())
                            .text_size(px(13.))
                            .font_weight(FontWeight::BOLD)
                            .text_color(timer_col)
                            .whitespace_nowrap()
                            .child(timer_text),
                    )
                    .child(
                        div()
                            .font(code_font())
                            .text_size(px(11.))
                            .text_color(p.muted)
                            .whitespace_nowrap()
                            .child(stats_text),
                    )
                    .child(div().flex_1())
                    // 暂停 / 继续
                    .child(
                        div()
                            .id("rec-pause-btn")
                            .h(px(28.))
                            .px(px(9.))
                            .flex()
                            .items_center()
                            .gap(px(4.))
                            .rounded(px(btn_r))
                            .bg(p.track)
                            .border_1()
                            .border_color(p.line)
                            .text_size(px(11.5))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(p.ink)
                            .cursor_pointer()
                            .whitespace_nowrap()
                            .hover(move |s| s.bg(p.hover))
                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                            .on_click(cx.listener(|this, _, _, cx| this.toggle_pause(cx)))
                            .child(svg().data(PAUSE).size(px(13.)).text_color(p.ink))
                            .child(if paused {
                                if en { "Resume" } else { "继续" }
                            } else if en {
                                "Pause"
                            } else {
                                "暂停"
                            }),
                    )
                    // ■ 停止并生成 GIF
                    .child(
                        div()
                            .id("rec-stop-btn")
                            .h(px(28.))
                            .px(px(10.))
                            .flex()
                            .items_center()
                            .gap(px(5.))
                            .rounded(px(btn_r))
                            .bg(red)
                            .text_size(px(12.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(0xffffff))
                            .cursor_pointer()
                            .whitespace_nowrap()
                            .hover(|s| s.opacity(0.92))
                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                            .on_click(cx.listener(|this, _, _, cx| this.stop_recording(cx)))
                            .child(div().size(px(8.)).rounded(px(1.5)).bg(rgb(0xffffff)))
                            .child(if en { "Stop" } else { "停止" }),
                    )
                    // 取消
                    .child(
                        div()
                            .id("rec-cancel-active")
                            .size(px(28.))
                            .flex()
                            .items_center()
                            .justify_center()
                            .rounded(px(outer_r))
                            .bg(p.track)
                            .cursor_pointer()
                            .hover(move |s| s.bg(p.hover))
                            .tooltip(move |w, cx| {
                                Tooltip::new(if en { "Cancel · Esc" } else { "取消 · Esc" })
                                    .build(w, cx)
                            })
                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                            .on_click(cx.listener(|this, _, _, cx| this.cancel_recording(cx)))
                            .child(svg().data(CANCEL01).size(px(14.)).text_color(p.muted)),
                    )
            }
            RecordingPhase::Encoding { progress, .. } => {
                let pct = (progress.clamp(0.0, 1.0) * 100.0).round() as u32;
                let label = if en {
                    format!("Encoding GIF… {pct}%")
                } else {
                    format!("gifski 编码中... {pct}%")
                };
                div()
                    .w_full()
                    .flex()
                    .items_center()
                    .gap(px(10.))
                    .px(px(4.))
                    .child(
                        div()
                            .text_size(px(12.))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(p.ink)
                            .whitespace_nowrap()
                            .child(label),
                    )
                    .child(
                        div()
                            .flex_1()
                            .h(px(6.))
                            .rounded_full()
                            .bg(p.track)
                            .overflow_hidden()
                            .child(
                                div()
                                    .h_full()
                                    .w(relative(progress.clamp(0.0, 1.0)))
                                    .rounded_full()
                                    .bg(p.brand),
                            ),
                    )
            }
            RecordingPhase::Idle => div(),
        };

        div()
            .id("recording-bar-root")
            .size_full()
            .p(px(BAR_SHADOW_INSET))
            .flex()
            .items_center()
            .justify_center()
            .font(ui_font())
            .text_size(px(BASE))
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::handle_keystroke))
            .child(
                div()
                    .id("recording-bar-shell")
                    .w_full()
                    .px(px(BAR_INNER_PAD))
                    .py(px(BAR_INNER_PAD))
                    .rounded(px(BAR_OUTER_RADIUS))
                    .bg(p.card)
                    .border_1()
                    .border_color(p.shell_border())
                    .shadow(p.compact_shell_shadows())
                    .cursor(CursorStyle::OpenHand)
                    .on_mouse_down(MouseButton::Left, |_, window, _| {
                        native::start_window_drag(window);
                    })
                    .child(content),
            )
    }
}

// ---------------------------------------------------------------------------
// ③ 1A 极简可交互 4.5 秒结果轻条视图（RecordingDoneView）
// ---------------------------------------------------------------------------

struct RecordingDoneView {
    actions: Sender<Action>,
    file_path: PathBuf,
    message: SharedString,
    dark: bool,
    en: bool,
}

impl Render for RecordingDoneView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = Palette::new(self.dark);
        let en = self.en;
        let btn_r = CONTROL;

        div()
            .size_full()
            .p(px(DONE_TOAST_SHADOW_INSET))
            .flex()
            .items_center()
            .justify_center()
            .font(ui_font())
            .child(
                div()
                    .id("recording-done-toast")
                    .w_full()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .px(px(12.))
                    .py(px(8.))
                    .rounded(px(14.))
                    .bg(p.card)
                    .border_1()
                    .border_color(p.shell_border())
                    .shadow(p.compact_shell_shadows())
                    .child(div().flex_none().size(px(8.)).rounded_full().bg(p.success))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(px(SMALL + 1.0))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(p.ink)
                            .child(self.message.clone()),
                    )
                    .child(
                        div()
                            .id("rec-done-save-as")
                            .flex_none()
                            .h(px(26.))
                            .px(px(8.))
                            .flex()
                            .items_center()
                            .gap(px(4.))
                            .rounded(px(btn_r))
                            .bg(p.track)
                            .border_1()
                            .border_color(p.line)
                            .text_size(px(11.5))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(p.ink)
                            .cursor_pointer()
                            .hover(move |s| s.bg(p.hover).text_color(p.brand))
                            .child(svg().data(DOWNLOAD01).size(px(13.)).text_color(p.ink))
                            .child(if en { "Save as…" } else { "另存为..." })
                            .on_click(cx.listener(|this, _, _, cx| {
                                let _ = this.actions.send(Action::SaveRecordedFileAs {
                                    source_path: this.file_path.clone(),
                                    owner_hwnd: 0,
                                });
                                cx.defer(dismiss_done_toast);
                            })),
                    )
                    .child(
                        div()
                            .id("rec-done-reveal")
                            .flex_none()
                            .h(px(26.))
                            .px(px(8.))
                            .flex()
                            .items_center()
                            .gap(px(4.))
                            .rounded(px(btn_r))
                            .bg(p.track)
                            .border_1()
                            .border_color(p.line)
                            .text_size(px(11.5))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(p.ink)
                            .cursor_pointer()
                            .hover(move |s| s.bg(p.hover).text_color(p.brand))
                            .child(svg().data(FOLDER_OPEN).size(px(13.)).text_color(p.ink))
                            .child(if en { "Folder" } else { "打开目录" })
                            .on_click(cx.listener(|this, _, _, cx| {
                                let _ = this
                                    .actions
                                    .send(Action::RevealRecordedFile(this.file_path.clone()));
                                cx.defer(dismiss_done_toast);
                            })),
                    )
                    .child(
                        div()
                            .id("rec-done-close")
                            .flex_none()
                            .size(px(24.))
                            .flex()
                            .items_center()
                            .justify_center()
                            .rounded(px(6.))
                            .cursor_pointer()
                            .hover(move |s| s.bg(p.hover))
                            .child(svg().data(CANCEL01).size(px(13.)).text_color(p.muted))
                            .on_click(cx.listener(|_, _, _, cx| {
                                cx.defer(dismiss_done_toast);
                            })),
                    ),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::{
        BAR_OUTER_RADIUS, PAUSED_AMBER_RGB, READY_ORANGE_RGB, RECORD_RED_DARK, RECORD_RED_LIGHT,
        RecordingPhase, bar_button_radius, compute_done_toast_rect, compute_recording_bar_rect,
        compute_recording_frame_rect, format_elapsed_mmss, format_recording_done_message,
    };
    use crate::theme::{CONTROL, Palette, nested_corner_radius};
    use orava_platform::{
        recording::{RecordOutput, RecordSnapshot},
        screenshot::ScreenRect,
    };
    use std::path::PathBuf;

    #[test]
    fn recording_bar_rect_prefers_below_flips_above_and_clamps_multimonitor_hidpi() {
        // 1. 常规主屏 100% DPI：优先选区正下方留 10px 间距并水平居中
        let work = ScreenRect {
            x: 0,
            y: 0,
            width: 1920,
            height: 1040,
        };
        let region = ScreenRect {
            x: 500,
            y: 200,
            width: 600,
            height: 400,
        };
        let r = compute_recording_bar_rect(region, work, 600.0, 60.0, 1.0);
        assert_eq!(r.x, 500);
        assert_eq!(r.y, 200 + 400 + 10);
        assert_eq!(r.width, 600);
        assert_eq!(r.height, 60);

        // 2. 选区贴近工作区底部：下方越界自动翻转至选区正上方留 10px 间距
        let bottom_region = ScreenRect {
            x: 400,
            y: 650,
            width: 500,
            height: 360,
        };
        let r_above = compute_recording_bar_rect(bottom_region, work, 500.0, 60.0, 1.0);
        assert_eq!(r_above.y, 650 - 10 - 60);

        // 3. 左侧副屏负坐标 + 150% DPI 钳位不越界
        let neg_work = ScreenRect {
            x: -2560,
            y: -1440,
            width: 2560,
            height: 1400,
        };
        let edge_region = ScreenRect {
            x: -2550,
            y: -1430,
            width: 2540,
            height: 1380,
        };
        let r_neg = compute_recording_bar_rect(edge_region, neg_work, 680.0, 60.0, 1.5);
        assert_eq!(r_neg.width, 1020);
        assert_eq!(r_neg.height, 90);
        assert!(r_neg.x >= neg_work.x);
        assert!(r_neg.x + r_neg.width as i32 <= neg_work.x + neg_work.width as i32);
        assert!(r_neg.y >= neg_work.y);
        assert!(r_neg.y + r_neg.height as i32 <= neg_work.y + neg_work.height as i32);
    }

    #[test]
    fn recording_frame_rect_expands_outward_without_encroaching_region() {
        let region = ScreenRect {
            x: -100,
            y: 50,
            width: 400,
            height: 300,
        };
        let frame = compute_recording_frame_rect(region, 5);
        assert_eq!(frame.x, -105);
        assert_eq!(frame.y, 45);
        assert_eq!(frame.width, 410);
        assert_eq!(frame.height, 310);
    }

    #[test]
    fn recording_state_machine_lifecycle_and_done_toast_formatting() {
        let region = ScreenRect {
            x: 100,
            y: 100,
            width: 640,
            height: 360,
        };
        let mut phase = RecordingPhase::Idle;
        assert!(!phase.is_active());

        // Ready 态进入成功，重复进入被单例守卫拦截
        assert!(phase.enter_ready(region, 12, 100, true));
        assert!(phase.is_active());
        assert!(!phase.is_backend_active());
        assert!(!phase.enter_ready(region, 15, 75, false));

        // Ready -> Recording
        let started = phase.start_recording();
        assert_eq!(started, Some((region, 12, 100, true)));
        assert!(phase.is_backend_active());

        // Tick 更新活跃计时与帧数
        assert!(phase.apply_tick(RecordSnapshot {
            elapsed_ms: 12_500,
            frames: 150,
            paused: false,
            estimated_bytes: 512 * 1024,
            encoding_progress: None,
        }));
        assert_eq!(format_elapsed_mmss(12_500), "00:12");
        assert_eq!(format_elapsed_mmss(65_000), "01:05");

        // Recording -> Encoding（进度单调推进）
        assert!(phase.enter_encoding(0.45));
        assert!(
            matches!(phase, RecordingPhase::Encoding { progress, .. } if (progress - 0.45).abs() < 1e-6)
        );
        assert!(phase.enter_encoding(0.2));
        assert!(
            matches!(phase, RecordingPhase::Encoding { progress, .. } if (progress - 0.45).abs() < 1e-6)
        );

        // 取消 / 结束回到 Idle
        phase.reset_idle();
        assert!(!phase.is_active());
        assert!(!phase.is_backend_active());

        // 结果轻条中英文文案与定位校验
        let out = RecordOutput {
            path: PathBuf::from(
                r"C:\Users\demo\Pictures\Orava Recordings\orava-20261229-161500.gif",
            ),
            width: 640,
            height: 360,
            duration_ms: 4200,
            frames: 50,
            bytes: 420 * 1024,
        };
        let zh = format_recording_done_message(&out, false);
        assert!(zh.contains("已生成并复制 GIF"));
        assert!(zh.contains("4.2 秒"));
        assert!(zh.contains("Ctrl+V"));
        let en = format_recording_done_message(&out, true);
        assert!(en.contains("GIF copied"));
        assert!(en.contains("4.2s"));

        let work = ScreenRect {
            x: -1920,
            y: 0,
            width: 1920,
            height: 1040,
        };
        let toast_rect = compute_done_toast_rect(work, 540.0, 1.0);
        assert!(toast_rect.x >= work.x);
        assert!(toast_rect.x + toast_rect.width as i32 <= work.x + work.width as i32);
    }

    #[test]
    fn recording_overlay_respects_warm_gray_dark_palette_and_nested_corner_radius() {
        let dark = Palette::new(true);
        // 校验暗色中性表面满足 R >= B（严禁偏蓝冷灰）
        for color in [
            dark.card,
            dark.solid,
            dark.track,
            dark.line,
            dark.ink,
            dark.muted,
            dark.nav_active,
            dark.hover,
            dark.pressed,
        ] {
            assert!(
                color.r >= color.b,
                "dark warm-gray color must satisfy R >= B, got r={}, b={}",
                color.r,
                color.b
            );
        }
        // 校验录屏强调色（暖红、暖橙、暖琥珀）均满足 R >= B
        for hex in [
            RECORD_RED_DARK,
            RECORD_RED_LIGHT,
            READY_ORANGE_RGB,
            PAUSED_AMBER_RGB,
        ] {
            let r = (hex >> 16) & 0xff;
            let b = hex & 0xff;
            assert!(r >= b, "accent hex #{hex:06x} must satisfy R >= B");
        }
        // 校验 §5.2.1 嵌套圆角公式：父 R=14，d=7 (0.5R)，子独立圆角 B=8，按钮高 28 => 严格为 7.0
        let expected = nested_corner_radius(BAR_OUTER_RADIUS, CONTROL, 7.0, 28.0);
        assert!((bar_button_radius(28.0) - expected).abs() < 1e-5);
        assert!((bar_button_radius(28.0) - 7.0).abs() < 1e-5);
    }

    #[test]
    fn recording_rapid_changes_survive_an_older_save_response() {
        let (tx, rx) = std::sync::mpsc::channel();
        let mut saved = super::GpuiSettings::default();
        super::SESSION.with(|slot| slot.borrow_mut().settings = saved.clone());
        super::persist_recording_settings(&tx, |s| s.record_fps = 15);
        super::persist_recording_settings(&tx, |s| s.record_fps = 10);
        let apply = |saved: &mut super::GpuiSettings| {
            let Ok(super::Action::SaveSettings(pair, 0)) = rx.try_recv() else {
                panic!("expected an independent recording settings patch")
            };
            saved.apply_changes(&pair.0, &pair.1);
        };
        apply(&mut saved);
        assert_eq!(saved.record_fps, 15);
        super::sync_settings(&saved, true);
        super::persist_recording_settings(&tx, |s| s.record_fps = 15);
        apply(&mut saved);
        assert_eq!(saved.record_fps, 10);
        apply(&mut saved);
        assert_eq!(saved.record_fps, 15);
    }

    #[test]
    fn recording_ready_rejects_stale_progress_and_blocks_capture() {
        let work = ScreenRect {
            x: -1920,
            y: -200,
            width: 1920,
            height: 1080,
        };
        let region = ScreenRect { width: 520, ..work };
        let bar = compute_recording_bar_rect(region, work, 696., 60., 1.5);
        assert!(bar.x >= region.x + region.width as i32);
        let mut phase = RecordingPhase::Idle;
        assert!(phase.enter_ready(region, 12, 100, true));
        assert!(!phase.enter_encoding(0.9));
        assert!(!phase.apply_tick(RecordSnapshot {
            elapsed_ms: 200,
            frames: 2,
            paused: false,
            estimated_bytes: 100,
            encoding_progress: None
        }));
        super::SESSION.with(|slot| slot.borrow_mut().phase = phase);
        let blocked = crate::screenshot::is_busy();
        let capture_blocked = crate::screenshot::is_capture_busy();
        let recording_now = super::is_recording();
        super::SESSION.with(|slot| slot.borrow_mut().phase.reset_idle());
        assert!(blocked);
        assert!(
            !capture_blocked,
            "recording ready state must not block tray menu via is_capture_busy"
        );
        assert!(!recording_now);
    }

    #[test]
    fn missing_bar_handle_recovers_back_to_idle_and_cancels_backend() {
        let region = ScreenRect {
            x: 0,
            y: 0,
            width: 320,
            height: 240,
        };
        let (tx, rx) = std::sync::mpsc::channel();
        let mut phase = RecordingPhase::Idle;
        assert!(phase.enter_ready(region, 12, 100, true));
        assert!(phase.start_recording().is_some());

        super::SESSION.with(|slot| {
            let mut st = slot.borrow_mut();
            st.phase = phase;
            st.actions = Some(tx);
            st.bar_window = None;
            st.frame_window = None;
            st.cancelling = false;
        });

        assert!(super::is_active());
        assert!(super::is_recording());
        assert!(crate::screenshot::is_busy());
        assert!(!crate::screenshot::is_capture_busy());

        // 模拟控制条句柄异常丢失时，focus_bar 恢复路径自动取消后台并复位回 Idle
        let (frame, bar) = super::recover_missing_bar();
        assert!(frame.is_none());
        assert!(bar.is_none());
        assert!(!super::is_active());
        assert!(!super::is_recording());
        assert!(!crate::screenshot::is_busy());
        assert!(matches!(
            rx.try_recv(),
            Ok(super::Action::CancelGifRecording)
        ));

        super::SESSION.with(|slot| {
            slot.borrow_mut().actions = None;
        });
    }
}
