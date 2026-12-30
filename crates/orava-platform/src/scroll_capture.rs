//! 跨平台滚动长截图抽象、纯 Rust 双向纵向拼接引擎 [`VerticalStitcher`] 与采集会话 [`ScrollCaptureSession`]。
//!
//! - 支持 D1 首滚自动锁方向（向下追加 / 向上前插双向拼接）与回滚去重，撤回至首屏自动解锁方向；
//! - 采用 L2 两段式上限（常规 ≤ 15,000px / 3,600 万像素全功能；15,000~50,000px / 1 亿像素自动切入超长模式仅另存 PNG）；
//! - Windows 平台在专用后台线程以物理 DPI 作用域 + GDI `BitBlt`（无光标）高频抓取选区，
//!   默认手动滚轮（2A），可选经 Win32 `SendInput` 定时向下或向上自动滚动并在连续无新内容后自动停止；
//! - 非 Windows 平台调用 [`ScrollCaptureSession::start`] 清晰返回 `PlatformError::Unsupported`。

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, mpsc};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use orava_core::PlatformError;

use crate::screenshot::{PIXELS_MAX, ScreenRect};

/// L2 常规模式最大高度（像素，对齐 D3D11 16,384px 纹理安全线）。
pub const NORMAL_MAX_SCROLL_HEIGHT_PX: u32 = 15_000;
/// L2 常规模式最大总像素数（3,600 万像素；超出自动切入超长模式）。
pub const NORMAL_MAX_SCROLL_PIXELS: u64 = 36_000_000;
/// L2 超长模式硬上限高度（像素，仅支持另存 PNG）。
pub const SUPER_LONG_MAX_SCROLL_HEIGHT_PX: u32 = 50_000;
/// L2 超长模式硬上限总像素数（1 亿像素）。
pub const SUPER_LONG_MAX_SCROLL_PIXELS: u64 = 100_000_000;
/// 兼容导出：滚动长截图成品最大高度（像素）。
pub const MAX_SCROLL_HEIGHT_PX: u32 = SUPER_LONG_MAX_SCROLL_HEIGHT_PX;
/// 兼容导出：滚动长截图成品最大总像素数。
pub const MAX_SCROLL_PIXELS: u64 = SUPER_LONG_MAX_SCROLL_PIXELS;
/// 有效滚动的最小位移步进（像素）。
pub const MIN_SCROLL_STEP_PX: u32 = 8;
/// 滚动长截图最大拼接屏数（含首屏）。
pub const MAX_SEGMENTS: u32 = 400;
/// 默认选区抓帧节拍（毫秒，~16 FPS，静止帧在快筛下零开销跳过）。
pub const DEFAULT_CAPTURE_INTERVAL_MS: u64 = 60;
/// 默认自动滚动节拍（毫秒）。
pub const DEFAULT_AUTO_SCROLL_INTERVAL_MS: u64 = 320;
/// 自动滚动起步缓冲延迟（毫秒，等待点击按钮的左键完全松开）。
pub const AUTO_SCROLL_STARTUP_DELAY_MS: u64 = 220;
/// 自动滚动连续无新增内容达到此次数后自动停止。
pub const AUTO_SCROLL_STALL_LIMIT: u32 = 4;

const STATIC_ROW_MAD_THRESHOLD: f32 = 2.5;
const PREFILTER_DIFF_THRESHOLD: u8 = 12;
const PREFILTER_DIFF_RATIO_MIN: f32 = 0.004;
const PREFILTER_MEAN_DIFF_MIN: f32 = 0.35;
const COARSE_CANDIDATE_MAD_CUTOFF: f32 = 28.0;
const MAX_FINE_TRIMMED_MAD: f32 = 7.5;
const FINE_GOOD_ROW_MAD: f32 = 8.0;
const FINE_GOOD_ROW_RATIO_MIN: f32 = 0.68;
const SIG_SAMPLES: usize = 32;
const COARSE_ROW_SAMPLES: usize = 47;
const FINE_ROW_SAMPLES: usize = 160;
const FINE_COL_SAMPLES: usize = 96;
const ACTIVE_COL_BLOCKS: usize = 8;
const TOP_CANDIDATES: usize = 24;
const STALLED_HINT_THRESHOLD: u32 = 3;

/// 滚动长截图方向（D1：首滚自动锁定，支持向下追加或向上前插）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ScrollDirection {
    /// 向下滚动页面（内容向上移动，新内容追加在底部）。
    #[default]
    Down,
    /// 向上滚动页面（内容向下移动，新内容前插在顶部，适合聊天记录回溯）。
    Up,
}

/// 单帧推送至 [`VerticalStitcher`] 后的判定结果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StitchStepOutcome {
    /// 识别到有效滚动并完成增量拼接。
    Appended {
        dy: u32,
        total_height: u32,
        segments: u32,
    },
    /// 画面静止、反向回滚、无有效重叠或缺乏纵向纹理，未拼接。
    NoChange,
    /// 已触及最大高度、最大像素预算或最大拼接屏数上限。
    LimitReached { total_height: u32, segments: u32 },
}

struct UpChunk {
    rgba: Vec<u8>,
    rows: u32,
    /// 从整个 `up_suffix` 底部向上计数的累计结束行号（严格单调递增，供 O(log K) 二分寻址）。
    bottom_end: u32,
}

struct StitchSegment {
    direction: ScrollDirection,
    prev_frozen_rows: u32,
    prev_live_rows: u32,
    /// `Down` 模式下为顶部静止栏行数；`Up` 模式下为底部静止栏行数。
    other_static: u32,
    /// `Down` 模式下为实际生效的吸底固定栏行数；`Up` 模式下为实际生效的吸顶固定栏行数。
    effective_bar: u32,
    /// 上一帧被冻结前的固定栏像素（`Down` 为底栏、`Up` 为顶栏），相邻同帧共享 `Arc<[u8]>` 供无损撤回。
    prev_bar_rgba: Arc<[u8]>,
    /// `Up` 模式下本段是否向 `up_suffix_chunks` 推入了新块。
    pushed_up_chunk: bool,
}

/// 纯 Rust 双向纵向滚动截图拼接器（D1 双向 + L2 两段式上限）。
///
/// 不变量：
/// - `Down` 模式：成品等价于 `down_prefix` + `last_frame[(frame_height - tail_rows) .. frame_height]`；
/// - `Up` 模式：成品等价于 `last_frame[0 .. head_rows]` + `up_suffix_chunks.iter().rev()`；
/// - `None`（首屏）：成品等价于 `last_frame`（即 `first_frame`）；
/// - 向上前插与向下追加均为 O(Δy) 增量开销，不做整图搬运；
/// - 撤回至首屏自动解锁方向为 `None`，允许重新向任意方向滚动。
pub struct VerticalStitcher {
    width: u32,
    frame_height: u32,
    row_bytes: usize,
    first_frame: Vec<u8>,
    direction: Option<ScrollDirection>,
    down_prefix: Vec<u8>,
    prefix_rows: u32,
    tail_rows: u32,
    up_suffix_chunks: Vec<UpChunk>,
    suffix_rows: u32,
    head_rows: u32,
    last_frame: Vec<u8>,
    segments: Vec<StitchSegment>,
    max_total_height: u32,
    unmatched_change_streak: u32,
}

impl VerticalStitcher {
    /// 以首帧紧凑 RGBA 像素缓冲初始化双向纵向拼接器。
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

        let max_by_pixels = (SUPER_LONG_MAX_SCROLL_PIXELS / u64::from(width))
            .min(u64::from(SUPER_LONG_MAX_SCROLL_HEIGHT_PX)) as u32;
        let max_total_height = max_by_pixels.max(height);

        Ok(Self {
            width,
            frame_height: height,
            row_bytes,
            first_frame: first_rgba.clone(),
            direction: None,
            down_prefix: Vec::new(),
            prefix_rows: 0,
            tail_rows: height,
            up_suffix_chunks: Vec::new(),
            suffix_rows: 0,
            head_rows: height,
            last_frame: first_rgba,
            segments: Vec::new(),
            max_total_height,
            unmatched_change_streak: 0,
        })
    }

    pub fn width(&self) -> u32 {
        self.width
    }

    pub fn frame_height(&self) -> u32 {
        self.frame_height
    }

    pub fn direction(&self) -> Option<ScrollDirection> {
        self.direction
    }

    pub fn total_height(&self) -> u32 {
        match self.direction {
            Some(ScrollDirection::Up) => self.head_rows.saturating_add(self.suffix_rows),
            None | Some(ScrollDirection::Down) => self.prefix_rows.saturating_add(self.tail_rows),
        }
    }

    /// 当前总屏数（首屏为 `1`，每次有效拼接递增 1）。
    pub fn segment_count(&self) -> u32 {
        1u32.saturating_add(self.segments.len() as u32)
    }

    pub fn can_undo(&self) -> bool {
        !self.segments.is_empty()
    }

    /// L2 两段式判定：超出 15,000px 或 3,600 万像素自动切入超长模式（仅支持另存 PNG）。
    pub fn is_super_long(&self) -> bool {
        let total_h = self.total_height();
        total_h > NORMAL_MAX_SCROLL_HEIGHT_PX
            || u64::from(self.width).saturating_mul(u64::from(total_h)) > NORMAL_MAX_SCROLL_PIXELS
    }

    /// 是否已连续多帧检测到明显滚动变化却无法找到有效重叠区（提示用户放慢或微回滚）。
    pub fn stalled_hint(&self) -> bool {
        self.unmatched_change_streak >= STALLED_HINT_THRESHOLD
    }

    pub fn is_at_limit(&self) -> bool {
        self.segment_count() >= MAX_SEGMENTS
            || self.total_height().saturating_add(MIN_SCROLL_STEP_PX) > self.max_total_height
    }

    fn backup_bar_bytes(&self, bar: &[u8]) -> Option<Arc<[u8]>> {
        if let Some(last) = self.segments.last()
            && last.prev_bar_rgba.as_ref() == bar
        {
            return Some(Arc::clone(&last.prev_bar_rgba));
        }
        let saved_bytes = self
            .segments
            .iter()
            .enumerate()
            .filter(|(i, s)| {
                *i == 0 || !Arc::ptr_eq(&s.prev_bar_rgba, &self.segments[*i - 1].prev_bar_rgba)
            })
            .map(|(_, s)| s.prev_bar_rgba.len())
            .sum::<usize>();
        if saved_bytes.saturating_add(bar.len()) > PIXELS_MAX as usize * 4 {
            return None;
        }
        Some(Arc::from(bar))
    }

    /// 推送新抓取的选区 RGBA 帧并尝试双向纵向增量拼接。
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
            self.unmatched_change_streak = 0;
            return Ok(StitchStepOutcome::LimitReached {
                total_height: self.total_height(),
                segments: self.segment_count(),
            });
        }

        let matched = match find_scroll_match(
            &self.last_frame,
            rgba,
            self.width,
            self.frame_height,
            self.row_bytes,
            self.direction,
        ) {
            MatchOutcome::Matched(m) => m,
            MatchOutcome::Static | MatchOutcome::Rollback => {
                self.unmatched_change_streak = 0;
                return Ok(StitchStepOutcome::NoChange);
            }
            MatchOutcome::UnmatchedChange => {
                self.unmatched_change_streak = self.unmatched_change_streak.saturating_add(1);
                return Ok(StitchStepOutcome::NoChange);
            }
        };

        let outcome = match matched.direction {
            ScrollDirection::Down => self.apply_down_match(rgba, matched),
            ScrollDirection::Up => self.apply_up_match(rgba, matched),
        };
        if matches!(
            outcome,
            StitchStepOutcome::Appended { .. } | StitchStepOutcome::LimitReached { .. }
        ) {
            self.unmatched_change_streak = 0;
        }
        Ok(outcome)
    }

    fn apply_down_match(&mut self, rgba: &[u8], matched: ScrollMatch) -> StitchStepOutcome {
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
            return StitchStepOutcome::NoChange;
        }
        if next_total_height > self.max_total_height
            || u64::from(next_total_height).saturating_mul(u64::from(self.width))
                > SUPER_LONG_MAX_SCROLL_PIXELS
        {
            return StitchStepOutcome::LimitReached {
                total_height: self.total_height(),
                segments: self.segment_count(),
            };
        }

        let footer_byte_start = (freeze_end as usize) * self.row_bytes;
        let Some(prev_bar_rgba) = self.backup_bar_bytes(&self.last_frame[footer_byte_start..])
        else {
            return StitchStepOutcome::LimitReached {
                total_height: self.total_height(),
                segments: self.segment_count(),
            };
        };

        let prev_prefix_rows = self.prefix_rows;
        let prev_tail_rows = self.tail_rows;
        if freeze_rows > 0 {
            let start_byte = (freeze_start as usize) * self.row_bytes;
            let end_byte = (freeze_end as usize) * self.row_bytes;
            self.down_prefix
                .extend_from_slice(&self.last_frame[start_byte..end_byte]);
            self.prefix_rows = self.prefix_rows.saturating_add(freeze_rows);
        }

        self.direction = Some(ScrollDirection::Down);
        self.segments.push(StitchSegment {
            direction: ScrollDirection::Down,
            prev_frozen_rows: prev_prefix_rows,
            prev_live_rows: prev_tail_rows,
            other_static: matched.top_static,
            effective_bar: effective_bottom,
            prev_bar_rgba,
            pushed_up_chunk: false,
        });
        self.last_frame.copy_from_slice(rgba);
        self.tail_rows = new_tail_rows;

        StitchStepOutcome::Appended {
            dy: matched.dy,
            total_height: self.total_height(),
            segments: self.segment_count(),
        }
    }

    fn apply_up_match(&mut self, rgba: &[u8], matched: ScrollMatch) -> StitchStepOutcome {
        let effective_top = matched.top_static.min(self.head_rows);
        let new_head_rows = matched
            .dy
            .saturating_add(effective_top)
            .min(self.frame_height);
        let freeze_start = effective_top;
        let freeze_end = self.head_rows;
        let freeze_rows = freeze_end.saturating_sub(freeze_start);
        let next_total_height = self
            .suffix_rows
            .saturating_add(freeze_rows)
            .saturating_add(new_head_rows);

        if next_total_height <= self.total_height() {
            return StitchStepOutcome::NoChange;
        }
        if next_total_height > self.max_total_height
            || u64::from(next_total_height).saturating_mul(u64::from(self.width))
                > SUPER_LONG_MAX_SCROLL_PIXELS
        {
            return StitchStepOutcome::LimitReached {
                total_height: self.total_height(),
                segments: self.segment_count(),
            };
        }

        let header_byte_end = (effective_top as usize) * self.row_bytes;
        let Some(prev_bar_rgba) = self.backup_bar_bytes(&self.last_frame[..header_byte_end]) else {
            return StitchStepOutcome::LimitReached {
                total_height: self.total_height(),
                segments: self.segment_count(),
            };
        };

        let prev_suffix_rows = self.suffix_rows;
        let prev_head_rows = self.head_rows;
        let mut pushed_up_chunk = false;
        if freeze_rows > 0 {
            let start_byte = (freeze_start as usize) * self.row_bytes;
            let end_byte = (freeze_end as usize) * self.row_bytes;
            let chunk_rgba = self.last_frame[start_byte..end_byte].to_vec();
            let next_suffix_rows = self.suffix_rows.saturating_add(freeze_rows);
            self.up_suffix_chunks.push(UpChunk {
                rgba: chunk_rgba,
                rows: freeze_rows,
                bottom_end: next_suffix_rows,
            });
            self.suffix_rows = next_suffix_rows;
            pushed_up_chunk = true;
        }

        self.direction = Some(ScrollDirection::Up);
        self.segments.push(StitchSegment {
            direction: ScrollDirection::Up,
            prev_frozen_rows: prev_suffix_rows,
            prev_live_rows: prev_head_rows,
            other_static: matched.bottom_static,
            effective_bar: effective_top,
            prev_bar_rgba,
            pushed_up_chunk,
        });
        self.last_frame.copy_from_slice(rgba);
        self.head_rows = new_head_rows;

        StitchStepOutcome::Appended {
            dy: matched.dy,
            total_height: self.total_height(),
            segments: self.segment_count(),
        }
    }

    /// 撤回上一屏拼接；回到首屏时自动解锁方向为 `None`，再次调用返回 `false`。
    pub fn undo_last_segment(&mut self) -> bool {
        let Some(seg) = self.segments.pop() else {
            return false;
        };
        self.unmatched_change_streak = 0;

        if self.segments.is_empty() && seg.prev_frozen_rows == 0 {
            self.down_prefix.clear();
            self.prefix_rows = 0;
            self.tail_rows = self.frame_height;
            self.up_suffix_chunks.clear();
            self.suffix_rows = 0;
            self.head_rows = self.frame_height;
            self.last_frame.copy_from_slice(&self.first_frame);
            self.direction = None;
            return true;
        }

        let h = self.frame_height;
        let mut restored = vec![0u8; (h as usize) * self.row_bytes];

        match seg.direction {
            ScrollDirection::Down => {
                let top_static = seg.other_static;
                let effective_bottom = seg.effective_bar;
                let body_rows = h
                    .saturating_sub(top_static)
                    .saturating_sub(effective_bottom);

                if top_static > 0 {
                    let top_bytes = (top_static as usize) * self.row_bytes;
                    restored[..top_bytes].copy_from_slice(&self.last_frame[..top_bytes]);
                }

                if body_rows > 0 && self.prefix_rows >= body_rows {
                    let src_start_row = (self.prefix_rows - body_rows) as usize;
                    let src_start = src_start_row * self.row_bytes;
                    let src_end = (self.prefix_rows as usize) * self.row_bytes;
                    let dst_start = (top_static as usize) * self.row_bytes;
                    let dst_end = dst_start + (src_end - src_start);
                    restored[dst_start..dst_end]
                        .copy_from_slice(&self.down_prefix[src_start..src_end]);
                }

                if effective_bottom > 0 {
                    let dst_start = ((h - effective_bottom) as usize) * self.row_bytes;
                    let copy_len = seg
                        .prev_bar_rgba
                        .len()
                        .min(restored.len().saturating_sub(dst_start));
                    restored[dst_start..dst_start + copy_len]
                        .copy_from_slice(&seg.prev_bar_rgba[..copy_len]);
                }

                self.prefix_rows = seg.prev_frozen_rows;
                self.down_prefix
                    .truncate((self.prefix_rows as usize) * self.row_bytes);
                self.last_frame = restored;
                self.tail_rows = seg.prev_live_rows;
            }
            ScrollDirection::Up => {
                let effective_top = seg.effective_bar;
                let bottom_static = seg.other_static;
                let body_rows = h
                    .saturating_sub(effective_top)
                    .saturating_sub(bottom_static);

                if effective_top > 0 {
                    let copy_len = seg
                        .prev_bar_rgba
                        .len()
                        .min((effective_top as usize) * self.row_bytes);
                    restored[..copy_len].copy_from_slice(&seg.prev_bar_rgba[..copy_len]);
                }

                // 中部活跃带精确位于当前 `up_suffix` 的最顶部 `body_rows` 行（弹出最新块前读取）。
                if body_rows > 0 && self.suffix_rows >= body_rows {
                    for r in 0..body_rows {
                        let src = self.row_slice(self.head_rows.saturating_add(r));
                        let dst_start = ((effective_top + r) as usize) * self.row_bytes;
                        restored[dst_start..dst_start + self.row_bytes].copy_from_slice(src);
                    }
                }

                if bottom_static > 0 {
                    let dst_start = ((h - bottom_static) as usize) * self.row_bytes;
                    restored[dst_start..].copy_from_slice(&self.last_frame[dst_start..]);
                }

                if seg.pushed_up_chunk {
                    self.up_suffix_chunks.pop();
                }
                self.suffix_rows = seg.prev_frozen_rows;
                self.last_frame = restored;
                self.head_rows = seg.prev_live_rows;
            }
        }
        true
    }

    #[inline]
    fn row_slice(&self, y: u32) -> &[u8] {
        match self.direction {
            Some(ScrollDirection::Up) => {
                if y < self.head_rows {
                    let start =
                        (y.min(self.frame_height.saturating_sub(1)) as usize) * self.row_bytes;
                    &self.last_frame[start..start + self.row_bytes]
                } else {
                    let total_h = self.total_height();
                    let dist_from_bottom = total_h
                        .saturating_sub(1)
                        .saturating_sub(y.min(total_h.saturating_sub(1)));
                    let idx = self
                        .up_suffix_chunks
                        .partition_point(|c| c.bottom_end <= dist_from_bottom);
                    if let Some(chunk) = self.up_suffix_chunks.get(idx) {
                        let row_in_chunk = chunk
                            .bottom_end
                            .saturating_sub(1)
                            .saturating_sub(dist_from_bottom)
                            .min(chunk.rows.saturating_sub(1));
                        let start = (row_in_chunk as usize) * self.row_bytes;
                        &chunk.rgba[start..start + self.row_bytes]
                    } else {
                        &self.last_frame[..self.row_bytes]
                    }
                }
            }
            None | Some(ScrollDirection::Down) => {
                if y < self.prefix_rows {
                    let start = (y as usize) * self.row_bytes;
                    &self.down_prefix[start..start + self.row_bytes]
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

        // 对每个输出像素在覆盖区域内取 2x2 子采样均值，兼顾 50,000px 长图下的抗锯齿与毫秒级速度。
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

    /// 合成最终完整紧凑 RGBA 成品 `(width, total_height, rgba)`。
    pub fn finalize_rgba(&self) -> (u32, u32, Vec<u8>) {
        let total_h = self.total_height();
        let total_bytes = (total_h as usize) * self.row_bytes;
        let mut out = Vec::with_capacity(total_bytes);
        match self.direction {
            Some(ScrollDirection::Up) => {
                let head_bytes = (self.head_rows as usize) * self.row_bytes;
                out.extend_from_slice(&self.last_frame[..head_bytes]);
                for chunk in self.up_suffix_chunks.iter().rev() {
                    out.extend_from_slice(&chunk.rgba);
                }
            }
            None | Some(ScrollDirection::Down) => {
                out.extend_from_slice(&self.down_prefix);
                let tail_start =
                    (self.frame_height.saturating_sub(self.tail_rows) as usize) * self.row_bytes;
                out.extend_from_slice(&self.last_frame[tail_start..]);
            }
        }
        (self.width, total_h, out)
    }
}

struct ScrollMatch {
    direction: ScrollDirection,
    top_static: u32,
    bottom_static: u32,
    dy: u32,
}

enum MatchOutcome {
    Matched(ScrollMatch),
    Static,
    Rollback,
    UnmatchedChange,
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

/// 极轻量 64×32 网格快筛（< 0.1ms）：静止帧立即跳过，同时对稀疏白底/暗底文字页保持高灵敏度。
fn prefilter_has_change(
    prev: &[u8],
    curr: &[u8],
    height: u32,
    row_bytes: usize,
    x_start: u32,
    x_end: u32,
) -> bool {
    let xs = build_sample_indices(x_start, x_end, 64);
    let ys = build_sample_indices(0, height, 32);
    if xs.is_empty() || ys.is_empty() {
        return false;
    }
    let mut changed_pts = 0u64;
    let mut sum_diff = 0u64;
    let total_pts = (xs.len() as u64) * (ys.len() as u64);

    for &y in &ys {
        let row_off = (y as usize) * row_bytes;
        for &x in &xs {
            let off = row_off + (x as usize) * 4;
            let dr = prev[off].abs_diff(curr[off]);
            let dg = prev[off + 1].abs_diff(curr[off + 1]);
            let db = prev[off + 2].abs_diff(curr[off + 2]);
            if dr.max(dg).max(db) >= PREFILTER_DIFF_THRESHOLD {
                changed_pts += 1;
            }
            sum_diff += u64::from(dr) + u64::from(dg) + u64::from(db);
        }
    }

    let diff_ratio = changed_pts as f32 / total_pts.max(1) as f32;
    let mean_diff = sum_diff as f32 / (total_pts.max(1) as f32 * 3.0);
    diff_ratio >= PREFILTER_DIFF_RATIO_MIN || mean_diff >= PREFILTER_MEAN_DIFF_MIN
}

/// 采样 96 列并分成 8 个横向块，自动剔除几乎无变化的固定侧边栏与空白边缘列，只保留真正滚动的主内容列。
fn select_active_columns(
    prev: &[u8],
    curr: &[u8],
    height: u32,
    row_bytes: usize,
    x_start: u32,
    x_end: u32,
) -> Vec<u32> {
    let all_xs = build_sample_indices(x_start, x_end, FINE_COL_SAMPLES);
    if all_xs.len() < 16 {
        return all_xs;
    }
    let probe_ys = build_sample_indices(0, height, 48);
    if probe_ys.is_empty() {
        return all_xs;
    }

    let block_count = ACTIVE_COL_BLOCKS.min(all_xs.len());
    let mut block_ratios = [0.0f32; ACTIVE_COL_BLOCKS];
    let mut block_mads = [0.0f32; ACTIVE_COL_BLOCKS];
    let mut max_ratio = 0.0f32;
    let mut max_mad = 0.0f32;

    for b in 0..block_count {
        let lo = (b * all_xs.len()) / block_count;
        let hi = ((b + 1) * all_xs.len()) / block_count;
        let cols = &all_xs[lo..hi];
        if cols.is_empty() {
            continue;
        }
        let mut changed = 0u64;
        let mut diff_sum = 0u64;
        let total = (cols.len() as u64) * (probe_ys.len() as u64);
        for &y in &probe_ys {
            let row_off = (y as usize) * row_bytes;
            for &x in cols {
                let off = row_off + (x as usize) * 4;
                let dr = prev[off].abs_diff(curr[off]);
                let dg = prev[off + 1].abs_diff(curr[off + 1]);
                let db = prev[off + 2].abs_diff(curr[off + 2]);
                if dr.max(dg).max(db) >= PREFILTER_DIFF_THRESHOLD {
                    changed += 1;
                }
                diff_sum += u64::from(dr) + u64::from(dg) + u64::from(db);
            }
        }
        let ratio = changed as f32 / total.max(1) as f32;
        let mad = diff_sum as f32 / (total.max(1) as f32 * 3.0);
        block_ratios[b] = ratio;
        block_mads[b] = mad;
        max_ratio = max_ratio.max(ratio);
        max_mad = max_mad.max(mad);
    }

    let ratio_cut = (max_ratio * 0.15).max(PREFILTER_DIFF_RATIO_MIN);
    let mad_cut = (max_mad * 0.15).max(PREFILTER_MEAN_DIFF_MIN);
    let mut active = Vec::with_capacity(all_xs.len());
    for b in 0..block_count {
        if block_ratios[b] >= ratio_cut || block_mads[b] >= mad_cut {
            let lo = (b * all_xs.len()) / block_count;
            let hi = ((b + 1) * all_xs.len()) / block_count;
            active.extend_from_slice(&all_xs[lo..hi]);
        }
    }

    if active.len() >= 12 { active } else { all_xs }
}

fn subsample_columns(cols: &[u32], max_samples: usize) -> Vec<u32> {
    if cols.len() <= max_samples {
        return cols.to_vec();
    }
    (0..max_samples)
        .map(|i| cols[(i * cols.len()) / max_samples])
        .collect()
}

fn row_mad_between(a: &[u8], ay: u32, b: &[u8], by: u32, row_bytes: usize, xs: &[u32]) -> f32 {
    if xs.is_empty() {
        return 0.0;
    }
    let a_off = (ay as usize) * row_bytes;
    let b_off = (by as usize) * row_bytes;
    let mut sum = 0u64;
    for &x in xs {
        let xo = (x as usize) * 4;
        sum += u64::from(a[a_off + xo].abs_diff(b[b_off + xo]));
        sum += u64::from(a[a_off + xo + 1].abs_diff(b[b_off + xo + 1]));
        sum += u64::from(a[a_off + xo + 2].abs_diff(b[b_off + xo + 2]));
    }
    sum as f32 / (xs.len() as f32 * 3.0)
}

/// 第 1 步（定位位移前）：计算受限的顶部/底部静止行安全带，单边 ≤ height/3 且总和 ≤ height/2，
/// 绝不把大片页面留白误切到无法搜索。
fn detect_raw_static_margins(
    prev: &[u8],
    curr: &[u8],
    height: u32,
    row_bytes: usize,
    xs: &[u32],
) -> (u32, u32) {
    let max_bar = height / 3;
    let mut top = 0u32;
    while top < max_bar
        && row_mad_between(prev, top, curr, top, row_bytes, xs) <= STATIC_ROW_MAD_THRESHOLD
    {
        top += 1;
    }
    let mut bottom = 0u32;
    while bottom < max_bar
        && top + bottom < height
        && row_mad_between(
            prev,
            height - 1 - bottom,
            curr,
            height - 1 - bottom,
            row_bytes,
            xs,
        ) <= STATIC_ROW_MAD_THRESHOLD
    {
        bottom += 1;
    }

    // 保证中部活跃搜索带至少保留 height / 2，防止上下大留白同时挤占搜索区。
    let max_combined = height / 2;
    if top.saturating_add(bottom) > max_combined {
        if top >= bottom {
            let excess = top + bottom - max_combined;
            let trim_top = excess.min(top);
            top -= trim_top;
            let rem = excess - trim_top;
            bottom = bottom.saturating_sub(rem);
        } else {
            let excess = top + bottom - max_combined;
            let trim_bot = excess.min(bottom);
            bottom -= trim_bot;
            let rem = excess - trim_bot;
            top = top.saturating_sub(rem);
        }
    }
    (top, bottom)
}

/// 第 3 步（找到精确位移 `dy` 后）：逐行反查真正不随内容移动的吸顶/吸底固定栏行数；
/// 纯色页面留白在偏移位置同样平齐，会自动缩减回 `0`，绝不误切为固定栏。
fn refine_static_bars(
    prev: &[u8],
    curr: &[u8],
    height: u32,
    row_bytes: usize,
    xs: &[u32],
    direction: ScrollDirection,
    dy: u32,
) -> (u32, u32) {
    let max_bar = height / 3;
    let shift_match_tol = STATIC_ROW_MAD_THRESHOLD + 1.0;

    let mut top = 0u32;
    while top < max_bar
        && row_mad_between(prev, top, curr, top, row_bytes, xs) <= STATIC_ROW_MAD_THRESHOLD
    {
        top += 1;
    }
    while top > 0 {
        let y = top - 1;
        let shifted_consistent = match direction {
            ScrollDirection::Down => y.checked_add(dy).is_some_and(|py| {
                py < height && row_mad_between(prev, py, curr, y, row_bytes, xs) <= shift_match_tol
            }),
            ScrollDirection::Up => y.checked_add(dy).is_some_and(|cy| {
                cy < height && row_mad_between(prev, y, curr, cy, row_bytes, xs) <= shift_match_tol
            }),
        };
        if shifted_consistent {
            top -= 1;
        } else {
            break;
        }
    }

    let mut bottom = 0u32;
    while bottom < max_bar
        && top + bottom < height
        && row_mad_between(
            prev,
            height - 1 - bottom,
            curr,
            height - 1 - bottom,
            row_bytes,
            xs,
        ) <= STATIC_ROW_MAD_THRESHOLD
    {
        bottom += 1;
    }
    while bottom > 0 {
        let y = height - bottom;
        let shifted_consistent = match direction {
            ScrollDirection::Down => y.checked_sub(dy).is_some_and(|cy| {
                row_mad_between(prev, y, curr, cy, row_bytes, xs) <= shift_match_tol
            }),
            ScrollDirection::Up => y.checked_sub(dy).is_some_and(|py| {
                row_mad_between(prev, py, curr, y, row_bytes, xs) <= shift_match_tol
            }),
        };
        if shifted_consistent {
            bottom -= 1;
        } else {
            break;
        }
    }

    (top, bottom)
}

type RowSig = [u8; SIG_SAMPLES];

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
        let mut sig = [0u8; SIG_SAMPLES];
        for (i, &x) in sig_xs.iter().enumerate() {
            let off = row_off + (x as usize) * 4;
            // 轻量整数亮度签名（32 字节/行），粗筛阶段提速 3 倍，精验阶段仍走全 RGB 96 列。
            let luma =
                (u16::from(rgba[off]) + u16::from(rgba[off + 1]) * 2 + u16::from(rgba[off + 2]))
                    >> 2;
            sig[i] = luma as u8;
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
    let mut curr_vert_diff = 0u64;
    let mut last_b: Option<&[u8]> = None;

    // 使用素数采样数 + 桶内非周期抖动，彻底消除等行高代码/文档页（18/20/24px）的等距混叠假零点。
    for i in 0..rows {
        let lo = (i * overlap) / rows;
        let hi = ((i + 1) * overlap) / rows;
        let span = hi.saturating_sub(lo).max(1);
        let r = lo + ((i * 29 + 7) % span);
        let a = &prev_sigs[prev_start + r][..sample_count];
        let b = &curr_sigs[curr_start + r][..sample_count];
        for j in 0..sample_count {
            sum += u64::from(a[j].abs_diff(b[j]));
        }
        if let Some(prev_b) = last_b {
            for j in 0..sample_count {
                curr_vert_diff += u64::from(b[j].abs_diff(prev_b[j]));
            }
        }
        last_b = Some(b);
    }
    if rows >= 2 && curr_vert_diff == 0 {
        return f32::MAX;
    }
    sum as f32 / (rows as f32 * sample_count as f32)
}

struct FineCheck {
    mad: f32,
    trimmed_mad: f32,
    good_row_ratio: f32,
    diff_ratio: f32,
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
            trimmed_mad: f32::MAX,
            good_row_ratio: 0.0,
            diff_ratio: 0.0,
            has_vertical_texture: false,
        };
    }

    let mut total_diff = 0u64;
    let mut total_channels = 0u64;
    let mut diff_points = 0u64;
    let mut total_points = 0u64;
    let mut good_rows = 0usize;
    let mut row_mads = Vec::with_capacity(row_offsets.len());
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
            let dr = prev[po].abs_diff(curr[co]);
            let dg = prev[po + 1].abs_diff(curr[co + 1]);
            let db = prev[po + 2].abs_diff(curr[co + 2]);
            if dr.max(dg).max(db) >= PREFILTER_DIFF_THRESHOLD {
                diff_points += 1;
            }
            row_diff += u64::from(dr) + u64::from(dg) + u64::from(db);
        }

        let row_channels = (fine_xs.len() as u64) * 3;
        let row_mad = row_diff as f32 / row_channels as f32;
        row_mads.push(row_mad);
        if row_mad <= FINE_GOOD_ROW_MAD {
            good_rows += 1;
        }
        total_diff += row_diff;
        total_channels += row_channels;
        total_points += fine_xs.len() as u64;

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
                if max_d >= PREFILTER_DIFF_THRESHOLD {
                    vert_contrast_pairs += 1;
                }
                vert_diff_sum += u64::from(dr) + u64::from(dg) + u64::from(db);
                vert_total_pairs += 1;
            }
        }
    }

    row_mads.sort_by(f32::total_cmp);
    let keep = ((row_mads.len() * 80) / 100).max(1);
    let trimmed_mad = row_mads[..keep].iter().copied().sum::<f32>() / keep as f32;

    let mad = total_diff as f32 / total_channels.max(1) as f32;
    let good_row_ratio = good_rows as f32 / row_offsets.len() as f32;
    let diff_ratio = diff_points as f32 / total_points.max(1) as f32;
    let vert_mad = vert_diff_sum as f32 / (vert_total_pairs.max(1) as f32 * 3.0);
    let vert_contrast_ratio = vert_contrast_pairs as f32 / vert_total_pairs.max(1) as f32;
    let has_vertical_texture = vert_mad >= 0.6 || vert_contrast_ratio >= 0.003;

    FineCheck {
        mad,
        trimmed_mad,
        good_row_ratio,
        diff_ratio,
        has_vertical_texture,
    }
}

#[derive(Clone, Copy)]
struct VerifiedShift {
    trimmed_mad: f32,
    mad: f32,
    dy: u32,
}

#[allow(clippy::too_many_arguments)]
fn search_best_direction_shift(
    prev: &[u8],
    curr: &[u8],
    prev_sigs: &[RowSig],
    curr_sigs: &[RowSig],
    sig_count: usize,
    row_bytes: usize,
    active_top: u32,
    active_h: u32,
    max_dy: u32,
    fine_xs: &[u32],
    zero_check: &FineCheck,
    direction: ScrollDirection,
) -> Option<VerifiedShift> {
    let mut candidates: Vec<(f32, u32)> = Vec::new();
    for dy in MIN_SCROLL_STEP_PX..=max_dy {
        let overlap = (active_h - dy) as usize;
        let (p_start, c_start) = match direction {
            ScrollDirection::Down => (dy as usize, 0),
            ScrollDirection::Up => (0, dy as usize),
        };
        let mad = coarse_shift_mad(prev_sigs, curr_sigs, p_start, c_start, overlap, sig_count);
        if mad <= COARSE_CANDIDATE_MAD_CUTOFF {
            candidates.push((mad, dy));
        }
    }
    if candidates.is_empty() {
        return None;
    }
    candidates.sort_by(|a, b| a.0.total_cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
    candidates.truncate(TOP_CANDIDATES);

    let mut verified: Vec<VerifiedShift> = Vec::new();
    for (_, dy) in candidates {
        let overlap = active_h - dy;
        let (prev_y, curr_y) = match direction {
            ScrollDirection::Down => (active_top + dy, active_top),
            ScrollDirection::Up => (active_top, active_top + dy),
        };
        let check = fine_verify_shift(prev, curr, row_bytes, prev_y, curr_y, overlap, fine_xs);
        let better_than_zero = check.trimmed_mad < zero_check.trimmed_mad * 0.72
            || check.mad < zero_check.mad * 0.72
            || (check.trimmed_mad <= 2.5 && zero_check.diff_ratio >= 0.008);
        if check.has_vertical_texture
            && check.good_row_ratio >= FINE_GOOD_ROW_RATIO_MIN
            && check.trimmed_mad <= MAX_FINE_TRIMMED_MAD
            && better_than_zero
        {
            verified.push(VerifiedShift {
                trimmed_mad: check.trimmed_mad,
                mad: check.mad,
                dy,
            });
        }
    }
    if verified.is_empty() {
        return None;
    }

    verified.sort_by(|a, b| {
        a.trimmed_mad
            .total_cmp(&b.trimmed_mad)
            .then_with(|| a.mad.total_cmp(&b.mad))
            .then_with(|| a.dy.cmp(&b.dy))
    });
    let best = verified[0];
    // 在误差等价带内优先取最小位移（最大重叠区，防止周期性重复元素误跨屏）。
    verified
        .into_iter()
        .filter(|v| v.trimmed_mad <= best.trimmed_mad + 0.5 && v.mad <= best.mad + 1.0)
        .min_by_key(|v| v.dy)
}

fn candidate_clearly_better(a: VerifiedShift, b: VerifiedShift) -> bool {
    a.trimmed_mad + 0.5 < b.trimmed_mad
        || ((a.trimmed_mad - b.trimmed_mad).abs() <= 0.5 && a.mad + 0.8 < b.mad)
}

fn find_scroll_match(
    prev: &[u8],
    curr: &[u8],
    width: u32,
    height: u32,
    row_bytes: usize,
    locked_direction: Option<ScrollDirection>,
) -> MatchOutcome {
    let (x_start, x_end) = active_x_range(width);
    if x_end <= x_start {
        return MatchOutcome::Static;
    }

    // 第 0 步：极低开销网格快筛，静止帧直接返回。
    if !prefilter_has_change(prev, curr, height, row_bytes, x_start, x_end) {
        return MatchOutcome::Static;
    }

    // 第 1 步：选出真正发生滚动的活跃列（自动排除固定侧边栏与滚动条带）。
    let fine_xs = select_active_columns(prev, curr, height, row_bytes, x_start, x_end);
    if fine_xs.is_empty() {
        return MatchOutcome::Static;
    }

    let (raw_top, raw_bottom) = detect_raw_static_margins(prev, curr, height, row_bytes, &fine_xs);
    let active_top = raw_top;
    let active_bottom = height.saturating_sub(raw_bottom);
    let active_h = active_bottom.saturating_sub(active_top);

    let min_overlap = (active_h / 8).clamp(24, 64).min(active_h / 2);
    if active_h < MIN_SCROLL_STEP_PX.saturating_add(min_overlap) {
        return MatchOutcome::Static;
    }
    let max_dy = active_h - min_overlap;

    let zero_check = fine_verify_shift(
        prev, curr, row_bytes, active_top, active_top, active_h, &fine_xs,
    );
    if zero_check.diff_ratio < PREFILTER_DIFF_RATIO_MIN && zero_check.mad < PREFILTER_MEAN_DIFF_MIN
    {
        return MatchOutcome::Static;
    }
    if !zero_check.has_vertical_texture {
        return MatchOutcome::Static;
    }

    let sig_xs = subsample_columns(&fine_xs, SIG_SAMPLES);
    let prev_sigs = compute_row_signatures(prev, active_top, active_h, row_bytes, &sig_xs);
    let curr_sigs = compute_row_signatures(curr, active_top, active_h, row_bytes, &sig_xs);

    let best_down = match locked_direction {
        Some(ScrollDirection::Up) => None,
        None | Some(ScrollDirection::Down) => search_best_direction_shift(
            prev,
            curr,
            &prev_sigs,
            &curr_sigs,
            sig_xs.len(),
            row_bytes,
            active_top,
            active_h,
            max_dy,
            &fine_xs,
            &zero_check,
            ScrollDirection::Down,
        ),
    };
    let skip_opposite_for_down = matches!(locked_direction, Some(ScrollDirection::Down))
        && best_down.is_some_and(|d| d.trimmed_mad <= 0.4 && d.mad <= 0.7);
    let best_up = if skip_opposite_for_down {
        None
    } else {
        search_best_direction_shift(
            prev,
            curr,
            &prev_sigs,
            &curr_sigs,
            sig_xs.len(),
            row_bytes,
            active_top,
            active_h,
            max_dy,
            &fine_xs,
            &zero_check,
            ScrollDirection::Up,
        )
    };
    let best_down = if matches!(locked_direction, Some(ScrollDirection::Up))
        && !best_up.is_some_and(|u| u.trimmed_mad <= 0.4 && u.mad <= 0.7)
    {
        search_best_direction_shift(
            prev,
            curr,
            &prev_sigs,
            &curr_sigs,
            sig_xs.len(),
            row_bytes,
            active_top,
            active_h,
            max_dy,
            &fine_xs,
            &zero_check,
            ScrollDirection::Down,
        )
    } else {
        best_down
    };

    let chosen = match locked_direction {
        Some(ScrollDirection::Down) => match (best_down, best_up) {
            (Some(down), Some(up)) if candidate_clearly_better(up, down) => {
                return MatchOutcome::Rollback;
            }
            (Some(down), _) => (ScrollDirection::Down, down),
            (None, Some(_)) => return MatchOutcome::Rollback,
            (None, None) => return MatchOutcome::UnmatchedChange,
        },
        Some(ScrollDirection::Up) => match (best_up, best_down) {
            (Some(up), Some(down)) if candidate_clearly_better(down, up) => {
                return MatchOutcome::Rollback;
            }
            (Some(up), _) => (ScrollDirection::Up, up),
            (None, Some(_)) => return MatchOutcome::Rollback,
            (None, None) => return MatchOutcome::UnmatchedChange,
        },
        None => match (best_down, best_up) {
            (Some(down), None) => (ScrollDirection::Down, down),
            (None, Some(up)) => (ScrollDirection::Up, up),
            (Some(down), Some(up)) => {
                if candidate_clearly_better(down, up) {
                    (ScrollDirection::Down, down)
                } else if candidate_clearly_better(up, down) {
                    (ScrollDirection::Up, up)
                } else {
                    return MatchOutcome::Rollback;
                }
            }
            (None, None) => return MatchOutcome::UnmatchedChange,
        },
    };

    // 第 3 步：拿到精确位移后再精确界定吸顶/吸底固定栏，纯色页面留白不会误切。
    let (top_static, bottom_static) = refine_static_bars(
        prev,
        curr,
        height,
        row_bytes,
        &fine_xs,
        chosen.0,
        chosen.1.dy,
    );

    MatchOutcome::Matched(ScrollMatch {
        direction: chosen.0,
        top_static,
        bottom_static,
        dy: chosen.1.dy,
    })
}

/// 滚动长截图会话配置。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScrollCaptureConfig {
    pub region: ScreenRect,
    /// 抓帧节拍（毫秒，默认 60ms，钳位 20..=1000ms）。
    pub capture_interval_ms: u64,
    /// 自动滚动节拍（毫秒，默认 320ms，钳位 30..=2000ms）。
    pub auto_scroll_interval_ms: u64,
    /// 开启自动滚动后的起步缓冲延迟（毫秒，默认 220ms，钳位 0..=2000ms）。
    pub auto_scroll_startup_delay_ms: u64,
    /// 自动滚动连续 `NoChange` 达到该次数后自动关闭自动滚动（默认 4）。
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
            auto_scroll_startup_delay_ms: AUTO_SCROLL_STARTUP_DELAY_MS,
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
    pub direction: Option<ScrollDirection>,
    pub auto_scroll_direction: ScrollDirection,
    pub auto_scrolling: bool,
    pub super_long: bool,
    pub limit_reached: bool,
    pub stalled_hint: bool,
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
    pub super_long: bool,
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
// 参数：(是否本次启用自动滚动的首个滚轮事件, 滚动方向)。
pub(crate) type AutoScrollFn = Box<dyn FnMut(bool, ScrollDirection) -> Result<(), PlatformError>>;
pub(crate) type SessionBackendFactory =
    Box<dyn FnOnce() -> Result<(FrameGrabFn, AutoScrollFn), PlatformError> + Send + 'static>;

enum WorkerCommand {
    SetAutoScroll(bool),
    SetAutoScrollDirection(ScrollDirection),
    Undo(mpsc::Sender<bool>),
    Finish,
    Cancel,
}

struct SharedControl {
    stopping: AtomicBool,
    auto_scrolling: AtomicBool,
    super_long: AtomicBool,
    wake_lock: Mutex<bool>,
    wake_cv: Condvar,
}

impl SharedControl {
    fn new() -> Self {
        Self {
            stopping: AtomicBool::new(false),
            auto_scrolling: AtomicBool::new(false),
            super_long: AtomicBool::new(false),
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
            Box::new(move || Ok((Box::new(grab_frame), Box::new(move |_, _| send_wheel())))),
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

    /// 运行期切换自动滚动方向（`Down` / `Up`）。
    pub fn set_auto_scroll_direction(&self, direction: ScrollDirection) {
        let _ = self
            .cmd_tx
            .send(WorkerCommand::SetAutoScrollDirection(direction));
        self.shared.notify();
    }

    /// 查询当前是否处于自动滚动状态。
    pub fn is_auto_scrolling(&self) -> bool {
        self.shared.auto_scrolling.load(Ordering::Acquire)
    }

    /// 查询当前拼接长度是否已进入 L2 超长模式（仅允许另存 PNG）。
    pub fn is_super_long(&self) -> bool {
        self.shared.super_long.load(Ordering::Acquire)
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

#[allow(clippy::too_many_arguments)]
fn emit_progress(
    stitcher: &VerticalStitcher,
    config: &ScrollCaptureConfig,
    callbacks: &ScrollCaptureCallbacks,
    shared: &SharedControl,
    auto_scroll_direction: ScrollDirection,
    auto_scrolling: bool,
    limit_reached: bool,
    include_preview: bool,
) {
    let super_long = stitcher.is_super_long();
    shared.super_long.store(super_long, Ordering::Release);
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
        direction: stitcher.direction(),
        auto_scroll_direction,
        auto_scrolling,
        super_long,
        limit_reached,
        stalled_hint: stitcher.stalled_hint(),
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
    let startup_delay = Duration::from_millis(config.auto_scroll_startup_delay_ms.min(2_000));
    let stall_limit = config.auto_scroll_stall_limit.max(1);

    let mut auto_scrolling = false;
    let mut auto_scroll_direction = ScrollDirection::Down;
    let mut auto_initial_pending = false;
    let mut auto_armed_at = Instant::now();
    let mut awaiting_wheel_result = false;
    let mut stitched_since_last_wheel = false;
    let mut limit_reached = stitcher.is_at_limit();
    let mut last_stalled_hint = stitcher.stalled_hint();
    let mut consecutive_stalls = 0u32;
    let mut last_capture = Instant::now();
    let mut last_auto_scroll = Instant::now();
    let mut undo_hold: Option<Vec<u8>> = None;
    let mut inject = |initial, direction| {
        if shared.stopping.load(Ordering::Acquire) {
            return false;
        }
        if let Err(err) = send_wheel(initial, direction) {
            tracing::warn!(%err, "auto scroll stopped, continuing manual capture");
            return false;
        }
        true
    };

    emit_progress(
        &stitcher,
        &config,
        &callbacks,
        &shared,
        auto_scroll_direction,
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
                        if next {
                            if let Some(locked) = stitcher.direction() {
                                auto_scroll_direction = locked;
                            }
                            auto_scrolling = true;
                            auto_initial_pending = true;
                            auto_armed_at = Instant::now() + startup_delay;
                            awaiting_wheel_result = false;
                            stitched_since_last_wheel = false;
                            consecutive_stalls = 0;
                        } else {
                            auto_scrolling = false;
                            auto_initial_pending = false;
                            awaiting_wheel_result = false;
                            stitched_since_last_wheel = false;
                            consecutive_stalls = 0;
                        }
                        shared
                            .auto_scrolling
                            .store(auto_scrolling, Ordering::Release);
                        emit_progress(
                            &stitcher,
                            &config,
                            &callbacks,
                            &shared,
                            auto_scroll_direction,
                            auto_scrolling,
                            limit_reached,
                            false,
                        );
                    }
                }
                WorkerCommand::SetAutoScrollDirection(direction) => {
                    // 若首滚已锁定方向则维持已锁方向，避免自动滚动逆向空转；未锁定时可自由切换。
                    let effective = stitcher.direction().unwrap_or(direction);
                    if effective != auto_scroll_direction {
                        auto_scroll_direction = effective;
                        consecutive_stalls = 0;
                        emit_progress(
                            &stitcher,
                            &config,
                            &callbacks,
                            &shared,
                            auto_scroll_direction,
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
                        auto_initial_pending = false;
                        awaiting_wheel_result = false;
                        stitched_since_last_wheel = false;
                        shared.auto_scrolling.store(false, Ordering::Release);
                        limit_reached = stitcher.is_at_limit();
                        last_stalled_hint = stitcher.stalled_hint();
                        consecutive_stalls = 0;
                        emit_progress(
                            &stitcher,
                            &config,
                            &callbacks,
                            &shared,
                            auto_scroll_direction,
                            auto_scrolling,
                            limit_reached,
                            true,
                        );
                    }
                    let _ = reply.send(undone);
                }
                WorkerCommand::Finish => {
                    shared.auto_scrolling.store(false, Ordering::Release);
                    let super_long = stitcher.is_super_long();
                    let (width, height, rgba) = stitcher.finalize_rgba();
                    return WorkerExit::Finished(ScrollCaptureOutput {
                        width,
                        height,
                        segments: stitcher.segment_count(),
                        super_long,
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

        if auto_scrolling {
            let wheel_due = if auto_initial_pending {
                now >= auto_armed_at
            } else {
                now.duration_since(last_auto_scroll) >= auto_interval
            };
            if wheel_due {
                if awaiting_wheel_result {
                    if stitched_since_last_wheel {
                        consecutive_stalls = 0;
                    } else {
                        consecutive_stalls = consecutive_stalls.saturating_add(1);
                        if consecutive_stalls >= stall_limit {
                            auto_scrolling = false;
                            auto_initial_pending = false;
                            awaiting_wheel_result = false;
                            stitched_since_last_wheel = false;
                            consecutive_stalls = 0;
                            shared.auto_scrolling.store(false, Ordering::Release);
                            emit_progress(
                                &stitcher,
                                &config,
                                &callbacks,
                                &shared,
                                auto_scroll_direction,
                                false,
                                limit_reached,
                                false,
                            );
                            continue;
                        }
                    }
                }

                let initial = auto_initial_pending;
                if !inject(initial, auto_scroll_direction) {
                    auto_scrolling = false;
                    auto_initial_pending = false;
                    awaiting_wheel_result = false;
                    stitched_since_last_wheel = false;
                    consecutive_stalls = 0;
                    shared.auto_scrolling.store(false, Ordering::Release);
                    emit_progress(
                        &stitcher,
                        &config,
                        &callbacks,
                        &shared,
                        auto_scroll_direction,
                        false,
                        limit_reached,
                        false,
                    );
                    continue;
                }
                auto_initial_pending = false;
                awaiting_wheel_result = true;
                stitched_since_last_wheel = false;
                last_auto_scroll = Instant::now();
                let settle = capture_interval.min(Duration::from_millis(60));
                shared.wait_timeout(settle);
                continue;
            }
        }

        if now.duration_since(last_capture) >= capture_interval {
            last_capture = Instant::now();

            let frame = match grab_frame() {
                Ok(rgba) => rgba,
                Err(err) => {
                    shared.auto_scrolling.store(false, Ordering::Release);
                    (callbacks.on_error)(PlatformError::ReadFailed(err.to_string()));
                    return WorkerExit::Failed(err);
                }
            };

            let prev_dir = stitcher.direction();
            let outcome = if undo_hold.as_deref() == Some(frame.as_slice()) {
                Ok(StitchStepOutcome::NoChange)
            } else {
                undo_hold = None;
                stitcher.push_frame(&frame)
            };
            match outcome {
                Ok(StitchStepOutcome::Appended { .. }) => {
                    stitched_since_last_wheel = true;
                    consecutive_stalls = 0;
                    last_stalled_hint = stitcher.stalled_hint();
                    if prev_dir.is_none()
                        && let Some(locked) = stitcher.direction()
                    {
                        auto_scroll_direction = locked;
                    }
                    limit_reached = stitcher.is_at_limit();
                    if limit_reached && auto_scrolling {
                        auto_scrolling = false;
                        auto_initial_pending = false;
                        awaiting_wheel_result = false;
                        shared.auto_scrolling.store(false, Ordering::Release);
                    }
                    emit_progress(
                        &stitcher,
                        &config,
                        &callbacks,
                        &shared,
                        auto_scroll_direction,
                        auto_scrolling,
                        limit_reached,
                        true,
                    );
                }
                Ok(StitchStepOutcome::NoChange) => {
                    let next_stalled = stitcher.stalled_hint();
                    if next_stalled != last_stalled_hint {
                        last_stalled_hint = next_stalled;
                        emit_progress(
                            &stitcher,
                            &config,
                            &callbacks,
                            &shared,
                            auto_scroll_direction,
                            auto_scrolling,
                            limit_reached,
                            false,
                        );
                    }
                }
                Ok(StitchStepOutcome::LimitReached { .. }) => {
                    let changed = !limit_reached || auto_scrolling;
                    limit_reached = true;
                    auto_scrolling = false;
                    auto_initial_pending = false;
                    awaiting_wheel_result = false;
                    consecutive_stalls = 0;
                    last_stalled_hint = stitcher.stalled_hint();
                    shared.auto_scrolling.store(false, Ordering::Release);
                    if changed {
                        emit_progress(
                            &stitcher,
                            &config,
                            &callbacks,
                            &shared,
                            auto_scroll_direction,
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
            let next_scroll = if auto_initial_pending {
                auto_armed_at.saturating_duration_since(now)
            } else {
                auto_interval.saturating_sub(now.duration_since(last_auto_scroll))
            };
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
    fn rejects_static_frames_solid_backgrounds_and_reverse_rollback() {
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
        assert_eq!(stitcher.direction(), None);

        // 2. 先向下滚一屏锁定 Down 方向，再向上回滚 -> NoChange（防重复拼接）
        let f_down = capture_viewport(&doc, width, vh, 160, 0, 0, None);
        assert_eq!(
            stitcher
                .push_frame(&f_down)
                .unwrap_or_else(|e| panic!("down: {e}")),
            StitchStepOutcome::Appended {
                dy: 60,
                total_height: vh + 60,
                segments: 2,
            }
        );
        assert_eq!(stitcher.direction(), Some(ScrollDirection::Down));

        let f_up = capture_viewport(&doc, width, vh, 100, 0, 0, None);
        assert_eq!(
            stitcher
                .push_frame(&f_up)
                .unwrap_or_else(|e| panic!("upward rollback: {e}")),
            StitchStepOutcome::NoChange
        );
        assert_eq!(stitcher.total_height(), vh + 60);
        assert!(!stitcher.stalled_hint());

        // 3. 纯白 / 纯灰无纹理页面 -> NoChange（绝不误拼且不误报 stalled_hint）
        let solid_white = vec![255u8; (width as usize) * (vh as usize) * 4];
        let mut solid_gray = vec![240u8; (width as usize) * (vh as usize) * 4];
        for px in solid_gray.as_chunks_mut::<4>().0 {
            px[3] = 255;
        }
        let mut solid_stitcher = VerticalStitcher::new(width, vh, solid_white)
            .unwrap_or_else(|e| panic!("solid init: {e}"));
        for _ in 0..4 {
            assert_eq!(
                solid_stitcher
                    .push_frame(&solid_gray)
                    .unwrap_or_else(|e| panic!("solid push: {e}")),
                StitchStepOutcome::NoChange
            );
        }
        assert_eq!(solid_stitcher.total_height(), vh);
        assert!(!solid_stitcher.stalled_hint());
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

        // 连续撤回两步回到首屏，方向自动解锁为 None，再撤回返回 false
        assert!(stitcher.undo_last_segment());
        assert!(stitcher.undo_last_segment());
        assert_eq!(stitcher.finalize_rgba(), snap0);
        assert_eq!(stitcher.direction(), None);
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

        // 测试 L2 超长像素预算上限：宽度 4000 -> max_total_height = 100_000_000 / 4000 = 25_000
        let wide_w = 4000u32;
        let wide_h = 100u32;
        let wide_frame = vec![128u8; (wide_w as usize) * (wide_h as usize) * 4];
        let mut wide_stitcher = VerticalStitcher::new(wide_w, wide_h, wide_frame)
            .unwrap_or_else(|e| panic!("wide init: {e}"));
        assert_eq!(wide_stitcher.max_total_height, 25_000);
        assert!(!wide_stitcher.is_super_long());
        // 跨越 36,000,000 像素线（4000 * 9001 = 36,004,000）进入超长模式
        wide_stitcher.prefix_rows = 9_001 - wide_h;
        assert!(wide_stitcher.is_super_long());
        assert!(!wide_stitcher.is_at_limit());
        wide_stitcher.prefix_rows = 25_000 - wide_h;
        assert!(wide_stitcher.is_at_limit());
        let dummy = vec![128u8; (wide_w as usize) * (wide_h as usize) * 4];
        assert!(matches!(
            wide_stitcher.push_frame(&dummy),
            Ok(StitchStepOutcome::LimitReached {
                total_height: 25_000,
                ..
            })
        ));
    }

    #[test]
    fn stitches_891x487_with_149px_top_solid_whitespace_real_world() {
        // 精准复现真机故障：891x487 选区顶部 149px 纯色留白，多屏连续向下滚动 100% 正确拼接
        let width = 891u32;
        let vh = 487u32;
        let top_flat = 149u32;
        let doc_h = 1500u32;
        let mut doc = make_synthetic_document(width, doc_h);
        let row_bytes = (width as usize) * 4;
        for y in 0..top_flat {
            for x in 0..width {
                let off = (y as usize) * row_bytes + (x as usize) * 4;
                doc[off] = 250;
                doc[off + 1] = 249;
                doc[off + 2] = 246;
                doc[off + 3] = 255;
            }
        }

        let f0 = capture_viewport(&doc, width, vh, 0, 0, 0, None);
        let f1 = capture_viewport(&doc, width, vh, 80, 0, 0, None);
        let f2 = capture_viewport(&doc, width, vh, 210, 0, 0, None);
        let f3 = capture_viewport(&doc, width, vh, 390, 0, 0, None);
        let f4 = capture_viewport(&doc, width, vh, 560, 0, 0, None);

        let mut stitcher = VerticalStitcher::new(width, vh, f0).unwrap();
        for (frame, expected_dy) in [(&f1, 80u32), (&f2, 130), (&f3, 180), (&f4, 170)] {
            assert!(
                matches!(
                    stitcher.push_frame(frame).unwrap(),
                    StitchStepOutcome::Appended { dy, .. } if dy == expected_dy
                ),
                "expected dy={expected_dy}"
            );
        }
        assert_eq!(stitcher.direction(), Some(ScrollDirection::Down));
        assert_eq!(stitcher.segment_count(), 5);
        let (out_w, out_h, out_rgba) = stitcher.finalize_rgba();
        assert_eq!((out_w, out_h), (width, vh + 560));
        // 验证逐像素与原文档完全一致（顶部 149px 留白自然滚出，绝不误冻为吸顶栏）
        assert_eq!(out_rgba, doc[..(out_h as usize) * row_bytes]);
    }

    #[test]
    fn d1_upward_scroll_chat_history_rollback_dedup_and_undo_unlock() {
        // 模拟微信/Kettu 聊天记录从底部向上翻 4 屏（含吸顶标题栏 + 吸底输入框）
        let width = 360u32;
        let vh = 260u32;
        let sticky_top = 34u32;
        let sticky_bottom = 28u32;
        let doc = make_synthetic_document(width, 1000);

        let f0 = capture_viewport(&doc, width, vh, 420, sticky_top, sticky_bottom, Some(180));
        let f1 = capture_viewport(&doc, width, vh, 330, sticky_top, sticky_bottom, Some(140));
        let f2 = capture_viewport(&doc, width, vh, 240, sticky_top, sticky_bottom, Some(100));
        let f3 = capture_viewport(&doc, width, vh, 145, sticky_top, sticky_bottom, Some(65));
        let f4 = capture_viewport(&doc, width, vh, 60, sticky_top, sticky_bottom, Some(40));

        let mut stitcher = VerticalStitcher::new(width, vh, f0).unwrap();
        let snap0 = stitcher.finalize_rgba();
        assert_eq!(stitcher.direction(), None);

        let r1 = stitcher.push_frame(&f1).unwrap();
        assert_eq!(
            r1,
            StitchStepOutcome::Appended {
                dy: 90,
                total_height: vh + 90,
                segments: 2,
            }
        );
        assert_eq!(stitcher.direction(), Some(ScrollDirection::Up));
        let snap1 = stitcher.finalize_rgba();

        assert_eq!(
            stitcher.push_frame(&f2).unwrap(),
            StitchStepOutcome::Appended {
                dy: 90,
                total_height: vh + 180,
                segments: 3,
            }
        );
        assert_eq!(
            stitcher.push_frame(&f3).unwrap(),
            StitchStepOutcome::Appended {
                dy: 95,
                total_height: vh + 275,
                segments: 4,
            }
        );
        assert_eq!(
            stitcher.push_frame(&f4).unwrap(),
            StitchStepOutcome::Appended {
                dy: 85,
                total_height: vh + 360,
                segments: 5,
            }
        );

        // 向上锁定后向下回滚 -> NoChange（防重复拼接且不误报 stalled_hint）
        assert_eq!(
            stitcher.push_frame(&f3).unwrap(),
            StitchStepOutcome::NoChange
        );
        assert!(!stitcher.stalled_hint());

        let (out_w, out_h, out_rgba) = stitcher.finalize_rgba();
        assert_eq!((out_w, out_h), (width, vh + 360));
        let row_bytes = (width as usize) * 4;
        let check_len = ((width - 16) as usize) * 4;
        // 顶部只保留一次吸顶栏，底部只保留一次吸底栏，中间内容逐像素对应 doc[60 .. 420 + body_h]
        for y in 0..sticky_top {
            let off = (y as usize) * row_bytes + 40 * 4;
            assert_eq!(&out_rgba[off..off + 4], &[44, 41, 38, 255]);
        }
        for y in (out_h - sticky_bottom)..out_h {
            let off = (y as usize) * row_bytes + 40 * 4;
            assert_eq!(&out_rgba[off..off + 4], &[62, 58, 54, 255]);
        }
        let total_body_h = out_h - sticky_top - sticky_bottom;
        for r in 0..total_body_h {
            let out_row = ((sticky_top + r) as usize) * row_bytes;
            let doc_row = ((60 + r) as usize) * row_bytes;
            assert_eq!(
                &out_rgba[out_row..out_row + check_len],
                &doc[doc_row..doc_row + check_len],
                "upward stitch pixel mismatch at body row {r}"
            );
        }

        // 预览缩略图虚拟采样正常
        let (pw, ph, preview) = stitcher.render_preview_rgba(180, 600);
        assert_eq!(pw, 180);
        assert!(ph > 180);
        assert_eq!(preview.len(), (pw as usize) * (ph as usize) * 4);

        // 连续撤回 3 步精确还原至 snap1，再撤回 1 步回到首屏并自动解锁方向为 None
        assert!(stitcher.undo_last_segment());
        assert!(stitcher.undo_last_segment());
        assert!(stitcher.undo_last_segment());
        assert_eq!(stitcher.finalize_rgba(), snap1);
        assert_eq!(stitcher.direction(), Some(ScrollDirection::Up));

        assert!(stitcher.undo_last_segment());
        assert_eq!(stitcher.finalize_rgba(), snap0);
        assert_eq!(stitcher.direction(), None);

        // 解锁后可以立刻重新向下滚动拼接
        let f_down = capture_viewport(&doc, width, vh, 510, sticky_top, sticky_bottom, Some(210));
        assert_eq!(
            stitcher.push_frame(&f_down).unwrap(),
            StitchStepOutcome::Appended {
                dy: 90,
                total_height: vh + 90,
                segments: 2,
            }
        );
        assert_eq!(stitcher.direction(), Some(ScrollDirection::Down));
    }

    #[test]
    fn stitches_sparse_light_and_dark_text_pages() {
        // 88%+ 纯色底 + 稀疏细文字（模拟真实代码/文档/聊天页，全帧 MAD 可能 < 1.0）
        let width = 640u32;
        let vh = 400u32;
        let doc_h = 1000u32;
        let row_bytes = (width as usize) * 4;

        for (bg, fg) in [
            ([255u8, 255, 255], [40u8, 40, 40]),
            ([28u8, 27, 25], [220u8, 216, 208]),
        ] {
            let mut doc = vec![0u8; (doc_h as usize) * row_bytes];
            for y in 0..doc_h {
                for x in 0..width {
                    let off = (y as usize) * row_bytes + (x as usize) * 4;
                    doc[off..off + 3].copy_from_slice(&bg);
                    doc[off + 3] = 255;
                }
                // 每 24px 绘 3px 高的细文字行（~10% 面积非纯色）
                if y % 24 < 3 {
                    let line_id = y / 24;
                    let start_x = 30 + ((line_id * 19) % 80);
                    let end_x = (start_x + 120 + ((line_id * 47) % 240)).min(width - 40);
                    for x in start_x..end_x {
                        let hash = line_id
                            .wrapping_mul(1103515245)
                            .wrapping_add((x / 3).wrapping_mul(12345));
                        if (hash & 1) == 0 {
                            let off = (y as usize) * row_bytes + (x as usize) * 4;
                            doc[off..off + 3].copy_from_slice(&fg);
                        }
                    }
                }
            }

            let f0 = capture_viewport(&doc, width, vh, 0, 0, 0, None);
            let f1 = capture_viewport(&doc, width, vh, 96, 0, 0, None);
            let f2 = capture_viewport(&doc, width, vh, 216, 0, 0, None);
            let mut stitcher = VerticalStitcher::new(width, vh, f0).unwrap();
            assert_eq!(
                stitcher.push_frame(&f1).unwrap(),
                StitchStepOutcome::Appended {
                    dy: 96,
                    total_height: vh + 96,
                    segments: 2,
                }
            );
            assert_eq!(
                stitcher.push_frame(&f2).unwrap(),
                StitchStepOutcome::Appended {
                    dy: 120,
                    total_height: vh + 216,
                    segments: 3,
                }
            );
        }
    }

    #[test]
    fn stitches_page_with_left_25pct_fixed_sidebar_sticky_header_and_scrollbar() {
        // 模拟微信 / Kettu / 文档页：左侧 25% 完全静止侧边栏 + 顶部真吸顶栏 + 右侧滚动条
        let width = 640u32;
        let vh = 400u32;
        let sidebar_w = width / 4; // 160px
        let sticky_top = 40u32;
        let doc = make_synthetic_document(width, 1200);
        let row_bytes = (width as usize) * 4;

        let make_frame = |scroll_y: u32, thumb_y: u32| {
            let mut frame =
                capture_viewport(&doc, width, vh, scroll_y, sticky_top, 0, Some(thumb_y));
            // 覆盖左侧 25% 为固定聊天列表侧边栏（含横向纹理，滚动期间纹丝不动）
            for y in sticky_top..vh {
                let item = y / 44;
                for x in 0..sidebar_w {
                    let off = (y as usize) * row_bytes + (x as usize) * 4;
                    let is_avatar = (12..34).contains(&x) && (y % 44 >= 10 && y % 44 < 32);
                    let is_title = (44..136).contains(&x) && (y % 44 >= 14 && y % 44 < 20);
                    if is_avatar {
                        frame[off] = ((item * 67 + 50) % 200) as u8;
                        frame[off + 1] = 110;
                        frame[off + 2] = 95;
                    } else if is_title {
                        frame[off] = 85;
                        frame[off + 1] = 82;
                        frame[off + 2] = 78;
                    } else {
                        frame[off] = 238;
                        frame[off + 1] = 235;
                        frame[off + 2] = 230;
                    }
                    frame[off + 3] = 255;
                }
            }
            frame
        };

        let f0 = make_frame(0, 60);
        let f1 = make_frame(110, 120);
        let f2 = make_frame(230, 190);
        let f3 = make_frame(350, 260);

        let mut stitcher = VerticalStitcher::new(width, vh, f0).unwrap();
        for (f, expected_dy) in [(&f1, 110u32), (&f2, 120), (&f3, 120)] {
            let before_h = stitcher.total_height();
            let before_segs = stitcher.segment_count();
            assert_eq!(
                stitcher.push_frame(f).unwrap(),
                StitchStepOutcome::Appended {
                    dy: expected_dy,
                    total_height: before_h + expected_dy,
                    segments: before_segs + 1,
                }
            );
        }
        let (_, out_h, out_rgba) = stitcher.finalize_rgba();
        assert_eq!(out_h, vh + 350);
        // 顶部吸顶栏仅在 0..sticky_top 出现一次，右侧正文内容区（sidebar_w..width-16）逐像素精确一致
        let check_x_start = (sidebar_w as usize) * 4;
        let check_x_end = ((width - 16) as usize) * 4;
        for r in 0..(out_h - sticky_top) {
            let out_row = ((sticky_top + r) as usize) * row_bytes;
            let doc_row = (r as usize) * row_bytes;
            assert_eq!(
                &out_rgba[out_row + check_x_start..out_row + check_x_end],
                &doc[doc_row + check_x_start..doc_row + check_x_end],
                "right content mismatch at row {r}"
            );
        }
    }

    #[test]
    fn stitches_robustly_with_15pct_mouse_hover_highlight_block() {
        // 模拟重叠区中 15% 的行出现鼠标悬停高亮卡片变化，截尾鲁棒匹配仍应准确拼接
        let width = 480u32;
        let vh = 320u32;
        let doc = make_synthetic_document(width, 900);
        let row_bytes = (width as usize) * 4;

        let f0 = capture_viewport(&doc, width, vh, 0, 0, 0, None);
        let mut f1 = capture_viewport(&doc, width, vh, 100, 0, 0, None);
        // 在重叠区（curr 的 y=0..220）中把 15% 行（33 行）涂成鼠标悬停高亮卡片色
        for y in 60..93 {
            for x in 20..(width - 20) {
                let off = (y as usize) * row_bytes + (x as usize) * 4;
                f1[off] = f1[off].saturating_sub(45);
                f1[off + 1] = f1[off + 1].saturating_sub(35);
                f1[off + 2] = f1[off + 2].saturating_sub(20);
            }
        }

        let mut stitcher = VerticalStitcher::new(width, vh, f0).unwrap();
        assert_eq!(
            stitcher.push_frame(&f1).unwrap(),
            StitchStepOutcome::Appended {
                dy: 100,
                total_height: vh + 100,
                segments: 2,
            }
        );
    }

    #[test]
    fn fast_scroll_triggers_stalled_hint_and_recovers_on_rollback() {
        let width = 320u32;
        let vh = 240u32;
        let doc = make_synthetic_document(width, 1400);

        let f0 = capture_viewport(&doc, width, vh, 0, 0, 0, None);
        // 一次性跳滚 450px（远超单屏 240px，完全无重叠区）
        let f_too_fast = capture_viewport(&doc, width, vh, 450, 0, 0, None);
        let f_recovered = capture_viewport(&doc, width, vh, 120, 0, 0, None);

        let mut stitcher = VerticalStitcher::new(width, vh, f0).unwrap();
        assert!(!stitcher.stalled_hint());
        assert_eq!(
            stitcher.push_frame(&f_too_fast).unwrap(),
            StitchStepOutcome::NoChange
        );
        assert!(!stitcher.stalled_hint());
        assert_eq!(
            stitcher.push_frame(&f_too_fast).unwrap(),
            StitchStepOutcome::NoChange
        );
        assert!(!stitcher.stalled_hint());
        // 连续第 3 帧明显变化却无重叠 -> 触发 stalled_hint = true
        assert_eq!(
            stitcher.push_frame(&f_too_fast).unwrap(),
            StitchStepOutcome::NoChange
        );
        assert!(stitcher.stalled_hint());

        // 用户略微往回滚到有重叠的 y=120 -> 成功接上并自动清零 stalled_hint
        assert_eq!(
            stitcher.push_frame(&f_recovered).unwrap(),
            StitchStepOutcome::Appended {
                dy: 120,
                total_height: vh + 120,
                segments: 2,
            }
        );
        assert!(!stitcher.stalled_hint());
    }

    #[test]
    fn l2_two_tier_super_long_threshold_undo_revert_and_hard_limit() {
        let (w, h) = (96u32, 300u32);
        let doc = make_synthetic_document(w, SUPER_LONG_MAX_SCROLL_HEIGHT_PX + 400);
        let frame = |y| capture_viewport(&doc, w, h, y, 0, 0, None);

        let mut stitcher = VerticalStitcher::new(w, h, frame(0)).unwrap();
        let mut y = 0u32;
        let mut crossed_super_long = false;
        let mut checked_undo_revert = false;

        while !stitcher.is_at_limit() {
            let remaining = SUPER_LONG_MAX_SCROLL_HEIGHT_PX - h - y;
            let dy = 200u32.min(remaining);
            y += dy;
            assert!(
                matches!(
                    stitcher.push_frame(&frame(y)).unwrap(),
                    StitchStepOutcome::Appended { dy: d, .. } if d == dy
                ),
                "failed stitch at offset {y}"
            );
            if !crossed_super_long && stitcher.total_height() > NORMAL_MAX_SCROLL_HEIGHT_PX {
                assert!(stitcher.is_super_long());
                crossed_super_long = true;
                // 撤回 1 段回落到 15,000px 以内 -> 自动退出超长模式
                assert!(stitcher.undo_last_segment());
                assert!(stitcher.total_height() <= NORMAL_MAX_SCROLL_HEIGHT_PX);
                assert!(!stitcher.is_super_long());
                checked_undo_revert = true;
                // 重新推入该帧回到超长模式继续冲顶
                assert!(matches!(
                    stitcher.push_frame(&frame(y)).unwrap(),
                    StitchStepOutcome::Appended { dy: d, .. } if d == dy
                ));
                assert!(stitcher.is_super_long());
            }
        }
        assert!(crossed_super_long && checked_undo_revert);
        assert_eq!(stitcher.total_height(), SUPER_LONG_MAX_SCROLL_HEIGHT_PX);
        assert!(stitcher.is_super_long());
        assert!(matches!(
            stitcher.push_frame(&frame(y)).unwrap(),
            StitchStepOutcome::LimitReached {
                total_height,
                ..
            } if total_height == SUPER_LONG_MAX_SCROLL_HEIGHT_PX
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
    fn scroll_worker_stops_on_first_injection_failure_after_startup_delay() {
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
        cfg.auto_scroll_startup_delay_ms = 40;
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
        // 启用后立即收到 auto_scrolling=true，延迟后首次注入失败才回落为 false
        assert!(rx.recv_timeout(Duration::from_secs(2)).unwrap());
        while rx.recv_timeout(Duration::from_secs(2)).unwrap() {}
        assert_eq!(calls.load(Ordering::Relaxed), 1);
        assert!(!session.is_auto_scrolling());
        assert_eq!(session.finish().unwrap().segments, 1);
    }

    #[test]
    fn scroll_height_and_segment_caps_are_inclusive() {
        let (w, h) = (96, 300);
        let doc = make_synthetic_document(w, MAX_SCROLL_HEIGHT_PX + 200);
        let frame = |y| capture_viewport(&doc, w, h, y, 0, 0, None);
        for step in [40, 200] {
            let mut stitcher = VerticalStitcher::new(w, h, frame(0)).unwrap();
            let mut y = 0;
            while !stitcher.is_at_limit() {
                let dy = step.min(MAX_SCROLL_HEIGHT_PX - h - y);
                y += dy;
                assert!(
                    matches!(stitcher.push_frame(&frame(y)), Ok(StitchStepOutcome::Appended { dy: d, .. }) if d == dy),
                    "offset {y}"
                );
            }
            if step == 40 {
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
        let seen_dirs = Arc::new(Mutex::new(Vec::<ScrollDirection>::new()));
        let progress_log = Arc::new(Mutex::new(Vec::<(u32, u32, bool)>::new()));

        let log_cb = Arc::clone(&progress_log);
        let mut cfg = ScrollCaptureConfig::new(ScreenRect {
            x: 0,
            y: 0,
            width,
            height: vh,
        });
        cfg.capture_interval_ms = 20;
        cfg.auto_scroll_interval_ms = 55;
        cfg.auto_scroll_startup_delay_ms = 20;
        cfg.auto_scroll_stall_limit = 3;

        let f_src = Arc::clone(&frames);
        let idx_grab = Arc::clone(&scroll_idx);
        let idx_wheel = Arc::clone(&scroll_idx);
        let wheels = Arc::clone(&wheel_calls);
        let dirs_sink = Arc::clone(&seen_dirs);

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
                let wheel: AutoScrollFn = Box::new(move |_, dir| {
                    dirs_sink
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .push(dir);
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

        // 开启自动滚动：应滚完 2 屏后在底部连续 3 次无新增自动停止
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
        assert!(
            seen_dirs
                .lock()
                .unwrap()
                .iter()
                .all(|&d| d == ScrollDirection::Down)
        );

        // 撤回上一屏后完成，高度应从 vh+100 回退为 vh+50
        assert!(session.undo());
        thread::sleep(Duration::from_millis(100));
        let out = session
            .finish()
            .unwrap_or_else(|e| panic!("finish session: {e}"));
        assert_eq!((out.width, out.height, out.segments), (width, vh + 50, 2));
        assert!(!out.super_long);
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

    #[test]
    fn session_supports_upward_auto_scroll_direction() {
        let width = 200u32;
        let vh = 160u32;
        let doc = make_synthetic_document(width, 600);
        // 从 y=200 向上自动滚动到 y=140 -> y=80
        let frames = Arc::new(vec![
            capture_viewport(&doc, width, vh, 200, 0, 0, None),
            capture_viewport(&doc, width, vh, 140, 0, 0, None),
            capture_viewport(&doc, width, vh, 80, 0, 0, None),
        ]);
        let idx = Arc::new(AtomicUsize::new(0));
        let seen_dirs = Arc::new(Mutex::new(Vec::<ScrollDirection>::new()));

        let mut cfg = ScrollCaptureConfig::new(ScreenRect {
            x: 0,
            y: 0,
            width,
            height: vh,
        });
        cfg.capture_interval_ms = 20;
        cfg.auto_scroll_interval_ms = 55;
        cfg.auto_scroll_startup_delay_ms = 20;
        cfg.auto_scroll_stall_limit = 2;

        let f_src = Arc::clone(&frames);
        let idx_grab = Arc::clone(&idx);
        let idx_wheel = Arc::clone(&idx);
        let dirs_sink = Arc::clone(&seen_dirs);

        let session = ScrollCaptureSession::start_with_factory(
            cfg,
            ScrollCaptureCallbacks {
                on_progress: Box::new(|_| {}),
                on_error: Box::new(|err| panic!("unexpected upward scroll error: {err}")),
            },
            Box::new(move || {
                let grab: FrameGrabFn = Box::new(move || {
                    let i = idx_grab.load(Ordering::Acquire).min(f_src.len() - 1);
                    Ok(f_src[i].clone())
                });
                let wheel: AutoScrollFn = Box::new(move |_, dir| {
                    dirs_sink.lock().unwrap().push(dir);
                    let _ = idx_wheel.try_update(Ordering::AcqRel, Ordering::Acquire, |v| {
                        Some((v + 1).min(2))
                    });
                    Ok(())
                });
                Ok((grab, wheel))
            }),
        )
        .unwrap();

        session.set_auto_scroll_direction(ScrollDirection::Up);
        session.set_auto_scroll(true);
        let deadline = Instant::now() + Duration::from_secs(4);
        while Instant::now() < deadline {
            if seen_dirs.lock().unwrap().len() >= 4 && !session.is_auto_scrolling() {
                break;
            }
            thread::sleep(Duration::from_millis(20));
        }
        assert!(!session.is_auto_scrolling());
        assert!(!seen_dirs.lock().unwrap().is_empty());
        assert!(
            seen_dirs
                .lock()
                .unwrap()
                .iter()
                .all(|&d| d == ScrollDirection::Up)
        );
        let out = session.finish().unwrap();
        assert_eq!((out.width, out.height, out.segments), (width, vh + 120, 3));
    }
}
