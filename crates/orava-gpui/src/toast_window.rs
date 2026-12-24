//! 全局轻量悬浮提示窗（用于主面板隐藏时展示 OCR 结果、屏幕取色等 `Event::Toast` 反馈）。
//! - 非激活、点击穿透、置顶、不进任务栏、零空闲定时器（2.6s 后自动销毁回收窗口）
//! - 严格遵守 `docs/ui-design.md` §3.1 暖灰色板与 §5.2.1 嵌套圆角

use crate::{
    native,
    theme::{Palette, SMALL, ui_font},
};
use gpui::{prelude::*, *};
use gpui_component::Root;
use std::{cell::RefCell, time::Duration};

const TOAST_WIN_W: f32 = 340.0;
const TOAST_WIN_H: f32 = 64.0;
const TOAST_SHADOW_INSET: f32 = 12.0;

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
                    .shadow(vec![p.popover_shadow()])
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
    let scale = dpi.max(1.0);
    let work_x = work.x as f32 / scale;
    let work_y = work.y as f32 / scale;
    let work_w = work.width as f32 / scale;
    let work_h = work.height as f32 / scale;

    let left = work_x + ((work_w - TOAST_WIN_W) * 0.5).max(8.0);
    let top = work_y + (work_h - TOAST_WIN_H - 24.0).max(8.0);
    let bounds = Bounds::new(
        point(px(left), px(top)),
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
            native::configure_toast_window(window);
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
