//! 菜单栏使用小尺寸专稿；不把 Windows 窗口大图标再缩一遍。
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

use anyhow::{Context, Result};
use tauri::{
    AppHandle, Manager, Theme, WindowEvent, Wry,
    image::Image,
    tray::{TrayIcon, TrayIconBuilder},
};

pub(super) fn install(app: &AppHandle, builder: TrayIconBuilder<Wry>) -> Result<()> {
    let scale = scale_for(app, None);
    let panel = app.get_webview_window("panel");
    let dark = panel.as_ref().and_then(|w| w.theme().ok()) != Some(Theme::Light);
    let platform = orava_platform::platform_name();
    let builder = match platform {
        "windows" => builder.icon(windows_icon(scale, dark)),
        "macos" => builder.icon_templated(if scale >= 2.0 {
            tauri::include_image!("icons/tray/OravaTemplate@2x.png")
        } else {
            tauri::include_image!("icons/tray/OravaTemplate.png")
        }),
        _ => match app.default_window_icon() {
            Some(icon) => builder.icon(icon.clone()),
            None => builder,
        },
    };
    let tray = builder.build(app).context("failed to build system tray")?;

    if platform == "windows" {
        // 先以窗口主题显示专用剪影，不为获取系统任务栏主题阻塞启动。
        let generation = Arc::new(AtomicUsize::new(0));
        refresh(&tray, &generation);
        if let Some(window) = panel {
            window.on_window_event(move |event| {
                if matches!(
                    event,
                    WindowEvent::ThemeChanged(_) | WindowEvent::ScaleFactorChanged { .. }
                ) {
                    refresh(&tray, &generation);
                }
            });
        }
    }
    Ok(())
}

fn scale_for(app: &AppHandle, tray: Option<&TrayIcon<Wry>>) -> f64 {
    // 任务栏不一定在面板所在屏幕。图标在溢出区、系统暂未返回位置时回退主屏。
    tray.and_then(|tray| tray.rect().ok().flatten())
        .and_then(|rect| {
            let pos = rect.position.to_physical::<f64>(1.0);
            let size = rect.size.to_physical::<f64>(1.0);
            app.monitor_from_point(pos.x + size.width / 2.0, pos.y + size.height / 2.0)
                .ok()
                .flatten()
        })
        .or_else(|| app.primary_monitor().ok().flatten())
        .map_or(1.0, |monitor| monitor.scale_factor())
}

fn refresh(tray: &TrayIcon<Wry>, generation: &Arc<AtomicUsize>) {
    let revision = generation.fetch_add(1, Ordering::Relaxed).wrapping_add(1);
    let latest = Arc::clone(generation);
    let tray = tray.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let app = tray.app_handle();
        let dark = orava_platform::tray::dark_taskbar().unwrap_or_else(|| {
            tracing::warn!("taskbar theme unavailable; using system window theme");
            app.get_webview_window("panel").and_then(|w| w.theme().ok()) != Some(Theme::Light)
        });
        let icon = windows_icon(scale_for(app, Some(&tray)), dark);
        if latest.load(Ordering::Relaxed) == revision
            && let Err(error) = tray.set_icon(Some(icon))
        {
            tracing::warn!(%error, "failed to refresh system tray icon");
        }
    });
}

fn windows_icon(scale: f64, dark: bool) -> Image<'static> {
    // 按 16 逻辑像素选择最接近的像素稿；两档等距时优先高分辨率。
    let px = (16.0 * scale).round() as u32;
    match (dark, px) {
        (false, ..=17) => tauri::include_image!("icons/tray/tray-light-16.png"),
        (false, 18..=21) => tauri::include_image!("icons/tray/tray-light-20.png"),
        (false, 22..=27) => tauri::include_image!("icons/tray/tray-light-24.png"),
        (false, _) => tauri::include_image!("icons/tray/tray-light-32.png"),
        (true, ..=17) => tauri::include_image!("icons/tray/tray-dark-16.png"),
        (true, 18..=21) => tauri::include_image!("icons/tray/tray-dark-20.png"),
        (true, 22..=27) => tauri::include_image!("icons/tray/tray-dark-24.png"),
        (true, _) => tauri::include_image!("icons/tray/tray-dark-32.png"),
    }
}

#[cfg(test)]
mod tests {
    use super::windows_icon;

    #[test]
    fn tray_uses_small_transparent_glyphs_with_contrasting_ink() {
        for (scale, size) in [
            (1.0, 16),
            (1.25, 20),
            (1.5, 24),
            (1.75, 32),
            (2.0, 32),
            (2.5, 32),
        ] {
            for dark in [false, true] {
                let icon = windows_icon(scale, dark);
                assert_eq!((icon.width(), icon.height()), (size, size));
                let (pixels, remainder) = icon.rgba().as_chunks::<4>();
                assert!(remainder.is_empty());
                assert!(pixels.iter().any(|rgba| rgba[3] == 0));
                assert!(
                    pixels
                        .iter()
                        .any(|rgba| rgba[3] == 255 && (rgba[0] > 128) == dark)
                );
            }
        }
    }
}
