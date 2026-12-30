//! 跨平台滚动长截图抽象、纯 Rust 纵向拼接引擎 [`VerticalStitcher`] 与采集会话 [`ScrollCaptureSession`]。
//!
//! - 所有平台均完整编译并可运行纯函数与拼接器回归测试；
//! - Windows 平台在专用后台线程以物理 DPI 作用域 + GDI `BitBlt`（无光标）抓取选区，
//!   默认手动滚轮（2A），可选经 Win32 `SendInput` 定时向下滚动并在连续无新内容后自动停止；
//! - 非 Windows 平台调用 [`ScrollCaptureSession::start`] 清晰返回 `PlatformError::Unsupported`。

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, mpsc};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use orava_core::PlatformError;

use crate::screenshot::{PIXELS_MAX, ScreenRect};

/// 滚动长截图成品最大高度（像素）。
pub const MAX_SCROLL_HEIGHT_PX: u32 = 20_000;
/// 滚动长截图成品最大总像素数（防超宽超高瀑布流撑爆内存）。
pub const MAX_SCROLL_PIXELS: u64 = 40_000_000;
/// 有效向下滚动的最小位移步进（像素）。
pub const MIN_SCROLL_STEP_PX: u32 = 12;
/// 滚动长截图最大拼接屏数（含首屏）。
pub const MAX_SEGMENTS: u32 = 200;
/// 默认选区抓帧节拍（毫秒）。
pub const DEFAULT_CAPTURE_INTERVAL_MS: u64 = 150;
/// 默认自动滚动节拍（毫秒）。
pub const DEFAULT_AUTO_SCROLL_INTERVAL_MS: u64 = 280;
/// 自动滚动连续无新增内容达到此次数后自动停止。
pub const AUTO_SCROLL_STALL_LIMIT: u32 = 3;

const STATIC_ROW_MAD_THRESHOLD: f32 = 2.5;
const STATIC_FRAME_MAD_THRESHOLD: f32 = 1.0;
const COARSE_CANDIDATE_MAD_CUTOFF: f32 = 22.0;
const MAX_FINE_MATCH_MAD: f32 = 6.5;
const FINE_GOOD_ROW_MAD: f32 = 8.0;
const SIG_SAMPLES: usize = 32;
const COARSE_ROW_SAMPLES: usize = 48;
const FINE_ROW_SAMPLES: usize = 160;
const FINE_COL_SAMPLES: usize = 64;
const TOP_CANDIDATES: usize = 10;

/// 单帧推送至 [`VerticalStitcher`] 后的判定结果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StitchStepOutcome {
    /// 识别到有效向下滚动并完成增量拼接。
    Appended {
        dy: u32,
        total_height: u32,
        segments: u32,
    },
    /// 画面静止、向上回滚或重叠区缺乏有效纹理，未拼接。
    NoChange,
    /// 已触及最大高度、最大像素预算或最大拼接屏数上限。
    LimitReached { total_height: u32, segments: u32 },
}

struct StitchSegment {
    prev_prefix_rows: u32,
    prev_tail_rows: u32,
    top_static: u32,
    effective_bottom: u32,
    /// 上一帧被冻结前的吸底固定栏像素（通常 0..80 行），用于精确无损撤回且避免保存整帧历史。
    prev_footer_rgba: Arc<[u8]>,
}

/// 纯 Rust 纵向滚动截图拼接器。
///
/// 不变量：任意时刻完整拼接成品等价于 `stitched_prefix` + `last_frame[(frame_height - tail_rows) .. frame_height]`。
/// - 吸顶固定栏仅保留在首屏顶部，不随后续帧重复拼接；
/// - 吸底固定栏在每一屏推进时延迟封底，最终由最新帧完整封底；
/// - 匹配时排除最右侧滚动条区域，并通过纹理方差与向上位移复核防止纯色/静止/回滚误拼；
/// - 撤回上一屏时逐字节还原至上一屏状态，直至回到首屏。
pub struct VerticalStitcher {
    width: u32,
    frame_height: u32,
    row_bytes: usize,
    first_frame: Vec<u8>,
    stitched_prefix: Vec<u8>,
    prefix_rows: u32,
    last_frame: Vec<u8>,
    tail_rows: u32,
    segments: Vec<StitchSegment>,
    max_total_height: u32,
}

impl VerticalStitcher {
    /// 以首帧紧凑 RGBA 像素缓冲初始化纵向拼接器。
    pub fn new(width: u32, height: u32, first_rgba: Vec<u8>) -> Result<Self, PlatformError> {
        if width == 0 || height == 0 {
            return Err(PlatformError::ReadFailed(
                "scroll capture dimensions must be non-zero".to_owned(),
            ));
        }
        if width > 8192 || height > 8192 {
            return Err(PlatformError::ReadFailed(
                "scroll capture single frame exceeds 8192px bound".to_owned(),
            ));
        }
        let pixels = u64::from(width)
            .checked_mul(u64::from(height))
            .ok_or_else(|| PlatformError::ReadFailed("scroll frame pixel overflow".to_owned()))?;
        if pixels > u64::from(PIXELS_MAX) {
            return Err(PlatformError::ReadFailed(
                "scroll capture initial frame exceeds pixel budget".to_owned(),
            ));
        }
        let row_bytes = (width as usize)
            .checked_mul(4)
            .ok_or_else(|| PlatformError::ReadFailed("scroll row stride overflow".to_owned()))?;
        let expected_len = row_bytes
            .checked_mul(height as usize)
            .ok_or_else(|| PlatformError::ReadFailed("scroll buffer length overflow".to_owned()))?;
        if first_rgba.len() != expected_len {
            return Err(PlatformError::ReadFailed(format!(
                "scroll frame length mismatch: expected {expected_len}, got {}",
                first_rgba.len()
            )));
        }

        let max_by_pixels =
            (MAX_SCROLL_PIXELS / u64::from(width)).min(u64::from(MAX_SCROLL_HEIGHT_PX)) as u32;
        let max_total_height = max_by_pixels.max(height);

        Ok(Self {
            width,
            frame_height: height,
            row_bytes,
            first_frame: first_rgba.clone(),
            stitched_prefix: Vec::new(),
            prefix_rows: 0,
            last_frame: first_rgba,
            tail_rows: height,
            segments: Vec::new(),
            max_total_height,
        })
    }

    pub fn width(&self) -> u32 {
        self.width
    }

    pub fn frame_height(&self) -> u32 {
        self.frame_height
    }

    pub fn total_height(&self) -> u32 {
        self.prefix_rows.saturating_add(self.tail_rows)
    }

    /// 当前总屏数（首屏为 `1`，每次有效拼接递增 1）。
    pub fn segment_count(&self) -> u32 {
        1u32.saturating_add(self.segments.len() as u32)
    }

    pub fn can_undo(&self) -> bool {
        !self.segments.is_empty()
    }

    pub fn is_at_limit(&self) -> bool {
        self.segment_count() >= MAX_SEGMENTS
            || self.total_height().saturating_add(MIN_SCROLL_STEP_PX) > self.max_total_height
    }

    /// 推送新抓取的选区 RGBA 帧并尝试纵向增量拼接。
    pub fn push_frame(&mut self, rgba: &[u8]) -> Result<StitchStepOutcome, PlatformError> {
        let expected_len = self
            .row_bytes
            .checked_mul(self.frame_height as usize)
            .ok_or_else(|| PlatformError::ReadFailed("scroll frame length overflow".to_owned()))?;
        if rgba.len() != expected_len {
            return Err(PlatformError::ReadFailed(format!(
                "scroll frame length mismatch: expected {expected_len}, got {}",
                rgba.len()
            )));
        }

        if self.is_at_limit() {
            return Ok(StitchStepOutcome::LimitReached {
                total_height: self.total_height(),
                segments: self.segment_count(),
            });
        }

        let Some(matched) = find_scroll_match(
            &self.last_frame,
            rgba,
            self.width,
            self.frame_height,
            self.row_bytes,
        ) else {
            return Ok(StitchStepOutcome::NoChange);
        };

        let effective_bottom = matched.bottom_static.min(self.tail_rows);
        let new_tail_rows = matched
            .dy
            .saturating_add(effective_bottom)
            .min(self.frame_height);
        let freeze_start = self.frame_height.saturating_sub(self.tail_rows);
        let freeze_end = self.frame_height.saturating_sub(effective_bottom);
        let freeze_rows = freeze_end.saturating_sub(freeze_start);
        let next_total_height = self
            .prefix_rows
            .saturating_add(freeze_rows)
            .saturating_add(new_tail_rows);

        if next_total_height <= self.total_height() {
            return Ok(StitchStepOutcome::NoChange);
        }
        if next_total_height > self.max_total_height
            || u64::from(next_total_height).saturating_mul(u64::from(self.width))
                > MAX_SCROLL_PIXELS
        {
            return Ok(StitchStepOutcome::LimitReached {
                total_height: self.total_height(),
                segments: self.segment_count(),
            });
        }

        let prev_prefix_rows = self.prefix_rows;
        let prev_tail_rows = self.tail_rows;
        let footer_byte_start = (freeze_end as usize) * self.row_bytes;
        // 固定栏通常逐帧相同。仅备份变化的栏，且限制极端动态底栏的撤回内存。
        let footer = &self.last_frame[footer_byte_start..];
        let prev_footer_rgba = if let Some(last) = self.segments.last()
            && last.prev_footer_rgba.as_ref() == footer
        {
            Arc::clone(&last.prev_footer_rgba)
        } else {
            let saved_bytes = self
                .segments
                .iter()
                .enumerate()
                .filter(|(i, s)| {
                    *i == 0
                        || !Arc::ptr_eq(
                            &s.prev_footer_rgba,
                            &self.segments[*i - 1].prev_footer_rgba,
                        )
                })
                .map(|(_, s)| s.prev_footer_rgba.len())
                .sum::<usize>();
            if saved_bytes + footer.len() > PIXELS_MAX as usize * 4 {
                return Ok(StitchStepOutcome::LimitReached {
                    total_height: self.total_height(),
                    segments: self.segment_count(),
                });
            }
            Arc::from(footer)
        };

        if freeze_rows > 0 {
            let start_byte = (freeze_start as usize) * self.row_bytes;
            let end_byte = (freeze_end as usize) * self.row_bytes;
            self.stitched_prefix
                .extend_from_slice(&self.last_frame[start_byte..end_byte]);
            self.prefix_rows = self.prefix_rows.saturating_add(freeze_rows);
        }

        self.segments.push(StitchSegment {
            prev_prefix_rows,
            prev_tail_rows,
            top_static: matched.top_static,
            effective_bottom,
            prev_footer_rgba,
        });
        self.last_frame.copy_from_slice(rgba);
        self.tail_rows = new_tail_rows;

        Ok(StitchStepOutcome::Appended {
            dy: matched.dy,
            total_height: self.total_height(),
            segments: self.segment_count(),
        })
    }

    /// 撤回上一屏拼接；回到首屏后再次调用返回 `false`。
    pub fn undo_last_segment(&mut self) -> bool {
        let Some(seg) = self.segments.pop() else {
            return false;
        };

        if self.segments.is_empty() && seg.prev_prefix_rows == 0 {
            self.stitched_prefix.clear();
            self.prefix_rows = 0;
            self.last_frame.copy_from_slice(&self.first_frame);
            self.tail_rows = self.frame_height;
            return true;
        }

        let h = self.frame_height;
        let body_rows = h
            .saturating_sub(seg.top_static)
            .saturating_sub(seg.effective_bottom);
        let mut restored = vec![0u8; (h as usize) * self.row_bytes];

        // 顶部静止行与当前帧（刚被撤回帧）一致，直接拷贝恢复。
        if seg.top_static > 0 {
            let top_bytes = (seg.top_static as usize) * self.row_bytes;
            restored[..top_bytes].copy_from_slice(&self.last_frame[..top_bytes]);
        }

        // 中部活跃带精确取自当前 `stitched_prefix` 末尾的 `body_rows` 行。
        if body_rows > 0 && self.prefix_rows >= body_rows {
            let src_start_row = (self.prefix_rows - body_rows) as usize;
            let src_start = src_start_row * self.row_bytes;
            let src_end = (self.prefix_rows as usize) * self.row_bytes;
            let dst_start = (seg.top_static as usize) * self.row_bytes;
            let dst_end = dst_start + (src_end - src_start);
            restored[dst_start..dst_end].copy_from_slice(&self.stitched_prefix[src_start..src_end]);
        }

        // 底部吸底固定栏从段内精确备份逐字节还原。
        if seg.effective_bottom > 0 {
            let dst_start = ((h - seg.effective_bottom) as usize) * self.row_bytes;
            let copy_len = seg
                .prev_footer_rgba
                .len()
                .min(restored.len().saturating_sub(dst_start));
            restored[dst_start..dst_start + copy_len]
                .copy_from_slice(&seg.prev_footer_rgba[..copy_len]);
        }

        self.prefix_rows = seg.prev_prefix_rows;
        self.stitched_prefix
            .truncate((self.prefix_rows as usize) * self.row_bytes);
        self.last_frame = restored;
        self.tail_rows = seg.prev_tail_rows;
        true
    }

    #[inline]
    fn row_slice(&self, y: u32) -> &[u8] {
        if y < self.prefix_rows {
            let start = (y as usize) * self.row_bytes;
            &self.stitched_prefix[start..start + self.row_bytes]
        } else {
            let tail_y = self
                .frame_height
                .saturating_sub(self.tail_rows)
                .saturating_add(y.saturating_sub(self.prefix_rows))
                .min(self.frame_height.saturating_sub(1));
            let start = (tail_y as usize) * self.row_bytes;
            &self.last_frame[start..start + self.row_bytes]
        }
    }

    /// 快速生成适配侧边预览条的等比缩小 RGBA 图，直接虚拟采样行缓冲，不拷贝完整成品。
    pub fn render_preview_rgba(&self, max_width: u32, max_height: u32) -> (u32, u32, Vec<u8>) {
        let src_w = self.width.max(1);
        let src_h = self.total_height().max(1);
        let max_w = max_width.max(1);
        let max_h = max_height.max(1);

        let scale = (f64::from(max_w) / f64::from(src_w))
            .min(f64::from(max_h) / f64::from(src_h))
            .min(1.0);
        let dst_w = ((f64::from(src_w) * scale).round() as u32).clamp(1, max_w);
        let dst_h = ((f64::from(src_h) * scale).round() as u32).clamp(1, max_h);

        let mut out = vec![0u8; (dst_w as usize) * (dst_h as usize) * 4];
        let step_x = f64::from(src_w) / f64::from(dst_w);
        let step_y = f64::from(src_h) / f64::from(dst_h);

        // 对每个输出像素在覆盖区域内取 2x2 子采样均值，兼顾 20,000px 长图下的抗锯齿与毫秒级速度。
        for dy in 0..dst_h {
            let y0 = ((f64::from(dy) + 0.25) * step_y).floor() as u32;
            let y1 = ((f64::from(dy) + 0.75) * step_y).floor() as u32;
            let row0 = self.row_slice(y0.min(src_h - 1));
            let row1 = self.row_slice(y1.min(src_h - 1));
            let dst_row = (dy as usize) * (dst_w as usize) * 4;

            for dx in 0..dst_w {
                let x0 = (((f64::from(dx) + 0.25) * step_x).floor() as u32).min(src_w - 1) as usize;
                let x1 = (((f64::from(dx) + 0.75) * step_x).floor() as u32).min(src_w - 1) as usize;
                let o0 = x0 * 4;
                let o1 = x1 * 4;

                let r = (u32::from(row0[o0])
                    + u32::from(row0[o1])
                    + u32::from(row1[o0])
                    + u32::from(row1[o1])
                    + 2)
                    / 4;
                let g = (u32::from(row0[o0 + 1])
                    + u32::from(row0[o1 + 1])
                    + u32::from(row1[o0 + 1])
                    + u32::from(row1[o1 + 1])
                    + 2)
                    / 4;
                let b = (u32::from(row0[o0 + 2])
                    + u32::from(row0[o1 + 2])
                    + u32::from(row1[o0 + 2])
                    + u32::from(row1[o1 + 2])
                    + 2)
                    / 4;

                let dst_off = dst_row + (dx as usize) * 4;
                out[dst_off] = r as u8;
                out[dst_off + 1] = g as u8;
                out[dst_off + 2] = b as u8;
                out[dst_off + 3] = 255;
            }
        }

        (dst_w, dst_h, out)
    }

    /// 合成最终完整紧凑 RGBA 成品 `(width, total_height, rgba)`，并以最新帧底栏完整封底。
    pub fn finalize_rgba(&self) -> (u32, u32, Vec<u8>) {
        let total_h = self.total_height();
        let total_bytes = (total_h as usize) * self.row_bytes;
        let mut out = Vec::with_capacity(total_bytes);
        out.extend_from_slice(&self.stitched_prefix);
        let tail_start =
            (self.frame_height.saturating_sub(self.tail_rows) as usize) * self.row_bytes;
        out.extend_from_slice(&self.last_frame[tail_start..]);
        (self.width, total_h, out)
    }
}

struct ScrollMatch {
    top_static: u32,
    bottom_static: u32,
    dy: u32,
}

fn active_x_range(width: u32) -> (u32, u32) {
    if width >= 240 {
        (4, width - 24)
    } else if width > 80 {
        (2, width - 20)
    } else if width > 40 {
        (0, width - width / 5)
    } else {
        (0, width)
    }
}

fn build_sample_indices(start: u32, end: u32, max_samples: usize) -> Vec<u32> {
    let span = end.saturating_sub(start);
    if span == 0 || max_samples == 0 {
        return Vec::new();
    }
    let count = (span as usize).min(max_samples);
    if count == span as usize {
        return (start..end).collect();
    }
    (0..count)
        .map(|i| start + ((i as u64 * u64::from(span)) / count as u64) as u32)
        .collect()
}

fn row_mad_sampled(prev: &[u8], curr: &[u8], y: u32, row_bytes: usize, xs: &[u32]) -> f32 {
    if xs.is_empty() {
        return 0.0;
    }
    let row_off = (y as usize) * row_bytes;
    let mut sum = 0u64;
    for &x in xs {
        let off = row_off + (x as usize) * 4;
        sum += u64::from(prev[off].abs_diff(curr[off]));
        sum += u64::from(prev[off + 1].abs_diff(curr[off + 1]));
        sum += u64::from(prev[off + 2].abs_diff(curr[off + 2]));
    }
    sum as f32 / (xs.len() as f32 * 3.0)
}

fn detect_static_bars(
    prev: &[u8],
    curr: &[u8],
    height: u32,
    row_bytes: usize,
    xs: &[u32],
) -> (u32, u32) {
    let max_bar = height / 2;
    let mut top = 0u32;
    while top < max_bar
        && row_mad_sampled(prev, curr, top, row_bytes, xs) <= STATIC_ROW_MAD_THRESHOLD
    {
        top += 1;
    }
    let mut bottom = 0u32;
    while bottom < max_bar
        && top + bottom < height
        && row_mad_sampled(prev, curr, height - 1 - bottom, row_bytes, xs)
            <= STATIC_ROW_MAD_THRESHOLD
    {
        bottom += 1;
    }
    (top, bottom)
}

type RowSig = [u8; SIG_SAMPLES * 3];

fn compute_row_signatures(
    rgba: &[u8],
    active_top: u32,
    active_h: u32,
    row_bytes: usize,
    sig_xs: &[u32],
) -> Vec<RowSig> {
    let mut sigs = Vec::with_capacity(active_h as usize);
    for r in 0..active_h {
        let row_off = ((active_top + r) as usize) * row_bytes;
        let mut sig = [0u8; SIG_SAMPLES * 3];
        for (i, &x) in sig_xs.iter().enumerate() {
            let off = row_off + (x as usize) * 4;
            sig[i * 3] = rgba[off];
            sig[i * 3 + 1] = rgba[off + 1];
            sig[i * 3 + 2] = rgba[off + 2];
        }
        sigs.push(sig);
    }
    sigs
}

fn coarse_shift_mad(
    prev_sigs: &[RowSig],
    curr_sigs: &[RowSig],
    prev_start: usize,
    curr_start: usize,
    overlap: usize,
    sample_count: usize,
) -> f32 {
    if overlap == 0 || sample_count == 0 {
        return f32::MAX;
    }
    let rows = overlap.min(COARSE_ROW_SAMPLES);
    let mut sum = 0u64;
    let bytes_per_sig = sample_count * 3;
    for i in 0..rows {
        let r = (i * overlap) / rows;
        let a = &prev_sigs[prev_start + r][..bytes_per_sig];
        let b = &curr_sigs[curr_start + r][..bytes_per_sig];
        for (&pa, &pb) in a.iter().zip(b.iter()) {
            sum += u64::from(pa.abs_diff(pb));
        }
    }
    sum as f32 / (rows as f32 * bytes_per_sig as f32)
}

struct FineCheck {
    mad: f32,
    good_row_ratio: f32,
    has_vertical_texture: bool,
}

#[allow(clippy::too_many_arguments)]
fn fine_verify_shift(
    prev: &[u8],
    curr: &[u8],
    row_bytes: usize,
    prev_y_start: u32,
    curr_y_start: u32,
    overlap: u32,
    fine_xs: &[u32],
) -> FineCheck {
    let row_offsets = build_sample_indices(0, overlap, FINE_ROW_SAMPLES);
    if row_offsets.is_empty() || fine_xs.is_empty() {
        return FineCheck {
            mad: f32::MAX,
            good_row_ratio: 0.0,
            has_vertical_texture: false,
        };
    }

    let mut total_diff = 0u64;
    let mut total_channels = 0u64;
    let mut good_rows = 0usize;
    let mut vert_contrast_pairs = 0u64;
    let mut vert_total_pairs = 0u64;
    let mut vert_diff_sum = 0u64;

    for (idx, &r) in row_offsets.iter().enumerate() {
        let py = (prev_y_start + r) as usize;
        let cy = (curr_y_start + r) as usize;
        let p_row = py * row_bytes;
        let c_row = cy * row_bytes;
        let mut row_diff = 0u64;

        for &x in fine_xs {
            let x_off = (x as usize) * 4;
            let po = p_row + x_off;
            let co = c_row + x_off;
            row_diff += u64::from(prev[po].abs_diff(curr[co]));
            row_diff += u64::from(prev[po + 1].abs_diff(curr[co + 1]));
            row_diff += u64::from(prev[po + 2].abs_diff(curr[co + 2]));
        }

        let row_channels = (fine_xs.len() as u64) * 3;
        let row_mad = row_diff as f32 / row_channels as f32;
        if row_mad <= FINE_GOOD_ROW_MAD {
            good_rows += 1;
        }
        total_diff += row_diff;
        total_channels += row_channels;

        // 检测重叠区域在纵向是否存在真实内容变化（拒绝纯色白底/灰底或纯竖条纹误拼）。
        if idx > 0 {
            let prev_c_row = ((curr_y_start + row_offsets[idx - 1]) as usize) * row_bytes;
            for &x in fine_xs {
                let x_off = (x as usize) * 4;
                let a = prev_c_row + x_off;
                let b = c_row + x_off;
                let dr = curr[a].abs_diff(curr[b]);
                let dg = curr[a + 1].abs_diff(curr[b + 1]);
                let db = curr[a + 2].abs_diff(curr[b + 2]);
                let max_d = dr.max(dg).max(db);
                if max_d >= 12 {
                    vert_contrast_pairs += 1;
                }
                vert_diff_sum += u64::from(dr) + u64::from(dg) + u64::from(db);
                vert_total_pairs += 1;
            }
        }
    }

    let mad = total_diff as f32 / total_channels.max(1) as f32;
    let good_row_ratio = good_rows as f32 / row_offsets.len() as f32;
    let vert_mad = vert_diff_sum as f32 / (vert_total_pairs.max(1) as f32 * 3.0);
    let vert_contrast_ratio = vert_contrast_pairs as f32 / vert_total_pairs.max(1) as f32;
    let has_vertical_texture = vert_mad >= 0.8 || vert_contrast_ratio >= 0.004;

    FineCheck {
        mad,
        good_row_ratio,
        has_vertical_texture,
    }
}

fn find_scroll_match(
    prev: &[u8],
    curr: &[u8],
    width: u32,
    height: u32,
    row_bytes: usize,
) -> Option<ScrollMatch> {
    let (x_start, x_end) = active_x_range(width);
    if x_end <= x_start {
        return None;
    }

    let bar_xs = build_sample_indices(x_start, x_end, 48);
    let (top_static, bottom_static) = detect_static_bars(prev, curr, height, row_bytes, &bar_xs);

    let active_top = top_static;
    let active_bottom = height.saturating_sub(bottom_static);
    let active_h = active_bottom.saturating_sub(active_top);

    let min_overlap = (active_h / 6).clamp(16, 80);
    if active_h < MIN_SCROLL_STEP_PX.saturating_add(min_overlap) {
        return None;
    }
    let max_dy = active_h - min_overlap;

    // 静止帧快速拦截：dy = 0 时几乎无像素差异则直接判定无变化。
    let fine_xs = build_sample_indices(x_start, x_end, FINE_COL_SAMPLES);
    let zero_check = fine_verify_shift(
        prev, curr, row_bytes, active_top, active_top, active_h, &fine_xs,
    );
    if zero_check.mad <= STATIC_FRAME_MAD_THRESHOLD {
        return None;
    }

    let sig_xs = build_sample_indices(x_start, x_end, SIG_SAMPLES);
    let prev_sigs = compute_row_signatures(prev, active_top, active_h, row_bytes, &sig_xs);
    let curr_sigs = compute_row_signatures(curr, active_top, active_h, row_bytes, &sig_xs);

    // 粗筛向下候选 dy（prev[active_top + dy ..] 对应 curr[active_top ..]）。
    let mut down_candidates: Vec<(f32, u32)> = Vec::new();
    for dy in MIN_SCROLL_STEP_PX..=max_dy {
        let overlap = (active_h - dy) as usize;
        let mad = coarse_shift_mad(
            &prev_sigs,
            &curr_sigs,
            dy as usize,
            0,
            overlap,
            sig_xs.len(),
        );
        if mad <= COARSE_CANDIDATE_MAD_CUTOFF {
            down_candidates.push((mad, dy));
        }
    }
    if down_candidates.is_empty() {
        return None;
    }
    down_candidates.sort_by(|a, b| a.0.total_cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
    down_candidates.truncate(TOP_CANDIDATES);

    // 精验候选 dy（多列均匀采样 MAD + 行匹配覆盖率 + 纵向纹理方差校验）。
    let mut verified_down: Vec<(f32, u32)> = Vec::new();
    for (_, dy) in down_candidates {
        let overlap = active_h - dy;
        let check = fine_verify_shift(
            prev,
            curr,
            row_bytes,
            active_top + dy,
            active_top,
            overlap,
            &fine_xs,
        );
        if check.has_vertical_texture
            && check.mad <= MAX_FINE_MATCH_MAD
            && check.good_row_ratio >= 0.85
            && check.mad < zero_check.mad * 0.65
        {
            verified_down.push((check.mad, dy));
        }
    }
    if verified_down.is_empty() {
        return None;
    }

    verified_down.sort_by(|a, b| a.0.total_cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
    let best_mad = verified_down[0].0;
    // 在误差等价带内优先取最小 dy（最大重叠区，抗周期性元素误跨屏）。
    let best_dy = verified_down
        .iter()
        .filter(|&&(mad, _)| mad <= best_mad + 0.5)
        .map(|&(_, dy)| dy)
        .min()?;
    let best_down_mad = verified_down
        .iter()
        .find(|&&(_, dy)| dy == best_dy)
        .map(|&(mad, _)| mad)?;

    // 向上回滚防误拼复核：若存在明显更贴合的向上位移 uy，说明用户实际在向上滚动，拒绝拼接。
    let mut best_up_coarse: Option<(f32, u32)> = None;
    for uy in MIN_SCROLL_STEP_PX..=max_dy {
        let overlap = (active_h - uy) as usize;
        let mad = coarse_shift_mad(
            &prev_sigs,
            &curr_sigs,
            0,
            uy as usize,
            overlap,
            sig_xs.len(),
        );
        if mad <= COARSE_CANDIDATE_MAD_CUTOFF && best_up_coarse.is_none_or(|(best, _)| mad < best) {
            best_up_coarse = Some((mad, uy));
        }
    }
    if let Some((_, uy)) = best_up_coarse {
        let up_check = fine_verify_shift(
            prev,
            curr,
            row_bytes,
            active_top,
            active_top + uy,
            active_h - uy,
            &fine_xs,
        );
        if up_check.has_vertical_texture
            && up_check.good_row_ratio >= 0.85
            && up_check.mad + 1.0 < best_down_mad
        {
            return None;
        }
    }

    Some(ScrollMatch {
        top_static,
        bottom_static,
        dy: best_dy,
    })
}

/// 滚动长截图会话配置。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScrollCaptureConfig {
    pub region: ScreenRect,
    /// 抓帧节拍（毫秒，默认 150ms，钳位 20..=1000ms）。
    pub capture_interval_ms: u64,
    /// 自动滚动节拍（毫秒，默认 280ms，钳位 30..=2000ms）。
    pub auto_scroll_interval_ms: u64,
    /// 自动滚动连续 `NoChange` 达到该次数后自动关闭自动滚动（默认 3）。
    pub auto_scroll_stall_limit: u32,
    /// 实时侧边缩略预览最大宽度（0 表示不生成预览，默认 200）。
    pub preview_max_width: u32,
    /// 实时侧边缩略预览最大高度（0 表示不生成预览，默认 600）。
    pub preview_max_height: u32,
}

impl ScrollCaptureConfig {
    pub fn new(region: ScreenRect) -> Self {
        Self {
            region,
            capture_interval_ms: DEFAULT_CAPTURE_INTERVAL_MS,
            auto_scroll_interval_ms: DEFAULT_AUTO_SCROLL_INTERVAL_MS,
            auto_scroll_stall_limit: AUTO_SCROLL_STALL_LIMIT,
            preview_max_width: 200,
            preview_max_height: 600,
        }
    }
}

/// 滚动长截图实时进度快照。
#[derive(Debug, Clone)]
pub struct ScrollCaptureProgress {
    pub width: u32,
    pub height: u32,
    pub segments: u32,
    pub auto_scrolling: bool,
    pub limit_reached: bool,
    pub preview_rgba: Option<(u32, u32, Vec<u8>)>,
}

/// 滚动长截图会话回调集合。
pub struct ScrollCaptureCallbacks {
    pub on_progress: Box<dyn Fn(ScrollCaptureProgress) + Send + 'static>,
    pub on_error: Box<dyn Fn(PlatformError) + Send + 'static>,
}

/// 滚动长截图完成后的成品 RGBA 数据。
#[derive(Debug, Clone)]
pub struct ScrollCaptureOutput {
    pub width: u32,
    pub height: u32,
    pub segments: u32,
    pub rgba: Vec<u8>,
}

/// 校验滚动长截图选区物理坐标与像素预算是否合法（与录屏选区边界保持一致）。
pub fn validate_scroll_region(region: ScreenRect) -> Result<(), PlatformError> {
    if region.width == 0
        || region.height == 0
        || region.width > 8192
        || region.height > 8192
        || region
            .width
            .checked_mul(region.height)
            .is_none_or(|px| px > PIXELS_MAX)
        || region.x.checked_add_unsigned(region.width).is_none()
        || region.y.checked_add_unsigned(region.height).is_none()
    {
        return Err(PlatformError::ReadFailed(
            "invalid or oversized scroll capture region".to_owned(),
        ));
    }
    Ok(())
}

pub(crate) type FrameGrabFn = Box<dyn FnMut() -> Result<Vec<u8>, PlatformError>>;
// 参数仅在本次启用自动滚动的首个滚轮事件为 true。
pub(crate) type AutoScrollFn = Box<dyn FnMut(bool) -> Result<(), PlatformError>>;
pub(crate) type SessionBackendFactory =
    Box<dyn FnOnce() -> Result<(FrameGrabFn, AutoScrollFn), PlatformError> + Send + 'static>;

enum WorkerCommand {
    SetAutoScroll(bool),
    Undo(mpsc::Sender<bool>),
    Finish,
    Cancel,
}

struct SharedControl {
    stopping: AtomicBool,
    auto_scrolling: AtomicBool,
    wake_lock: Mutex<bool>,
    wake_cv: Condvar,
}

impl SharedControl {
    fn new() -> Self {
        Self {
            stopping: AtomicBool::new(false),
            auto_scrolling: AtomicBool::new(false),
            wake_lock: Mutex::new(false),
            wake_cv: Condvar::new(),
        }
    }

    fn notify(&self) {
        let mut ready = self
            .wake_lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *ready = true;
        self.wake_cv.notify_all();
    }

    fn wait_timeout(&self, timeout: Duration) {
        let mut ready = self
            .wake_lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if *ready {
            *ready = false;
            return;
        }
        let (mut guard, _) = self
            .wake_cv
            .wait_timeout(ready, timeout)
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *guard = false;
    }
}

enum WorkerExit {
    Finished(ScrollCaptureOutput),
    Cancelled,
    Failed(PlatformError),
}

/// 跨平台滚动长截图会话控制句柄；`Drop` 自动停止后台线程并释放全部抓帧资源。
pub struct ScrollCaptureSession {
    shared: Arc<SharedControl>,
    cmd_tx: mpsc::Sender<WorkerCommand>,
    worker: Option<JoinHandle<WorkerExit>>,
    done: bool,
}

impl ScrollCaptureSession {
    /// 启动滚动长截图会话（默认 2A 手动滚动；非 Windows 返回 `PlatformError::Unsupported`）。
    pub fn start(
        config: ScrollCaptureConfig,
        callbacks: ScrollCaptureCallbacks,
    ) -> Result<Self, PlatformError> {
        validate_scroll_region(config.region)?;

        #[cfg(target_os = "windows")]
        {
            crate::windows::scroll_capture::start_windows_session(config, callbacks)
        }
        #[cfg(not(target_os = "windows"))]
        {
            let _ = (config, callbacks);
            Err(PlatformError::Unsupported)
        }
    }

    /// 注入自定义抓帧源与滚轮驱动（供跨平台集成测试与离线单测使用，不触碰真实屏幕与鼠标）。
    pub fn start_with_hooks<G, W>(
        config: ScrollCaptureConfig,
        callbacks: ScrollCaptureCallbacks,
        grab_frame: G,
        mut send_wheel: W,
    ) -> Result<Self, PlatformError>
    where
        G: FnMut() -> Result<Vec<u8>, PlatformError> + Send + 'static,
        W: FnMut() -> Result<(), PlatformError> + Send + 'static,
    {
        Self::start_with_factory(
            config,
            callbacks,
            Box::new(move || Ok((Box::new(grab_frame), Box::new(move |_| send_wheel())))),
        )
    }

    /// 供平台实现与确定性单测调用：在后台工作线程内通过工厂闭包构造抓帧器与滚轮驱动器。
    pub(crate) fn start_with_factory(
        config: ScrollCaptureConfig,
        callbacks: ScrollCaptureCallbacks,
        backend_factory: SessionBackendFactory,
    ) -> Result<Self, PlatformError> {
        validate_scroll_region(config.region)?;
        let shared = Arc::new(SharedControl::new());
        let (cmd_tx, cmd_rx) = mpsc::channel();
        let (ready_tx, ready_rx) = mpsc::channel::<Result<(), PlatformError>>();

        let worker_shared = Arc::clone(&shared);
        let worker = thread::Builder::new()
            .name("orava-scroll-capture".to_owned())
            .spawn(move || {
                scroll_worker_main(
                    config,
                    callbacks,
                    backend_factory,
                    worker_shared,
                    cmd_rx,
                    ready_tx,
                )
            })
            .map_err(|err| {
                PlatformError::WatchFailed(format!("failed to spawn scroll capture thread: {err}"))
            })?;

        match ready_rx.recv() {
            Ok(Ok(())) => Ok(Self {
                shared,
                cmd_tx,
                worker: Some(worker),
                done: false,
            }),
            Ok(Err(err)) => {
                let _ = worker.join();
                Err(err)
            }
            Err(_) => {
                let _ = worker.join();
                Err(PlatformError::WatchFailed(
                    "scroll capture thread exited before ready".to_owned(),
                ))
            }
        }
    }

    /// 运行期切换自动滚动开关（2A 默认为 `false` 手动滚轮）。
    pub fn set_auto_scroll(&self, enabled: bool) {
        let _ = self.cmd_tx.send(WorkerCommand::SetAutoScroll(enabled));
        self.shared.notify();
    }

    /// 查询当前是否处于自动滚动状态。
    pub fn is_auto_scrolling(&self) -> bool {
        self.shared.auto_scrolling.load(Ordering::Acquire)
    }

    /// 撤回上一屏拼接；若已处于首屏或会话已结束则返回 `false`。
    pub fn undo(&self) -> bool {
        let (tx, rx) = mpsc::channel();
        if self.cmd_tx.send(WorkerCommand::Undo(tx)).is_err() {
            return false;
        }
        self.shared.notify();
        rx.recv().unwrap_or(false)
    }

    /// 结束采集并合成最终完整 RGBA 长图成品。
    pub fn finish(mut self) -> Result<ScrollCaptureOutput, PlatformError> {
        self.done = true;
        self.shared.stopping.store(true, Ordering::Release);
        let _ = self.cmd_tx.send(WorkerCommand::Finish);
        self.shared.notify();
        let exit = self
            .worker
            .take()
            .ok_or_else(|| {
                PlatformError::ReadFailed("scroll capture thread already stopped".to_owned())
            })?
            .join()
            .map_err(|_| PlatformError::ReadFailed("scroll capture thread panicked".to_owned()))?;

        match exit {
            WorkerExit::Finished(out) => Ok(out),
            WorkerExit::Cancelled => Err(PlatformError::ReadFailed(
                "scroll capture was cancelled".to_owned(),
            )),
            WorkerExit::Failed(err) => Err(err),
        }
    }

    /// 立即取消采集并回收后台线程。
    pub fn cancel(mut self) {
        self.done = true;
        self.cancel_inner();
    }

    fn cancel_inner(&mut self) {
        self.shared.stopping.store(true, Ordering::Release);
        let _ = self.cmd_tx.send(WorkerCommand::Cancel);
        self.shared.notify();
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

impl Drop for ScrollCaptureSession {
    fn drop(&mut self) {
        if !self.done {
            self.cancel_inner();
        }
    }
}

fn emit_progress(
    stitcher: &VerticalStitcher,
    config: &ScrollCaptureConfig,
    callbacks: &ScrollCaptureCallbacks,
    auto_scrolling: bool,
    limit_reached: bool,
    include_preview: bool,
) {
    let preview_rgba =
        if include_preview && config.preview_max_width > 0 && config.preview_max_height > 0 {
            Some(stitcher.render_preview_rgba(config.preview_max_width, config.preview_max_height))
        } else {
            None
        };
    (callbacks.on_progress)(ScrollCaptureProgress {
        width: stitcher.width(),
        height: stitcher.total_height(),
        segments: stitcher.segment_count(),
        auto_scrolling,
        limit_reached,
        preview_rgba,
    });
}

fn scroll_worker_main(
    config: ScrollCaptureConfig,
    callbacks: ScrollCaptureCallbacks,
    backend_factory: SessionBackendFactory,
    shared: Arc<SharedControl>,
    cmd_rx: mpsc::Receiver<WorkerCommand>,
    ready_tx: mpsc::Sender<Result<(), PlatformError>>,
) -> WorkerExit {
    let (mut grab_frame, mut send_wheel) = match backend_factory() {
        Ok(pair) => pair,
        Err(err) => {
            let _ = ready_tx.send(Err(err));
            return WorkerExit::Cancelled;
        }
    };

    let first_rgba = match grab_frame() {
        Ok(frame) => frame,
        Err(err) => {
            let _ = ready_tx.send(Err(err));
            return WorkerExit::Cancelled;
        }
    };

    let mut stitcher =
        match VerticalStitcher::new(config.region.width, config.region.height, first_rgba) {
            Ok(s) => s,
            Err(err) => {
                let _ = ready_tx.send(Err(err));
                return WorkerExit::Cancelled;
            }
        };

    let _ = ready_tx.send(Ok(()));

    let capture_interval = Duration::from_millis(config.capture_interval_ms.clamp(20, 1_000));
    let auto_interval = Duration::from_millis(config.auto_scroll_interval_ms.clamp(30, 2_000));
    let stall_limit = config.auto_scroll_stall_limit.max(1);

    let mut auto_scrolling = false;
    let mut limit_reached = stitcher.is_at_limit();
    let mut consecutive_stalls = 0u32;
    let mut last_capture = Instant::now();
    let mut last_auto_scroll = Instant::now();
    let mut pending_auto_scroll_check = false;
    let mut undo_hold: Option<Vec<u8>> = None;
    let mut inject = |initial| {
        if shared.stopping.load(Ordering::Acquire) {
            return false;
        }
        if let Err(err) = send_wheel(initial) {
            tracing::warn!(%err, "auto scroll stopped, continuing manual capture");
            return false;
        }
        true
    };

    emit_progress(
        &stitcher,
        &config,
        &callbacks,
        auto_scrolling,
        limit_reached,
        true,
    );

    loop {
        while let Ok(cmd) = cmd_rx.try_recv() {
            match cmd {
                WorkerCommand::SetAutoScroll(enabled) => {
                    let next = enabled && !limit_reached;
                    if next != auto_scrolling {
                        auto_scrolling = next && inject(true);
                        consecutive_stalls = 0;
                        pending_auto_scroll_check = auto_scrolling;
                        shared
                            .auto_scrolling
                            .store(auto_scrolling, Ordering::Release);
                        if auto_scrolling {
                            last_auto_scroll = Instant::now();
                        }
                        emit_progress(
                            &stitcher,
                            &config,
                            &callbacks,
                            auto_scrolling,
                            limit_reached,
                            false,
                        );
                    }
                }
                WorkerCommand::Undo(reply) => {
                    // 撤回不会让目标应用滚回原位。静止期间保留撤回结果，直到页面再次变化。
                    if stitcher.can_undo() && undo_hold.is_none() {
                        undo_hold = Some(stitcher.last_frame.clone());
                    }
                    let undone = stitcher.undo_last_segment();
                    if undone {
                        auto_scrolling = false;
                        pending_auto_scroll_check = false;
                        shared.auto_scrolling.store(false, Ordering::Release);
                        limit_reached = stitcher.is_at_limit();
                        consecutive_stalls = 0;
                        emit_progress(
                            &stitcher,
                            &config,
                            &callbacks,
                            auto_scrolling,
                            limit_reached,
                            true,
                        );
                    }
                    let _ = reply.send(undone);
                }
                WorkerCommand::Finish => {
                    shared.auto_scrolling.store(false, Ordering::Release);
                    let (width, height, rgba) = stitcher.finalize_rgba();
                    return WorkerExit::Finished(ScrollCaptureOutput {
                        width,
                        height,
                        segments: stitcher.segment_count(),
                        rgba,
                    });
                }
                WorkerCommand::Cancel => {
                    shared.auto_scrolling.store(false, Ordering::Release);
                    return WorkerExit::Cancelled;
                }
            }
        }

        if limit_reached {
            // 等待撤回、完成或取消，触顶后不再重复抓取同一屏。
            shared.wait_timeout(Duration::from_secs(60));
            continue;
        }
        let now = Instant::now();

        if auto_scrolling
            && !pending_auto_scroll_check
            && now.duration_since(last_auto_scroll) >= auto_interval
        {
            if !inject(false) {
                auto_scrolling = false;
                shared.auto_scrolling.store(false, Ordering::Release);
                emit_progress(&stitcher, &config, &callbacks, false, limit_reached, false);
                continue;
            }
            last_auto_scroll = now;
            pending_auto_scroll_check = true;
            // 给目标应用短暂渲染帧时间再抓帧，同时保证及时响应命令。
            let settle = (capture_interval / 2).max(Duration::from_millis(20));
            shared.wait_timeout(settle);
            continue;
        }

        let due_capture = if pending_auto_scroll_check {
            now.duration_since(last_auto_scroll)
                >= (capture_interval / 2).max(Duration::from_millis(20))
        } else {
            now.duration_since(last_capture) >= capture_interval
        };

        if due_capture {
            last_capture = Instant::now();
            let was_auto_check = pending_auto_scroll_check;
            pending_auto_scroll_check = false;

            let frame = match grab_frame() {
                Ok(rgba) => rgba,
                Err(err) => {
                    shared.auto_scrolling.store(false, Ordering::Release);
                    (callbacks.on_error)(PlatformError::ReadFailed(err.to_string()));
                    return WorkerExit::Failed(err);
                }
            };

            let outcome = if undo_hold.as_deref() == Some(frame.as_slice()) {
                Ok(StitchStepOutcome::NoChange)
            } else {
                undo_hold = None;
                stitcher.push_frame(&frame)
            };
            match outcome {
                Ok(StitchStepOutcome::Appended { .. }) => {
                    consecutive_stalls = 0;
                    limit_reached = stitcher.is_at_limit();
                    if limit_reached && auto_scrolling {
                        auto_scrolling = false;
                        shared.auto_scrolling.store(false, Ordering::Release);
                    }
                    emit_progress(
                        &stitcher,
                        &config,
                        &callbacks,
                        auto_scrolling,
                        limit_reached,
                        true,
                    );
                }
                Ok(StitchStepOutcome::NoChange) => {
                    if auto_scrolling && was_auto_check {
                        consecutive_stalls = consecutive_stalls.saturating_add(1);
                        if consecutive_stalls >= stall_limit {
                            auto_scrolling = false;
                            consecutive_stalls = 0;
                            shared.auto_scrolling.store(false, Ordering::Release);
                            emit_progress(
                                &stitcher,
                                &config,
                                &callbacks,
                                auto_scrolling,
                                limit_reached,
                                false,
                            );
                        }
                    }
                }
                Ok(StitchStepOutcome::LimitReached { .. }) => {
                    let changed = !limit_reached || auto_scrolling;
                    limit_reached = true;
                    auto_scrolling = false;
                    consecutive_stalls = 0;
                    shared.auto_scrolling.store(false, Ordering::Release);
                    if changed {
                        emit_progress(
                            &stitcher,
                            &config,
                            &callbacks,
                            auto_scrolling,
                            limit_reached,
                            false,
                        );
                    }
                }
                Err(err) => {
                    shared.auto_scrolling.store(false, Ordering::Release);
                    (callbacks.on_error)(PlatformError::ReadFailed(err.to_string()));
                    return WorkerExit::Failed(err);
                }
            }
            continue;
        }

        let next_cap = capture_interval.saturating_sub(now.duration_since(last_capture));
        let sleep_dur = if auto_scrolling {
            let next_scroll = auto_interval.saturating_sub(now.duration_since(last_auto_scroll));
            next_cap.min(next_scroll).max(Duration::from_millis(10))
        } else {
            next_cap.max(Duration::from_millis(10))
        };
        shared.wait_timeout(sleep_dur);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    /// 生成具有唯一纵向行纹理的合成长页面（每行颜色与横条图案唯一可区分，无重复周期）。
    fn make_synthetic_document(width: u32, doc_height: u32) -> Vec<u8> {
        let mut buf = vec![0u8; (width as usize) * (doc_height as usize) * 4];
        for y in 0..doc_height {
            let band = y / 18;
            let in_band = y % 18;
            for x in 0..width {
                let off = ((y as usize) * (width as usize) + (x as usize)) * 4;
                // 在浅暖纸色底上绘制唯一位置与配色的“文字块”与行号特征条
                let mut r = 248u8;
                let mut g = 246u8;
                let mut b = 242u8;

                if (4..14).contains(&in_band) {
                    let hash = band
                        .wrapping_mul(2654435761)
                        .wrapping_add((x / 8).wrapping_mul(2246822519));
                    let line_len = 40 + ((band * 37) % (width.saturating_sub(60).max(1)));
                    if x >= 12 && x < line_len && (hash & 3) != 0 {
                        r = ((band * 53 + x * 3) % 180) as u8;
                        g = ((band * 97 + in_band * 11) % 180) as u8;
                        b = ((band * 29 + (x / 4) * 7) % 180) as u8;
                    }
                }
                // 每 36px 绘一条彩色分隔线，确保精确对齐检验
                if y % 36 == 0 {
                    r = ((y * 7) % 200 + 30) as u8;
                    g = ((y * 13) % 200 + 30) as u8;
                    b = ((y * 19) % 200 + 30) as u8;
                }

                buf[off] = r;
                buf[off + 1] = g;
                buf[off + 2] = b;
                buf[off + 3] = 255;
            }
        }
        buf
    }

    /// 从合成长文档截取视口，并可选叠加吸顶导航栏、吸底栏与右侧移动滚动条。
    fn capture_viewport(
        doc: &[u8],
        width: u32,
        viewport_h: u32,
        scroll_y: u32,
        sticky_top: u32,
        sticky_bottom: u32,
        scrollbar_thumb_y: Option<u32>,
    ) -> Vec<u8> {
        let row_bytes = (width as usize) * 4;
        let mut frame = vec![0u8; (viewport_h as usize) * row_bytes];
        let body_h = viewport_h - sticky_top - sticky_bottom;

        // 吸顶固定导航栏（深暖灰 + 唯一亮条）
        for y in 0..sticky_top {
            for x in 0..width {
                let off = (y as usize) * row_bytes + (x as usize) * 4;
                frame[off] = 44;
                frame[off + 1] = 41;
                frame[off + 2] = 38;
                frame[off + 3] = 255;
            }
        }

        // 中部可滚动内容区
        for r in 0..body_h {
            let doc_y = (scroll_y + r) as usize;
            let dst_y = (sticky_top + r) as usize;
            frame[dst_y * row_bytes..(dst_y + 1) * row_bytes]
                .copy_from_slice(&doc[doc_y * row_bytes..(doc_y + 1) * row_bytes]);
        }

        // 吸底固定状态栏（暖灰底）
        for y in (viewport_h - sticky_bottom)..viewport_h {
            for x in 0..width {
                let off = (y as usize) * row_bytes + (x as usize) * 4;
                frame[off] = 62;
                frame[off + 1] = 58;
                frame[off + 2] = 54;
                frame[off + 3] = 255;
            }
        }

        // 右侧 16px 滚动条（滑块位置随滚动变化，测试是否抗滚动条干扰）
        if let Some(thumb_y) = scrollbar_thumb_y {
            let sb_start = width.saturating_sub(16);
            for y in sticky_top..(viewport_h - sticky_bottom) {
                let is_thumb = y >= thumb_y && y < thumb_y + 40;
                for x in sb_start..width {
                    let off = (y as usize) * row_bytes + (x as usize) * 4;
                    let c = if is_thumb { 120u8 } else { 230u8 };
                    frame[off] = c;
                    frame[off + 1] = c;
                    frame[off + 2] = c;
                    frame[off + 3] = 255;
                }
            }
        }

        frame
    }

    #[test]
    fn stitches_multiple_screens_with_sticky_header_footer_and_scrollbar_without_duplication() {
        let width = 320;
        let vh = 240;
        let sticky_top = 32;
        let sticky_bottom = 24;
        let doc = make_synthetic_document(width, 900);

        let f0 = capture_viewport(&doc, width, vh, 0, sticky_top, sticky_bottom, Some(40));
        let f1 = capture_viewport(&doc, width, vh, 90, sticky_top, sticky_bottom, Some(80));
        let f2 = capture_viewport(&doc, width, vh, 175, sticky_top, sticky_bottom, Some(125));
        let f3 = capture_viewport(&doc, width, vh, 260, sticky_top, sticky_bottom, Some(165));

        let mut stitcher = VerticalStitcher::new(width, vh, f0)
            .unwrap_or_else(|e| panic!("init stitcher failed: {e}"));
        assert_eq!(stitcher.total_height(), vh);
        assert_eq!(stitcher.segment_count(), 1);
        assert!(!stitcher.can_undo());

        let r1 = stitcher
            .push_frame(&f1)
            .unwrap_or_else(|e| panic!("push f1: {e}"));
        assert_eq!(
            r1,
            StitchStepOutcome::Appended {
                dy: 90,
                total_height: vh + 90,
                segments: 2,
            }
        );

        let r2 = stitcher
            .push_frame(&f2)
            .unwrap_or_else(|e| panic!("push f2: {e}"));
        assert_eq!(
            r2,
            StitchStepOutcome::Appended {
                dy: 85,
                total_height: vh + 175,
                segments: 3,
            }
        );

        let r3 = stitcher
            .push_frame(&f3)
            .unwrap_or_else(|e| panic!("push f3: {e}"));
        assert_eq!(
            r3,
            StitchStepOutcome::Appended {
                dy: 85,
                total_height: vh + 260,
                segments: 4,
            }
        );

        let (out_w, out_h, out_rgba) = stitcher.finalize_rgba();
        assert_eq!((out_w, out_h), (width, vh + 260));
        assert_eq!(out_rgba.len(), (out_w as usize) * (out_h as usize) * 4);

        let row_bytes = (width as usize) * 4;
        // 1. 顶部只保留一次吸顶栏（0..sticky_top）
        for y in 0..sticky_top {
            let off = (y as usize) * row_bytes + 40 * 4;
            assert_eq!(&out_rgba[off..off + 4], &[44, 41, 38, 255]);
        }
        // 2. 底部只保留一次吸底栏（out_h - sticky_bottom .. out_h）
        for y in (out_h - sticky_bottom)..out_h {
            let off = (y as usize) * row_bytes + 40 * 4;
            assert_eq!(&out_rgba[off..off + 4], &[62, 58, 54, 255]);
        }
        // 3. 中间内容区（跳过右侧滚动条列）逐像素与原始合成文档完全一致，绝无重复吸顶栏或底栏！
        let total_body_h = out_h - sticky_top - sticky_bottom;
        assert_eq!(total_body_h, (vh - sticky_top - sticky_bottom) + 260);
        for r in 0..total_body_h {
            let out_row = ((sticky_top + r) as usize) * row_bytes;
            let doc_row = (r as usize) * row_bytes;
            let check_len = ((width - 16) as usize) * 4;
            assert_eq!(
                &out_rgba[out_row..out_row + check_len],
                &doc[doc_row..doc_row + check_len],
                "pixel mismatch at body row {r}"
            );
        }
    }

    #[test]
    fn rejects_static_frames_solid_backgrounds_and_upward_scroll() {
        let width = 260;
        let vh = 200;
        let doc = make_synthetic_document(width, 600);

        let f0 = capture_viewport(&doc, width, vh, 100, 0, 0, None);
        let mut stitcher =
            VerticalStitcher::new(width, vh, f0.clone()).unwrap_or_else(|e| panic!("init: {e}"));

        // 1. 静止帧 -> NoChange
        assert_eq!(
            stitcher
                .push_frame(&f0)
                .unwrap_or_else(|e| panic!("static: {e}")),
            StitchStepOutcome::NoChange
        );
        assert_eq!(stitcher.total_height(), vh);

        // 2. 向上回滚（scroll_y 从 100 回到 40）-> NoChange
        let f_up = capture_viewport(&doc, width, vh, 40, 0, 0, None);
        assert_eq!(
            stitcher
                .push_frame(&f_up)
                .unwrap_or_else(|e| panic!("upward: {e}")),
            StitchStepOutcome::NoChange
        );
        assert_eq!(stitcher.total_height(), vh);

        // 3. 纯白 / 纯灰无纹理页面 -> NoChange（绝不误拼）
        let solid_white = vec![255u8; (width as usize) * (vh as usize) * 4];
        let mut solid_gray = vec![240u8; (width as usize) * (vh as usize) * 4];
        for px in solid_gray.as_chunks_mut::<4>().0 {
            px[3] = 255;
        }
        let mut solid_stitcher = VerticalStitcher::new(width, vh, solid_white)
            .unwrap_or_else(|e| panic!("solid init: {e}"));
        assert_eq!(
            solid_stitcher
                .push_frame(&solid_gray)
                .unwrap_or_else(|e| panic!("solid push: {e}")),
            StitchStepOutcome::NoChange
        );
        assert_eq!(solid_stitcher.total_height(), vh);
    }

    #[test]
    fn undo_restores_exact_bytes_step_by_step_down_to_initial_screen() {
        let width = 240;
        let vh = 200;
        let doc = make_synthetic_document(width, 700);
        let f0 = capture_viewport(&doc, width, vh, 0, 20, 16, None);
        let f1 = capture_viewport(&doc, width, vh, 60, 20, 16, None);
        let f2 = capture_viewport(&doc, width, vh, 130, 20, 16, None);

        let mut stitcher =
            VerticalStitcher::new(width, vh, f0).unwrap_or_else(|e| panic!("init: {e}"));
        let snap0 = stitcher.finalize_rgba();

        assert!(matches!(
            stitcher.push_frame(&f1),
            Ok(StitchStepOutcome::Appended { dy: 60, .. })
        ));
        let snap1 = stitcher.finalize_rgba();

        assert!(matches!(
            stitcher.push_frame(&f2),
            Ok(StitchStepOutcome::Appended { dy: 70, .. })
        ));
        assert_eq!(stitcher.segment_count(), 3);

        // 撤回 f2 -> 与 snap1 逐字节完全一致
        assert!(stitcher.undo_last_segment());
        assert_eq!(stitcher.segment_count(), 2);
        assert_eq!(stitcher.finalize_rgba(), snap1);

        // 撤回后仍可继续正确拼接后续帧
        let f2_alt = capture_viewport(&doc, width, vh, 115, 20, 16, None);
        assert_eq!(
            stitcher
                .push_frame(&f2_alt)
                .unwrap_or_else(|e| panic!("re-push after undo: {e}")),
            StitchStepOutcome::Appended {
                dy: 55,
                total_height: vh + 115,
                segments: 3,
            }
        );

        // 连续撤回两步回到首屏，再撤回返回 false
        assert!(stitcher.undo_last_segment());
        assert!(stitcher.undo_last_segment());
        assert_eq!(stitcher.finalize_rgba(), snap0);
        assert!(!stitcher.can_undo());
        assert!(!stitcher.undo_last_segment());
    }

    #[test]
    fn preview_thumbnail_preserves_aspect_and_respects_height_limit() {
        let width = 300;
        let vh = 200;
        let doc = make_synthetic_document(width, 600);
        let f0 = capture_viewport(&doc, width, vh, 0, 0, 0, None);
        let f1 = capture_viewport(&doc, width, vh, 100, 0, 0, None);

        let mut stitcher =
            VerticalStitcher::new(width, vh, f0).unwrap_or_else(|e| panic!("init: {e}"));
        assert!(matches!(
            stitcher.push_frame(&f1),
            Ok(StitchStepOutcome::Appended { dy: 100, .. })
        ));

        let (pw, ph, preview) = stitcher.render_preview_rgba(150, 600);
        assert_eq!((pw, ph), (150, 150));
        assert_eq!(preview.len(), (pw as usize) * (ph as usize) * 4);
        assert!(preview.iter().skip(3).step_by(4).all(|&a| a == 255));

        // 测试像素预算上限保护：将宽度设为 4000，则 max_total_height = 40_000_000 / 4000 = 10_000
        let wide_w = 4000u32;
        let wide_h = 100u32;
        let wide_frame = vec![128u8; (wide_w as usize) * (wide_h as usize) * 4];
        let mut wide_stitcher = VerticalStitcher::new(wide_w, wide_h, wide_frame)
            .unwrap_or_else(|e| panic!("wide init: {e}"));
        assert_eq!(wide_stitcher.max_total_height, 10_000);
        wide_stitcher.prefix_rows = 10_000 - wide_h;
        assert!(wide_stitcher.is_at_limit());
        let dummy = vec![128u8; (wide_w as usize) * (wide_h as usize) * 4];
        assert!(matches!(
            wide_stitcher.push_frame(&dummy),
            Ok(StitchStepOutcome::LimitReached {
                total_height: 10_000,
                ..
            })
        ));
    }

    #[cfg(not(target_os = "windows"))]
    #[test]
    fn native_scroll_capture_reports_unsupported() {
        let config = ScrollCaptureConfig::new(ScreenRect {
            x: 0,
            y: 0,
            width: 100,
            height: 100,
        });
        let callbacks = ScrollCaptureCallbacks {
            on_progress: Box::new(|_| {}),
            on_error: Box::new(|_| {}),
        };
        assert!(matches!(
            ScrollCaptureSession::start(config, callbacks),
            Err(PlatformError::Unsupported)
        ));
    }

    #[test]
    fn scroll_worker_stops_on_first_injection_failure() {
        let (tx, rx) = mpsc::channel();
        let calls = Arc::new(AtomicUsize::new(0));
        let count = calls.clone();
        let mut cfg = ScrollCaptureConfig::new(ScreenRect {
            x: -20,
            y: -30,
            width: 100,
            height: 80,
        });
        cfg.auto_scroll_interval_ms = 35;
        cfg.capture_interval_ms = 20;
        let session = ScrollCaptureSession::start_with_hooks(
            cfg,
            ScrollCaptureCallbacks {
                on_progress: Box::new(move |p| {
                    let _ = tx.send(p.auto_scrolling);
                }),
                on_error: Box::new(|_| panic!("manual capture should remain usable")),
            },
            || Ok(vec![0; 100 * 80 * 4]),
            move || {
                count.fetch_add(1, Ordering::Relaxed);
                Err(PlatformError::PasteFailed("target lost".into()))
            },
        )
        .unwrap();
        assert!(!rx.recv_timeout(Duration::from_secs(2)).unwrap());
        session.set_auto_scroll(true);
        while rx.recv_timeout(Duration::from_secs(2)).unwrap() {}
        assert_eq!(calls.load(Ordering::Relaxed), 1);
        assert!(!session.is_auto_scrolling());
        assert_eq!(session.finish().unwrap().segments, 1);
    }

    #[test]
    fn scroll_height_and_segment_caps_are_inclusive() {
        let (w, h) = (96, 180);
        let doc = make_synthetic_document(w, MAX_SCROLL_HEIGHT_PX + 200);
        let frame = |y| capture_viewport(&doc, w, h, y, 0, 0, None);
        for step in [36, 110] {
            let mut stitcher = VerticalStitcher::new(w, h, frame(0)).unwrap();
            let mut y = 0;
            while !stitcher.is_at_limit() {
                let dy = step.min(MAX_SCROLL_HEIGHT_PX - h - y);
                y += dy;
                assert!(
                    matches!(stitcher.push_frame(&frame(y)),Ok(StitchStepOutcome::Appended{dy:d,..}) if d==dy),
                    "offset {y}"
                );
            }
            if step == 36 {
                assert_eq!(stitcher.segment_count(), MAX_SEGMENTS);
            } else {
                assert_eq!(stitcher.total_height(), MAX_SCROLL_HEIGHT_PX);
            }
            assert!(matches!(
                stitcher.push_frame(&frame(y)),
                Ok(StitchStepOutcome::LimitReached { .. })
            ));
            let (_, height, rgba) = stitcher.finalize_rgba();
            assert_eq!(rgba.len(), (w * height * 4) as usize);
            assert!(stitcher.undo_last_segment());
            assert!(!stitcher.is_at_limit());
        }
    }

    #[test]
    fn scroll_limits_and_rollback_preserve_sealed_output() {
        let (w, h) = (240, 180);
        let doc = make_synthetic_document(w, 700);
        let frame = |y| capture_viewport(&doc, w, h, y, 16, 14, Some(20 + y / 5));
        let mut s = VerticalStitcher::new(w, h, frame(0)).unwrap();
        for y in [50, 100, 150] {
            assert!(matches!(
                s.push_frame(&frame(y)),
                Ok(StitchStepOutcome::Appended { dy: 50, .. })
            ));
        }
        let snapshot = s.finalize_rgba();
        assert_eq!(
            s.push_frame(&frame(100)).unwrap(),
            StitchStepOutcome::NoChange
        );
        assert_eq!(s.finalize_rgba(), snapshot);
        assert!(matches!(
            s.push_frame(&frame(200)),
            Ok(StitchStepOutcome::Appended { dy: 50, .. })
        ));
        for _ in 0..3 {
            assert!(s.undo_last_segment());
        }
        for y in [100, 150] {
            s.push_frame(&frame(y)).unwrap();
        }
        assert_eq!(s.finalize_rgba(), snapshot);
        s.max_total_height = s.total_height() + MIN_SCROLL_STEP_PX - 1;
        assert!(s.is_at_limit());
        assert!(matches!(
            s.push_frame(&frame(150)),
            Ok(StitchStepOutcome::LimitReached { .. })
        ));
        assert_eq!(s.finalize_rgba(), snapshot);
        assert!(
            validate_scroll_region(ScreenRect {
                x: i32::MAX,
                y: 0,
                width: 2,
                height: 1
            })
            .is_err()
        );
    }

    #[test]
    fn session_supports_auto_scroll_stall_stop_undo_and_finish() {
        let width = 200u32;
        let vh = 160u32;
        let doc = make_synthetic_document(width, 600);
        let frames = Arc::new(vec![
            capture_viewport(&doc, width, vh, 0, 0, 0, None),
            capture_viewport(&doc, width, vh, 50, 0, 0, None),
            capture_viewport(&doc, width, vh, 100, 0, 0, None),
        ]);
        let scroll_idx = Arc::new(AtomicUsize::new(0));
        let wheel_calls = Arc::new(AtomicUsize::new(0));
        let progress_log = Arc::new(Mutex::new(Vec::<(u32, u32, bool)>::new()));

        let log_cb = Arc::clone(&progress_log);
        let mut cfg = ScrollCaptureConfig::new(ScreenRect {
            x: 0,
            y: 0,
            width,
            height: vh,
        });
        cfg.capture_interval_ms = 20;
        cfg.auto_scroll_interval_ms = 35;
        cfg.auto_scroll_stall_limit = 3;

        let f_src = Arc::clone(&frames);
        let idx_grab = Arc::clone(&scroll_idx);
        let idx_wheel = Arc::clone(&scroll_idx);
        let wheels = Arc::clone(&wheel_calls);

        let session = ScrollCaptureSession::start_with_factory(
            cfg,
            ScrollCaptureCallbacks {
                on_progress: Box::new(move |p| {
                    log_cb
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .push((p.height, p.segments, p.auto_scrolling));
                }),
                on_error: Box::new(|err| panic!("unexpected scroll error: {err}")),
            },
            Box::new(move || {
                let grab: FrameGrabFn = Box::new(move || {
                    let i = idx_grab.load(Ordering::Acquire).min(f_src.len() - 1);
                    Ok(f_src[i].clone())
                });
                let wheel: AutoScrollFn = Box::new(move |_| {
                    wheels.fetch_add(1, Ordering::AcqRel);
                    let _ = idx_wheel.try_update(Ordering::AcqRel, Ordering::Acquire, |v| {
                        Some((v + 1).min(2))
                    });
                    Ok(())
                });
                Ok((grab, wheel))
            }),
        )
        .unwrap_or_else(|e| panic!("start session: {e}"));

        // 默认为手动模式（2A）
        assert!(!session.is_auto_scrolling());

        // 开启自动滚动：应滚完 2 屏后在底部连续 3 次 NoChange 自动停止
        session.set_auto_scroll(true);
        let deadline = Instant::now() + Duration::from_secs(4);
        while Instant::now() < deadline {
            if wheel_calls.load(Ordering::Acquire) >= 5 && !session.is_auto_scrolling() {
                break;
            }
            thread::sleep(Duration::from_millis(20));
        }
        assert!(
            !session.is_auto_scrolling(),
            "auto scroll should auto-stop after consecutive stalls at bottom"
        );
        assert_eq!(wheel_calls.load(Ordering::Acquire), 5);

        // 撤回上一屏后完成，高度应从 vh+100 回退为 vh+50
        assert!(session.undo());
        thread::sleep(Duration::from_millis(100));
        let out = session
            .finish()
            .unwrap_or_else(|e| panic!("finish session: {e}"));
        assert_eq!((out.width, out.height, out.segments), (width, vh + 50, 2));
        assert_eq!(
            out.rgba.len(),
            (out.width as usize) * (out.height as usize) * 4
        );

        // 验证 cancel 与 Drop 均可干净回收后台线程不阻塞
        let frame_for_cancel = frames[0].clone();
        let mut cancel_cfg = ScrollCaptureConfig::new(ScreenRect {
            x: 0,
            y: 0,
            width,
            height: vh,
        });
        cancel_cfg.capture_interval_ms = 20;
        let s_cancel = ScrollCaptureSession::start_with_hooks(
            cancel_cfg.clone(),
            ScrollCaptureCallbacks {
                on_progress: Box::new(|_| {}),
                on_error: Box::new(|_| {}),
            },
            move || Ok(frame_for_cancel.clone()),
            || Ok(()),
        )
        .unwrap_or_else(|e| panic!("start cancel session: {e}"));
        s_cancel.cancel();

        let frame_for_drop = frames[0].clone();
        let s_drop = ScrollCaptureSession::start_with_hooks(
            cancel_cfg,
            ScrollCaptureCallbacks {
                on_progress: Box::new(|_| {}),
                on_error: Box::new(|_| {}),
            },
            move || Ok(frame_for_drop.clone()),
            || Ok(()),
        )
        .unwrap_or_else(|e| panic!("start drop session: {e}"));
        drop(s_drop);
    }
}
