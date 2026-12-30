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

/// 行纹理判定门槛：行内通道跨度或相邻行跳变 >= 16 才视为活跃纹理行（排除纯色空白行）。
const ROW_TEXTURE_CONTRAST_MIN: u8 = 16;
/// 粗筛行签名采样列数（32 字节/行，配合全 96 列纹理行标记，兼顾稀疏文字覆盖率与高吞吐）。
const SIG_SAMPLES: usize = 32;
const COARSE_ROW_SAMPLES: usize = 47;
const COARSE_TEXTURED_SAMPLES: usize = 32;
const COARSE_NCC_CUTOFF: f32 = 0.45;
const FINE_ROW_SAMPLES: usize = 160;
const FINE_TEXTURED_ROW_SAMPLES: usize = 120;
const FINE_COL_SAMPLES: usize = 96;
const ACTIVE_COL_BLOCKS: usize = 8;
const TOP_CANDIDATES: usize = 24;

/// 精验三重硬门槛：
/// 1. 全局重叠区零均值归一化互相关 NCC >= 0.88（存在 ≤15% 悬停高亮等局部突变时要求好行占比 >= 82% 且好行 NCC >= 0.92 且全局 NCC >= 0.72）；
/// 2. 活跃纹理行校验：至少存在 2 行活跃纹理行，且 >= 82% 活跃纹理行满足 row_mad <= 8.0 与行内 NCC >= 0.85；
/// 3. 显著优于原位 (dy = 0)：防静止/微抖误拼。
const FINE_MIN_NCC: f32 = 0.88;
const FINE_HOVER_MIN_FULL_NCC: f32 = 0.78;
const FINE_HOVER_MIN_INLIER_NCC: f32 = 0.95;
const FINE_HOVER_MIN_UNION_TEX_RATIO: f32 = 0.72;
const FINE_TEXTURED_ROW_MAD_MAX: f32 = 8.0;
const FINE_TEXTURED_ROW_NCC_MIN: f32 = 0.85;
const FINE_TEXTURED_GOOD_RATIO_MIN: f32 = 0.82;
const FINE_MIN_TEXTURED_ROWS: usize = 2;
const FINE_MIN_VAR_PER_CHANNEL: f64 = 4.0;
const FINE_ROW_MIN_VAR_PER_CHANNEL: f64 = 12.0;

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
    /// 上一段之前的吸顶/吸底固定栏记录与视口追踪锚点，供撤回无损还原。
    prev_top_bar: u32,
    prev_bottom_bar: u32,
    prev_viewport_pos: Option<u32>,
    /// 上一帧被冻结前的固定栏像素（`Down` 为底栏、`Up` 为顶栏），相邻同帧共享 `Arc<[u8]>` 供无损撤回。
    prev_bar_rgba: Arc<[u8]>,
    /// `Up` 模式下本段是否向 `up_suffix_chunks` 推入了新块。
    pushed_up_chunk: bool,
}

/// 纯 Rust 双向纵向滚动截图拼接器（D1 双向 + L2 两段式上限 + 画布窗口 NCC 追踪）。
///
/// 不变量：
/// - `Down` 模式：成品等价于 `down_prefix` + `last_frame[(frame_height - tail_rows) .. frame_height]`；
/// - `Up` 模式：成品等价于 `last_frame[0 .. head_rows]` + `up_suffix_chunks.iter().rev()`；
/// - `None`（首屏）：成品等价于 `last_frame`（即 `first_frame`）；
/// - 向上前插与向下追加均为 O(Δy) 增量开销，不做整图搬运；
/// - 锁定方向后在已拼画布边缘滑动窗口（`min(total_height, 2 * frame_height)` + `viewport_pos ± frame_height` 追踪窗）内以 NCC + 活跃纹理行校验定位，
///   落回画布内部的来回滚动零拼接、零重复，只有真正越过边界的新内容才增量拼接；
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
    /// 最近一段确认的顶部/底部固定栏行数。
    last_top_bar: u32,
    last_bottom_bar: u32,
    /// 当前视口在画布内的追踪锚点：
    /// - `Down` 模式：当前视口顶边在画布中的行号 `canvas_y`；
    /// - `Up` 模式：当前视口顶边距画布底部的距离 `total_height - canvas_y`（前插新行时不变量恒定）。
    viewport_pos: Option<u32>,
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
            last_top_bar: 0,
            last_bottom_bar: 0,
            viewport_pos: None,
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

        let matched = match self.match_frame_against_canvas(rgba) {
            MatchOutcome::Matched(m) => m,
            MatchOutcome::InsideCanvas { viewport_pos } => {
                self.viewport_pos = Some(viewport_pos);
                self.unmatched_change_streak = 0;
                return Ok(StitchStepOutcome::NoChange);
            }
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
        let prev_top_bar = self.last_top_bar;
        let prev_bottom_bar = self.last_bottom_bar;
        let prev_viewport_pos = self.viewport_pos;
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
            prev_top_bar,
            prev_bottom_bar,
            prev_viewport_pos,
            prev_bar_rgba,
            pushed_up_chunk: false,
        });
        self.last_frame.copy_from_slice(rgba);
        self.tail_rows = new_tail_rows;
        self.last_top_bar = matched.top_static;
        self.last_bottom_bar = effective_bottom;
        self.viewport_pos = Some(self.total_height().saturating_sub(self.frame_height));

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
        let prev_top_bar = self.last_top_bar;
        let prev_bottom_bar = self.last_bottom_bar;
        let prev_viewport_pos = self.viewport_pos;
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
            prev_top_bar,
            prev_bottom_bar,
            prev_viewport_pos,
            prev_bar_rgba,
            pushed_up_chunk,
        });
        self.last_frame.copy_from_slice(rgba);
        self.head_rows = new_head_rows;
        self.last_top_bar = effective_top;
        self.last_bottom_bar = matched.bottom_static;
        // `Up` 模式下当前视口紧贴画布顶部 `0`，其距画布底部距离恰好等于 `total_height`。
        self.viewport_pos = Some(self.total_height());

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
            self.last_top_bar = 0;
            self.last_bottom_bar = 0;
            self.viewport_pos = None;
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
        self.last_top_bar = seg.prev_top_bar;
        self.last_bottom_bar = seg.prev_bottom_bar;
        self.viewport_pos = seg.prev_viewport_pos;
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

#[cfg_attr(test, derive(Debug))]
struct ScrollMatch {
    direction: ScrollDirection,
    top_static: u32,
    bottom_static: u32,
    dy: u32,
}

#[cfg_attr(test, derive(Debug))]
enum MatchOutcome {
    Matched(ScrollMatch),
    /// 新帧精准落回已拼画布内部（用户来回滚动未越过已拼边界）：零拼接、零重复、不触发 stalled_hint。
    InsideCanvas {
        viewport_pos: u32,
    },
    Static,
    Rollback,
    UnmatchedChange,
}

#[derive(Clone, Copy)]
enum RowSource<'a> {
    Frame { rgba: &'a [u8], row_bytes: usize },
    Canvas(&'a VerticalStitcher),
}

impl<'a> RowSource<'a> {
    #[inline]
    fn row(&self, y: u32) -> &'a [u8] {
        match self {
            Self::Frame { rgba, row_bytes } => {
                let off = (y as usize) * *row_bytes;
                &rgba[off..off + *row_bytes]
            }
            Self::Canvas(s) => s.row_slice(y),
        }
    }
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

fn row_mad_slices(row_a: &[u8], row_b: &[u8], xs: &[u32]) -> f32 {
    if xs.is_empty() {
        return 0.0;
    }
    let mut sum = 0u64;
    for &x in xs {
        let xo = (x as usize) * 4;
        sum += u64::from(row_a[xo].abs_diff(row_b[xo]));
        sum += u64::from(row_a[xo + 1].abs_diff(row_b[xo + 1]));
        sum += u64::from(row_a[xo + 2].abs_diff(row_b[xo + 2]));
    }
    sum as f32 / (xs.len() as f32 * 3.0)
}

fn clamp_combined_static_margins(mut top: u32, mut bottom: u32, height: u32) -> (u32, u32) {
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

/// 第 1 步（定位位移前）：计算受限的顶部/底部静止行安全带，单边 ≤ height/3 且总和 ≤ height/2，
/// 绝不把大片页面留白误切到无法搜索。
fn detect_raw_static_margins(
    top_src: RowSource<'_>,
    bottom_src: RowSource<'_>,
    bottom_src_height: u32,
    curr: &[u8],
    height: u32,
    row_bytes: usize,
    xs: &[u32],
) -> (u32, u32) {
    let curr_src = RowSource::Frame {
        rgba: curr,
        row_bytes,
    };
    let max_bar = height / 3;
    let mut top = 0u32;
    while top < max_bar
        && row_mad_slices(top_src.row(top), curr_src.row(top), xs) <= STATIC_ROW_MAD_THRESHOLD
    {
        top += 1;
    }
    let mut bottom = 0u32;
    let max_bot = max_bar.min(bottom_src_height);
    while bottom < max_bot
        && top + bottom < height
        && row_mad_slices(
            bottom_src.row(bottom_src_height - 1 - bottom),
            curr_src.row(height - 1 - bottom),
            xs,
        ) <= STATIC_ROW_MAD_THRESHOLD
    {
        bottom += 1;
    }
    clamp_combined_static_margins(top, bottom, height)
}

/// 第 3 步（找到精确位移 `dy` 后）：逐行反查真正不随内容移动的吸顶/吸底固定栏行数；
/// 纯色页面留白在偏移位置同样平齐，会自动缩减回 `0`，绝不误切为固定栏。
#[allow(clippy::too_many_arguments)]
fn refine_static_bars(
    top_ref_src: RowSource<'_>,
    canvas_src: RowSource<'_>,
    canvas_h: u32,
    curr: &[u8],
    frame_h: u32,
    row_bytes: usize,
    xs: &[u32],
    direction: ScrollDirection,
    dy: u32,
) -> (u32, u32) {
    let curr_src = RowSource::Frame {
        rgba: curr,
        row_bytes,
    };
    let max_bar = frame_h / 3;
    let shift_match_tol = STATIC_ROW_MAD_THRESHOLD + 1.0;

    let mut top = 0u32;
    while top < max_bar
        && row_mad_slices(top_ref_src.row(top), curr_src.row(top), xs) <= STATIC_ROW_MAD_THRESHOLD
    {
        top += 1;
    }
    while top > 0 {
        let y = top - 1;
        let shifted_consistent = match direction {
            ScrollDirection::Down => {
                // Down 模式下 curr[y] 若为正文，在画布中对应 canvas_h - frame_h + dy + y。
                canvas_h
                    .saturating_sub(frame_h)
                    .checked_add(dy)
                    .and_then(|base| base.checked_add(y))
                    .is_some_and(|py| {
                        py < canvas_h
                            && row_mad_slices(canvas_src.row(py), curr_src.row(y), xs)
                                <= shift_match_tol
                    })
            }
            ScrollDirection::Up => y.checked_add(dy).is_some_and(|cy| {
                cy < frame_h
                    && row_mad_slices(canvas_src.row(y), curr_src.row(cy), xs) <= shift_match_tol
            }),
        };
        if shifted_consistent {
            top -= 1;
        } else {
            break;
        }
    }

    let mut bottom = 0u32;
    let max_bot = max_bar.min(canvas_h);
    while bottom < max_bot
        && top + bottom < frame_h
        && row_mad_slices(
            match direction {
                ScrollDirection::Down => canvas_src.row(canvas_h - 1 - bottom),
                ScrollDirection::Up => top_ref_src.row(frame_h - 1 - bottom),
            },
            curr_src.row(frame_h - 1 - bottom),
            xs,
        ) <= STATIC_ROW_MAD_THRESHOLD
    {
        bottom += 1;
    }
    while bottom > 0 {
        let y = frame_h - bottom;
        let shifted_consistent = match direction {
            ScrollDirection::Down => y.checked_sub(dy).is_some_and(|cy| {
                row_mad_slices(canvas_src.row(canvas_h - bottom), curr_src.row(cy), xs)
                    <= shift_match_tol
            }),
            ScrollDirection::Up => y.checked_sub(dy).is_some_and(|py| {
                py < canvas_h
                    && row_mad_slices(canvas_src.row(py), curr_src.row(y), xs) <= shift_match_tol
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

#[derive(Clone, Copy)]
struct RowSignature {
    luma: [u8; SIG_SAMPLES],
    sum: u32,
    sq_sum: u32,
    /// 该行在活跃列上存在真实水平纹理或与上一行的强纵向跳变边（纯色空白行为 `false`）。
    textured: bool,
}

fn compute_row_signatures(
    src: RowSource<'_>,
    y_start: u32,
    rows: u32,
    sig_xs: &[u32],
    fine_xs: &[u32],
) -> (Vec<RowSignature>, Vec<usize>) {
    let mut sigs = Vec::with_capacity(rows as usize);
    let mut textured_indices = Vec::new();
    let mut prev_luma_row: Option<[u8; SIG_SAMPLES]> = None;

    for r in 0..rows {
        let row = src.row(y_start + r);
        let mut luma = [0u8; SIG_SAMPLES];
        let mut sum = 0u32;
        let mut sq_sum = 0u32;
        for (i, &x) in sig_xs.iter().enumerate() {
            let off = (x as usize) * 4;
            let v = ((u16::from(row[off]) + u16::from(row[off + 1]) * 2 + u16::from(row[off + 2]))
                >> 2) as u8;
            luma[i] = v;
            let vu = u32::from(v);
            sum += vu;
            sq_sum += vu * vu;
        }

        // 在全量活跃列 fine_xs 上判别水平对比度，避免极窄细文字漏过 64 列签名采样。
        let mut min_r = u8::MAX;
        let mut max_r = 0u8;
        let mut min_g = u8::MAX;
        let mut max_g = 0u8;
        let mut min_b = u8::MAX;
        let mut max_b = 0u8;
        for &x in fine_xs {
            let off = (x as usize) * 4;
            let rv = row[off];
            let gv = row[off + 1];
            let bv = row[off + 2];
            min_r = min_r.min(rv);
            max_r = max_r.max(rv);
            min_g = min_g.min(gv);
            max_g = max_g.max(gv);
            min_b = min_b.min(bv);
            max_b = max_b.max(bv);
        }
        let horiz_contrast = (max_r.saturating_sub(min_r))
            .max(max_g.saturating_sub(min_g))
            .max(max_b.saturating_sub(min_b));
        let vert_edge = prev_luma_row.is_some_and(|prev_l| {
            let mut max_diff = 0u8;
            for i in 0..sig_xs.len() {
                max_diff = max_diff.max(luma[i].abs_diff(prev_l[i]));
            }
            max_diff >= ROW_TEXTURE_CONTRAST_MIN
        });
        let textured = horiz_contrast >= ROW_TEXTURE_CONTRAST_MIN || vert_edge;
        if textured {
            textured_indices.push(r as usize);
        }
        prev_luma_row = Some(luma);
        sigs.push(RowSignature {
            luma,
            sum,
            sq_sum,
            textured,
        });
    }
    (sigs, textured_indices)
}

#[inline]
fn calc_ncc(sum_a: u64, sum_b: u64, sq_a: u64, sq_b: u64, sum_ab: u64, count: u64) -> f32 {
    if count < 2 {
        return 0.0;
    }
    let n = count as f64;
    let sa = sum_a as f64;
    let sb = sum_b as f64;
    let var_a = (sq_a as f64) - (sa * sa) / n;
    let var_b = (sq_b as f64) - (sb * sb) / n;
    let min_total_var = FINE_MIN_VAR_PER_CHANNEL * n;
    if var_a < min_total_var || var_b < min_total_var {
        return 0.0;
    }
    let cov = (sum_ab as f64) - (sa * sb) / n;
    let denom = (var_a * var_b).sqrt();
    if denom <= 0.0 || !denom.is_finite() {
        return 0.0;
    }
    (cov / denom).clamp(-1.0, 1.0) as f32
}

/// 预选粗筛行采样表：优先瞄准 `b_sigs` 在重叠区内的活跃纹理行（最多 32 行）+ 全局素数抖动补充采样（总计 ≤ 47 行），
/// 彻底避免 85%+ 纯白文字页稀释误差以及等行高代码/列表页的等距混叠假峰。
fn pick_coarse_rows(
    b_textured_rows: &[usize],
    b_start: usize,
    overlap: usize,
) -> ([usize; COARSE_ROW_SAMPLES], usize) {
    let mut picked = [0usize; COARSE_ROW_SAMPLES];
    let mut picked_len = 0usize;

    let b_end = b_start + overlap;
    let tex_lo = b_textured_rows.partition_point(|&idx| idx < b_start);
    let tex_hi = b_textured_rows.partition_point(|&idx| idx < b_end);
    let tex_span = tex_hi.saturating_sub(tex_lo);
    if tex_span > 0 {
        let take = tex_span.min(COARSE_TEXTURED_SAMPLES);
        for i in 0..take {
            let lo = (i * tex_span) / take;
            let hi = ((i + 1) * tex_span) / take;
            let bucket = hi.saturating_sub(lo).max(1);
            let idx = tex_lo + lo + ((i * 29 + 7) % bucket);
            picked[picked_len] = b_textured_rows[idx] - b_start;
            picked_len += 1;
        }
    }

    let rem = COARSE_ROW_SAMPLES.saturating_sub(picked_len).min(overlap);
    for i in 0..rem {
        let lo = (i * overlap) / rem;
        let hi = ((i + 1) * overlap) / rem;
        let bucket = hi.saturating_sub(lo).max(1);
        let r = lo + ((i * 29 + 7) % bucket);
        picked[picked_len] = r;
        picked_len += 1;
    }

    (picked, picked_len)
}

#[inline]
fn coarse_shift_ncc_with_rows(
    a_sigs: &[RowSignature],
    b_sigs: &[RowSignature],
    a_start: usize,
    b_start: usize,
    picked: &[usize],
    sample_count: usize,
) -> f32 {
    if picked.is_empty() || sample_count == 0 {
        return -1.0;
    }

    let mut sum_a = 0u64;
    let mut sum_b = 0u64;
    let mut sq_a = 0u64;
    let mut sq_b = 0u64;
    let mut sum_ab = 0u64;
    let mut b_vert_diff = 0u64;
    let mut last_b_idx: Option<usize> = None;

    for &r in picked {
        let sa = &a_sigs[a_start + r];
        let sb = &b_sigs[b_start + r];
        sum_a += u64::from(sa.sum);
        sum_b += u64::from(sb.sum);
        sq_a += u64::from(sa.sq_sum);
        sq_b += u64::from(sb.sq_sum);
        let mut dot = 0u32;
        for j in 0..sample_count {
            dot += u32::from(sa.luma[j]) * u32::from(sb.luma[j]);
        }
        sum_ab += u64::from(dot);

        if let Some(prev_r) = last_b_idx {
            let pb = &b_sigs[b_start + prev_r];
            for j in 0..sample_count {
                b_vert_diff += u64::from(sb.luma[j].abs_diff(pb.luma[j]));
            }
        }
        last_b_idx = Some(r);
    }

    if picked.len() >= 2 && b_vert_diff == 0 {
        return -1.0;
    }
    let total_n = (picked.len() as u64) * (sample_count as u64);
    calc_ncc(sum_a, sum_b, sq_a, sq_b, sum_ab, total_n)
}

/// 粗筛 NCC：优先瞄准 `curr` 在重叠区内的活跃纹理行（最多 32 行）+ 全局素数抖动补充采样（总计 ≤ 47 行），
/// 彻底避免 85%+ 纯白文字页稀释误差以及等行高代码/列表页的等距混叠假峰。
#[allow(clippy::too_many_arguments)]
fn coarse_shift_ncc(
    a_sigs: &[RowSignature],
    b_sigs: &[RowSignature],
    b_textured_rows: &[usize],
    a_start: usize,
    b_start: usize,
    overlap: usize,
    sample_count: usize,
) -> f32 {
    if overlap == 0 || sample_count == 0 {
        return -1.0;
    }
    let (picked, picked_len) = pick_coarse_rows(b_textured_rows, b_start, overlap);
    coarse_shift_ncc_with_rows(
        a_sigs,
        b_sigs,
        a_start,
        b_start,
        &picked[..picked_len],
        sample_count,
    )
}

#[derive(Clone, Copy)]
struct FineCheck {
    full_ncc: f32,
    inlier_ncc: f32,
    effective_ncc: f32,
    mad: f32,
    diff_ratio: f32,
    good_row_ratio: f32,
    textured_rows: usize,
    textured_good_ratio: f32,
    a_textured_rows: usize,
    a_textured_good_ratio: f32,
    b_textured_rows: usize,
    b_textured_good_ratio: f32,
    has_vertical_texture: bool,
}

fn select_fine_row_offsets(
    a_sigs: Option<&[RowSignature]>,
    b_sigs: Option<&[RowSignature]>,
    a_sig_start: usize,
    b_sig_start: usize,
    overlap: u32,
) -> Vec<u32> {
    let ov = overlap as usize;
    if ov == 0 {
        return Vec::new();
    }
    if ov <= FINE_ROW_SAMPLES {
        return (0..overlap).collect();
    }

    let (Some(asigs), Some(bsigs)) = (a_sigs, b_sigs) else {
        return build_sample_indices(0, overlap, FINE_ROW_SAMPLES);
    };

    // 取两侧活跃纹理行的并集，保证无论哪一侧的文字笔画错位都必定接受审查。
    let mut tex_rows = Vec::new();
    let mut flat_rows = Vec::new();
    for r in 0..ov {
        if asigs[a_sig_start + r].textured || bsigs[b_sig_start + r].textured {
            tex_rows.push(r as u32);
        } else {
            flat_rows.push(r as u32);
        }
    }

    let mut out = Vec::with_capacity(FINE_ROW_SAMPLES);
    let tex_take = tex_rows.len().min(FINE_TEXTURED_ROW_SAMPLES);
    if tex_take == tex_rows.len() {
        out.extend_from_slice(&tex_rows);
    } else if tex_take > 0 {
        for i in 0..tex_take {
            out.push(tex_rows[(i * tex_rows.len()) / tex_take]);
        }
    }

    let rem = FINE_ROW_SAMPLES.saturating_sub(out.len());
    let flat_take = flat_rows.len().min(rem);
    if flat_take == flat_rows.len() {
        out.extend_from_slice(&flat_rows);
    } else if flat_take > 0 {
        for i in 0..flat_take {
            out.push(flat_rows[(i * flat_rows.len()) / flat_take]);
        }
    }

    out.sort_unstable();
    out
}

#[allow(clippy::too_many_arguments)]
fn fine_verify_rows(
    src_a: RowSource<'_>,
    src_b: RowSource<'_>,
    a_y_start: u32,
    b_y_start: u32,
    overlap: u32,
    fine_xs: &[u32],
    a_sigs: Option<&[RowSignature]>,
    b_sigs: Option<&[RowSignature]>,
    a_sig_start: usize,
    b_sig_start: usize,
) -> FineCheck {
    let row_offsets = select_fine_row_offsets(a_sigs, b_sigs, a_sig_start, b_sig_start, overlap);
    if row_offsets.is_empty() || fine_xs.is_empty() {
        return FineCheck {
            full_ncc: 0.0,
            inlier_ncc: 0.0,
            effective_ncc: 0.0,
            mad: f32::MAX,
            diff_ratio: 0.0,
            good_row_ratio: 0.0,
            textured_rows: 0,
            textured_good_ratio: 0.0,
            a_textured_rows: 0,
            a_textured_good_ratio: 0.0,
            b_textured_rows: 0,
            b_textured_good_ratio: 0.0,
            has_vertical_texture: false,
        };
    }

    let mut total_diff = 0u64;
    let mut total_channels = 0u64;
    let mut diff_points = 0u64;
    let mut total_points = 0u64;
    let mut good_rows = 0usize;
    let mut textured_rows = 0usize;
    let mut good_textured_rows = 0usize;
    let mut a_textured_rows = 0usize;
    let mut good_a_textured_rows = 0usize;
    let mut b_textured_rows = 0usize;
    let mut good_b_textured_rows = 0usize;

    let mut full_sum_a = 0u64;
    let mut full_sum_b = 0u64;
    let mut full_sq_a = 0u64;
    let mut full_sq_b = 0u64;
    let mut full_ab = 0u64;

    let mut inlier_sum_a = 0u64;
    let mut inlier_sum_b = 0u64;
    let mut inlier_sq_a = 0u64;
    let mut inlier_sq_b = 0u64;
    let mut inlier_ab = 0u64;
    let mut inlier_channels = 0u64;

    let mut vert_contrast_pairs = 0u64;
    let mut vert_total_pairs = 0u64;
    let mut vert_diff_sum = 0u64;

    let row_channels = (fine_xs.len() as u64) * 3;
    let row_min_total_var = FINE_ROW_MIN_VAR_PER_CHANNEL * (row_channels as f64);

    for (idx, &r) in row_offsets.iter().enumerate() {
        let row_a = src_a.row(a_y_start + r);
        let row_b = src_b.row(b_y_start + r);

        let mut r_sum_a = 0u64;
        let mut r_sum_b = 0u64;
        let mut r_sq_a = 0u64;
        let mut r_sq_b = 0u64;
        let mut r_ab = 0u64;
        let mut row_diff = 0u64;

        let mut a_min_r = u8::MAX;
        let mut a_max_r = 0u8;
        let mut a_min_g = u8::MAX;
        let mut a_max_g = 0u8;
        let mut a_min_b = u8::MAX;
        let mut a_max_b = 0u8;

        let mut b_min_r = u8::MAX;
        let mut b_max_r = 0u8;
        let mut b_min_g = u8::MAX;
        let mut b_max_g = 0u8;
        let mut b_min_b = u8::MAX;
        let mut b_max_b = 0u8;

        for &x in fine_xs {
            let xo = (x as usize) * 4;
            let ar = row_a[xo];
            let ag = row_a[xo + 1];
            let ab = row_a[xo + 2];
            let br = row_b[xo];
            let bg = row_b[xo + 1];
            let bb = row_b[xo + 2];

            a_min_r = a_min_r.min(ar);
            a_max_r = a_max_r.max(ar);
            a_min_g = a_min_g.min(ag);
            a_max_g = a_max_g.max(ag);
            a_min_b = a_min_b.min(ab);
            a_max_b = a_max_b.max(ab);

            b_min_r = b_min_r.min(br);
            b_max_r = b_max_r.max(br);
            b_min_g = b_min_g.min(bg);
            b_max_g = b_max_g.max(bg);
            b_min_b = b_min_b.min(bb);
            b_max_b = b_max_b.max(bb);

            let dr = ar.abs_diff(br);
            let dg = ag.abs_diff(bg);
            let db = ab.abs_diff(bb);
            if dr.max(dg).max(db) >= PREFILTER_DIFF_THRESHOLD {
                diff_points += 1;
            }
            row_diff += u64::from(dr) + u64::from(dg) + u64::from(db);

            let aru = u64::from(ar);
            let agu = u64::from(ag);
            let abu = u64::from(ab);
            let bru = u64::from(br);
            let bgu = u64::from(bg);
            let bbu = u64::from(bb);

            r_sum_a += aru + agu + abu;
            r_sum_b += bru + bgu + bbu;
            r_sq_a += aru * aru + agu * agu + abu * abu;
            r_sq_b += bru * bru + bgu * bgu + bbu * bbu;
            r_ab += aru * bru + agu * bgu + abu * bbu;
        }

        let row_mad = row_diff as f32 / row_channels as f32;
        let a_horiz_contrast = (a_max_r.saturating_sub(a_min_r))
            .max(a_max_g.saturating_sub(a_min_g))
            .max(a_max_b.saturating_sub(a_min_b));
        let b_horiz_contrast = (b_max_r.saturating_sub(b_min_r))
            .max(b_max_g.saturating_sub(b_min_g))
            .max(b_max_b.saturating_sub(b_min_b));

        let mut a_vert_edge = false;
        let mut b_vert_edge = false;
        if idx > 0 {
            let prev_r = row_offsets[idx - 1];
            let prev_row_a = src_a.row(a_y_start + prev_r);
            let prev_row_b = src_b.row(b_y_start + prev_r);
            let mut max_a_vd = 0u8;
            let mut max_b_vd = 0u8;
            for &x in fine_xs {
                let xo = (x as usize) * 4;
                let adb = prev_row_a[xo]
                    .abs_diff(row_a[xo])
                    .max(prev_row_a[xo + 1].abs_diff(row_a[xo + 1]))
                    .max(prev_row_a[xo + 2].abs_diff(row_a[xo + 2]));
                max_a_vd = max_a_vd.max(adb);

                let dr = prev_row_b[xo].abs_diff(row_b[xo]);
                let dg = prev_row_b[xo + 1].abs_diff(row_b[xo + 1]);
                let db = prev_row_b[xo + 2].abs_diff(row_b[xo + 2]);
                let max_d = dr.max(dg).max(db);
                max_b_vd = max_b_vd.max(max_d);
                if max_d >= PREFILTER_DIFF_THRESHOLD {
                    vert_contrast_pairs += 1;
                }
                vert_diff_sum += u64::from(dr) + u64::from(dg) + u64::from(db);
                vert_total_pairs += 1;
            }
            // 仅当紧邻两行（或采样步长内）出现清晰色块/横分隔线跳变时计为纵向纹理边。
            a_vert_edge = max_a_vd >= ROW_TEXTURE_CONTRAST_MIN;
            b_vert_edge = max_b_vd >= ROW_TEXTURE_CONTRAST_MIN;
        }

        let n_f = row_channels as f64;
        let var_a = (r_sq_a as f64) - (r_sum_a as f64) * (r_sum_a as f64) / n_f;
        let var_b = (r_sq_b as f64) - (r_sum_b as f64) * (r_sum_b as f64) / n_f;
        let a_has_var = var_a >= row_min_total_var;
        let b_has_var = var_b >= row_min_total_var;
        let a_is_textured = a_horiz_contrast >= ROW_TEXTURE_CONTRAST_MIN || a_vert_edge;
        let b_is_textured = b_horiz_contrast >= ROW_TEXTURE_CONTRAST_MIN || b_vert_edge;
        let is_textured = a_is_textured || b_is_textured;

        // 活跃纹理行校验：若任一侧含显著水平文字/边缘方差，则必须同时满足行 MAD <= 8.0 且行内 NCC >= 0.85；
        // 若两侧均为整行单色横线（无水平方差），要求行 MAD <= 4.0。
        let row_good = if a_has_var || b_has_var {
            if a_has_var && b_has_var && row_mad <= FINE_TEXTURED_ROW_MAD_MAX {
                let cov = (r_ab as f64) - (r_sum_a as f64) * (r_sum_b as f64) / n_f;
                let denom = (var_a * var_b).sqrt();
                denom > 0.0 && (cov / denom) as f32 >= FINE_TEXTURED_ROW_NCC_MIN
            } else {
                false
            }
        } else if is_textured {
            row_mad <= 4.0
        } else {
            row_mad <= FINE_TEXTURED_ROW_MAD_MAX
        };

        if row_good {
            good_rows += 1;
            inlier_sum_a += r_sum_a;
            inlier_sum_b += r_sum_b;
            inlier_sq_a += r_sq_a;
            inlier_sq_b += r_sq_b;
            inlier_ab += r_ab;
            inlier_channels += row_channels;
        }
        if a_is_textured {
            a_textured_rows += 1;
            if row_good {
                good_a_textured_rows += 1;
            }
        }
        if b_is_textured {
            b_textured_rows += 1;
            if row_good {
                good_b_textured_rows += 1;
            }
        }
        if is_textured {
            textured_rows += 1;
            if row_good {
                good_textured_rows += 1;
            }
        }

        full_sum_a += r_sum_a;
        full_sum_b += r_sum_b;
        full_sq_a += r_sq_a;
        full_sq_b += r_sq_b;
        full_ab += r_ab;
        total_diff += row_diff;
        total_channels += row_channels;
        total_points += fine_xs.len() as u64;
    }

    let full_ncc = calc_ncc(
        full_sum_a,
        full_sum_b,
        full_sq_a,
        full_sq_b,
        full_ab,
        total_channels,
    );
    let inlier_ncc = calc_ncc(
        inlier_sum_a,
        inlier_sum_b,
        inlier_sq_a,
        inlier_sq_b,
        inlier_ab,
        inlier_channels,
    );
    let mad = total_diff as f32 / total_channels.max(1) as f32;
    let good_row_ratio = good_rows as f32 / row_offsets.len() as f32;
    let diff_ratio = diff_points as f32 / total_points.max(1) as f32;
    let textured_good_ratio = if textured_rows > 0 {
        good_textured_rows as f32 / textured_rows as f32
    } else {
        0.0
    };
    let a_textured_good_ratio = if a_textured_rows > 0 {
        good_a_textured_rows as f32 / a_textured_rows as f32
    } else {
        0.0
    };
    let b_textured_good_ratio = if b_textured_rows > 0 {
        good_b_textured_rows as f32 / b_textured_rows as f32
    } else {
        0.0
    };
    let vert_mad = vert_diff_sum as f32 / (vert_total_pairs.max(1) as f32 * 3.0);
    let vert_contrast_ratio = vert_contrast_pairs as f32 / vert_total_pairs.max(1) as f32;
    let has_vertical_texture = vert_mad >= 0.6 || vert_contrast_ratio >= 0.003;

    let effective_ncc = if full_ncc >= FINE_MIN_NCC {
        full_ncc
    } else if good_row_ratio >= FINE_TEXTURED_GOOD_RATIO_MIN
        && textured_good_ratio >= FINE_HOVER_MIN_UNION_TEX_RATIO
        && full_ncc >= FINE_HOVER_MIN_FULL_NCC
        && inlier_ncc >= FINE_HOVER_MIN_INLIER_NCC
    {
        full_ncc.max(inlier_ncc * 0.96)
    } else {
        full_ncc
    };

    FineCheck {
        full_ncc,
        inlier_ncc,
        effective_ncc,
        mad,
        diff_ratio,
        good_row_ratio,
        textured_rows,
        textured_good_ratio,
        a_textured_rows,
        a_textured_good_ratio,
        b_textured_rows,
        b_textured_good_ratio,
        has_vertical_texture,
    }
}

fn passes_fine_thresholds(check: &FineCheck) -> bool {
    if !check.has_vertical_texture
        || check.textured_rows < FINE_MIN_TEXTURED_ROWS
        || check.good_row_ratio < FINE_TEXTURED_GOOD_RATIO_MIN
    {
        return false;
    }
    if check.textured_good_ratio >= FINE_TEXTURED_GOOD_RATIO_MIN && check.full_ncc >= FINE_MIN_NCC {
        return true;
    }
    // 局部 ≤15% 鼠标悬停高亮卡片容忍：高亮块会把单侧空白行染成卡片色并拉高并集分母，
    // 因此允许单侧自身纹理行 >= 82% 且并集 >= 72%，同时强制好行子集具备高纹理相关性 (inlier_ncc >= 0.95)。
    let single_side_tex_ok = (check.a_textured_rows >= FINE_MIN_TEXTURED_ROWS
        && check.a_textured_good_ratio >= FINE_TEXTURED_GOOD_RATIO_MIN)
        || (check.b_textured_rows >= FINE_MIN_TEXTURED_ROWS
            && check.b_textured_good_ratio >= FINE_TEXTURED_GOOD_RATIO_MIN);
    single_side_tex_ok
        && check.textured_good_ratio >= FINE_HOVER_MIN_UNION_TEX_RATIO
        && check.inlier_ncc >= FINE_HOVER_MIN_INLIER_NCC
        && check.full_ncc >= FINE_HOVER_MIN_FULL_NCC
}

fn beats_zero_baseline(check: &FineCheck, zero: &FineCheck) -> bool {
    check.effective_ncc >= zero.full_ncc + 0.12
        || (check.effective_ncc >= 0.95 && zero.full_ncc < 0.90)
        || (check.effective_ncc >= 0.98
            && zero.full_ncc < 0.95
            && check.textured_good_ratio >= zero.textured_good_ratio + 0.15)
}

#[derive(Clone, Copy)]
struct VerifiedShift {
    ncc: f32,
    textured_good_ratio: f32,
    mad: f32,
    dy: u32,
}

#[derive(Clone, Copy)]
struct VerifiedCanvasPos {
    ncc: f32,
    textured_good_ratio: f32,
    mad: f32,
    /// 对 `Down` 模式为 `curr_active_top` 对齐到的画布行号；
    /// 对 `Up` 模式：内部候选为非负画布行号，扩展候选为 `canvas_search_start - net_new`（可能为负）。
    canvas_y: i32,
    net_new: u32,
}

fn compare_verified_quality(
    ncc_a: f32,
    tex_a: f32,
    mad_a: f32,
    ncc_b: f32,
    tex_b: f32,
    mad_b: f32,
) -> std::cmp::Ordering {
    ncc_b
        .total_cmp(&ncc_a)
        .then_with(|| tex_b.total_cmp(&tex_a))
        .then_with(|| mad_a.total_cmp(&mad_b))
}

fn candidate_clearly_better(a: VerifiedShift, b: VerifiedShift) -> bool {
    a.ncc >= b.ncc + 0.03
        || ((a.ncc - b.ncc).abs() < 0.03 && a.textured_good_ratio >= b.textured_good_ratio + 0.05)
        || ((a.ncc - b.ncc).abs() < 0.015 && a.mad + 0.8 < b.mad)
}

fn ext_overwhelmingly_beats_inside(ext: VerifiedCanvasPos, inside: VerifiedCanvasPos) -> bool {
    // 仅当边缘扩展在像素精度上压倒性胜过内部匹配（典型场景：高度同构的模板卡片/日志列表，
    // 新一屏与旧卡片结构 95%~99% 相似，而边缘接缝处逐像素严丝合缝）时才放行扩展；
    // 其余任何等价或内部占优情形一律按 InsideCanvas 拒拼，严防重复。
    if ext.ncc < 0.985 || ext.textured_good_ratio < 0.95 {
        return false;
    }
    let clear_margin = ext.ncc >= inside.ncc + 0.012 && ext.mad + 0.4 < inside.mad;
    let pixel_exact_wins = ext.ncc >= 0.995
        && ext.mad <= 0.25
        && ext.textured_good_ratio >= 0.98
        && inside.mad >= ext.mad + 0.25
        && ext.ncc >= inside.ncc + 0.003;
    clear_margin || pixel_exact_wins
}

#[allow(clippy::too_many_arguments)]
fn search_initial_direction_shift(
    prev: &[u8],
    curr: &[u8],
    prev_sigs: &[RowSignature],
    curr_sigs: &[RowSignature],
    curr_textured_rows: &[usize],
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
        let ncc = coarse_shift_ncc(
            prev_sigs,
            curr_sigs,
            curr_textured_rows,
            p_start,
            c_start,
            overlap,
            sig_count,
        );
        if ncc >= COARSE_NCC_CUTOFF {
            candidates.push((ncc, dy));
        }
    }
    if candidates.is_empty() {
        return None;
    }
    candidates.sort_by(|a, b| b.0.total_cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    candidates.truncate(TOP_CANDIDATES);

    let prev_src = RowSource::Frame {
        rgba: prev,
        row_bytes,
    };
    let curr_src = RowSource::Frame {
        rgba: curr,
        row_bytes,
    };
    let mut verified: Vec<VerifiedShift> = Vec::new();
    for (_, dy) in candidates {
        let overlap = active_h - dy;
        let (prev_y, curr_y, p_sig, c_sig) = match direction {
            ScrollDirection::Down => (active_top + dy, active_top, dy as usize, 0usize),
            ScrollDirection::Up => (active_top, active_top + dy, 0usize, dy as usize),
        };
        let check = fine_verify_rows(
            prev_src,
            curr_src,
            prev_y,
            curr_y,
            overlap,
            fine_xs,
            Some(prev_sigs),
            Some(curr_sigs),
            p_sig,
            c_sig,
        );
        if passes_fine_thresholds(&check) && beats_zero_baseline(&check, zero_check) {
            verified.push(VerifiedShift {
                ncc: check.effective_ncc,
                textured_good_ratio: check.textured_good_ratio,
                mad: check.mad,
                dy,
            });
        }
    }
    if verified.is_empty() {
        return None;
    }

    verified.sort_by(|a, b| {
        compare_verified_quality(
            a.ncc,
            a.textured_good_ratio,
            a.mad,
            b.ncc,
            b.textured_good_ratio,
            b.mad,
        )
        .then_with(|| a.dy.cmp(&b.dy))
    });
    let best = verified[0];
    // 在高质量等价带内优先取最小位移（最大重叠区，防止周期性重复元素跨屏误跳）。
    verified
        .into_iter()
        .filter(|v| v.ncc >= best.ncc - 0.015 && v.mad <= best.mad + 1.0)
        .min_by_key(|v| v.dy)
}

impl VerticalStitcher {
    fn match_frame_against_canvas(&self, curr: &[u8]) -> MatchOutcome {
        let (x_start, x_end) = active_x_range(self.width);
        if x_end <= x_start {
            return MatchOutcome::Static;
        }

        // 第 0 步：极低开销网格快筛，静止帧直接返回。
        if !prefilter_has_change(
            &self.last_frame,
            curr,
            self.frame_height,
            self.row_bytes,
            x_start,
            x_end,
        ) {
            return MatchOutcome::Static;
        }

        // 第 1 步：选出真正发生滚动的活跃列（自动排除固定侧边栏与滚动条带）。
        let fine_xs = select_active_columns(
            &self.last_frame,
            curr,
            self.frame_height,
            self.row_bytes,
            x_start,
            x_end,
        );
        if fine_xs.is_empty() {
            return MatchOutcome::Static;
        }

        match self.direction {
            None => self.match_initial_direction(curr, &fine_xs),
            Some(ScrollDirection::Down) => self.match_in_down_canvas(curr, &fine_xs),
            Some(ScrollDirection::Up) => self.match_in_up_canvas(curr, &fine_xs),
        }
    }

    fn match_initial_direction(&self, curr: &[u8], fine_xs: &[u32]) -> MatchOutcome {
        let vh = self.frame_height;
        let prev_src = RowSource::Frame {
            rgba: &self.last_frame,
            row_bytes: self.row_bytes,
        };
        let curr_src = RowSource::Frame {
            rgba: curr,
            row_bytes: self.row_bytes,
        };
        let (raw_top, raw_bottom) =
            detect_raw_static_margins(prev_src, prev_src, vh, curr, vh, self.row_bytes, fine_xs);
        let active_top = raw_top;
        let active_bottom = vh.saturating_sub(raw_bottom);
        let active_h = active_bottom.saturating_sub(active_top);

        let min_overlap = (active_h / 6).clamp(32, 110).min(active_h / 2);
        if active_h < MIN_SCROLL_STEP_PX.saturating_add(min_overlap) {
            return MatchOutcome::Static;
        }
        let max_dy = active_h - min_overlap;

        let sig_xs = subsample_columns(fine_xs, SIG_SAMPLES);
        let (prev_sigs, _) =
            compute_row_signatures(prev_src, active_top, active_h, &sig_xs, fine_xs);
        let (curr_sigs, curr_textured_rows) =
            compute_row_signatures(curr_src, active_top, active_h, &sig_xs, fine_xs);
        if curr_textured_rows.len() < FINE_MIN_TEXTURED_ROWS {
            return MatchOutcome::Static;
        }

        let zero_check = fine_verify_rows(
            prev_src,
            curr_src,
            active_top,
            active_top,
            active_h,
            fine_xs,
            Some(&prev_sigs),
            Some(&curr_sigs),
            0,
            0,
        );
        if zero_check.diff_ratio < PREFILTER_DIFF_RATIO_MIN
            && zero_check.mad < PREFILTER_MEAN_DIFF_MIN
        {
            return MatchOutcome::Static;
        }
        if !zero_check.has_vertical_texture {
            return MatchOutcome::Static;
        }

        let best_down = search_initial_direction_shift(
            &self.last_frame,
            curr,
            &prev_sigs,
            &curr_sigs,
            &curr_textured_rows,
            sig_xs.len(),
            self.row_bytes,
            active_top,
            active_h,
            max_dy,
            fine_xs,
            &zero_check,
            ScrollDirection::Down,
        );
        let best_up = search_initial_direction_shift(
            &self.last_frame,
            curr,
            &prev_sigs,
            &curr_sigs,
            &curr_textured_rows,
            sig_xs.len(),
            self.row_bytes,
            active_top,
            active_h,
            max_dy,
            fine_xs,
            &zero_check,
            ScrollDirection::Up,
        );

        let chosen = match (best_down, best_up) {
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
        };

        let (top_static, bottom_static) = refine_static_bars(
            prev_src,
            prev_src,
            vh,
            curr,
            vh,
            self.row_bytes,
            fine_xs,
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

    fn match_in_down_canvas(&self, curr: &[u8], fine_xs: &[u32]) -> MatchOutcome {
        let vh = self.frame_height;
        let total_h = self.total_height();
        let last_src = RowSource::Frame {
            rgba: &self.last_frame,
            row_bytes: self.row_bytes,
        };
        let canvas_src = RowSource::Canvas(self);
        let curr_src = RowSource::Frame {
            rgba: curr,
            row_bytes: self.row_bytes,
        };

        let (raw_top, raw_bottom) = detect_raw_static_margins(
            last_src,
            canvas_src,
            total_h,
            curr,
            vh,
            self.row_bytes,
            fine_xs,
        );
        let (curr_active_top, trim_bot) = clamp_combined_static_margins(
            raw_top,
            raw_bottom.max(self.last_bottom_bar).min(vh / 3),
            vh,
        );
        let curr_active_bottom = vh.saturating_sub(trim_bot);
        let active_h = curr_active_bottom.saturating_sub(curr_active_top);

        let min_overlap = (active_h / 6).clamp(32, 110).min(active_h / 2);
        if active_h < MIN_SCROLL_STEP_PX.saturating_add(min_overlap) {
            return MatchOutcome::Static;
        }
        let canvas_body_start = self.last_top_bar.min(total_h);
        let canvas_search_end = total_h.saturating_sub(trim_bot);
        if canvas_search_end < canvas_body_start.saturating_add(min_overlap) {
            return MatchOutcome::Static;
        }

        let sig_xs = subsample_columns(fine_xs, SIG_SAMPLES);
        let (curr_sigs, curr_textured_rows) =
            compute_row_signatures(curr_src, curr_active_top, active_h, &sig_xs, fine_xs);
        if curr_textured_rows.len() < FINE_MIN_TEXTURED_ROWS {
            return MatchOutcome::Static;
        }

        // 原位基线：比较 last_frame 与 curr 同活跃带，防静止/微抖误拼。
        let (last_sigs, _) =
            compute_row_signatures(last_src, curr_active_top, active_h, &sig_xs, fine_xs);
        let zero_check = fine_verify_rows(
            last_src,
            curr_src,
            curr_active_top,
            curr_active_top,
            active_h,
            fine_xs,
            Some(&last_sigs),
            Some(&curr_sigs),
            0,
            0,
        );
        if zero_check.diff_ratio < PREFILTER_DIFF_RATIO_MIN
            && zero_check.mad < PREFILTER_MEAN_DIFF_MIN
        {
            return MatchOutcome::Static;
        }
        if !zero_check.has_vertical_texture {
            return MatchOutcome::Static;
        }

        let max_canvas_y = canvas_search_end.saturating_sub(min_overlap);
        let edge_win_start = canvas_search_end
            .saturating_sub(vh.saturating_mul(2))
            .max(canvas_body_start);

        // 将画布底端 `min(total_h, 2 * vh)` 主边缘窗与 `viewport_pos ± vh` 回滚追踪窗统一合并考量：
        // 绝不能在尚未确认是否落回追踪窗内部前，就采信底端短重叠扩展，彻底杜绝深度回滚重复拼接！
        let merged_start = if let Some(vp) = self.viewport_pos {
            let vp_active_y = vp.saturating_add(curr_active_top);
            let vp_lo = vp_active_y.saturating_sub(vh).max(canvas_body_start);
            let vp_hi = vp_active_y.saturating_add(vh).min(max_canvas_y);
            if vp_hi.saturating_add(1) >= edge_win_start {
                // 两窗口重叠或紧邻：合并为单次连续搜索，零重复签名计算。
                edge_win_start.min(vp_lo)
            } else {
                edge_win_start
            }
        } else {
            edge_win_start
        };

        // 若追踪窗与主边缘窗分离（用户回滚超过 3 屏深），先验证追踪窗内是否命中画布内部！
        if let Some(vp) = self.viewport_pos {
            let vp_active_y = vp.saturating_add(curr_active_top);
            let vp_lo = vp_active_y.saturating_sub(vh).max(canvas_body_start);
            let vp_hi = vp_active_y
                .saturating_add(vh)
                .min(merged_start.saturating_sub(1))
                .min(max_canvas_y);
            if vp_lo <= vp_hi {
                let deep_end = vp_hi.saturating_add(active_h).min(canvas_search_end);
                if deep_end >= vp_lo.saturating_add(min_overlap)
                    && let Some(MatchOutcome::InsideCanvas { viewport_pos }) = self
                        .search_down_canvas_range(
                            curr_src,
                            &curr_sigs,
                            &curr_textured_rows,
                            &sig_xs,
                            fine_xs,
                            curr_active_top,
                            active_h,
                            vp_lo,
                            deep_end,
                            vp_hi,
                            &zero_check,
                        )
                {
                    return MatchOutcome::InsideCanvas { viewport_pos };
                }
            }
        }

        // 搜索合并后的画布底部滑动窗口（优先判定内部命中，无内部命中时才允许底端净新增扩展）。
        if let Some(outcome) = self.search_down_canvas_range(
            curr_src,
            &curr_sigs,
            &curr_textured_rows,
            &sig_xs,
            fine_xs,
            curr_active_top,
            active_h,
            merged_start,
            canvas_search_end,
            max_canvas_y,
            &zero_check,
        ) {
            return outcome;
        }

        // 3. 检测是否逆向向上滚过了首屏起点（不拼接且不误报 stalled_hint）。
        if self.is_reverse_past_down_top(
            curr_src,
            &curr_sigs,
            &curr_textured_rows,
            &sig_xs,
            fine_xs,
            curr_active_top,
            active_h,
            canvas_body_start,
            canvas_search_end,
            min_overlap,
        ) {
            return MatchOutcome::Rollback;
        }

        MatchOutcome::UnmatchedChange
    }

    #[allow(clippy::too_many_arguments)]
    fn search_down_canvas_range(
        &self,
        curr_src: RowSource<'_>,
        curr_sigs: &[RowSignature],
        curr_textured_rows: &[usize],
        sig_xs: &[u32],
        fine_xs: &[u32],
        curr_active_top: u32,
        active_h: u32,
        win_start: u32,
        win_end: u32,
        max_canvas_y: u32,
        zero_check: &FineCheck,
    ) -> Option<MatchOutcome> {
        if win_start > max_canvas_y || win_end <= win_start {
            return None;
        }
        let canvas_src = RowSource::Canvas(self);
        let canvas_rows = win_end - win_start;
        let (canvas_sigs, _) =
            compute_row_signatures(canvas_src, win_start, canvas_rows, sig_xs, fine_xs);
        let canvas_search_end = self
            .total_height()
            .saturating_sub(self.frame_height.saturating_sub(curr_active_top + active_h));

        let mut inside_cands: Vec<(f32, u32)> = Vec::new();
        let mut ext_cands: Vec<(f32, u32, u32)> = Vec::new();

        let (full_picked, full_picked_len) =
            pick_coarse_rows(curr_textured_rows, 0, active_h as usize);

        for canvas_y in win_start..=max_canvas_y {
            let overlap_u32 = canvas_search_end.saturating_sub(canvas_y).min(active_h);
            let net_new = canvas_y
                .saturating_add(active_h)
                .saturating_sub(canvas_search_end);
            let c_sig_start = (canvas_y - win_start) as usize;
            if c_sig_start + (overlap_u32 as usize) > canvas_sigs.len() {
                continue;
            }
            let ncc = if overlap_u32 == active_h {
                coarse_shift_ncc_with_rows(
                    &canvas_sigs,
                    curr_sigs,
                    c_sig_start,
                    0,
                    &full_picked[..full_picked_len],
                    sig_xs.len(),
                )
            } else {
                coarse_shift_ncc(
                    &canvas_sigs,
                    curr_sigs,
                    curr_textured_rows,
                    c_sig_start,
                    0,
                    overlap_u32 as usize,
                    sig_xs.len(),
                )
            };
            if ncc >= COARSE_NCC_CUTOFF {
                if net_new < MIN_SCROLL_STEP_PX {
                    inside_cands.push((ncc, canvas_y));
                } else {
                    ext_cands.push((ncc, canvas_y, net_new));
                }
            }
        }

        // 强制把当前视口追踪位置与 last_frame 位置纳入内部精验，确保静止/微抖零漏检。
        for anchor_y in [
            self.viewport_pos
                .map(|vp| vp.saturating_add(curr_active_top)),
            Some(canvas_search_end.saturating_sub(active_h)),
        ]
        .into_iter()
        .flatten()
        {
            if anchor_y >= win_start
                && anchor_y <= max_canvas_y
                && anchor_y.saturating_add(active_h) <= canvas_search_end
                && !inside_cands.iter().any(|&(_, y)| y == anchor_y)
            {
                inside_cands.push((0.0, anchor_y));
            }
        }

        inside_cands.sort_by(|a, b| b.0.total_cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
        inside_cands.truncate(TOP_CANDIDATES);
        ext_cands.sort_by(|a, b| b.0.total_cmp(&a.0).then_with(|| a.2.cmp(&b.2)));
        ext_cands.truncate(TOP_CANDIDATES);

        let mut best_inside: Option<VerifiedCanvasPos> = None;
        for (_, canvas_y) in inside_cands {
            let overlap = canvas_search_end.saturating_sub(canvas_y).min(active_h);
            let c_sig_start = (canvas_y - win_start) as usize;
            if c_sig_start + (overlap as usize) > canvas_sigs.len() {
                continue;
            }
            let check = fine_verify_rows(
                canvas_src,
                curr_src,
                canvas_y,
                curr_active_top,
                overlap,
                fine_xs,
                Some(&canvas_sigs),
                Some(curr_sigs),
                c_sig_start,
                0,
            );
            if passes_fine_thresholds(&check) {
                let cand = VerifiedCanvasPos {
                    ncc: check.effective_ncc,
                    textured_good_ratio: check.textured_good_ratio,
                    mad: check.mad,
                    canvas_y: canvas_y as i32,
                    net_new: 0,
                };
                if best_inside.is_none_or(|b| {
                    compare_verified_quality(
                        cand.ncc,
                        cand.textured_good_ratio,
                        cand.mad,
                        b.ncc,
                        b.textured_good_ratio,
                        b.mad,
                    )
                    .is_lt()
                }) {
                    best_inside = Some(cand);
                }
            }
        }

        let mut verified_ext: Vec<VerifiedCanvasPos> = Vec::new();
        for (_, canvas_y, net_new) in ext_cands {
            let overlap = active_h.saturating_sub(net_new);
            let c_sig_start = (canvas_y - win_start) as usize;
            if c_sig_start + (overlap as usize) > canvas_sigs.len() {
                continue;
            }
            let check = fine_verify_rows(
                canvas_src,
                curr_src,
                canvas_y,
                curr_active_top,
                overlap,
                fine_xs,
                Some(&canvas_sigs),
                Some(curr_sigs),
                c_sig_start,
                0,
            );
            if passes_fine_thresholds(&check) && beats_zero_baseline(&check, zero_check) {
                verified_ext.push(VerifiedCanvasPos {
                    ncc: check.effective_ncc,
                    textured_good_ratio: check.textured_good_ratio,
                    mad: check.mad,
                    canvas_y: canvas_y as i32,
                    net_new,
                });
            }
        }

        verified_ext.sort_by(|a, b| {
            compare_verified_quality(
                a.ncc,
                a.textured_good_ratio,
                a.mad,
                b.ncc,
                b.textured_good_ratio,
                b.mad,
            )
            .then_with(|| a.net_new.cmp(&b.net_new))
        });
        let best_ext = verified_ext.first().copied().and_then(|top| {
            verified_ext
                .into_iter()
                .filter(|v| v.ncc >= top.ncc - 0.015 && v.mad <= top.mad + 1.0)
                .min_by_key(|v| v.net_new)
        });

        // 防重复铁律：只要新帧精准落回已拼画布内部（整屏重叠且通过三重硬门槛），
        // 除非边缘扩展在像素精度上压倒性胜出（防重复模板卡片误锁内部），一律按 InsideCanvas 零拼接！
        if let Some(inside) = best_inside
            && !best_ext.is_some_and(|ext| ext_overwhelmingly_beats_inside(ext, inside))
        {
            let new_vp = (inside.canvas_y as u32).saturating_sub(curr_active_top);
            return Some(MatchOutcome::InsideCanvas {
                viewport_pos: new_vp,
            });
        }

        let ext = best_ext?;
        let last_src = RowSource::Frame {
            rgba: &self.last_frame,
            row_bytes: self.row_bytes,
        };
        let curr_slice = match curr_src {
            RowSource::Frame { rgba, .. } => rgba,
            RowSource::Canvas(_) => return None,
        };
        let (top_static, bottom_static) = refine_static_bars(
            last_src,
            canvas_src,
            self.total_height(),
            curr_slice,
            self.frame_height,
            self.row_bytes,
            fine_xs,
            ScrollDirection::Down,
            ext.net_new,
        );
        Some(MatchOutcome::Matched(ScrollMatch {
            direction: ScrollDirection::Down,
            top_static,
            bottom_static,
            dy: ext.net_new,
        }))
    }

    #[allow(clippy::too_many_arguments)]
    fn is_reverse_past_down_top(
        &self,
        curr_src: RowSource<'_>,
        curr_sigs: &[RowSignature],
        curr_textured_rows: &[usize],
        sig_xs: &[u32],
        fine_xs: &[u32],
        curr_active_top: u32,
        active_h: u32,
        canvas_body_start: u32,
        canvas_search_end: u32,
        min_overlap: u32,
    ) -> bool {
        let reverse_min_overlap = min_overlap.max(active_h / 4);
        let top_rows = canvas_search_end
            .saturating_sub(canvas_body_start)
            .min(active_h);
        if top_rows < reverse_min_overlap {
            return false;
        }
        let canvas_src = RowSource::Canvas(self);
        let (top_sigs, _) =
            compute_row_signatures(canvas_src, canvas_body_start, top_rows, sig_xs, fine_xs);
        let max_up = active_h.saturating_sub(reverse_min_overlap);
        let mut cands: Vec<(f32, u32)> = Vec::new();
        for up_dy in MIN_SCROLL_STEP_PX..=max_up {
            let overlap = active_h.saturating_sub(up_dy).min(top_rows);
            if overlap < reverse_min_overlap {
                continue;
            }
            let ncc = coarse_shift_ncc(
                &top_sigs,
                curr_sigs,
                curr_textured_rows,
                0,
                up_dy as usize,
                overlap as usize,
                sig_xs.len(),
            );
            if ncc >= COARSE_NCC_CUTOFF {
                cands.push((ncc, up_dy));
            }
        }
        cands.sort_by(|a, b| b.0.total_cmp(&a.0));
        cands.truncate(8);
        for (_, up_dy) in cands {
            let overlap = active_h.saturating_sub(up_dy).min(top_rows);
            let check = fine_verify_rows(
                canvas_src,
                curr_src,
                canvas_body_start,
                curr_active_top + up_dy,
                overlap,
                fine_xs,
                Some(&top_sigs),
                Some(curr_sigs),
                0,
                up_dy as usize,
            );
            if passes_fine_thresholds(&check) && check.full_ncc >= 0.90 {
                return true;
            }
        }
        false
    }

    fn match_in_up_canvas(&self, curr: &[u8], fine_xs: &[u32]) -> MatchOutcome {
        let vh = self.frame_height;
        let total_h = self.total_height();
        let last_src = RowSource::Frame {
            rgba: &self.last_frame,
            row_bytes: self.row_bytes,
        };
        let canvas_src = RowSource::Canvas(self);
        let curr_src = RowSource::Frame {
            rgba: curr,
            row_bytes: self.row_bytes,
        };

        let (raw_top, raw_bottom) =
            detect_raw_static_margins(canvas_src, last_src, vh, curr, vh, self.row_bytes, fine_xs);
        let (trim_top, curr_bottom_trim) = clamp_combined_static_margins(
            raw_top.max(self.last_top_bar).min(vh / 3),
            raw_bottom,
            vh,
        );
        let curr_active_top = trim_top;
        let curr_active_bottom = vh.saturating_sub(curr_bottom_trim);
        let active_h = curr_active_bottom.saturating_sub(curr_active_top);

        let min_overlap = (active_h / 6).clamp(32, 110).min(active_h / 2);
        if active_h < MIN_SCROLL_STEP_PX.saturating_add(min_overlap) {
            return MatchOutcome::Static;
        }
        let canvas_search_start = trim_top.min(total_h);
        let canvas_body_end = total_h.saturating_sub(self.last_bottom_bar);
        if canvas_body_end < canvas_search_start.saturating_add(min_overlap) {
            return MatchOutcome::Static;
        }

        let sig_xs = subsample_columns(fine_xs, SIG_SAMPLES);
        let (curr_sigs, curr_textured_rows) =
            compute_row_signatures(curr_src, curr_active_top, active_h, &sig_xs, fine_xs);
        if curr_textured_rows.len() < FINE_MIN_TEXTURED_ROWS {
            return MatchOutcome::Static;
        }

        let (last_sigs, _) =
            compute_row_signatures(last_src, curr_active_top, active_h, &sig_xs, fine_xs);
        let zero_check = fine_verify_rows(
            last_src,
            curr_src,
            curr_active_top,
            curr_active_top,
            active_h,
            fine_xs,
            Some(&last_sigs),
            Some(&curr_sigs),
            0,
            0,
        );
        if zero_check.diff_ratio < PREFILTER_DIFF_RATIO_MIN
            && zero_check.mad < PREFILTER_MEAN_DIFF_MIN
        {
            return MatchOutcome::Static;
        }
        if !zero_check.has_vertical_texture {
            return MatchOutcome::Static;
        }

        // 将画布顶端 `min(total_h, 2 * vh)` 主边缘窗与 `viewport_pos ± vh` 回滚追踪窗统一合并考量，
        // 绝不在尚未确认是否落回追踪窗内部前采信顶端短重叠扩展！
        let edge_win_end = canvas_search_start
            .saturating_add(vh.saturating_mul(2))
            .min(canvas_body_end);
        let merged_end = if let Some(vp_from_bottom) = self.viewport_pos {
            let vp_top_y = total_h.saturating_sub(vp_from_bottom);
            let vp_active_y = vp_top_y.saturating_add(curr_active_top);
            let vp_lo = vp_active_y.saturating_sub(vh).max(canvas_search_start);
            let vp_end = vp_active_y
                .saturating_add(vh)
                .saturating_add(active_h)
                .min(canvas_body_end);
            if vp_lo <= edge_win_end {
                edge_win_end.max(vp_end)
            } else {
                edge_win_end
            }
        } else {
            edge_win_end
        };

        // 若追踪窗与主边缘窗分离（用户向下回滚超过 3 屏深），先验证追踪窗内是否命中画布内部！
        if let Some(vp_from_bottom) = self.viewport_pos {
            let vp_top_y = total_h.saturating_sub(vp_from_bottom);
            let vp_active_y = vp_top_y.saturating_add(curr_active_top);
            let vp_lo = vp_active_y.saturating_sub(vh).max(canvas_search_start);
            let vp_end = vp_active_y
                .saturating_add(vh)
                .saturating_add(active_h)
                .min(canvas_body_end);
            if vp_lo > merged_end
                && vp_end >= vp_lo.saturating_add(min_overlap)
                && let Some(MatchOutcome::InsideCanvas { viewport_pos }) = self
                    .search_up_canvas_range(
                        curr_src,
                        &curr_sigs,
                        &curr_textured_rows,
                        &sig_xs,
                        fine_xs,
                        curr_active_top,
                        active_h,
                        vp_lo,
                        vp_end,
                        canvas_body_end,
                        min_overlap,
                        false,
                        &zero_check,
                    )
            {
                return MatchOutcome::InsideCanvas { viewport_pos };
            }
        }

        // 搜索合并后的画布顶部滑动窗口（优先判定内部命中，无内部命中时才允许顶端净新增前插）。
        if let Some(outcome) = self.search_up_canvas_range(
            curr_src,
            &curr_sigs,
            &curr_textured_rows,
            &sig_xs,
            fine_xs,
            curr_active_top,
            active_h,
            canvas_search_start,
            merged_end,
            canvas_body_end,
            min_overlap,
            true,
            &zero_check,
        ) {
            return outcome;
        }

        // 3. 检测是否逆向向下滚过了首屏底端（不拼接且不误报 stalled_hint）。
        if self.is_reverse_past_up_bottom(
            curr_src,
            &curr_sigs,
            &curr_textured_rows,
            &sig_xs,
            fine_xs,
            curr_active_top,
            active_h,
            canvas_search_start,
            canvas_body_end,
            min_overlap,
        ) {
            return MatchOutcome::Rollback;
        }

        MatchOutcome::UnmatchedChange
    }

    #[allow(clippy::too_many_arguments)]
    fn search_up_canvas_range(
        &self,
        curr_src: RowSource<'_>,
        curr_sigs: &[RowSignature],
        curr_textured_rows: &[usize],
        sig_xs: &[u32],
        fine_xs: &[u32],
        curr_active_top: u32,
        active_h: u32,
        win_start: u32,
        win_end: u32,
        canvas_body_end: u32,
        min_overlap: u32,
        allow_top_extension: bool,
        zero_check: &FineCheck,
    ) -> Option<MatchOutcome> {
        if win_end < win_start.saturating_add(min_overlap) {
            return None;
        }
        let canvas_src = RowSource::Canvas(self);
        let canvas_rows = win_end - win_start;
        let (canvas_sigs, _) =
            compute_row_signatures(canvas_src, win_start, canvas_rows, sig_xs, fine_xs);
        let total_h = self.total_height();

        let mut inside_cands: Vec<(f32, u32)> = Vec::new();
        let mut ext_cands: Vec<(f32, u32)> = Vec::new();

        // 内部候选：curr 活跃带落在画布 [win_start .. win_end] 内（零新增）。
        let max_inside_y = win_end
            .saturating_sub(active_h)
            .min(canvas_body_end.saturating_sub(min_overlap));
        if win_start <= max_inside_y {
            for canvas_y in win_start..=max_inside_y {
                let overlap_u32 = canvas_body_end.saturating_sub(canvas_y).min(active_h);
                if overlap_u32 < min_overlap {
                    continue;
                }
                let c_sig_start = (canvas_y - win_start) as usize;
                if c_sig_start + (overlap_u32 as usize) > canvas_sigs.len() {
                    continue;
                }
                let ncc = coarse_shift_ncc(
                    &canvas_sigs,
                    curr_sigs,
                    curr_textured_rows,
                    c_sig_start,
                    0,
                    overlap_u32 as usize,
                    sig_xs.len(),
                );
                if ncc >= COARSE_NCC_CUTOFF {
                    inside_cands.push((ncc, canvas_y));
                }
            }
        }
        // 也覆盖接近 win_end 尾部但仍在画布内的偏移（保证内部无漏检）。
        let tail_inside_lo = max_inside_y.saturating_add(1).max(win_start);
        let tail_inside_hi = win_end
            .saturating_sub(min_overlap)
            .min(canvas_body_end.saturating_sub(active_h));
        if tail_inside_lo <= tail_inside_hi {
            for canvas_y in tail_inside_lo..=tail_inside_hi {
                let overlap_u32 = win_end.saturating_sub(canvas_y).min(active_h);
                if overlap_u32 < min_overlap {
                    continue;
                }
                let c_sig_start = (canvas_y - win_start) as usize;
                let ncc = coarse_shift_ncc(
                    &canvas_sigs,
                    curr_sigs,
                    curr_textured_rows,
                    c_sig_start,
                    0,
                    overlap_u32 as usize,
                    sig_xs.len(),
                );
                if ncc >= COARSE_NCC_CUTOFF {
                    inside_cands.push((ncc, canvas_y));
                }
            }
        }

        // 强制将顶端原位与当前追踪视口纳入内部精验。
        let vp_anchor = self.viewport_pos.map(|from_bot| {
            total_h
                .saturating_sub(from_bot)
                .saturating_add(curr_active_top)
        });
        for anchor_y in [vp_anchor, Some(curr_active_top)].into_iter().flatten() {
            if anchor_y >= win_start
                && anchor_y.saturating_add(min_overlap) <= win_end
                && anchor_y.saturating_add(min_overlap) <= canvas_body_end
                && !inside_cands.iter().any(|&(_, y)| y == anchor_y)
            {
                inside_cands.push((0.0, anchor_y));
            }
        }

        // 顶端扩展候选：真正向上越过画布顶端边界（净新增 net_new >= MIN_SCROLL_STEP_PX）。
        if allow_top_extension {
            let max_dy = active_h.saturating_sub(min_overlap);
            for net_new in MIN_SCROLL_STEP_PX..=max_dy {
                let overlap_u32 = active_h.saturating_sub(net_new);
                if (overlap_u32 as usize) > canvas_sigs.len() {
                    continue;
                }
                let ncc = coarse_shift_ncc(
                    &canvas_sigs,
                    curr_sigs,
                    curr_textured_rows,
                    0,
                    net_new as usize,
                    overlap_u32 as usize,
                    sig_xs.len(),
                );
                if ncc >= COARSE_NCC_CUTOFF {
                    ext_cands.push((ncc, net_new));
                }
            }
        }

        inside_cands.sort_by(|a, b| b.0.total_cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
        inside_cands.truncate(TOP_CANDIDATES);
        ext_cands.sort_by(|a, b| b.0.total_cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
        ext_cands.truncate(TOP_CANDIDATES);

        let mut best_inside: Option<VerifiedCanvasPos> = None;
        for (_, canvas_y) in inside_cands {
            let overlap = win_end
                .min(canvas_body_end)
                .saturating_sub(canvas_y)
                .min(active_h);
            if overlap < min_overlap {
                continue;
            }
            let c_sig_start = (canvas_y - win_start) as usize;
            if c_sig_start + (overlap as usize) > canvas_sigs.len() {
                continue;
            }
            let check = fine_verify_rows(
                canvas_src,
                curr_src,
                canvas_y,
                curr_active_top,
                overlap,
                fine_xs,
                Some(&canvas_sigs),
                Some(curr_sigs),
                c_sig_start,
                0,
            );
            if passes_fine_thresholds(&check) {
                let cand = VerifiedCanvasPos {
                    ncc: check.effective_ncc,
                    textured_good_ratio: check.textured_good_ratio,
                    mad: check.mad,
                    canvas_y: canvas_y as i32,
                    net_new: 0,
                };
                if best_inside.is_none_or(|b| {
                    compare_verified_quality(
                        cand.ncc,
                        cand.textured_good_ratio,
                        cand.mad,
                        b.ncc,
                        b.textured_good_ratio,
                        b.mad,
                    )
                    .is_lt()
                }) {
                    best_inside = Some(cand);
                }
            }
        }

        let mut verified_ext: Vec<VerifiedCanvasPos> = Vec::new();
        for (_, net_new) in ext_cands {
            let overlap = active_h.saturating_sub(net_new);
            if (overlap as usize) > canvas_sigs.len() {
                continue;
            }
            let check = fine_verify_rows(
                canvas_src,
                curr_src,
                win_start,
                curr_active_top + net_new,
                overlap,
                fine_xs,
                Some(&canvas_sigs),
                Some(curr_sigs),
                0,
                net_new as usize,
            );
            if passes_fine_thresholds(&check) && beats_zero_baseline(&check, zero_check) {
                verified_ext.push(VerifiedCanvasPos {
                    ncc: check.effective_ncc,
                    textured_good_ratio: check.textured_good_ratio,
                    mad: check.mad,
                    canvas_y: (win_start as i32) - (net_new as i32),
                    net_new,
                });
            }
        }

        verified_ext.sort_by(|a, b| {
            compare_verified_quality(
                a.ncc,
                a.textured_good_ratio,
                a.mad,
                b.ncc,
                b.textured_good_ratio,
                b.mad,
            )
            .then_with(|| a.net_new.cmp(&b.net_new))
        });
        let best_ext = verified_ext.first().copied().and_then(|top| {
            verified_ext
                .into_iter()
                .filter(|v| v.ncc >= top.ncc - 0.015 && v.mad <= top.mad + 1.0)
                .min_by_key(|v| v.net_new)
        });

        // 防重复铁律：只要新帧精准落回已拼画布内部（整屏重叠且通过三重硬门槛），
        // 除非顶端扩展在像素精度上压倒性胜出（防重复模板卡片误锁内部），一律按 InsideCanvas 零前插！
        if let Some(inside) = best_inside
            && !best_ext.is_some_and(|ext| ext_overwhelmingly_beats_inside(ext, inside))
        {
            let top_y = (inside.canvas_y as u32).saturating_sub(curr_active_top);
            let vp_from_bottom = total_h.saturating_sub(top_y);
            return Some(MatchOutcome::InsideCanvas {
                viewport_pos: vp_from_bottom,
            });
        }

        let ext = best_ext?;
        let last_src = RowSource::Frame {
            rgba: &self.last_frame,
            row_bytes: self.row_bytes,
        };
        let curr_slice = match curr_src {
            RowSource::Frame { rgba, .. } => rgba,
            RowSource::Canvas(_) => return None,
        };
        let (top_static, bottom_static) = refine_static_bars(
            canvas_src,
            canvas_src,
            total_h,
            curr_slice,
            self.frame_height,
            self.row_bytes,
            fine_xs,
            ScrollDirection::Up,
            ext.net_new,
        );
        // Up 模式下 bottom_static 应参考 last_frame 与 curr 的底部静止行。
        let (_, bottom_static_from_last) = refine_static_bars(
            last_src,
            canvas_src,
            total_h,
            curr_slice,
            self.frame_height,
            self.row_bytes,
            fine_xs,
            ScrollDirection::Up,
            ext.net_new,
        );
        Some(MatchOutcome::Matched(ScrollMatch {
            direction: ScrollDirection::Up,
            top_static,
            bottom_static: bottom_static.min(bottom_static_from_last),
            dy: ext.net_new,
        }))
    }

    #[allow(clippy::too_many_arguments)]
    fn is_reverse_past_up_bottom(
        &self,
        curr_src: RowSource<'_>,
        curr_sigs: &[RowSignature],
        curr_textured_rows: &[usize],
        sig_xs: &[u32],
        fine_xs: &[u32],
        curr_active_top: u32,
        active_h: u32,
        canvas_search_start: u32,
        canvas_body_end: u32,
        min_overlap: u32,
    ) -> bool {
        let reverse_min_overlap = min_overlap.max(active_h / 4);
        let bot_start = canvas_body_end
            .saturating_sub(active_h)
            .max(canvas_search_start);
        let bot_rows = canvas_body_end.saturating_sub(bot_start);
        if bot_rows < reverse_min_overlap {
            return false;
        }
        let canvas_src = RowSource::Canvas(self);
        let (bot_sigs, _) =
            compute_row_signatures(canvas_src, bot_start, bot_rows, sig_xs, fine_xs);
        let max_down = active_h.saturating_sub(reverse_min_overlap);
        let mut cands: Vec<(f32, u32)> = Vec::new();
        for down_dy in MIN_SCROLL_STEP_PX..=max_down {
            let overlap = active_h.saturating_sub(down_dy).min(bot_rows);
            if overlap < reverse_min_overlap {
                continue;
            }
            let c_start = (bot_rows - overlap) as usize;
            let ncc = coarse_shift_ncc(
                &bot_sigs,
                curr_sigs,
                curr_textured_rows,
                c_start,
                0,
                overlap as usize,
                sig_xs.len(),
            );
            if ncc >= COARSE_NCC_CUTOFF {
                cands.push((ncc, down_dy));
            }
        }
        cands.sort_by(|a, b| b.0.total_cmp(&a.0));
        cands.truncate(8);
        for (_, down_dy) in cands {
            let overlap = active_h.saturating_sub(down_dy).min(bot_rows);
            let c_start = (bot_rows - overlap) as usize;
            let check = fine_verify_rows(
                canvas_src,
                curr_src,
                bot_start + (c_start as u32),
                curr_active_top,
                overlap,
                fine_xs,
                Some(&bot_sigs),
                Some(curr_sigs),
                c_start,
                0,
            );
            if passes_fine_thresholds(&check) && check.full_ncc >= 0.90 {
                return true;
            }
        }
        false
    }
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

    fn make_sparse_text_document(width: u32, doc_height: u32, bg: [u8; 3], fg: [u8; 3]) -> Vec<u8> {
        let row_bytes = (width as usize) * 4;
        let mut doc = vec![0u8; (doc_height as usize) * row_bytes];
        for y in 0..doc_height {
            for x in 0..width {
                let off = (y as usize) * row_bytes + (x as usize) * 4;
                doc[off..off + 3].copy_from_slice(&bg);
                doc[off + 3] = 255;
            }
            // 每 28px 仅绘 3px 细文字（~90% 纯白/纯暗留白）
            if y % 28 < 3 {
                let line_id = y / 28;
                let start_x = 28 + ((line_id * 23) % 72);
                let end_x = (start_x + 110 + ((line_id * 53) % 240)).min(width - 36);
                for x in start_x..end_x {
                    let hash = line_id
                        .wrapping_mul(2654435761)
                        .wrapping_add((x / 3).wrapping_mul(2246822519))
                        ^ (line_id.rotate_left(13));
                    if ((hash >> 16) & 1) == 0 {
                        let off = (y as usize) * row_bytes + (x as usize) * 4;
                        doc[off..off + 3].copy_from_slice(&fg);
                    }
                }
            }
        }
        doc
    }

    #[test]
    fn rejects_disjoint_sparse_light_and_dark_text_pages_without_false_match() {
        let width = 640u32;
        let vh = 400u32;
        let doc_h = 2000u32;

        for (bg, fg) in [
            ([255u8, 255, 255], [38u8, 38, 38]),
            ([26u8, 25, 23], [224u8, 220, 212]),
        ] {
            let doc = make_sparse_text_document(width, doc_h, bg, fg);
            let f0 = capture_viewport(&doc, width, vh, 0, 0, 0, None);
            let f_disjoint = capture_viewport(&doc, width, vh, 980, 0, 0, None);
            let f_real_next = capture_viewport(&doc, width, vh, 140, 0, 0, None);
            let f_disjoint_after_lock = capture_viewport(&doc, width, vh, 1300, 0, 0, None);

            // 1. 首屏未锁方向：喂完全不重叠的稀疏文字页必须被 NCC + 纹理行校验彻底拒绝，
            //    绝不能靠 90% 空白行稀释误差误拼，且连续 3 帧应准确上报 stalled_hint！
            let mut stitcher = VerticalStitcher::new(width, vh, f0).unwrap();
            for step in 0..3 {
                assert_eq!(
                    stitcher.push_frame(&f_disjoint).unwrap(),
                    StitchStepOutcome::NoChange,
                    "disjoint sparse frame must never false-match at step {step}"
                );
            }
            assert_eq!(stitcher.total_height(), vh);
            assert_eq!(stitcher.direction(), None);
            assert!(
                stitcher.stalled_hint(),
                "disjoint sparse frames should trigger UnmatchedChange -> stalled_hint"
            );

            // 2. 喂入真正重叠的一屏后立即正确拼接并清零 stalled_hint
            assert_eq!(
                stitcher.push_frame(&f_real_next).unwrap(),
                StitchStepOutcome::Appended {
                    dy: 140,
                    total_height: vh + 140,
                    segments: 2,
                }
            );
            assert!(!stitcher.stalled_hint());

            // 3. 锁定 Down 方向后再次喂入不重叠稀疏页，同样 0 误拼并触发 stalled_hint
            for step in 0..3 {
                let diag = stitcher.match_frame_against_canvas(&f_disjoint_after_lock);
                assert!(
                    matches!(diag, MatchOutcome::UnmatchedChange),
                    "expected UnmatchedChange at step {step}, got {diag:?}"
                );
                assert_eq!(
                    stitcher.push_frame(&f_disjoint_after_lock).unwrap(),
                    StitchStepOutcome::NoChange,
                    "locked-direction disjoint sparse frame must never false-match at step {step}"
                );
            }
            assert_eq!(stitcher.total_height(), vh + 140);
            assert!(stitcher.stalled_hint());
        }
    }

    #[test]
    fn downward_back_and_forth_10_times_produces_exact_zero_duplicate_bytes() {
        // 铁证：0 → 200 → 400 → 600 → 350 → 150 → 300 → 550 → 600 → 800 → 650 → 950
        // 全程来回上下滚动 10+ 次，最终成品像素必须与真实长文档 [0 .. 950 + H] 逐字节 100% 一致！
        let width = 360u32;
        let vh = 300u32;
        let doc = make_synthetic_document(width, 1600);
        let row_bytes = (width as usize) * 4;

        let seq: &[(u32, Option<u32>)] = &[
            (200, Some(200)),
            (400, Some(200)),
            (600, Some(200)),
            (350, None),
            (150, None),
            (300, None),
            (550, None),
            (600, None),
            (800, Some(200)),
            (650, None),
            (950, Some(150)),
        ];

        // 场景 A：无固定栏纯正文
        let mut stitcher =
            VerticalStitcher::new(width, vh, capture_viewport(&doc, width, vh, 0, 0, 0, None))
                .unwrap();
        let mut expected_max_scroll = 0u32;
        for &(scroll_y, expected_dy) in seq {
            let frame = capture_viewport(&doc, width, vh, scroll_y, 0, 0, None);
            let outcome = stitcher.push_frame(&frame).unwrap();
            match expected_dy {
                Some(dy) => {
                    expected_max_scroll += dy;
                    assert_eq!(
                        outcome,
                        StitchStepOutcome::Appended {
                            dy,
                            total_height: vh + expected_max_scroll,
                            segments: stitcher.segment_count(),
                        },
                        "expected append dy={dy} at scroll_y={scroll_y}"
                    );
                }
                None => {
                    assert_eq!(
                        outcome,
                        StitchStepOutcome::NoChange,
                        "rollback/re-scroll inside canvas at scroll_y={scroll_y} must not duplicate"
                    );
                }
            }
            assert!(
                !stitcher.stalled_hint(),
                "back-and-forth inside canvas should never trigger stalled_hint at scroll_y={scroll_y}"
            );
        }
        let (out_w, out_h, out_rgba) = stitcher.finalize_rgba();
        assert_eq!((out_w, out_h), (width, vh + 950));
        assert_eq!(out_rgba, doc[..(out_h as usize) * row_bytes]);

        // 场景 B：带吸顶栏 30px + 吸底栏 22px + 右侧移动滚动条，同样 0 重复、逐字节精确一致
        let sticky_top = 30u32;
        let sticky_bottom = 22u32;
        let make_sticky = |y: u32| {
            capture_viewport(
                &doc,
                width,
                vh,
                y,
                sticky_top,
                sticky_bottom,
                Some(sticky_top + (y / 8).min(180)),
            )
        };
        let mut sticky_stitcher = VerticalStitcher::new(width, vh, make_sticky(0)).unwrap();
        let mut expected_max_sticky = 0u32;
        for &(scroll_y, expected_dy) in seq {
            let outcome = sticky_stitcher.push_frame(&make_sticky(scroll_y)).unwrap();
            match expected_dy {
                Some(dy) => {
                    expected_max_sticky += dy;
                    assert_eq!(
                        outcome,
                        StitchStepOutcome::Appended {
                            dy,
                            total_height: vh + expected_max_sticky,
                            segments: sticky_stitcher.segment_count(),
                        },
                        "sticky expected append dy={dy} at scroll_y={scroll_y}"
                    );
                }
                None => {
                    assert_eq!(
                        outcome,
                        StitchStepOutcome::NoChange,
                        "sticky rollback at scroll_y={scroll_y} must not duplicate"
                    );
                }
            }
            assert!(!sticky_stitcher.stalled_hint());
        }
        let (_, sticky_out_h, sticky_rgba) = sticky_stitcher.finalize_rgba();
        assert_eq!(sticky_out_h, vh + 950);
        let check_len = ((width - 16) as usize) * 4;
        let body_h = sticky_out_h - sticky_top - sticky_bottom;
        for r in 0..body_h {
            let out_off = ((sticky_top + r) as usize) * row_bytes;
            let doc_off = (r as usize) * row_bytes;
            assert_eq!(
                &sticky_rgba[out_off..out_off + check_len],
                &doc[doc_off..doc_off + check_len],
                "sticky downward back-and-forth mismatch at body row {r}"
            );
        }
    }

    #[test]
    fn upward_back_and_forth_scrolling_produces_exact_zero_duplicate_bytes() {
        // 铁证：聊天窗从底向上 1000 → 800 → 600 → 850 → 700 → 400 → 550 → 200
        // 最终成品与真实长文档 [200 .. 1000 + H] 逐字节 100% 精确一致！
        let width = 360u32;
        let vh = 300u32;
        let doc = make_synthetic_document(width, 1600);
        let row_bytes = (width as usize) * 4;

        let seq: &[(u32, Option<u32>)] = &[
            (800, Some(200)),
            (600, Some(200)),
            (850, None),
            (700, None),
            (400, Some(200)),
            (550, None),
            (200, Some(200)),
        ];

        let mut stitcher = VerticalStitcher::new(
            width,
            vh,
            capture_viewport(&doc, width, vh, 1000, 0, 0, None),
        )
        .unwrap();
        let mut expected_total = vh;
        for &(scroll_y, expected_dy) in seq {
            let frame = capture_viewport(&doc, width, vh, scroll_y, 0, 0, None);
            let outcome = stitcher.push_frame(&frame).unwrap();
            match expected_dy {
                Some(dy) => {
                    expected_total += dy;
                    assert_eq!(
                        outcome,
                        StitchStepOutcome::Appended {
                            dy,
                            total_height: expected_total,
                            segments: stitcher.segment_count(),
                        },
                        "upward expected prepend dy={dy} at scroll_y={scroll_y}"
                    );
                }
                None => {
                    assert_eq!(
                        outcome,
                        StitchStepOutcome::NoChange,
                        "upward rollback inside canvas at scroll_y={scroll_y} must not duplicate"
                    );
                }
            }
            assert!(!stitcher.stalled_hint());
        }
        assert_eq!(stitcher.direction(), Some(ScrollDirection::Up));
        let (out_w, out_h, out_rgba) = stitcher.finalize_rgba();
        assert_eq!((out_w, out_h), (width, vh + 800));
        let expected_start = 200usize * row_bytes;
        let expected_end = (1000usize + vh as usize) * row_bytes;
        assert_eq!(out_rgba, doc[expected_start..expected_end]);
    }

    #[test]
    fn fast_scroll_stalled_hint_recovers_inside_canvas_window_and_continues_zero_duplicate() {
        // 先拼 0 → 200 → 400 -> 滚太快跳到 1100 触发 stalled_hint -> 往回滚入画布内部 280 自动清零
        // -> 再向下滚到 560 精准续拼 dy=160，成品逐字节与 [0 .. 560 + H] 100% 一致！
        let width = 360u32;
        let vh = 280u32;
        let doc = make_synthetic_document(width, 1600);
        let row_bytes = (width as usize) * 4;
        let frame = |y: u32| capture_viewport(&doc, width, vh, y, 0, 0, None);

        let mut stitcher = VerticalStitcher::new(width, vh, frame(0)).unwrap();
        assert_eq!(
            stitcher.push_frame(&frame(200)).unwrap(),
            StitchStepOutcome::Appended {
                dy: 200,
                total_height: vh + 200,
                segments: 2,
            }
        );
        assert_eq!(
            stitcher.push_frame(&frame(400)).unwrap(),
            StitchStepOutcome::Appended {
                dy: 200,
                total_height: vh + 400,
                segments: 3,
            }
        );

        // 滚太快跨过整屏到 1100 -> 连续 3 帧触发 stalled_hint，不拼任何垃圾像素
        let fast = frame(1100);
        for _ in 0..3 {
            assert_eq!(
                stitcher.push_frame(&fast).unwrap(),
                StitchStepOutcome::NoChange
            );
        }
        assert!(stitcher.stalled_hint());
        assert_eq!(stitcher.total_height(), vh + 400);

        // 往回滚回画布窗口内 280 -> 精准命中画布内部，立即清零 stalled_hint 且 0 重复拼接
        assert_eq!(
            stitcher.push_frame(&frame(280)).unwrap(),
            StitchStepOutcome::NoChange
        );
        assert!(!stitcher.stalled_hint());
        assert_eq!(stitcher.total_height(), vh + 400);

        // 再次向下滚过底端到 560 -> 仅追加净新增 160px，零重复、零错位
        assert_eq!(
            stitcher.push_frame(&frame(560)).unwrap(),
            StitchStepOutcome::Appended {
                dy: 160,
                total_height: vh + 560,
                segments: 4,
            }
        );
        assert!(!stitcher.stalled_hint());

        let (out_w, out_h, out_rgba) = stitcher.finalize_rgba();
        assert_eq!((out_w, out_h), (width, vh + 560));
        assert_eq!(out_rgba, doc[..(out_h as usize) * row_bytes]);
    }
}
