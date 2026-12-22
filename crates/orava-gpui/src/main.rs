#![cfg_attr(windows, windows_subsystem = "windows")]

#[cfg(windows)]
mod backup;
#[cfg(windows)]
mod cards;
#[cfg(windows)]
mod icons;
#[cfg(windows)]
mod native;
#[cfg(windows)]
mod panel;
#[cfg(windows)]
mod runtime;
#[cfg(windows)]
mod screenshot;
#[cfg(windows)]
mod screenshot_pin;
#[cfg(windows)]
mod secrets;
#[cfg(windows)]
mod settings;
#[cfg(windows)]
mod settings_model;
#[cfg(windows)]
mod settings_window;
#[cfg(windows)]
mod theme;
#[cfg(windows)]
mod timeline;
#[cfg(windows)]
mod updater;

#[cfg(not(windows))]
fn main() {
    eprintln!("This experiment requires Windows.");
}

#[cfg(windows)]
fn main() -> anyhow::Result<()> {
    use gpui::*;
    use gpui_component::Root;
    use orava_core::{ClipboardSource, Paster};
    use std::sync::mpsc;

    let (events, inbox) = tokio::sync::mpsc::unbounded_channel();
    let (actions, rx) = mpsc::channel();
    let (tx, raw) = mpsc::channel();
    let watch = orava_platform::clipboard()?.watch(tx)?;
    let (worker, mut initial_settings, bus) = runtime::Runtime::start(events.clone(), rx)?;

    // 允许可选 CLI 参数覆盖启动主题（用于实机核验亮/暗主题，不修改持久化设置）
    if let Some(theme_arg) =
        std::env::args().find_map(|a| a.strip_prefix("--theme=").map(str::to_owned))
    {
        match theme_arg.to_ascii_lowercase().as_str() {
            "light" => initial_settings.theme = settings_model::ThemeMode::Light,
            "dark" => initial_settings.theme = settings_model::ThemeMode::Dark,
            _ => {}
        }
    }

    native::refresh_system_theme();
    let writer = actions.clone();
    let pump = std::thread::spawn(move || {
        for clip in raw {
            if writer.send(cards::Action::Capture(clip)).is_err() {
                break;
            }
        }
    });
    let stop = actions.clone();
    let paster = orava_platform::paster();
    paster.remember_target();

    gpui_platform::application().run(move |cx| {
        if cx
            .text_system()
            .add_fonts(vec![std::borrow::Cow::Borrowed(include_bytes!(
                "../fonts/inter-latin.ttf"
            ))])
            .is_err()
        {
            eprintln!("Inter font unavailable");
        }
        gpui_component::init(cx);
        gpui_component::set_locale(if initial_settings.is_english() {
            "en"
        } else {
            "zh-CN"
        });
        let Some(display) = cx.primary_display() else {
            cx.quit();
            return;
        };
        let work = display.visible_bounds();
        let size = size(px(920.).min(work.size.width), px(320.));
        let bounds = Bounds::new(
            point(
                work.center().x - size.width / 2.,
                work.bottom() - size.height - px(12.),
            ),
            size,
        );
        // 关闭独立设置窗、截图编辑窗或桌面钉图窗只销毁该窗口并释放资源，不退出主进程；仅主面板关闭时退出。
        let result = cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                display_id: Some(display.id()),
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
                let panel = window.window_handle().window_id();
                cx.on_window_closed(move |cx, id| {
                    if id == panel {
                        cx.quit();
                        return;
                    }
                    settings_window::clear_if_settings_window(id);
                    screenshot::clear_if_editor_window(id);
                    screenshot_pin::clear_if_pin_window(id);
                })
                .detach();
                window.set_window_title("Orava GPUI");
                let view = cx.new(|cx| {
                    panel::Panel::new(
                        actions,
                        events,
                        inbox,
                        bus,
                        initial_settings,
                        paster,
                        window,
                        cx,
                    )
                });
                // Root 默认会在自绘圆角外填充主题底色。
                cx.new(|cx| Root::new(view, window, cx).bg(transparent_black()))
            },
        );
        cx.spawn(async move |cx| {
            if let Err(error) = result.await {
                eprintln!("Window failed: {error}");
                cx.update(|cx| cx.quit());
            }
        })
        .detach();
    });
    drop(watch);
    let _ = pump.join();
    let _ = stop.send(cards::Action::Stop);
    let _ = worker.join();
    Ok(())
}
