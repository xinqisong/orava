#![cfg_attr(windows, windows_subsystem = "windows")]

#[cfg(windows)]
mod backup;
#[cfg(windows)]
mod card_actions;
#[cfg(windows)]
mod cards;
#[cfg(windows)]
mod hover_preview_window;
#[cfg(windows)]
mod icons;
#[cfg(windows)]
mod image_files;
#[cfg(windows)]
mod motion;
#[cfg(windows)]
mod native;
#[cfg(windows)]
mod ocr;
#[cfg(windows)]
mod ocr_window;
#[cfg(windows)]
mod panel;
#[cfg(windows)]
mod preview_window;
#[cfg(windows)]
mod recording_overlay;
#[cfg(windows)]
mod runtime;
#[cfg(windows)]
mod screenshot;
#[cfg(windows)]
mod screenshot_pin;
#[cfg(windows)]
mod scroll_overlay;
#[cfg(windows)]
mod secrets;
#[cfg(windows)]
mod settings;
#[cfg(windows)]
mod settings_model;
#[cfg(windows)]
mod settings_window;
#[cfg(windows)]
mod smart_actions;
#[cfg(windows)]
mod theme;
#[cfg(windows)]
mod timeline;
#[cfg(windows)]
mod toast_window;
#[cfg(windows)]
mod updater;

/// 判定当前构建是否为开发/测试构建。
/// 正式发行版（release）恒返回 `false`，绝不读取环境变量逃逸数据目录、钥匙串或更新门控。
#[cfg(windows)]
pub const fn is_dev_build() -> bool {
    cfg!(debug_assertions)
}

/// 识别命令行参数中是否包含静默登录自启参数 `--autostart`。
#[cfg(windows)]
pub fn has_autostart_arg<I, S>(args: I) -> bool
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    args.into_iter()
        .any(|arg| arg.as_ref() == orava_platform::autostart::AUTOSTART_ARG)
}

#[cfg(not(windows))]
fn main() {
    eprintln!("Orava GPUI currently requires Windows.");
}

#[cfg(windows)]
fn main() -> anyhow::Result<()> {
    use gpui::*;
    use gpui_component::Root;
    use orava_core::{ClipboardSource, Paster};
    use std::sync::mpsc;

    let is_dev = is_dev_build();
    let is_autostart = has_autostart_arg(std::env::args());

    // 启动最早期（打开 SQLite 与绑定同步端口前）获取单实例互斥锁。
    let Some(_single_instance) = native::SingleInstanceGuard::acquire(is_dev)? else {
        if !is_autostart {
            native::notify_existing_instance(is_dev);
        }
        return Ok(());
    };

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
    native::refresh_reduced_motion();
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
    let window_title = native::main_window_title(is_dev);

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
        // 关闭独立设置窗、截图编辑窗、桌面钉图窗、OCR 选字浮窗、大图预览窗或轻提示窗只销毁该窗口并释放资源，不退出主进程；仅主面板关闭时退出。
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
                    ocr_window::clear_if_ocr_window(id);
                    preview_window::clear_if_preview_window(id);
                    hover_preview_window::clear_if_hover_preview_window(id);
                    recording_overlay::clear_if_recording_window(id, cx);
                    scroll_overlay::clear_if_scroll_window(id, cx);
                    toast_window::clear_if_toast_window(id);
                })
                .detach();
                window.set_window_title(window_title);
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

#[cfg(all(windows, test))]
mod tests {
    use super::{has_autostart_arg, is_dev_build};

    #[test]
    fn recognizes_autostart_cli_flag() {
        assert!(has_autostart_arg(["Orava.exe", "--autostart"]));
        assert!(!has_autostart_arg(["Orava.exe"]));
        assert!(!has_autostart_arg(["Orava.exe", "--autostart=1"]));
        assert!(!has_autostart_arg(["Orava.exe", "--open-settings"]));
    }

    #[test]
    fn debug_test_build_is_always_dev_isolated() {
        assert!(is_dev_build());
    }
}
