//! 菜单栏使用小尺寸专稿；不把 Windows 窗口大图标再缩一遍。
use std::sync::atomic::{AtomicUsize, Ordering};

use anyhow::{Context, Result};
use tauri::{
    AppHandle, Manager, Theme, WindowEvent, Wry,
    image::Image,
    tray::{TrayIcon, TrayIconBuilder},
};

// 参考背景比设置预览更接近中间亮度，为任务栏半透明和抗锯齿留出余量。
const LIGHT_TASKBAR: [u8; 3] = [222, 222, 224];
const DARK_TASKBAR: [u8; 3] = [56, 56, 59];
const MIN_CONTRAST: f64 = 3.0;

// 显式换色与异步主题/DPI 刷新串行，旧的自动配色不能覆盖刚保存的选择。
struct WindowsTray {
    color: tokio::sync::Mutex<Option<[u8; 3]>>,
    generation: AtomicUsize,
}

pub(crate) fn color_supported(app: &AppHandle) -> bool {
    app.try_state::<WindowsTray>().is_some()
}

pub(crate) async fn set_color(app: &AppHandle, color: Option<[u8; 3]>) -> Result<()> {
    let style = app
        .try_state::<WindowsTray>()
        .context("tray color unavailable")?;
    let mut active = style.color.lock().await;
    let tray = app
        .tray_by_id(super::TRAY_ID)
        .context("system tray unavailable")?;
    render(tray, color).await?;
    *active = color;
    Ok(())
}

pub(super) fn install(
    app: &AppHandle,
    builder: TrayIconBuilder<Wry>,
    color: Option<[u8; 3]>,
) -> Result<()> {
    let scale = scale_for(app, None);
    let panel = app.get_webview_window("panel");
    let dark = panel.as_ref().and_then(|w| w.theme().ok()) != Some(Theme::Light);
    let platform = orava_platform::platform_name();
    let builder = match platform {
        // 先用可见的默认图标；不在 UI 线程读注册表。
        "windows" => builder.icon(if color.is_none() {
            windows_mascot_icon(scale)
        } else {
            windows_icon(scale, dark)
        }),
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
        // 先以默认全彩松鼠或窗口主题剪影显示，不为获取系统任务栏主题阻塞启动。
        app.manage(WindowsTray {
            color: tokio::sync::Mutex::new(color),
            generation: AtomicUsize::new(0),
        });
        refresh(&tray);
        if let Some(window) = panel {
            // Tauri 的 ThemeChanged 仅在应用主题变化时触发；Windows 模式可以单独切换。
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
        let style = app.state::<WindowsTray>();
        let active = style.color.lock().await;
        if style.generation.load(Ordering::Relaxed) == revision
            && let Err(error) = render(tray, *active).await
        {
            tracing::warn!(%error, "failed to refresh system tray icon");
        }
    });
}

async fn render(tray: TrayIcon<Wry>, color: Option<[u8; 3]>) -> Result<()> {
    tauri::async_runtime::spawn_blocking(move || {
        let app = tray.app_handle();
        let high_contrast = orava_platform::tray::high_contrast_ink();
        let dark = high_contrast.is_none()
            && orava_platform::tray::dark_taskbar().unwrap_or_else(|| {
                tracing::warn!("taskbar theme unavailable; using system window theme");
                app.get_webview_window("panel").and_then(|w| w.theme().ok()) != Some(Theme::Light)
            });
        tray.set_icon(Some(taskbar_icon(
            scale_for(app, Some(&tray)),
            color,
            dark,
            high_contrast,
        )))
        .context("failed to replace tray icon")
    })
    .await?
}

fn taskbar_icon(
    scale: f64,
    saved: Option<[u8; 3]>,
    dark: bool,
    high_contrast: Option<[u8; 3]>,
) -> Image<'static> {
    if high_contrast.is_none() && saved.is_none() {
        return windows_mascot_icon(scale);
    }
    let ink = high_contrast.or_else(|| saved.map(|rgb| readable_ink(rgb, dark)));
    with_ink(windows_icon(scale, dark), ink)
}

fn luminance(rgb: [u8; 3]) -> f64 {
    let [r, g, b] = rgb.map(|v| {
        let c = f64::from(v) / 255.0;
        if c <= 0.04045 {
            c / 12.92
        } else {
            ((c + 0.055) / 1.055).powf(2.4)
        }
    });
    0.2126 * r + 0.7152 * g + 0.0722 * b
}

fn contrast_ratio(a: f64, b: f64) -> f64 {
    (a.max(b) + 0.05) / (a.min(b) + 0.05)
}

fn mix_rgb(rgb: [u8; 3], target: u8, step: u16) -> [u8; 3] {
    rgb.map(|r| ((u16::from(r) * (255 - step) + u16::from(target) * step + 127) / 255) as u8)
}

fn readable_ink(rgb: [u8; 3], dark: bool) -> [u8; 3] {
    let bg = luminance(if dark { DARK_TASKBAR } else { LIGHT_TASKBAR });
    if contrast_ratio(luminance(rgb), bg) >= MIN_CONTRAST {
        return rgb;
    }
    let target = if dark { 255 } else { 0 };
    // 沿原色往白或黑最小幅度推进，保持单色、透明轮廓与保存的原始 RGB。
    let enough = |step| {
        let foreground = luminance(mix_rgb(rgb, target, step));
        (if dark {
            foreground >= bg
        } else {
            foreground <= bg
        }) && contrast_ratio(foreground, bg) >= MIN_CONTRAST
    };
    let mut first = 1;
    let mut last = 255;
    while first < last {
        let mid = (first + last) / 2;
        if enough(mid) {
            last = mid;
        } else {
            first = mid + 1;
        }
    }
    mix_rgb(rgb, target, first)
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
    // 默认未自定义纯色且非高对比度时，使用透明底全彩红松鼠四档像素稿。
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

    use super::{
        DARK_TASKBAR, LIGHT_TASKBAR, MIN_CONTRAST, contrast_ratio, luminance, readable_ink,
        taskbar_icon, windows_icon, windows_mascot_icon, with_ink,
    };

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
            for dark in [false, true] {
                let icon = taskbar_icon(scale, None, dark, None);
                assert_eq!((icon.width(), icon.height()), (size, size));
                assert_eq!(icon.rgba(), expected.rgba());
            }
        }
    }

    #[test]
    fn graphite_is_visible_on_dark_taskbar_at_every_native_size_without_touching_alpha() {
        let graphite = [41, 33, 41];
        assert!(contrast_ratio(luminance(graphite), luminance(DARK_TASKBAR)) < 1.4);
        assert_eq!(readable_ink(graphite, false), graphite);
        for (scale, px) in [(1.0, 16), (1.25, 20), (1.5, 24), (2.0, 32)] {
            let light = taskbar_icon(scale, Some(graphite), false, None);
            let dark = taskbar_icon(scale, Some(graphite), true, None);
            assert_eq!(dark.width(), px);
            assert_eq!(dark.height(), px);
            let legacy = windows_icon(scale, true);
            for ((on_light, on_dark), original) in light
                .rgba()
                .as_chunks::<4>()
                .0
                .iter()
                .zip(dark.rgba().as_chunks::<4>().0)
                .zip(legacy.rgba().as_chunks::<4>().0)
            {
                assert_eq!(on_dark[3], original[3]);
                assert_eq!(on_light[3], original[3]);
                if original[3] == 255 {
                    assert_eq!(on_light[..3], graphite);
                    let &[r, g, b, _] = on_dark;
                    assert_ne!([r, g, b], graphite);
                    assert!(
                        contrast_ratio(luminance([r, g, b]), luminance(DARK_TASKBAR))
                            >= MIN_CONTRAST
                    );
                }
            }
        }
    }

    #[test]
    fn taskbar_ink_preserves_enough_contrast_and_corrects_arbitrary_colors() {
        for rgb in [
            [0, 0, 0],
            [255, 255, 255],
            [56, 56, 59],
            [222, 222, 224],
            [196, 85, 67],
            [0, 133, 102],
            [123, 101, 222],
            [240, 230, 220],
            [113, 5, 10],
            [64, 255, 1],
            [70, 70, 70],
            [128, 128, 128],
        ] {
            for (dark, surface) in [(true, DARK_TASKBAR), (false, LIGHT_TASKBAR)] {
                let converted = readable_ink(rgb, dark);
                let bg = luminance(surface);
                let before = contrast_ratio(luminance(rgb), bg);
                assert!(contrast_ratio(luminance(converted), bg) >= MIN_CONTRAST);
                if before >= MIN_CONTRAST {
                    assert_eq!(converted, rgb);
                }
            }
        }
        for color in [None, Some([0, 0, 0]), Some([255, 255, 255])] {
            for dark in [false, true] {
                let system = [255, 247, 0];
                let img = taskbar_icon(1.0, color, dark, Some(system));
                assert!(
                    img.rgba()
                        .as_chunks::<4>()
                        .0
                        .iter()
                        .all(|p| p[..3] == system)
                );
            }
        }
    }

    #[test]
    fn preview_reference_palette_matches_native_policy() {
        let css = include_str!("../../../src/styles/tokens.css");
        for (key, [r, g, b]) in [("light", LIGHT_TASKBAR), ("dark", DARK_TASKBAR)] {
            assert!(css.contains(&format!("--tray-reference-{key}: #{r:02x}{g:02x}{b:02x};")));
        }
        assert!(css.contains(&format!("--tray-min-contrast: {MIN_CONTRAST};")));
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
