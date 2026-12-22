//! 分层窗要求从上到下排列的预乘 BGRA。
use super::*;
use crate::settings_model::EdgeDockEdge;

pub(super) fn pixels(bytes: &[u8], n: i32) -> anyhow::Result<Vec<u8>> {
    let src = image::load_from_memory(bytes)?.into_rgba8();
    let mut dst = vec![0; (n * n * 4) as usize];
    let (sx, sy) = (
        src.width() as f64 / n as f64,
        src.height() as f64 / n as f64,
    );
    for (i, out) in dst.as_chunks_mut::<4>().0.iter_mut().enumerate() {
        let (x, y) = ((i as i32 % n) as f64 * sx, (i as i32 / n) as f64 * sy);
        let mut sum = [0.; 4];
        for j in y.floor() as u32..((y + sy).ceil() as u32).min(src.height()) {
            for k in x.floor() as u32..((x + sx).ceil() as u32).min(src.width()) {
                let [r, g, b, a] = src.get_pixel(k, j).0;
                let area =
                    |p: f64, size: f64, q: u32| (p + size).min(q as f64 + 1.) - p.max(q as f64);
                let weight = area(x, sx, k) * area(y, sy, j) * a as f64 / (255. * sx * sy);
                for (s, c) in sum.iter_mut().zip([b, g, r, 255]) {
                    *s += c as f64 * weight;
                }
            }
        }
        out.copy_from_slice(&sum.map(|v| v.round() as u8));
    }
    Ok(dst)
}

/// 极简贴边小耳片（严格对齐 `dock.css` `.handle[data-style='minimal']`）：
/// 靠所停靠的屏幕边缘绘制纤细圆角胶囊耳片 + 柔和栗红橙微光与内侧高光脊线，不再画整只松鼠。
pub(crate) fn minimal_edge_pixels(n: i32, edge: EdgeDockEdge, dark: bool) -> Vec<u8> {
    let mut dst = vec![0u8; (n * n * 4) as usize];
    if n <= 0 {
        return dst;
    }
    let nf = n as f32;
    // 耳片底座宽度与垂直高度（占总高约 80%）
    let tab_w = (nf * 0.24).clamp(10.0, 22.0);
    let tab_h = (nf * 0.80).clamp(26.0, nf - 4.0);
    let top_y = (nf - tab_h) * 0.5;
    let bot_y = top_y + tab_h;
    let corner_r = (tab_w * 0.65).min(tab_h * 0.25);

    // 贴左缘或右缘的耳片外框
    let (tab_l, tab_r) = match edge {
        EdgeDockEdge::Left => (0.0, tab_w),
        EdgeDockEdge::Right => (nf - tab_w, nf),
    };

    // 核心发光条（4px ~ 6px 胶囊条，居中于耳片内）
    let bar_w = (nf * 0.09).clamp(4.0, 6.0);
    let bar_h = tab_h * 0.72;
    let bar_cx = match edge {
        EdgeDockEdge::Left => tab_w * 0.48,
        EdgeDockEdge::Right => nf - tab_w * 0.48,
    };
    let bar_cy = nf * 0.5;

    let surface: [u8; 4] = if dark {
        [0x2b, 0x2d, 0x31, 224]
    } else {
        [0xff, 0xfe, 0xfa, 232]
    };
    let border: [u8; 4] = if dark {
        [255, 255, 255, 68]
    } else {
        [0x45, 0x38, 0x32, 48]
    };
    let brand: [u8; 4] = if dark {
        [0xf2, 0x8c, 0x69, 255]
    } else {
        [0xa5, 0x46, 0x23, 255]
    };
    let glow: [u8; 4] = if dark {
        [0xf2, 0x8c, 0x69, 78]
    } else {
        [0xa5, 0x46, 0x23, 68]
    };

    let sdf_tab = |px: f32, py: f32| -> f32 {
        // 靠边一侧直角贴屏，朝向屏幕内侧圆角
        let (rx0, rx1) = match edge {
            EdgeDockEdge::Left => (tab_l - corner_r, tab_r),
            EdgeDockEdge::Right => (tab_l, tab_r + corner_r),
        };
        let cx = (rx0 + rx1) * 0.5;
        let cy = (top_y + bot_y) * 0.5;
        let hx = (rx1 - rx0) * 0.5 - corner_r;
        let hy = (bot_y - top_y) * 0.5 - corner_r;
        let qx = (px - cx).abs() - hx.max(0.0);
        let qy = (py - cy).abs() - hy.max(0.0);
        let outside = qx.max(0.0).hypot(qy.max(0.0)) + qx.max(qy).min(0.0) - corner_r;
        let clip_edge = match edge {
            EdgeDockEdge::Left => -px,
            EdgeDockEdge::Right => px - nf,
        };
        outside.max(clip_edge)
    };

    let sdf_pill = |px: f32, py: f32| -> f32 {
        let half_h = (bar_h - bar_w).max(0.0) * 0.5;
        let dy = (py - bar_cy).abs() - half_h;
        (px - bar_cx).hypot(dy.max(0.0)) - bar_w * 0.5
    };

    for (i, p) in dst.as_chunks_mut::<4>().0.iter_mut().enumerate() {
        let px = (i as i32 % n) as f32 + 0.5;
        let py = (i as i32 / n) as f32 + 0.5;

        let d_tab = sdf_tab(px, py);
        let d_pill = sdf_pill(px, py);
        if d_tab > 6.0 && d_pill > 7.0 {
            continue;
        }

        let mut acc = [0.0f32; 4]; // premultiplied BGRA
        let mut over = |color: [u8; 4], cover: f32| {
            let a = (cover.clamp(0.0, 1.0) * color[3] as f32 / 255.0).clamp(0.0, 1.0);
            if a <= 0.0 {
                return;
            }
            let src_bgra = [
                color[2] as f32 * a,
                color[1] as f32 * a,
                color[0] as f32 * a,
                255.0 * a,
            ];
            let inv = 1.0 - a;
            for k in 0..4 {
                acc[k] = src_bgra[k] + acc[k] * inv;
            }
        };

        // 外柔光
        if d_pill < 6.0 {
            let g = (1.0 - (d_pill.max(0.0) / 6.0)).powi(2);
            over(glow, g);
        }
        // 贴边玻璃耳片底板 + 细边框
        over(surface, 0.5 - d_tab);
        over(border, 1.0 - (d_tab.abs() - 0.3).max(0.0));
        // 中央品牌色极简竖条
        over(brand, 0.5 - d_pill);

        for (out, &v) in p.iter_mut().zip(&acc) {
            *out = v.round().clamp(0.0, 255.0) as u8;
        }
        // 确保预乘不变量 c <= alpha
        let alpha = p[3];
        for c in &mut p[..3] {
            if *c > alpha {
                *c = alpha;
            }
        }
    }
    dst
}

pub(super) fn badge(buf: &mut [u8], n: i32, scale: f32, dark: bool, hot: bool) {
    let (bg, fg, rim) = theme::badge(dark, hot);
    for (i, p) in buf.as_chunks_mut::<4>().0.iter_mut().enumerate() {
        let x = (i as i32 % n) as f32 + 0.5 - n as f32 + 12. * scale;
        let y = (i as i32 / n) as f32 + 0.5 - 12. * scale;
        let radius = x.hypot(y);
        if radius > 8. * scale + 0.5 {
            continue;
        }
        let mut over = |color: [u8; 4], cover: f32| {
            let a = cover.clamp(0., 1.) * color[3] as f32 / 255.;
            for (out, c) in p.iter_mut().zip([color[2], color[1], color[0], 255]) {
                *out = (*out as f32 * (1. - a) + c as f32 * a).round() as u8;
            }
        };
        over(bg, 8. * scale + 0.5 - radius);
        over(rim, 0.5 + scale * 0.5 - (radius - 7.5 * scale).abs());
        over(
            fg,
            (0.9 * scale + 0.5 - (x.abs() - y.abs()).abs() * std::f32::consts::FRAC_1_SQRT_2)
                .min(4. * scale + 0.5 - radius),
        );
    }
}

fn bitmap(n: i32, bytes: &[u8]) -> windows::core::Result<HBITMAP> {
    let info = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as _,
            biWidth: n,
            biHeight: -n,
            biPlanes: 1,
            biBitCount: 32,
            ..Default::default()
        },
        ..Default::default()
    };
    let mut bits = std::ptr::null_mut();
    assert_eq!(bytes.len(), (n * n * 4) as usize);
    // SAFETY: DIB 为 32 位，行宽天然四字节对齐；输入字节数严格等于分配大小。
    unsafe {
        let bmp = CreateDIBSection(None, &info, DIB_RGB_COLORS, &mut bits, None, 0)?;
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), bits.cast(), bytes.len());
        Ok(bmp)
    }
}

pub(super) fn draw(hwnd: HWND, n: i32, buf: &[u8]) -> windows::core::Result<()> {
    let mut frame = buf.to_vec();
    // WS_EX_LAYERED 的全透明像素会直接穿透，保留最小非零覆盖保证整个热区可点击。
    for p in frame.as_chunks_mut::<4>().0 {
        p[3] = p[3].max(1);
    }
    let bmp = bitmap(n, &frame)?;
    let blend = BLENDFUNCTION {
        SourceConstantAlpha: 255,
        AlphaFormat: AC_SRC_ALPHA as _,
        ..Default::default()
    };
    // SAFETY: 绘制期间保持源位图有效，先恢复原对象再释放 DC 和位图。
    unsafe {
        let dc = CreateCompatibleDC(None);
        let old = SelectObject(dc, bmp.into());
        let result = UpdateLayeredWindow(
            hwnd,
            None,
            None,
            Some(&SIZE { cx: n, cy: n }),
            Some(dc),
            Some(&POINT::default()),
            COLORREF(0),
            Some(&blend),
            ULW_ALPHA,
        );
        SelectObject(dc, old);
        let _ = DeleteDC(dc);
        let _ = DeleteObject(bmp.into());
        result
    }
}

pub(super) fn tray_icon() -> anyhow::Result<HICON> {
    let bytes = include_bytes!("../../../../app/src-tauri/icons/tray/tray-mascot-32.png");
    let bmp = bitmap(32, &pixels(bytes, 32)?)?;
    // SAFETY: CreateIconIndirect 复制两个位图，图标本身留给托盘退出时释放。
    unsafe {
        let mask = CreateBitmap(32, 32, 1, 1, Some([0u8; 128].as_ptr().cast()));
        let icon = CreateIconIndirect(&ICONINFO {
            fIcon: true.into(),
            hbmMask: mask,
            hbmColor: bmp,
            ..Default::default()
        });
        let _ = DeleteObject(mask.into());
        let _ = DeleteObject(bmp.into());
        Ok(icon?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn premultiplied_sizes_and_centered_badge() {
        for n in [40, 72, 96] {
            let buf = pixels(MASCOT, n).unwrap_or_default();
            assert_eq!(buf.len(), (n * n * 4) as usize);
            assert!(
                buf.as_chunks::<4>()
                    .0
                    .iter()
                    .all(|p| p[..3].iter().all(|c| *c <= p[3]))
            );
            let mut dots = vec![0; buf.len()];
            badge(&mut dots, n, 1., false, false);
            let sample = |x: i32, y: i32| dots[((y * n + x) * 4) as usize];
            for y in 4..20 {
                for x in n - 20..n - 4 {
                    assert_eq!(sample(x, y), sample(2 * n - 25 - x, 23 - y));
                }
            }
        }
    }

    #[test]
    fn minimal_edge_ear_tab_hugs_requested_edge_and_is_premultiplied() {
        for dark in [false, true] {
            let n = 60;
            let left = minimal_edge_pixels(n, EdgeDockEdge::Left, dark);
            let right = minimal_edge_pixels(n, EdgeDockEdge::Right, dark);
            assert_eq!(left.len(), (n * n * 4) as usize);
            assert_eq!(right.len(), (n * n * 4) as usize);

            // 验证所有像素满足预乘不变量 c <= alpha
            for buf in [&left, &right] {
                assert!(
                    buf.as_chunks::<4>()
                        .0
                        .iter()
                        .all(|p| p[..3].iter().all(|c| *c <= p[3]))
                );
            }

            // 左贴边耳片在左侧（x=4, y=30）不透明，右侧远端（x=55, y=30）透明
            let alpha_at = |buf: &[u8], x: i32, y: i32| buf[((y * n + x) * 4 + 3) as usize];
            assert!(alpha_at(&left, 4, 30) > 180);
            assert_eq!(alpha_at(&left, 55, 30), 0);

            // 右贴边耳片在右侧（x=55, y=30）不透明，左侧远端（x=4, y=30）透明
            assert!(alpha_at(&right, 55, 30) > 180);
            assert_eq!(alpha_at(&right, 4, 30), 0);
        }
    }
}
