//! 菜单栏使用小尺寸专稿；不把 Windows 窗口大图标再缩一遍。
use std::sync::atomic::{AtomicUsize, Ordering};

use anyhow::{Context, Result};
use tauri::{
    AppHandle, Manager, WindowEvent, Wry,
    image::Image,
    tray::{TrayIcon, TrayIconBuilder},
};

// 记录异步主题/高对比度/DPI 刷新代数，旧的刷新结果不能覆盖最新状态。
struct WindowsTray {
    generation: AtomicUsize,
}

pub(super) fn install(app: &AppHandle, builder: TrayIconBuilder<Wry>) -> Result<()> {
    let scale = scale_for(app, None);
    let panel = app.get_webview_window("panel");
    let platform = orava_platform::platform_name();
    let builder = match platform {
        // 先用透明底全彩红松鼠；不在 UI 线程读注册表或系统高对比度状态。
        "windows" => builder.icon(windows_mascot_icon(scale)),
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
        app.manage(WindowsTray {
            generation: AtomicUsize::new(0),
        });
        refresh(&tray);
        if let Some(window) = panel {
            // Tauri 的 ThemeChanged 仅在应用主题变化时触发；系统高对比度切换需监听原生消息。
            // HWND 句柄获取只能在 Windows 上编译，具体的 Win32 操作在平台层。
            #[cfg(windows)]
            {
                let observed = tray.clone();
                match window.hwnd() {
                    Ok(hwnd)
                        if orava_platform::tray::observe_appearance(
                            hwnd.0 as isize,
                            move || {
                                refresh(&observed);
                            },
                        ) => {}
                    _ => tracing::warn!("could not subscribe to native taskbar appearance changes"),
                }
            }
            window.on_window_event(move |event| {
                if matches!(
                    event,
                    WindowEvent::ThemeChanged(_) | WindowEvent::ScaleFactorChanged { .. }
                ) {
                    refresh(&tray);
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

fn refresh(tray: &TrayIcon<Wry>) {
    let app = tray.app_handle().clone();
    let revision = app
        .state::<WindowsTray>()
        .generation
        .fetch_add(1, Ordering::Relaxed)
        .wrapping_add(1);
    let tray = tray.clone();
    tauri::async_runtime::spawn(async move {
        if app
            .state::<WindowsTray>()
            .generation
            .load(Ordering::Relaxed)
            == revision
            && let Err(error) = render(tray, revision).await
        {
            tracing::warn!(%error, "failed to refresh system tray icon");
        }
    });
}

async fn render(tray: TrayIcon<Wry>, revision: usize) -> Result<()> {
    tauri::async_runtime::spawn_blocking(move || {
        let app = tray.app_handle();
        let high_contrast = orava_platform::tray::high_contrast_ink();
        if app
            .state::<WindowsTray>()
            .generation
            .load(Ordering::Relaxed)
            != revision
        {
            return Ok(());
        }
        tray.set_icon(Some(taskbar_icon(
            scale_for(app, Some(&tray)),
            high_contrast,
        )))
        .context("failed to replace tray icon")
    })
    .await?
}

fn taskbar_icon(scale: f64, high_contrast: Option<[u8; 3]>) -> Image<'static> {
    match high_contrast {
        Some(rgb) => with_ink(windows_icon(scale, false), Some(rgb)),
        None => windows_mascot_icon(scale),
    }
}

fn with_ink(source: Image<'static>, color: Option<[u8; 3]>) -> Image<'static> {
    let Some(rgb) = color else { return source };
    // 直接按小尺寸专稿的 alpha 蒙版着色。没有重采样，眼睛、尾巴和抗锯齿边缘都不变。
    let mut pixels = source.rgba().to_vec();
    for pixel in pixels.as_chunks_mut::<4>().0 {
        pixel[..3].copy_from_slice(&rgb);
    }
    Image::new_owned(pixels, source.width(), source.height())
}

fn windows_mascot_icon(scale: f64) -> Image<'static> {
    // 常规模式下固定使用透明底全彩红松鼠四档像素稿。
    let px = (16.0 * scale).round() as u32;
    match px {
        ..=17 => tauri::include_image!("icons/tray/tray-mascot-16.png"),
        18..=21 => tauri::include_image!("icons/tray/tray-mascot-20.png"),
        22..=27 => tauri::include_image!("icons/tray/tray-mascot-24.png"),
        _ => tauri::include_image!("icons/tray/tray-mascot-32.png"),
    }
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
    use std::collections::HashSet;

    use super::{taskbar_icon, windows_icon, windows_mascot_icon, with_ink};

    #[test]
    fn default_taskbar_icon_uses_full_color_mascot_at_every_native_size() {
        for (scale, size) in [
            (1.0, 16),
            (1.25, 20),
            (1.5, 24),
            (1.75, 32),
            (2.0, 32),
            (2.5, 32),
        ] {
            let expected = windows_mascot_icon(scale);
            assert_eq!((expected.width(), expected.height()), (size, size));
            let (pixels, remainder) = expected.rgba().as_chunks::<4>();
            assert!(remainder.is_empty());
            assert!(pixels.iter().any(|rgba| rgba[3] == 0));
            assert!(pixels.iter().any(|rgba| rgba[3] >= 250));
            let colors: HashSet<[u8; 3]> = pixels
                .iter()
                .filter(|rgba| rgba[3] >= 250)
                .map(|rgba| [rgba[0], rgba[1], rgba[2]])
                .collect();
            assert!(
                colors.len() > 2,
                "expected full-color mascot pixels at {size}px"
            );
            let icon = taskbar_icon(scale, None);
            assert_eq!((icon.width(), icon.height()), (size, size));
            assert_eq!(icon.rgba(), expected.rgba());
        }
    }

    #[test]
    fn high_contrast_falls_back_to_monochrome_silhouette_preserving_alpha() {
        let system = [255, 247, 0];
        for (scale, size) in [
            (1.0, 16),
            (1.25, 20),
            (1.5, 24),
            (1.75, 32),
            (2.0, 32),
            (2.5, 32),
        ] {
            let expected_mask = windows_icon(scale, false);
            let icon = taskbar_icon(scale, Some(system));
            assert_eq!((icon.width(), icon.height()), (size, size));
            for (pixel, original) in icon
                .rgba()
                .as_chunks::<4>()
                .0
                .iter()
                .zip(expected_mask.rgba().as_chunks::<4>().0)
            {
                assert_eq!(pixel[..3], system);
                assert_eq!(pixel[3], original[3]);
            }
        }
    }

    #[test]
    fn tray_tints_preserve_exact_alpha_and_automatic_native_ink() {
        for scale in [1.0, 1.25, 1.5, 1.75, 2.0, 2.5] {
            let light = windows_icon(scale, false);
            let dark = windows_icon(scale, true);
            for source in [&light, &dark] {
                assert_eq!(with_ink(source.clone(), None).rgba(), source.rgba());
                for rgb in [[0, 0, 0], [255, 255, 255], [3, 150, 241]] {
                    let icon = with_ink(source.clone(), Some(rgb));
                    assert_eq!(
                        (icon.width(), icon.height()),
                        (source.width(), source.height())
                    );
                    for (i, pixel) in icon.rgba().as_chunks::<4>().0.iter().enumerate() {
                        assert_eq!(pixel[..3], rgb);
                        assert_eq!(pixel[3], light.rgba()[i * 4 + 3]);
                        assert_eq!(pixel[3], dark.rgba()[i * 4 + 3]);
                    }
                }
            }
        }
    }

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
