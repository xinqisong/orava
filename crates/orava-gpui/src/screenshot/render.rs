//! 纯 Rust 离屏截屏合成引擎：
//! - 解析 `orava-platform` 的 32bpp BGRA BMP 冻结帧
//! - 高保真栅格化矩形、椭圆、箭头、画笔、实线、虚线、原图网格对齐马赛克、中英文文字标注与最终实色遮盖
//! - 输出合法 PNG 字节流，并提供放大镜像素块采样

use crate::{
    native,
    screenshot::{
        geometry::{PixelPoint, PixelRect, SizePx},
        model::{
            Annotation, EditorTool, InkColor, STEP_RADIUS_MAX, STEP_RADIUS_MIN,
            step_digit_font_size, step_halo_width,
        },
    },
};
use anyhow::{Result, bail};
use image::{ImageFormat, Rgba, RgbaImage};
use std::io::Cursor;

/// 解析 `orava_platform::screenshot::ScreenFrame.bmp`（32bpp BGRA DIB）为 `RgbaImage`。
pub fn decode_screen_bmp(bmp: &[u8]) -> Result<RgbaImage> {
    if bmp.len() < 54 || &bmp[0..2] != b"BM" {
        bail!("invalid BMP header");
    }
    let data_offset = u32::from_le_bytes([bmp[10], bmp[11], bmp[12], bmp[13]]) as usize;
    let width_i32 = i32::from_le_bytes([bmp[18], bmp[19], bmp[20], bmp[21]]);
    let height_i32 = i32::from_le_bytes([bmp[22], bmp[23], bmp[24], bmp[25]]);
    let bpp = u16::from_le_bytes([bmp[28], bmp[29]]);
    if data_offset < 54 || width_i32 <= 0 || height_i32 == 0 || bpp != 32 {
        bail!("unsupported BMP geometry or bit depth");
    }
    let width = width_i32 as u32;
    let top_down = height_i32 < 0;
    let height = height_i32.unsigned_abs();
    let expected = (width as usize)
        .checked_mul(height as usize)
        .and_then(|px| px.checked_mul(4))
        .ok_or_else(|| anyhow::anyhow!("BMP size overflow"))?;
    let pixels = bmp
        .get(data_offset..data_offset.saturating_add(expected))
        .ok_or_else(|| anyhow::anyhow!("truncated BMP pixel payload"))?;

    let mut out = vec![0u8; expected];
    let row_bytes = width as usize * 4;
    for y in 0..height as usize {
        let src_y = if top_down { y } else { height as usize - 1 - y };
        let src_row = &pixels[src_y * row_bytes..(src_y + 1) * row_bytes];
        let dst_row = &mut out[y * row_bytes..(y + 1) * row_bytes];
        for (s, d) in src_row
            .as_chunks::<4>()
            .0
            .iter()
            .zip(dst_row.as_chunks_mut::<4>().0.iter_mut())
        {
            // BGRA -> RGBA (opaque)
            d[0] = s[2];
            d[1] = s[1];
            d[2] = s[0];
            d[3] = 255;
        }
    }
    RgbaImage::from_raw(width, height, out)
        .ok_or_else(|| anyhow::anyhow!("failed to construct RgbaImage"))
}

/// 将 `RgbaImage` 编码为标准 PNG 字节流。
pub fn encode_png(image: &RgbaImage) -> Result<Vec<u8>> {
    let mut out = Cursor::new(Vec::new());
    image.write_to(&mut out, ImageFormat::Png)?;
    Ok(out.into_inner())
}

/// 从原始定格截图底图中裁剪选区纯 RGBA 像素（不含暗遮罩、选框线条或标注）。
/// 选区坐标以底图左上角为 `(0, 0)`，对负坐标、越界、0 宽/0 高与整数溢出做全边界安全防御。
pub fn extract_crop_rgba(source: &RgbaImage, crop: PixelRect) -> Option<(u32, u32, Vec<u8>)> {
    let Ok(src_w) = i32::try_from(source.width()) else {
        return None;
    };
    let Ok(src_h) = i32::try_from(source.height()) else {
        return None;
    };
    if src_w <= 0 || src_h <= 0 || crop.width <= 0 || crop.height <= 0 {
        return None;
    }
    let cx = crop.x.max(0);
    let cy = crop.y.max(0);
    if cx >= src_w || cy >= src_h {
        return None;
    }
    let right = crop.right().min(src_w);
    let bottom = crop.bottom().min(src_h);
    let cw = right.saturating_sub(cx);
    let ch = bottom.saturating_sub(cy);
    if cw <= 0 || ch <= 0 {
        return None;
    }
    let w = cw as u32;
    let h = ch as u32;
    let total_bytes = (w as usize).checked_mul(h as usize)?.checked_mul(4)?;
    let src_stride = (source.width() as usize).checked_mul(4)?;
    let row_bytes = (w as usize).checked_mul(4)?;
    let src_raw = source.as_raw();
    let mut rgba = Vec::with_capacity(total_bytes);
    let x_byte_off = (cx as usize).checked_mul(4)?;
    for y in 0..ch as usize {
        let row_start = (cy as usize + y)
            .checked_mul(src_stride)?
            .checked_add(x_byte_off)?;
        let row_end = row_start.checked_add(row_bytes)?;
        rgba.extend_from_slice(src_raw.get(row_start..row_end)?);
    }
    Some((w, h, rgba))
}

/// 将源图像裁剪到 `crop` 并叠加所有标注后合成输出 `RgbaImage`。
pub fn composite_annotations(
    source: &RgbaImage,
    crop: PixelRect,
    marks: &[Annotation],
) -> Result<RgbaImage> {
    let src_w = source.width() as i32;
    let src_h = source.height() as i32;
    if src_w <= 0 || src_h <= 0 {
        bail!("empty source image");
    }
    let cx = crop.x.max(0);
    let cy = crop.y.max(0);
    let cw = crop.right().min(src_w).saturating_sub(cx);
    let ch = crop.bottom().min(src_h).saturating_sub(cy);
    if cw <= 0 || ch <= 0 {
        bail!("empty screenshot intersection");
    }
    let clamped_crop = PixelRect::new(cx, cy, cw, ch);

    let mut canvas = RgbaImage::new(cw as u32, ch as u32);
    for y in 0..ch {
        for x in 0..cw {
            let p = *source.get_pixel((cx + x) as u32, (cy + y) as u32);
            canvas.put_pixel(x as u32, y as u32, p);
        }
    }

    let source_bounds = SizePx::new(src_w, src_h);

    // 第一遍：绘制除实色遮盖外的所有标注（与 paintCapture.ts 保持一致）
    for mark in marks {
        if mark.tool == EditorTool::Cover || !mark.is_usable() {
            continue;
        }
        match mark.tool {
            EditorTool::Move | EditorTool::Cover => {}
            EditorTool::Mosaic => {
                apply_mosaic(&mut canvas, source, clamped_crop, mark, source_bounds);
            }
            EditorTool::Rect => draw_rect(&mut canvas, clamped_crop, mark),
            EditorTool::Ellipse => draw_ellipse(&mut canvas, clamped_crop, mark),
            EditorTool::Line => draw_line(&mut canvas, clamped_crop, mark, false),
            EditorTool::Dash => draw_line(&mut canvas, clamped_crop, mark, true),
            EditorTool::Arrow => draw_arrow(&mut canvas, clamped_crop, mark),
            EditorTool::Pen => draw_pen(&mut canvas, clamped_crop, mark),
            EditorTool::Text => draw_text(&mut canvas, clamped_crop, mark),
            EditorTool::Step => draw_step(&mut canvas, clamped_crop, mark),
        }
    }

    // 第二遍：实色遮盖永远最后绘制，确保后续画笔或马赛克无法透出被遮盖的敏感像素。
    let cover_rgba = InkColor::Cover.rgba();
    for mark in marks {
        if mark.tool != EditorTool::Cover || !mark.is_usable() {
            continue;
        }
        if let Some(rect) = mark.rect_in(source_bounds) {
            fill_clipped_rect(&mut canvas, clamped_crop, rect, cover_rgba);
        }
    }

    Ok(canvas)
}

/// 一步完成裁剪、标注合成与 PNG 编码。
pub fn render_crop_png(
    source: &RgbaImage,
    crop: PixelRect,
    marks: &[Annotation],
) -> Result<Vec<u8>> {
    let img = composite_annotations(source, crop, marks)?;
    encode_png(&img)
}

/// 采样光标周围 `(2*half+1) × (2*half+1)` 的像素网格与中心像素 RGB，用于放大镜预览。
pub fn sample_magnifier_grid(
    source: &RgbaImage,
    center_x: i32,
    center_y: i32,
    half_cells: i32,
) -> (Vec<[u8; 3]>, [u8; 3]) {
    let half_cells = half_cells.clamp(0, 64);
    let side = (half_cells * 2 + 1).max(1) as usize;
    let mut grid = Vec::with_capacity(side * side);
    let max_x = source.width().saturating_sub(1) as i32;
    let max_y = source.height().saturating_sub(1) as i32;

    let sample = |x: i32, y: i32| -> [u8; 3] {
        if source.width() == 0 || source.height() == 0 {
            return [0; 3];
        }
        let px = source.get_pixel(x.clamp(0, max_x) as u32, y.clamp(0, max_y) as u32);
        [px.0[0], px.0[1], px.0[2]]
    };

    for dy in -half_cells..=half_cells {
        for dx in -half_cells..=half_cells {
            grid.push(sample(
                center_x.saturating_add(dx),
                center_y.saturating_add(dy),
            ));
        }
    }
    (grid, sample(center_x, center_y))
}

#[inline]
fn blend_pixel(canvas: &mut RgbaImage, x: i32, y: i32, color: [u8; 4], coverage: f32) {
    if x < 0 || y < 0 || x >= canvas.width() as i32 || y >= canvas.height() as i32 {
        return;
    }
    let a = (coverage.clamp(0.0, 1.0) * (color[3] as f32 / 255.0)).clamp(0.0, 1.0);
    if a <= 0.0 {
        return;
    }
    let dst = canvas.get_pixel_mut(x as u32, y as u32);
    if a >= 0.999 {
        *dst = Rgba([color[0], color[1], color[2], 255]);
        return;
    }
    let inv = 1.0 - a;
    dst.0[0] = (color[0] as f32 * a + dst.0[0] as f32 * inv).round() as u8;
    dst.0[1] = (color[1] as f32 * a + dst.0[1] as f32 * inv).round() as u8;
    dst.0[2] = (color[2] as f32 * a + dst.0[2] as f32 * inv).round() as u8;
    dst.0[3] = 255;
}

fn fill_clipped_rect(canvas: &mut RgbaImage, crop: PixelRect, rect: PixelRect, color: [u8; 4]) {
    let x0 = (rect.x - crop.x).max(0);
    let y0 = (rect.y - crop.y).max(0);
    let x1 = (rect.right() - crop.x).min(crop.width);
    let y1 = (rect.bottom() - crop.y).min(crop.height);
    if x0 >= x1 || y0 >= y1 {
        return;
    }
    let px = Rgba([color[0], color[1], color[2], 255]);
    for y in y0..y1 {
        for x in x0..x1 {
            canvas.put_pixel(x as u32, y as u32, px);
        }
    }
}

/// 严格对齐 `paintCapture.ts`：马赛克网格锚定在原图坐标 `(floor(x/block)*block)`，不因选区移动或缩放重排像素块。
fn apply_mosaic(
    canvas: &mut RgbaImage,
    source: &RgbaImage,
    crop: PixelRect,
    mark: &Annotation,
    source_bounds: SizePx,
) {
    let Some(rect) = mark.rect_in(source_bounds) else {
        return;
    };
    if !rect.intersects(crop) {
        return;
    }
    let block = (mark.mosaic_size as i32).max(1);
    let grid_left = rect.x.div_euclid(block) * block;
    let grid_top = rect.y.div_euclid(block) * block;
    let cols = ((rect.right() - grid_left) + block - 1) / block;
    let rows = ((rect.bottom() - grid_top) + block - 1) / block;

    for row in 0..rows {
        let ty0 = grid_top + row * block;
        let ty1 = (ty0 + block).min(source_bounds.height);
        if ty0 >= ty1 {
            continue;
        }
        for col in 0..cols {
            let tx0 = grid_left + col * block;
            let tx1 = (tx0 + block).min(source_bounds.width);
            if tx0 >= tx1 {
                continue;
            }
            // 计算该网格块内源图有效像素的均值，边缘窄块不混入越界像素
            let mut sum_r = 0u64;
            let mut sum_g = 0u64;
            let mut sum_b = 0u64;
            let mut count = 0u64;
            for sy in ty0..ty1 {
                for sx in tx0..tx1 {
                    let p = source.get_pixel(sx as u32, sy as u32).0;
                    sum_r += u64::from(p[0]);
                    sum_g += u64::from(p[1]);
                    sum_b += u64::from(p[2]);
                    count += 1;
                }
            }
            if count == 0 {
                continue;
            }
            let avg = Rgba([
                ((sum_r + count / 2) / count) as u8,
                ((sum_g + count / 2) / count) as u8,
                ((sum_b + count / 2) / count) as u8,
                255,
            ]);

            // 将块裁剪到 rect ∩ crop 后填充到画布
            let fx0 = tx0.max(rect.x).max(crop.x) - crop.x;
            let fy0 = ty0.max(rect.y).max(crop.y) - crop.y;
            let fx1 = tx1.min(rect.right()).min(crop.right()) - crop.x;
            let fy1 = ty1.min(rect.bottom()).min(crop.bottom()) - crop.y;
            for y in fy0..fy1 {
                for x in fx0..fx1 {
                    canvas.put_pixel(x as u32, y as u32, avg);
                }
            }
        }
    }
}

/// 抗锯齿粗线段（带圆头端点，使用精确点到线段有向距离场）。
fn draw_segment(canvas: &mut RgbaImage, a: PixelPoint, b: PixelPoint, width: f32, color: [u8; 4]) {
    let radius = (width * 0.5).max(0.5);
    let pad = (radius + 1.5).ceil() as i32;
    let min_x = (a.x.min(b.x).floor() as i32 - pad).max(0);
    let max_x = (a.x.max(b.x).ceil() as i32 + pad).min(canvas.width() as i32 - 1);
    let min_y = (a.y.min(b.y).floor() as i32 - pad).max(0);
    let max_y = (a.y.max(b.y).ceil() as i32 + pad).min(canvas.height() as i32 - 1);
    if min_x > max_x || min_y > max_y {
        return;
    }

    let vx = b.x - a.x;
    let vy = b.y - a.y;
    let len_sq = vx * vx + vy * vy;

    for y in min_y..=max_y {
        let py = y as f32 + 0.5;
        for x in min_x..=max_x {
            let px = x as f32 + 0.5;
            let dist = if len_sq <= 1e-6 {
                (px - a.x).hypot(py - a.y)
            } else {
                let t = (((px - a.x) * vx + (py - a.y) * vy) / len_sq).clamp(0.0, 1.0);
                let proj_x = a.x + t * vx;
                let proj_y = a.y + t * vy;
                (px - proj_x).hypot(py - proj_y)
            };
            let cov = (radius + 0.5 - dist).clamp(0.0, 1.0);
            if cov > 0.0 {
                blend_pixel(canvas, x, y, color, cov);
            }
        }
    }
}

fn to_local(p: PixelPoint, crop: PixelRect) -> PixelPoint {
    PixelPoint::new(p.x - crop.x as f32, p.y - crop.y as f32)
}

fn draw_rect(canvas: &mut RgbaImage, crop: PixelRect, mark: &Annotation) {
    let (Some(&p0), Some(&p1)) = (mark.points.first(), mark.points.last()) else {
        return;
    };
    let a = to_local(p0, crop);
    let b = to_local(p1, crop);
    let left = a.x.min(b.x);
    let right = a.x.max(b.x);
    let top = a.y.min(b.y);
    let bottom = a.y.max(b.y);
    let w = mark.line_width as f32;

    let tl = PixelPoint::new(left, top);
    let tr = PixelPoint::new(right, top);
    let br = PixelPoint::new(right, bottom);
    let bl = PixelPoint::new(left, bottom);
    draw_segment(canvas, tl, tr, w, mark.color);
    draw_segment(canvas, tr, br, w, mark.color);
    draw_segment(canvas, br, bl, w, mark.color);
    draw_segment(canvas, bl, tl, w, mark.color);
}

fn draw_ellipse(canvas: &mut RgbaImage, crop: PixelRect, mark: &Annotation) {
    let (Some(&p0), Some(&p1)) = (mark.points.first(), mark.points.last()) else {
        return;
    };
    let a = to_local(p0, crop);
    let b = to_local(p1, crop);
    let cx = (a.x + b.x) * 0.5;
    let cy = (a.y + b.y) * 0.5;
    let rx = ((b.x - a.x) * 0.5).abs();
    let ry = ((b.y - a.y) * 0.5).abs();
    if rx < 0.5 || ry < 0.5 {
        return;
    }
    let perimeter = std::f32::consts::TAU * ((rx * rx + ry * ry) * 0.5).sqrt();
    let steps = (perimeter / 3.0).ceil().clamp(24.0, 256.0) as usize;
    let w = mark.line_width as f32;
    let mut prev = PixelPoint::new(cx + rx, cy);
    for i in 1..=steps {
        let theta = (i as f32 / steps as f32) * std::f32::consts::TAU;
        let next = PixelPoint::new(cx + rx * theta.cos(), cy + ry * theta.sin());
        draw_segment(canvas, prev, next, w, mark.color);
        prev = next;
    }
}

fn draw_line(canvas: &mut RgbaImage, crop: PixelRect, mark: &Annotation, dashed: bool) {
    let (Some(&p0), Some(&p1)) = (mark.points.first(), mark.points.last()) else {
        return;
    };
    let a = to_local(p0, crop);
    let b = to_local(p1, crop);
    let w = mark.line_width as f32;
    if !dashed {
        draw_segment(canvas, a, b, w, mark.color);
        return;
    }
    let total = a.dist(b);
    if total < 1e-4 {
        return;
    }
    let dash_len = w * 3.0;
    let gap_len = w * 2.0;
    let ux = (b.x - a.x) / total;
    let uy = (b.y - a.y) / total;
    let mut d = 0.0;
    while d < total {
        let end = (d + dash_len).min(total);
        let s = PixelPoint::new(a.x + ux * d, a.y + uy * d);
        let e = PixelPoint::new(a.x + ux * end, a.y + uy * end);
        draw_segment(canvas, s, e, w, mark.color);
        d += dash_len + gap_len;
    }
}

fn draw_arrow(canvas: &mut RgbaImage, crop: PixelRect, mark: &Annotation) {
    let (Some(&p0), Some(&p1)) = (mark.points.first(), mark.points.last()) else {
        return;
    };
    let a = to_local(p0, crop);
    let b = to_local(p1, crop);
    let w = mark.line_width as f32;
    draw_segment(canvas, a, b, w, mark.color);

    let angle = (b.y - a.y).atan2(b.x - a.x);
    let len = (a.dist(b) * 0.6).min(w * 4.0 + 6.0);
    for wing in [
        angle - std::f32::consts::FRAC_PI_6,
        angle + std::f32::consts::FRAC_PI_6,
    ] {
        let tip = PixelPoint::new(b.x - wing.cos() * len, b.y - wing.sin() * len);
        draw_segment(canvas, b, tip, w, mark.color);
    }
}

fn draw_pen(canvas: &mut RgbaImage, crop: PixelRect, mark: &Annotation) {
    let w = mark.line_width as f32;
    if mark.points.len() == 1 {
        let p = to_local(mark.points[0], crop);
        draw_segment(canvas, p, p, w, mark.color);
        return;
    }
    for pair in mark.points.windows(2) {
        let a = to_local(pair[0], crop);
        let b = to_local(pair[1], crop);
        draw_segment(canvas, a, b, w, mark.color);
    }
}

fn draw_text(canvas: &mut RgbaImage, crop: PixelRect, mark: &Annotation) {
    let Some(&anchor) = mark.points.first() else {
        return;
    };
    let text = mark.text.trim();
    if text.is_empty() {
        return;
    }
    let local = to_local(anchor, crop);
    let origin_x = local.x.round() as i32;
    let origin_y = local.y.round() as i32;

    // 优先使用原生 GDI 离屏抗锯齿栅格化（支持完整中文、英文与 Unicode 字体，不依赖桌面会话）
    if let Some((tw, th, alpha_mask)) = native::rasterize_text_alpha(text, mark.font_size) {
        for y in 0..th as i32 {
            for x in 0..tw as i32 {
                let cov = alpha_mask[(y as usize) * (tw as usize) + (x as usize)] as f32 / 255.0;
                if cov > 0.0 {
                    blend_pixel(canvas, origin_x + x, origin_y + y, mark.color, cov);
                }
            }
        }
    }
}

/// 离屏抗锯齿序号标注渲染：实心着色圆形气泡 + 按比例缩放柔白外环 + 紧致字形像素居中高对比加粗数字。
/// 自动校验字形外接圆半径不超过内圆 `r - 1.5`，确保两位数/三位数在最小字号与高 DPI 下均完整落于圆内。
fn draw_step(canvas: &mut RgbaImage, crop: PixelRect, mark: &Annotation) {
    let Some(center) = mark.step_center() else {
        return;
    };
    if mark.step_number == 0 {
        return;
    }
    let local = to_local(center, crop);
    let r = mark.step_radius.clamp(STEP_RADIUS_MIN, STEP_RADIUS_MAX);
    let halo_r = r + step_halo_width(r);
    let pad = (halo_r + 2.0).ceil() as i32;
    let min_x = (local.x.floor() as i32 - pad).max(0);
    let max_x = (local.x.ceil() as i32 + pad).min(canvas.width() as i32 - 1);
    let min_y = (local.y.floor() as i32 - pad).max(0);
    let max_y = (local.y.ceil() as i32 + pad).min(canvas.height() as i32 - 1);

    let white_halo = [255, 255, 255, 235];
    for y in min_y..=max_y {
        let py = y as f32 + 0.5;
        for x in min_x..=max_x {
            let px = x as f32 + 0.5;
            let dist = (px - local.x).hypot(py - local.y);
            let outer_cov = (halo_r + 0.5 - dist).clamp(0.0, 1.0);
            if outer_cov > 0.0 {
                blend_pixel(canvas, x, y, white_halo, outer_cov);
            }
            let inner_cov = (r + 0.5 - dist).clamp(0.0, 1.0);
            if inner_cov > 0.0 {
                blend_pixel(canvas, x, y, mark.color, inner_cov);
            }
        }
    }

    let label = mark.step_number.to_string();
    let is_near_white = mark.color[0] > 230 && mark.color[1] > 230 && mark.color[2] > 230;
    let text_color = if is_near_white {
        [24, 24, 28, 255]
    } else {
        [255, 255, 255, 255]
    };
    let mut font_px = step_digit_font_size(r, label.len())
        .round()
        .clamp(8.0, 160.0) as u32;
    let max_glyph_radius = (r - 1.5).max(4.0);

    let mut fitted: Option<(u32, u32, u32, u32, u32, Vec<u8>)> = None;
    for _ in 0..8 {
        let Some((tw, th, alpha_mask)) = native::rasterize_bold_text_alpha(&label, font_px) else {
            break;
        };
        let mut gx0 = tw;
        let mut gy0 = th;
        let mut gx1 = 0u32;
        let mut gy1 = 0u32;
        for y in 0..th {
            for x in 0..tw {
                if alpha_mask[(y as usize) * (tw as usize) + (x as usize)] > 20 {
                    gx0 = gx0.min(x);
                    gy0 = gy0.min(y);
                    gx1 = gx1.max(x);
                    gy1 = gy1.max(y);
                }
            }
        }
        if gx0 > gx1 || gy0 > gy1 {
            break;
        }
        let half_w = (gx1 - gx0 + 1) as f32 * 0.5;
        let half_h = (gy1 - gy0 + 1) as f32 * 0.5;
        let glyph_radius = half_w.hypot(half_h);
        fitted = Some((tw, gx0, gy0, gx1, gy1, alpha_mask));
        if glyph_radius <= max_glyph_radius || font_px <= 8 {
            break;
        }
        let next_px = ((font_px as f32 * (max_glyph_radius / glyph_radius) * 0.96).floor() as u32)
            .min(font_px.saturating_sub(1))
            .max(8);
        if next_px == font_px {
            break;
        }
        font_px = next_px;
    }

    if let Some((tw, gx0, gy0, gx1, gy1, alpha_mask)) = fitted {
        let glyph_cx = (gx0 + gx1) as f32 * 0.5 + 0.5;
        let glyph_cy = (gy0 + gy1) as f32 * 0.5 + 0.5;
        let origin_x = (local.x - glyph_cx).round() as i32;
        let origin_y = (local.y - glyph_cy).round() as i32;
        for y in gy0..=gy1 {
            for x in gx0..=gx1 {
                let cov = alpha_mask[(y as usize) * (tw as usize) + (x as usize)] as f32 / 255.0;
                if cov > 0.0 {
                    blend_pixel(
                        canvas,
                        origin_x + x as i32,
                        origin_y + y as i32,
                        text_color,
                        cov,
                    );
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {

    #[test]
    fn review_zero_area_and_outside_crop_are_rejected() {
        let image = make_test_source(8, 8);
        for crop in [
            PixelRect::new(0, 0, 0, 5),
            PixelRect::new(2, 3, 3, 0),
            PixelRect::new(8, 8, 1, 1),
        ] {
            assert!(composite_annotations(&image, crop, &[]).is_err());
        }
    }

    #[test]
    fn extract_crop_rgba_handles_exact_partial_negative_and_empty_bounds() {
        let mut src = RgbaImage::new(10, 8);
        for y in 0..8 {
            for x in 0..10 {
                src.put_pixel(x, y, Rgba([x as u8 * 20, y as u8 * 30, 99, 255]));
            }
        }

        // 正常区域裁剪：像素逐字节精确对齐
        let (w, h, buf) = extract_crop_rgba(&src, PixelRect::new(2, 3, 4, 2))
            .expect("normal crop should succeed");
        assert_eq!((w, h), (4, 2));
        assert_eq!(buf.len(), 4 * 2 * 4);
        assert_eq!(&buf[0..4], &[40, 90, 99, 255]); // (2, 3)
        assert_eq!(&buf[12..16], &[100, 90, 99, 255]); // (5, 3)
        assert_eq!(&buf[16..20], &[40, 120, 99, 255]); // (2, 4)

        // 左/上负坐标部分越界自动夹紧到 [0, src)
        let (nw, nh, nbuf) = extract_crop_rgba(&src, PixelRect::new(-3, -2, 5, 4))
            .expect("partial negative crop should clamp cleanly");
        assert_eq!((nw, nh), (2, 2));
        assert_eq!(&nbuf[0..4], &[0, 0, 99, 255]); // (0, 0)

        // 右/下越界部分裁剪自动夹紧
        let (rw, rh, rbuf) = extract_crop_rgba(&src, PixelRect::new(8, 6, 10, 10))
            .expect("partial bottom-right crop should clamp cleanly");
        assert_eq!((rw, rh), (2, 2));
        assert_eq!(&rbuf[0..4], &[160, 180, 99, 255]); // (8, 6)

        // 0 宽/0 高/负宽高/完全越界/极大坐标溢出均返回 None 且绝不 panic
        for bad in [
            PixelRect::new(0, 0, 0, 4),
            PixelRect::new(0, 0, 4, 0),
            PixelRect::new(2, 2, -4, 4),
            PixelRect::new(-10, 0, 5, 5),
            PixelRect::new(10, 0, 2, 2),
            PixelRect::new(0, 8, 2, 2),
            PixelRect::new(i32::MAX, i32::MAX, 100, 100),
        ] {
            assert_eq!(
                extract_crop_rgba(&src, bad),
                None,
                "expected None for {bad:?}"
            );
        }
    }

    #[test]
    fn review_bmp_cannot_use_header_as_pixel_data() {
        let mut bmp = make_synthetic_bmp(1, 1, [1, 2, 3]);
        bmp[10..14].fill(0);
        assert!(decode_screen_bmp(&bmp).is_err());
    }
    use super::*;
    use crate::screenshot::model::InkColor;

    fn make_test_source(w: u32, h: u32) -> RgbaImage {
        let mut img = RgbaImage::new(w, h);
        for y in 0..h {
            for x in 0..w {
                let r = ((x * 255) / w.max(1)) as u8;
                let g = ((y * 255) / h.max(1)) as u8;
                let b = 60u8;
                img.put_pixel(x, y, Rgba([r, g, b, 255]));
            }
        }
        img
    }

    fn make_synthetic_bmp(w: u32, h: u32, bgr: [u8; 3]) -> Vec<u8> {
        let pixel_bytes = w * h * 4;
        let mut bmp = Vec::with_capacity(54 + pixel_bytes as usize);
        bmp.extend_from_slice(b"BM");
        bmp.extend_from_slice(&(54 + pixel_bytes).to_le_bytes());
        bmp.extend_from_slice(&[0; 4]);
        bmp.extend_from_slice(&54u32.to_le_bytes());
        bmp.extend_from_slice(&40u32.to_le_bytes());
        bmp.extend_from_slice(&w.to_le_bytes());
        bmp.extend_from_slice(&(-(h as i32)).to_le_bytes());
        bmp.extend_from_slice(&1u16.to_le_bytes());
        bmp.extend_from_slice(&32u16.to_le_bytes());
        bmp.extend_from_slice(&[0; 4]);
        bmp.extend_from_slice(&pixel_bytes.to_le_bytes());
        bmp.extend_from_slice(&[0; 16]);
        for _ in 0..(w * h) {
            bmp.extend_from_slice(&[bgr[0], bgr[1], bgr[2], 0]);
        }
        bmp
    }

    #[test]
    fn decode_bmp_converts_bgra_to_opaque_rgba() {
        let bmp = make_synthetic_bmp(16, 12, [0x33, 0x66, 0x99]);
        let img = decode_screen_bmp(&bmp).unwrap_or_else(|e| panic!("decode failed: {e}"));
        assert_eq!((img.width(), img.height()), (16, 12));
        assert_eq!(img.get_pixel(0, 0).0, [0x99, 0x66, 0x33, 255]);
    }

    #[test]
    fn composite_all_annotations_produces_valid_png_and_modifies_regions() {
        let src = make_test_source(320, 240);
        let crop = PixelRect::new(20, 20, 260, 180);

        let mut rect = Annotation::new_stroke(
            EditorTool::Rect,
            InkColor::Red,
            4,
            12,
            PixelPoint::new(30.0, 30.0),
        );
        rect.add_point(PixelPoint::new(90.0, 80.0));

        let mut ellipse = Annotation::new_stroke(
            EditorTool::Ellipse,
            InkColor::Blue,
            3,
            12,
            PixelPoint::new(100.0, 30.0),
        );
        ellipse.add_point(PixelPoint::new(160.0, 80.0));

        let mut arrow = Annotation::new_stroke(
            EditorTool::Arrow,
            InkColor::Gold,
            3,
            12,
            PixelPoint::new(30.0, 100.0),
        );
        arrow.add_point(PixelPoint::new(120.0, 140.0));

        let mut pen = Annotation::new_stroke(
            EditorTool::Pen,
            InkColor::Green,
            3,
            12,
            PixelPoint::new(140.0, 100.0),
        );
        pen.add_point(PixelPoint::new(160.0, 120.0));
        pen.add_point(PixelPoint::new(185.0, 110.0));

        let mut mosaic = Annotation::new_stroke(
            EditorTool::Mosaic,
            InkColor::Red,
            3,
            12,
            PixelPoint::new(180.0, 30.0),
        );
        mosaic.add_point(PixelPoint::new(250.0, 90.0));

        let mut cover = Annotation::new_stroke(
            EditorTool::Cover,
            InkColor::Cover,
            3,
            12,
            PixelPoint::new(190.0, 120.0),
        );
        cover.add_point(PixelPoint::new(260.0, 170.0));

        let text = Annotation::new_text(
            InkColor::White,
            20,
            PixelPoint::new(40.0, 150.0),
            "Orava 截图测试".to_owned(),
        );

        let marks = [rect, ellipse, arrow, pen, mosaic, cover, text];
        let composited =
            composite_annotations(&src, crop, &marks).unwrap_or_else(|e| panic!("composite: {e}"));
        assert_eq!((composited.width(), composited.height()), (260, 180));

        // 校验矩形边框像素已被着色为朱红
        let rect_edge = composited.get_pixel(10, 10).0;
        assert_eq!(rect_edge[0], InkColor::Red.rgba()[0]);

        // 校验实色遮盖区域完全为不透明炭黑
        let covered_px = composited.get_pixel(200, 120).0;
        assert_eq!(covered_px, InkColor::Cover.rgba());

        // 校验马赛克区域内同一 12×12 块像素完全均一
        let m_a = composited.get_pixel(172, 22).0;
        let m_b = composited.get_pixel(175, 25).0;
        assert_eq!(m_a, m_b);

        // 校验文字区域有非底色像素被写入
        let mut text_changed = 0usize;
        for y in 130..175 {
            for x in 20..180 {
                let orig = src.get_pixel(x + 20, y + 20).0;
                if composited.get_pixel(x, y).0 != orig {
                    text_changed += 1;
                }
            }
        }
        assert!(
            text_changed > 20,
            "expected rasterized text pixels, got {text_changed}"
        );

        // 校验最终 PNG 通过 orava-platform 的严格 PNG 边界验证
        let png = encode_png(&composited).unwrap_or_else(|e| panic!("encode png: {e}"));
        assert!(!png.is_empty());
        let validated = orava_platform::screenshot::validate_png(&png, 260, 180);
        assert!(matches!(validated, Ok((260, 180))));
    }

    #[test]
    fn cover_always_overrides_later_paint_and_mosaic() {
        let src = make_test_source(100, 100);
        let crop = PixelRect::new(0, 0, 100, 100);
        let mut cover = Annotation::new_stroke(
            EditorTool::Cover,
            InkColor::Cover,
            3,
            12,
            PixelPoint::new(10.0, 10.0),
        );
        cover.add_point(PixelPoint::new(50.0, 50.0));

        // 后续在遮盖区域上画白线与马赛克，也不应穿透遮盖
        let mut line = Annotation::new_stroke(
            EditorTool::Line,
            InkColor::White,
            6,
            12,
            PixelPoint::new(15.0, 30.0),
        );
        line.add_point(PixelPoint::new(45.0, 30.0));

        let out = composite_annotations(&src, crop, &[cover, line])
            .unwrap_or_else(|e| panic!("composite: {e}"));
        assert_eq!(out.get_pixel(30, 30).0, InkColor::Cover.rgba());
    }

    #[test]
    fn magnifier_grid_clamps_edges_and_invalid_bmp_is_rejected() {
        let src = make_test_source(32, 32);
        let (grid, center) = sample_magnifier_grid(&src, 0, 0, 5);
        assert_eq!(grid.len(), 11 * 11);
        assert_eq!(center, [0, 0, 60]);
        let (grid_br, _) = sample_magnifier_grid(&src, 31, 31, 5);
        assert_eq!(grid_br.len(), 11 * 11);

        assert!(decode_screen_bmp(b"not-a-bmp").is_err());
        assert!(decode_screen_bmp(&make_synthetic_bmp(4, 4, [1, 2, 3])[..40]).is_err());
    }

    #[test]
    fn composite_step_annotation_renders_colored_circle_and_centered_white_digit() {
        let src = make_test_source(160, 120);
        let crop = PixelRect::new(10, 10, 140, 100);
        let step = Annotation::new_step(PixelPoint::new(70.0, 60.0), 1, InkColor::Red, 16.0);
        let out = composite_annotations(&src, crop, &[step])
            .unwrap_or_else(|e| panic!("composite step failed: {e}"));

        // 圆心在本地坐标 (60, 50)，圆内偏左区域应为朱红底色，中心附近应有高对比白色数字像素
        let bubble_px = out.get_pixel(50, 50).0;
        assert_eq!(bubble_px, InkColor::Red.rgba());

        let mut white_digit_pixels = 0usize;
        for y in 40..=60 {
            for x in 52..=68 {
                let px = out.get_pixel(x, y).0;
                if px[0] > 235 && px[1] > 235 && px[2] > 235 {
                    white_digit_pixels += 1;
                }
            }
        }
        assert!(
            white_digit_pixels > 15,
            "expected centered white digit pixels inside step circle, got {white_digit_pixels}"
        );

        let png = encode_png(&out).unwrap_or_else(|e| panic!("encode png: {e}"));
        assert!(matches!(
            orava_platform::screenshot::validate_png(&png, 140, 100),
            Ok((140, 100))
        ));
    }

    #[test]
    fn composite_step_two_digit_and_hidpi_digits_stay_strictly_inside_circle() {
        use crate::screenshot::model::{FONT_DEFAULT, FONT_MIN, step_radius_in_source};

        let src = make_test_source(240, 200);
        let crop = PixelRect::new(0, 0, 240, 200);

        // 最小字号 (100% DPI) 下两位数 10 / 12 / 99 与 200% HiDPI 下 99 均不溢出圆形边界
        let cases = [
            (10u32, step_radius_in_source(FONT_MIN, 1.0)),
            (12u32, step_radius_in_source(FONT_MIN, 1.0)),
            (99u32, step_radius_in_source(FONT_MIN, 1.0)),
            (99u32, step_radius_in_source(FONT_DEFAULT, 2.0)),
        ];
        for (num, radius) in cases {
            let cx = 120.0f32;
            let cy = 100.0f32;
            let step = Annotation::new_step(PixelPoint::new(cx, cy), num, InkColor::Red, radius);
            let out = composite_annotations(&src, crop, &[step])
                .unwrap_or_else(|e| panic!("composite step {num} failed: {e}"));

            let mut white_inside = 0usize;
            let mut white_on_inner_rim = 0usize;
            let bound = (radius.ceil() as i32) + 2;
            for y in (cy as i32 - bound)..=(cy as i32 + bound) {
                for x in (cx as i32 - bound)..=(cx as i32 + bound) {
                    let px = out.get_pixel(x as u32, y as u32).0;
                    let is_white = px[0] > 235 && px[1] > 235 && px[2] > 235;
                    if !is_white {
                        continue;
                    }
                    let dist = ((x as f32 + 0.5) - cx).hypot((y as f32 + 0.5) - cy);
                    if dist <= radius - 1.2 {
                        white_inside += 1;
                    } else if dist < radius - 0.4 {
                        white_on_inner_rim += 1;
                    }
                }
            }
            assert!(
                white_inside >= 12,
                "step {num} (r={radius}) should render clear white digits inside circle, got {white_inside}"
            );
            assert_eq!(
                white_on_inner_rim, 0,
                "step {num} (r={radius}) digits must not bleed into circle edge"
            );
        }
    }
}
