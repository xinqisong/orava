//! 全局轻量悬浮提示窗（用于主面板隐藏时展示 OCR 结果、屏幕取色等 `Event::Toast` 反馈）。
//! - 非激活、点击穿透、置顶、不进任务栏、零空闲定时器（2.6s 后自动销毁回收窗口）
//! - 支持多屏异 DPI 与副屏负坐标物理像素精准居中定位
//! - 严格遵守 `docs/ui-design.md` §3.1 暖灰色板与 §5.2.1 嵌套圆角

use crate::{
    native,
    theme::{Palette, SMALL, ui_font},
};
use gpui::{prelude::*, *};
use gpui_component::Root;
use orava_platform::screenshot::ScreenRect;
use std::{cell::RefCell, time::Duration};

const TOAST_WIN_W: f32 = 340.0;
const TOAST_WIN_H: f32 = 72.0;
const TOAST_SHADOW_INSET: f32 = 16.0;
const TOAST_BOTTOM_MARGIN: f32 = 24.0;

thread_local! {
    static ACTIVE_TOAST: RefCell<Option<(u64, WindowHandle<Root>)>> = const { RefCell::new(None) };
    static TOAST_SEQ: RefCell<u64> = const { RefCell::new(0) };
}

pub fn clear_if_toast_window(id: WindowId) -> bool {
    ACTIVE_TOAST.with(|slot| {
        let mut guard = slot.borrow_mut();
        if guard.as_ref().is_some_and(|(_, h)| h.window_id() == id) {
            *guard = None;
            true
        } else {
            false
        }
    })
}

/// 主动关闭当前残留的全局轻提示窗（例如主面板呼出时避免与面板内轻提示重叠）。
pub fn dismiss_active_toast(cx: &mut App) {
    TOAST_SEQ.with(|s| {
        let mut v = s.borrow_mut();
        *v = v.wrapping_add(1).max(1);
    });
    let prev = ACTIVE_TOAST.with(|slot| slot.borrow_mut().take());
    if let Some((_, handle)) = prev {
        let _ = handle.update(cx, |_, window, _| {
            window.remove_window();
        });
    }
}

/// 纯函数：根据目标显示器物理工作区与 DPI 缩放比计算全局轻提示窗的精确物理像素矩形。
/// 支持左侧/上方副屏负坐标（`work.x < 0` / `work.y < 0`）与小屏安全夹紧。
pub(crate) fn compute_toast_rect(work: ScreenRect, scale: f32) -> ScreenRect {
    let s = scale.clamp(1.0, 4.0);
    let phys_w = ((TOAST_WIN_W * s).round() as u32).min(work.width.max(1));
    let phys_h = ((TOAST_WIN_H * s).round() as u32).min(work.height.max(1));
    let margin_x = (8.0 * s).round() as i32;
    let margin_bottom = (TOAST_BOTTOM_MARGIN * s).round() as i32;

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

struct ToastView {
    message: SharedString,
    is_error: bool,
    dark: bool,
}

impl Render for ToastView {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        let p = Palette::new(self.dark);
        let accent = if self.is_error { p.danger } else { p.brand };
        div()
            .size_full()
            .p(px(TOAST_SHADOW_INSET))
            .flex()
            .items_center()
            .justify_center()
            .font(ui_font())
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .max_w(px(TOAST_WIN_W - 2.0 * TOAST_SHADOW_INSET))
                    .px(px(14.))
                    .py(px(8.))
                    .rounded_full()
                    .bg(p.card)
                    .border_1()
                    .border_color(if self.is_error { p.danger } else { p.line })
                    .shadow(p.compact_shell_shadows())
                    .child(div().flex_none().size(px(7.)).rounded_full().bg(accent))
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_size(px(SMALL + 1.0))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(p.ink)
                            .child(self.message.clone()),
                    ),
            )
    }
}

/// 在当前光标所在显示器底部居中弹出一条不抢焦点的全局轻提示，2.6 秒后自动关闭。
pub fn show_global_toast(
    message: impl Into<SharedString>,
    is_error: bool,
    dark: bool,
    cx: &mut App,
) {
    let msg: SharedString = message.into();
    let seq = TOAST_SEQ.with(|s| {
        let mut v = s.borrow_mut();
        *v = v.wrapping_add(1).max(1);
        *v
    });

    // 关闭上一条尚未消失的全局轻提示窗，确保屏幕上至多只存在一条轻提示
    let prev = ACTIVE_TOAST.with(|slot| slot.borrow_mut().take());
    if let Some((_, handle)) = prev {
        let _ = handle.update(cx, |_, window, _| {
            window.remove_window();
        });
    }

    let (cx_pos, cy_pos) = native::cursor_physical_pos();
    let (work, dpi) = native::monitor_work_area_for_point(cx_pos, cy_pos);
    let phys_rect = compute_toast_rect(work, dpi);
    // 初始逻辑尺寸与最终物理矩形按目标显示器 DPI 一致；真正物理坐标由 configure_toast_window 异步对齐。
    let scale = dpi.clamp(1.0, 4.0);
    let bounds = Bounds::new(
        point(
            px(phys_rect.x as f32 / scale),
            px(phys_rect.y as f32 / scale),
        ),
        size(px(TOAST_WIN_W), px(TOAST_WIN_H)),
    );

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
            let still_current = TOAST_SEQ.with(|s| *s.borrow() == seq);
            if still_current {
                native::configure_toast_window(window, phys_rect);
            } else {
                window.remove_window();
            }
            let view = cx.new(|_| ToastView {
                message: msg,
                is_error,
                dark,
            });
            cx.new(|cx| Root::new(view, window, cx).bg(transparent_black()))
        },
    );

    cx.spawn(async move |cx| {
        let Ok(handle) = task.await else {
            return;
        };
        let is_current = TOAST_SEQ.with(|s| *s.borrow() == seq);
        if !is_current {
            let _ = handle.update(cx, |_, window, _| window.remove_window());
            return;
        }
        ACTIVE_TOAST.with(|slot| {
            *slot.borrow_mut() = Some((seq, handle));
        });
        cx.background_executor()
            .timer(Duration::from_millis(2600))
            .await;
        let to_close = ACTIVE_TOAST.with(|slot| {
            let mut guard = slot.borrow_mut();
            if guard.as_ref().is_some_and(|(s, _)| *s == seq) {
                guard.take().map(|(_, h)| h)
            } else {
                None
            }
        });
        if let Some(h) = to_close {
            let _ = h.update(cx, |_, window, _| {
                window.remove_window();
            });
        }
    })
    .detach();
}

#[cfg(test)]
mod tests {
    use super::compute_toast_rect;
    use orava_platform::screenshot::ScreenRect;

    #[test]
    fn toast_rect_centers_on_hidpi_and_negative_origin_secondary_monitors() {
        // 主屏 150% DPI
        let primary = ScreenRect {
            x: 0,
            y: 0,
            width: 2560,
            height: 1400,
        };
        let r1 = compute_toast_rect(primary, 1.5);
        assert_eq!(r1.width, 510);
        assert_eq!(r1.height, 108);
        assert_eq!(r1.x, (2560 - 510) / 2);
        assert_eq!(r1.y, 1400 - 108 - 36);

        // 左侧副屏负坐标 100% DPI
        let left_secondary = ScreenRect {
            x: -1920,
            y: -120,
            width: 1920,
            height: 1040,
        };
        let r2 = compute_toast_rect(left_secondary, 1.0);
        assert_eq!(r2.width, 340);
        assert_eq!(r2.height, 72);
        assert_eq!(r2.x, -1920 + (1920 - 340) / 2);
        assert_eq!(r2.y, -120 + 1040 - 72 - 24);
        assert!(r2.x >= left_secondary.x);
        assert!(r2.x + r2.width as i32 <= left_secondary.x + left_secondary.width as i32);

        // 极窄小屏安全夹紧不溢出
        let tiny = ScreenRect {
            x: 100,
            y: 50,
            width: 240,
            height: 60,
        };
        let r3 = compute_toast_rect(tiny, 1.25);
        assert_eq!(r3.width, 240);
        assert_eq!(r3.height, 60);
        assert_eq!(r3.x, 100);
        assert_eq!(r3.y, 50);
    }
}
