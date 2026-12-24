//! 分层窗要求从上到下排列的预乘 BGRA。
use super::*;
use crate::settings_model::{EdgeDockEdge, EdgeDockStyle};

pub(crate) const DOCKED_IDLE_OPACITY: f32 = 0.68;

/// 贴边半藏态单侧裁切像素数（支持连续 `hover_t: 0.0..=1.0` 插值）：
/// - `hover_t = 0.0`：常态藏入约 45%（外露 ~55%，对齐 `dock.css`）
/// - `hover_t = 1.0`：悬停向屏幕内侧探出至藏入 36%（外露 ~64%，灵动探头）
pub(crate) fn docked_squirrel_hide_px(n: i32, hover_t: f32) -> i32 {
    if n <= 0 {
        return 0;
    }
    let t = hover_t.clamp(0.0, 1.0);
    let ratio = 0.45 + (0.36 - 0.45) * t;
    ((n as f32) * ratio)
        .round()
        .clamp(1.0, (n - 4).max(1) as f32) as i32
}

/// 根据贴边/悬浮状态、停靠方向与连续悬停进度 `hover_t`（`0.0..=1.0`）合成松鼠分层位图（预乘 BGRA）：
/// - 贴边态：窗内半藏裁切 + 水平镜像面向屏幕内侧（贴右朝左、贴左朝右）+ `0.68 -> 1.0` 平滑不透明度与探出位移
/// - 自由悬浮态：100% 完整绘制，不半藏裁切，不透明度 1.0
pub(crate) fn compose_squirrel_frame(
    base: &[u8],
    n: i32,
    edge: EdgeDockEdge,
    docked: bool,
    hover_t: f32,
) -> Vec<u8> {
    if !docked || n <= 0 {
        return base.to_vec();
    }
    let t = hover_t.clamp(0.0, 1.0);
    let mut dst = vec![0u8; (n * n * 4) as usize];
    let hide = docked_squirrel_hide_px(n, t);
    let opacity = DOCKED_IDLE_OPACITY + (1.0 - DOCKED_IDLE_OPACITY) * t;
    let flip_x = edge == EdgeDockEdge::Right;
    for y in 0..n {
        for x in 0..n {
            // 贴左：尾巴在左裁入左边界、头朝右露向屏内；贴右：水平镜像后尾巴在右裁入右边界、头朝左露向屏内
            let src_unflipped_x = match edge {
                EdgeDockEdge::Left => x + hide,
                EdgeDockEdge::Right => x - hide,
            };
            if src_unflipped_x < 0 || src_unflipped_x >= n {
                continue;
            }
            let sx = if flip_x {
                n - 1 - src_unflipped_x
            } else {
                src_unflipped_x
            };
            let si = ((y * n + sx) * 4) as usize;
            let di = ((y * n + x) * 4) as usize;
            let a = ((base[si + 3] as f32) * opacity).round().clamp(0.0, 255.0) as u8;
            if a == 0 {
                continue;
            }
            dst[di] = ((base[si] as f32) * opacity).round().min(a as f32) as u8;
            dst[di + 1] = ((base[si + 1] as f32) * opacity).round().min(a as f32) as u8;
            dst[di + 2] = ((base[si + 2] as f32) * opacity).round().min(a as f32) as u8;
            dst[di + 3] = a;
        }
    }
    dst
}

/// 计算悬停小 `×` 关闭徽标圆心（绘制与点击命中共用唯一真源）：
/// - 自由悬浮态：右上角
/// - 贴左边态：外露松鼠/边条右侧上角（面向屏幕内侧，不被左屏边切掉）
/// - 贴右边态：外露松鼠/边条左侧上角（面向屏幕内侧，不被右屏边切掉）
pub(crate) fn close_badge_center(
    n: i32,
    scale: f32,
    style: EdgeDockStyle,
    edge: EdgeDockEdge,
    docked: bool,
) -> (f32, f32) {
    let nf = n as f32;
    let pad = (9.0 * scale).min(nf * 0.5);
    let max_pos = (nf - pad).max(pad);
    let cy = (12.0 * scale).clamp(pad, max_pos);
    let cx = if !docked {
        (nf - 12.0 * scale).clamp(pad, max_pos)
    } else if style == EdgeDockStyle::Minimal {
        let tab_w = (nf * 0.24).clamp(10.0, 22.0);
        match edge {
            EdgeDockEdge::Left => (tab_w + 4.0 * scale).clamp(pad, max_pos),
            EdgeDockEdge::Right => (nf - tab_w - 4.0 * scale).clamp(pad, max_pos),
        }
    } else {
        let hide_px = docked_squirrel_hide_px(n, 1.0) as f32;
        match edge {
            EdgeDockEdge::Left => ((nf - hide_px) - 4.0 * scale).clamp(pad, max_pos),
            EdgeDockEdge::Right => (hide_px + 4.0 * scale).clamp(pad, max_pos),
        }
    };
    (cx, cy)
}

/// 判断窗口局部坐标是否命中小 `×` 关闭徽标热区（与 `close_badge_center` 严格同步）。
pub(crate) fn hit_close_badge(
    local_x: f32,
    local_y: f32,
    n: i32,
    scale: f32,
    style: EdgeDockStyle,
    edge: EdgeDockEdge,
    docked: bool,
) -> bool {
    let (cx, cy) = close_badge_center(n, scale, style, edge, docked);
    let hit_r = 11.0 * scale;
    (local_x - cx).hypot(local_y - cy) <= hit_r
}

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
        [0x29, 0x28, 0x27, 224]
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

#[cfg(test)]
pub(super) fn badge(buf: &mut [u8], n: i32, scale: f32, dark: bool, hot: bool, cx: f32, cy: f32) {
    badge_with_opacity(buf, n, scale, dark, hot, cx, cy, 1.0);
}

#[allow(clippy::too_many_arguments)]
pub(super) fn badge_with_opacity(
    buf: &mut [u8],
    n: i32,
    scale: f32,
    dark: bool,
    hot: bool,
    cx: f32,
    cy: f32,
    opacity: f32,
) {
    let op = opacity.clamp(0.0, 1.0);
    if op <= 0.001 {
        return;
    }
    let (bg, fg, rim) = theme::badge(dark, hot);
    for (i, p) in buf.as_chunks_mut::<4>().0.iter_mut().enumerate() {
        let x = (i as i32 % n) as f32 + 0.5 - cx;
        let y = (i as i32 / n) as f32 + 0.5 - cy;
        let radius = x.hypot(y);
        if radius > 8. * scale + 0.5 {
            continue;
        }
        let mut over = |color: [u8; 4], cover: f32| {
            let a = cover.clamp(0., 1.) * op * color[3] as f32 / 255.;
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
    // 保持全透明（alpha == 0）区域鼠标穿透，仅非透明松鼠/耳片/关闭按钮区域响应点击与悬停。
    let bmp = bitmap(n, buf)?;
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
    let bytes = include_bytes!("../../assets/tray-mascot-32.png");
    icon_from_png(bytes, 32)
}

fn icon_from_png(bytes: &[u8], size: i32) -> anyhow::Result<HICON> {
    let n = size.max(1);
    let bmp = bitmap(n, &pixels(bytes, n)?)?;
    // SAFETY: CreateIconIndirect 复制两个位图，返回的新 HICON 由调用方在不再使用时 DestroyIcon。
    unsafe {
        // CreateBitmap 要求每行按 WORD（2 字节）对齐。
        let row_bytes = (n as usize).div_ceil(16) * 2;
        let mask_len = (row_bytes * (n as usize)).max(2);
        let mask_bits = vec![0u8; mask_len];
        let mask = CreateBitmap(n, n, 1, 1, Some(mask_bits.as_ptr().cast()));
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

/// 从标准 `.ico` 容器中选择最接近目标像素尺寸的内嵌 PNG 帧（平局优先更大尺寸以保证清晰下采样）。
pub(super) fn select_ico_png(ico: &[u8], target: i32) -> Option<&[u8]> {
    const PNG_SIG: &[u8; 8] = b"\x89PNG\r\n\x1a\n";
    if ico.len() < 6 {
        return None;
    }
    let reserved = u16::from_le_bytes([ico[0], ico[1]]);
    let img_type = u16::from_le_bytes([ico[2], ico[3]]);
    let count = u16::from_le_bytes([ico[4], ico[5]]) as usize;
    if reserved != 0 || img_type != 1 || count == 0 {
        return None;
    }
    let dir_end = 6usize.checked_add(count.checked_mul(16)?)?;
    if ico.len() < dir_end {
        return None;
    }
    let want = target.max(1);
    let mut best: Option<(i32, i32, &[u8])> = None;
    for i in 0..count {
        let off = 6 + i * 16;
        let w = match ico[off] {
            0 => 256,
            v => v as i32,
        };
        let size =
            u32::from_le_bytes([ico[off + 8], ico[off + 9], ico[off + 10], ico[off + 11]]) as usize;
        let img_off =
            u32::from_le_bytes([ico[off + 12], ico[off + 13], ico[off + 14], ico[off + 15]])
                as usize;
        let Some(img_end) = img_off.checked_add(size) else {
            continue;
        };
        if img_end > ico.len() || size < PNG_SIG.len() {
            continue;
        }
        let slice = &ico[img_off..img_end];
        if !slice.starts_with(PNG_SIG) {
            continue;
        }
        let diff = (w - want).abs();
        let better = match best {
            None => true,
            Some((best_diff, best_w, _)) => diff < best_diff || (diff == best_diff && w > best_w),
        };
        if better {
            best = Some((diff, w, slice));
        }
    }
    best.map(|(_, _, slice)| slice)
}

/// 从内嵌 `icon.ico` 解析并创建指定尺寸的 `HICON`（调用方负责 `DestroyIcon`）。
pub(super) fn icon_from_ico(ico: &[u8], size: i32) -> anyhow::Result<HICON> {
    let png = select_ico_png(ico, size)
        .ok_or_else(|| anyhow::anyhow!("icon.ico does not contain a valid PNG frame"))?;
    icon_from_png(png, size)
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
            let (cx, cy) =
                close_badge_center(n, 1., EdgeDockStyle::Squirrel, EdgeDockEdge::Right, false);
            badge(&mut dots, n, 1., false, false, cx, cy);
            let sample = |x: i32, y: i32| dots[((y * n + x) * 4) as usize];
            for y in 4..20 {
                for x in n - 20..n - 4 {
                    assert_eq!(sample(x, y), sample(2 * n - 25 - x, 23 - y));
                }
            }
        }
    }

    #[test]
    fn docked_squirrel_half_hides_peeks_on_hover_and_restores_full_when_floating() {
        let n = 64;
        let base = pixels(MASCOT, n).unwrap_or_default();
        let alpha_at = |buf: &[u8], x: i32, y: i32| buf[((y * n + x) * 4 + 3) as usize];
        let max_alpha = |buf: &[u8]| {
            buf.as_chunks::<4>()
                .0
                .iter()
                .map(|p| p[3])
                .max()
                .unwrap_or(0)
        };
        let col_has_ink = |buf: &[u8], x: i32| (0..n).any(|y| alpha_at(buf, x, y) > 0);
        let first_ink_col = |buf: &[u8]| (0..n).find(|&x| col_has_ink(buf, x)).unwrap_or(n);
        let last_ink_col = |buf: &[u8]| (0..n).rev().find(|&x| col_has_ink(buf, x)).unwrap_or(0);

        let base_peak = max_alpha(&base);
        assert!(
            base_peak >= 250,
            "expected opaque mascot core, got {base_peak}"
        );

        // 1. 贴右半藏态：最左侧大块全透明（click-through），最右侧贴边非空且常态 alpha ≈ 0.68
        let right_idle = compose_squirrel_frame(&base, n, EdgeDockEdge::Right, true, 0.0);
        let right_hide = docked_squirrel_hide_px(n, 0.0);
        for x in 0..right_hide {
            assert!(
                !col_has_ink(&right_idle, x),
                "right idle col {x} must be transparent"
            );
        }
        assert!(
            col_has_ink(&right_idle, n - 1),
            "right docked edge must touch right border"
        );
        let idle_peak = max_alpha(&right_idle);
        let expected_idle = (base_peak as f32 * DOCKED_IDLE_OPACITY).round() as u8;
        assert!(
            idle_peak.abs_diff(expected_idle) <= 2,
            "expected idle alpha ~{expected_idle}, got {idle_peak}"
        );

        // 2. 贴左半藏态对称：最右侧大块全透明，最左侧贴边非空且常态 alpha ≈ 0.68
        let left_idle = compose_squirrel_frame(&base, n, EdgeDockEdge::Left, true, 0.0);
        for x in (n - right_hide)..n {
            assert!(
                !col_has_ink(&left_idle, x),
                "left idle col {x} must be transparent"
            );
        }
        assert!(
            col_has_ink(&left_idle, 0),
            "left docked edge must touch left border"
        );
        assert!(max_alpha(&left_idle).abs_diff(expected_idle) <= 2);

        // 3. 悬停态：alpha 恢复 1.0（与原图峰值一致），且向屏幕内侧多探出一截
        let right_hover = compose_squirrel_frame(&base, n, EdgeDockEdge::Right, true, 1.0);
        let left_hover = compose_squirrel_frame(&base, n, EdgeDockEdge::Left, true, 1.0);
        assert_eq!(max_alpha(&right_hover), base_peak);
        assert_eq!(max_alpha(&left_hover), base_peak);
        assert!(
            first_ink_col(&right_hover) < first_ink_col(&right_idle),
            "right hover must peek further left into screen"
        );
        assert!(
            last_ink_col(&left_hover) > last_ink_col(&left_idle),
            "left hover must peek further right into screen"
        );

        // 3b. 连续 hover_t 插值单调性：0.0 -> 0.5 -> 1.0 期间外露位移与不透明度严格平滑过渡且满足预乘不变量
        let right_mid = compose_squirrel_frame(&base, n, EdgeDockEdge::Right, true, 0.5);
        let mid_peak = max_alpha(&right_mid);
        let expected_mid = (base_peak as f32 * ((DOCKED_IDLE_OPACITY + 1.0) * 0.5)).round() as u8;
        assert!(
            mid_peak.abs_diff(expected_mid) <= 2,
            "expected mid alpha ~{expected_mid}, got {mid_peak}"
        );
        assert!(first_ink_col(&right_hover) <= first_ink_col(&right_mid));
        assert!(first_ink_col(&right_mid) <= first_ink_col(&right_idle));
        assert!(
            right_mid
                .as_chunks::<4>()
                .0
                .iter()
                .all(|p| p[..3].iter().all(|c| *c <= p[3])),
            "intermediate hover_t frame must remain premultiplied"
        );
        assert!(docked_squirrel_hide_px(n, 0.0) > docked_squirrel_hide_px(n, 0.5));
        assert!(docked_squirrel_hide_px(n, 0.5) > docked_squirrel_hide_px(n, 1.0));
        // 越界 hover_t 安全钳制
        assert_eq!(
            docked_squirrel_hide_px(n, -0.5),
            docked_squirrel_hide_px(n, 0.0)
        );
        assert_eq!(
            docked_squirrel_hide_px(n, 1.8),
            docked_squirrel_hide_px(n, 1.0)
        );

        // 4. 自由悬浮态：100% 完整绘制，无半藏裁切且不透明度 1.0
        let floating = compose_squirrel_frame(&base, n, EdgeDockEdge::Right, false, 0.0);
        assert_eq!(floating, base);
        assert_eq!(max_alpha(&floating), base_peak);
        assert!(first_ink_col(&floating) < first_ink_col(&right_hover));

        // 5. 贴左 / 贴右 / 悬浮三种状态下小 × 关闭徽标绘制圆心与命中区域完全一致，且朝向屏幕内侧
        for (edge, docked) in [
            (EdgeDockEdge::Right, true),
            (EdgeDockEdge::Left, true),
            (EdgeDockEdge::Right, false),
        ] {
            let (cx, cy) = close_badge_center(n, 1.0, EdgeDockStyle::Squirrel, edge, docked);
            assert!(hit_close_badge(
                cx,
                cy,
                n,
                1.0,
                EdgeDockStyle::Squirrel,
                edge,
                docked
            ));
            assert!(!hit_close_badge(
                cx + 24.0,
                cy + 24.0,
                n,
                1.0,
                EdgeDockStyle::Squirrel,
                edge,
                docked
            ));
            let mut layer = vec![0u8; (n * n * 4) as usize];
            badge(&mut layer, n, 1.0, true, true, cx, cy);
            assert!(
                alpha_at(&layer, cx.round() as i32, cy.round() as i32) > 200,
                "badge center must be opaque at ({cx}, {cy})"
            );
        }
        let (rx, _) =
            close_badge_center(n, 1.0, EdgeDockStyle::Squirrel, EdgeDockEdge::Right, true);
        let (lx, _) = close_badge_center(n, 1.0, EdgeDockStyle::Squirrel, EdgeDockEdge::Left, true);
        let (fx, _) =
            close_badge_center(n, 1.0, EdgeDockStyle::Squirrel, EdgeDockEdge::Right, false);
        assert!(
            rx < fx,
            "right-docked close badge should sit inward (left of floating corner)"
        );
        assert!(
            lx > n as f32 * 0.4 && lx < n as f32 - 8.0,
            "left-docked close badge should sit on inward upper-right"
        );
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

    #[test]
    fn app_icon_ico_selects_frames_and_creates_releasable_hicons() {
        let ico = include_bytes!("../../assets/icon.ico");
        for target in [16, 20, 24, 32, 48, 64, 256] {
            let png = select_ico_png(ico, target)
                .unwrap_or_else(|| panic!("expected PNG frame for {target}px"));
            assert!(png.starts_with(b"\x89PNG\r\n\x1a\n"));
            let decoded = image::load_from_memory(png)
                .unwrap_or_else(|e| panic!("failed to decode {target}px frame: {e}"));
            assert_eq!(decoded.width() as i32, target);
            assert_eq!(decoded.height() as i32, target);
        }
        assert!(select_ico_png(&[], 32).is_none());
        assert!(select_ico_png(&[0, 0, 2, 0, 1, 0], 32).is_none());

        let big = icon_from_ico(ico, 32).unwrap_or_else(|e| panic!("big icon failed: {e}"));
        let small = icon_from_ico(ico, 16).unwrap_or_else(|e| panic!("small icon failed: {e}"));
        assert!(!big.is_invalid());
        assert!(!small.is_invalid());
        // SAFETY: 仅销毁本测试刚刚创建的自有 HICON。
        unsafe {
            assert!(DestroyIcon(big).is_ok());
            assert!(DestroyIcon(small).is_ok());
        }
    }
}
