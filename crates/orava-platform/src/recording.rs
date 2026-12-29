//! 跨平台选区录屏抽象与纯 Rust 流式 `gifski` 编码器。
//!
//! - 所有平台均完整编译并可运行纯函数与 `GifskiEncoder` 单元测试；
//! - Windows 平台使用 `Windows.Graphics.Capture` + Direct3D11 硬件抓帧（失败时优雅降级至 GDI `BitBlt`）；
//! - 非 Windows 平台启动会话返回 `Err(PlatformError::Unsupported)`；
//! - 编码器通过 [`FrameEncoder`] trait 抽象，第一期内置 [`GifskiEncoder`]，清晰预留后续外部 FFmpeg 扩展插槽（[`EncoderKind::FfmpegExternal`]）。

use std::fs::{self, File, OpenOptions};
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::mpsc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use gifski::collector::{ImgVec, RGBA8};
use gifski::progress::ProgressReporter;
use orava_core::PlatformError;

use crate::screenshot::ScreenRect;

/// 单次录屏最长活跃录制时长（秒），超时由引擎自动安全停止。
pub const MAX_RECORD_DURATION_SECS: u32 = 60;
/// 输出视频/动图最小宽高（像素，偶数）。
pub const MIN_RECORD_DIM: u32 = 16;
/// 输出视频/动图最大宽高（像素，偶数）。
pub const MAX_RECORD_DIM: u32 = 4096;
/// `gifski` 默认编码质量（1..=100），兼顾桌面文字锐利度与文件体积。
pub const DEFAULT_GIF_QUALITY: u8 = 90;

static TEMP_FILE_SEQ: AtomicU64 = AtomicU64::new(1);

/// 录屏帧率档位。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RecordFps {
    Fps10 = 10,
    #[default]
    Fps12 = 12,
    Fps15 = 15,
}

impl RecordFps {
    pub const fn as_u8(self) -> u8 {
        self as u8
    }

    pub const fn from_u8(fps: u8) -> Self {
        match fps {
            10 => Self::Fps10,
            15 => Self::Fps15,
            _ => Self::Fps12,
        }
    }

    /// 帧间隔毫秒数（用于显示与粗粒度等待）。
    pub const fn frame_interval_ms(self) -> u64 {
        match self {
            Self::Fps10 => 100,
            Self::Fps12 => 83,
            Self::Fps15 => 67,
        }
    }

    /// 精确帧间隔时长。
    pub fn frame_interval(self) -> Duration {
        Duration::from_secs_f64(1.0 / f64::from(self.as_u8()))
    }
}

/// 录屏输出缩放比例档位。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RecordScale {
    #[default]
    Full100 = 100,
    Compact75 = 75,
}

impl RecordScale {
    pub const fn as_u8(self) -> u8 {
        self as u8
    }

    pub const fn from_u8(pct: u8) -> Self {
        match pct {
            75 => Self::Compact75,
            _ => Self::Full100,
        }
    }
}

/// 录屏编码器槽位：第一期内置纯 Rust `Gifski`，预留按需下载外部 FFmpeg 扩展位。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum EncoderKind {
    #[default]
    Gifski,
    /// 后续按需下载外部 FFmpeg 后接入 MP4 / WebM 编码。
    FfmpegExternal,
}

/// 录屏会话配置。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecordConfig {
    pub region: ScreenRect,
    pub fps: RecordFps,
    pub scale: RecordScale,
    pub capture_cursor: bool,
    pub max_duration_secs: u32,
    pub output_path: PathBuf,
}

/// 录制中 / 编码中实时状态快照。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RecordSnapshot {
    pub elapsed_ms: u64,
    pub frames: u32,
    pub paused: bool,
    pub estimated_bytes: u64,
    pub encoding_progress: Option<f32>,
}

/// 录屏成品信息。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecordOutput {
    pub path: PathBuf,
    pub width: u32,
    pub height: u32,
    pub duration_ms: u64,
    pub frames: u32,
    pub bytes: u64,
}

/// 帧流编码器抽象：支持纯 Rust [`GifskiEncoder`] 以及后续外部 `FfmpegExternalEncoder` 扩展。
pub trait FrameEncoder: Send {
    /// 推入一帧紧凑 RGBA 像素（长度必须等于 `width * height * 4`）与活跃秒级时间戳。
    fn push_frame(&mut self, rgba: Vec<u8>, timestamp_secs: f64) -> Result<(), PlatformError>;

    /// 当前已编码落盘的近似字节数（用于实时体积展示）。
    fn written_bytes(&self) -> u64 {
        0
    }

    /// 结束帧流并完成最终封装落盘，过程中按单调递增的 `0.0..=1.0` 回调进度。
    fn finish(
        self: Box<Self>,
        on_progress: &mut dyn FnMut(f32),
    ) -> Result<RecordOutput, PlatformError>;

    /// 取消编码并清理全部临时文件。
    fn cancel(self: Box<Self>) {
        drop(self);
    }
}

struct GifskiProgressBridge {
    cancelled: Arc<AtomicBool>,
    abort: Arc<AtomicBool>,
    written_frames: Arc<AtomicU32>,
    written_bytes: Arc<AtomicU64>,
    progress_tx: mpsc::Sender<u32>,
}

impl ProgressReporter for GifskiProgressBridge {
    fn increase(&mut self) -> bool {
        if self.abort.load(Ordering::Acquire) || self.cancelled.load(Ordering::Acquire) {
            return false;
        }
        let done = self.written_frames.fetch_add(1, Ordering::AcqRel) + 1;
        let _ = self.progress_tx.send(done);
        !self.abort.load(Ordering::Acquire)
    }

    fn written_bytes(&mut self, current_file_size_in_bytes: u64) {
        self.written_bytes
            .store(current_file_size_in_bytes, Ordering::Release);
    }

    fn error(&mut self, message: String) {
        tracing::warn!(%message, "gifski encoder reported warning");
    }
}

fn create_atomic_temp_file(output_path: &Path) -> Result<(PathBuf, File), PlatformError> {
    let parent = output_path.parent().ok_or_else(|| {
        PlatformError::WriteFailed("recording output path has no parent directory".to_owned())
    })?;
    fs::create_dir_all(parent).map_err(|e| {
        PlatformError::WriteFailed(format!("failed to create recording directory: {e}"))
    })?;

    let stem = output_path
        .file_stem()
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty())
        .unwrap_or("orava-recording");
    let pid = std::process::id();

    for _ in 0..32 {
        let seq = TEMP_FILE_SEQ.fetch_add(1, Ordering::Relaxed);
        let candidate = parent.join(format!(".{stem}.orava-tmp-{pid}-{seq}.gif"));
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&candidate)
        {
            Ok(file) => return Ok((candidate, file)),
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(err) => {
                return Err(PlatformError::WriteFailed(format!(
                    "failed to create temp recording file: {err}"
                )));
            }
        }
    }

    Err(PlatformError::WriteFailed(
        "exhausted attempts to allocate temporary GIF file".to_owned(),
    ))
}

/// 纯 Rust 流式双线程 `gifski` 编码器：
/// 构造时即启动后台写入线程，逐帧推送边压缩边写入临时文件，避免未压缩帧堆积在内存中；
/// 完成时刷新并原子 rename 至最终路径，取消或异常丢弃时自动删除临时文件。
pub struct GifskiEncoder {
    output_path: PathBuf,
    tmp_path: PathBuf,
    width: u32,
    height: u32,
    collector: Option<gifski::Collector>,
    writer_handle: Option<JoinHandle<Result<(), String>>>,
    progress_rx: mpsc::Receiver<u32>,
    cancelled: Arc<AtomicBool>,
    abort: Arc<AtomicBool>,
    written_frames: Arc<AtomicU32>,
    written_bytes: Arc<AtomicU64>,
    frames: u32,
    first_ts_secs: Option<f64>,
    last_pts_secs: f64,
    finished: bool,
}

impl GifskiEncoder {
    pub fn new(
        output_path: PathBuf,
        width: u32,
        height: u32,
        quality: u8,
    ) -> Result<Self, PlatformError> {
        Self::with_cancel(output_path, width, height, quality, Arc::default())
    }

    pub(crate) fn with_cancel(
        output_path: PathBuf,
        width: u32,
        height: u32,
        quality: u8,
        cancelled: Arc<AtomicBool>,
    ) -> Result<Self, PlatformError> {
        if !(MIN_RECORD_DIM..=MAX_RECORD_DIM).contains(&width)
            || !(MIN_RECORD_DIM..=MAX_RECORD_DIM).contains(&height)
        {
            return Err(PlatformError::WriteFailed(format!(
                "invalid GIF dimensions: {width}x{height}"
            )));
        }

        let (tmp_path, tmp_file) = create_atomic_temp_file(&output_path)?;
        let settings = gifski::Settings {
            width: Some(width),
            height: Some(height),
            quality: quality.clamp(50, 100),
            fast: false,
            repeat: gifski::Repeat::Infinite,
        };
        let (collector, writer) = match gifski::new(settings) {
            Ok(pair) => pair,
            Err(err) => {
                drop(tmp_file);
                let _ = fs::remove_file(&tmp_path);
                return Err(PlatformError::WriteFailed(format!(
                    "failed to initialize gifski: {err}"
                )));
            }
        };

        let abort = Arc::new(AtomicBool::new(false));
        let written_frames = Arc::new(AtomicU32::new(0));
        let written_bytes = Arc::new(AtomicU64::new(0));
        let (progress_tx, progress_rx) = mpsc::channel();

        let mut reporter = GifskiProgressBridge {
            cancelled: cancelled.clone(),
            abort: Arc::clone(&abort),
            written_frames: Arc::clone(&written_frames),
            written_bytes: Arc::clone(&written_bytes),
            progress_tx,
        };

        let writer_handle = match thread::Builder::new()
            .name("orava-gifski-writer".to_owned())
            .spawn(move || {
                let mut buffered = BufWriter::new(tmp_file);
                writer
                    .write(&mut buffered, &mut reporter)
                    .map_err(|e| e.to_string())?;
                buffered.flush().map_err(|e| e.to_string())?;
                Ok(())
            }) {
            Ok(handle) => handle,
            Err(err) => {
                drop(collector);
                let _ = fs::remove_file(&tmp_path);
                return Err(PlatformError::WriteFailed(format!(
                    "failed to spawn gifski writer thread: {err}"
                )));
            }
        };

        Ok(Self {
            output_path,
            tmp_path,
            width,
            height,
            collector: Some(collector),
            writer_handle: Some(writer_handle),
            progress_rx,
            cancelled,
            abort,
            written_frames,
            written_bytes,
            frames: 0,
            first_ts_secs: None,
            last_pts_secs: 0.0,
            finished: false,
        })
    }

    /// 返回当前临时文件路径（用于测试验证取消后零残留）。
    pub fn temp_path(&self) -> &Path {
        &self.tmp_path
    }

    fn shutdown_and_cleanup(&mut self) {
        self.abort.store(true, Ordering::Release);
        drop(self.collector.take());
        if let Some(handle) = self.writer_handle.take() {
            let _ = handle.join();
        }
        if let Err(error) = fs::remove_file(&self.tmp_path) {
            tracing::warn!(kind=?error.kind(),"failed to remove temporary recording");
        }
    }
}

impl FrameEncoder for GifskiEncoder {
    fn push_frame(&mut self, rgba: Vec<u8>, timestamp_secs: f64) -> Result<(), PlatformError> {
        if !timestamp_secs.is_finite() || timestamp_secs < 0. {
            return Err(PlatformError::WriteFailed("invalid frame timestamp".into()));
        }
        let expected_len = (self.width as usize)
            .checked_mul(self.height as usize)
            .and_then(|px| px.checked_mul(4))
            .ok_or_else(|| PlatformError::WriteFailed("frame buffer overflow".to_owned()))?;
        if rgba.len() != expected_len {
            return Err(PlatformError::WriteFailed(format!(
                "frame size mismatch: expected {expected_len} bytes, got {}",
                rgba.len()
            )));
        }

        let collector = self
            .collector
            .as_ref()
            .ok_or_else(|| PlatformError::WriteFailed("encoder already closed".to_owned()))?;

        // 将首帧时间戳归一化为 0.0，避免 gifski 把首帧非零 PTS 当作全局偏移；
        // 后续帧严格保证单调递增（最小间隔 10ms，即 GIF 1/100s 精度单位）。
        let pts = if self.frames == 0 {
            self.first_ts_secs = Some(timestamp_secs);
            0.0
        } else {
            let base = self.first_ts_secs.unwrap_or(0.0);
            let rel = (timestamp_secs - base).max(0.0);
            rel.max(self.last_pts_secs + 0.01)
        };

        let mut pixels = Vec::with_capacity((self.width as usize) * (self.height as usize));
        for &[r, g, b, a] in rgba.as_chunks::<4>().0 {
            pixels.push(RGBA8::new(r, g, b, a));
        }
        let img = ImgVec::new(pixels, self.width as usize, self.height as usize);
        let frame_index = self.frames as usize;

        collector
            .add_frame_rgba(frame_index, img, pts)
            .map_err(|err| {
                PlatformError::WriteFailed(format!("gifski failed to accept frame: {err}"))
            })?;

        self.frames = self.frames.saturating_add(1);
        self.last_pts_secs = pts;
        Ok(())
    }

    fn written_bytes(&self) -> u64 {
        self.written_bytes.load(Ordering::Acquire)
    }

    fn finish(
        mut self: Box<Self>,
        on_progress: &mut dyn FnMut(f32),
    ) -> Result<RecordOutput, PlatformError> {
        if self.frames == 0 {
            return Err(PlatformError::WriteFailed(
                "no frames were captured".to_owned(),
            ));
        }

        let total = self.frames.max(1);
        let mut last_emitted: f32 = 0.0;

        let already_done = self.written_frames.load(Ordering::Acquire);
        if already_done > 0 && already_done < total {
            let p = (already_done as f32 / total as f32).clamp(0.0, 1.0);
            on_progress(p);
            last_emitted = p;
        }

        // 关闭 Collector 通道，驱动后台 Writer 刷新 denoiser 管线并收尾输出。
        drop(self.collector.take());

        while let Ok(done) = self.progress_rx.recv() {
            let p = (done as f32 / total as f32).clamp(0.0, 1.0);
            if p > last_emitted && done < total {
                on_progress(p);
                last_emitted = p;
            }
        }

        let join_res = self
            .writer_handle
            .take()
            .ok_or_else(|| PlatformError::WriteFailed("writer thread missing".to_owned()))?
            .join();

        match join_res {
            Ok(Ok(())) => {}
            Ok(Err(err)) => {
                return Err(PlatformError::WriteFailed(format!(
                    "gifski encoding failed: {err}"
                )));
            }
            Err(_) => {
                return Err(PlatformError::WriteFailed(
                    "gifski writer thread panicked".to_owned(),
                ));
            }
        }

        if self.cancelled.load(Ordering::Acquire) {
            return Err(PlatformError::WriteFailed("recording cancelled".into()));
        }
        if let Err(err) = publish_gif(&self.tmp_path, &self.output_path) {
            return Err(PlatformError::WriteFailed(format!(
                "failed to atomically move GIF to output path: {err}"
            )));
        }
        self.finished = true;

        let bytes = fs::metadata(&self.output_path)
            .map(|m| m.len())
            .unwrap_or_else(|_| self.written_bytes.load(Ordering::Acquire));

        if last_emitted < 1.0 {
            on_progress(1.0);
        }

        let duration_ms = ((self.last_pts_secs * 1000.0).round() as u64).max(20);
        Ok(RecordOutput {
            path: self.output_path.clone(),
            width: self.width,
            height: self.height,
            duration_ms,
            frames: self.frames,
            bytes,
        })
    }
}

// 最终文件名在录制开始时分配，提交时不能覆盖期间出现的同名文件。
fn publish_gif(tmp: &Path, output: &Path) -> std::io::Result<()> {
    #[cfg(windows)]
    {
        crate::windows::recording::rename_new(tmp, output)
    }
    #[cfg(not(windows))]
    {
        fs::hard_link(tmp, output)?;
        fs::remove_file(tmp)
    }
}

impl Drop for GifskiEncoder {
    fn drop(&mut self) {
        if !self.finished {
            self.shutdown_and_cleanup();
        }
    }
}

/// 纯函数：根据选区原始宽高与缩放比例计算最终输出宽高。
/// 结果始终为偶数并钳位于 `[MIN_RECORD_DIM, MAX_RECORD_DIM]`，避免奇数尺寸导致下游兼容性问题。
pub fn compute_scaled_dimensions(width: u32, height: u32, scale: RecordScale) -> (u32, u32) {
    let pct = u64::from(scale.as_u8());
    let scale_dim = |d: u32| -> u32 {
        let raw = ((u64::from(d) * pct) + 50) / 100;
        let clamped = raw.clamp(u64::from(MIN_RECORD_DIM), u64::from(MAX_RECORD_DIM)) as u32;
        let even = clamped & !1;
        even.max(MIN_RECORD_DIM)
    };
    (scale_dim(width), scale_dim(height))
}

/// 纯函数：估算当前录制体积（优先返回编码器真实已写入字节，前几帧尚在管线缓冲时给出平滑估算）。
pub fn estimate_gif_bytes(written_bytes: u64, frames: u32, width: u32, height: u32) -> u64 {
    if written_bytes > 0 {
        return written_bytes;
    }
    if frames == 0 {
        return 0;
    }
    let per_frame_est = (u64::from(width) * u64::from(height) / 24).clamp(512, 256 * 1024);
    per_frame_est.saturating_mul(u64::from(frames))
}

/// 纯函数：将全局物理选区映射到目标显示器内的相对裁剪坐标，并钳位于实际表面纹理尺寸内。
/// 完整支持多屏负坐标与异 DPI 物理矩形。
pub fn clamp_region_to_monitor(
    region: ScreenRect,
    monitor_rect: ScreenRect,
    surface_width: u32,
    surface_height: u32,
) -> Option<(u32, u32, u32, u32)> {
    if surface_width == 0 || surface_height == 0 || region.width == 0 || region.height == 0 {
        return None;
    }
    let reg_left = i64::from(region.x);
    let reg_top = i64::from(region.y);
    let reg_right = reg_left + i64::from(region.width);
    let reg_bottom = reg_top + i64::from(region.height);

    let mon_left = i64::from(monitor_rect.x);
    let mon_top = i64::from(monitor_rect.y);
    let mon_right = mon_left + i64::from(monitor_rect.width);
    let mon_bottom = mon_top + i64::from(monitor_rect.height);

    let inter_left = reg_left.max(mon_left);
    let inter_top = reg_top.max(mon_top);
    let inter_right = reg_right.min(mon_right);
    let inter_bottom = reg_bottom.min(mon_bottom);

    if inter_right <= inter_left || inter_bottom <= inter_top {
        return None;
    }

    let rel_x = u32::try_from(inter_left - mon_left).ok()?;
    let rel_y = u32::try_from(inter_top - mon_top).ok()?;
    if rel_x >= surface_width || rel_y >= surface_height {
        return None;
    }
    let rel_w = u32::try_from(inter_right - inter_left)
        .ok()?
        .min(surface_width - rel_x);
    let rel_h = u32::try_from(inter_bottom - inter_top)
        .ok()?
        .min(surface_height - rel_y);

    if rel_w == 0 || rel_h == 0 {
        return None;
    }
    Some((rel_x, rel_y, rel_w, rel_h))
}

/// 纯函数：从带行步长（`src_stride_bytes`）的 BGRA 表面裁剪出指定区域，转换通道序为不透明 RGBA，
/// 并在尺寸变化时使用高质量面积盒式/双线性过滤缩帧至 `(dst_w, dst_h)`。
#[allow(clippy::too_many_arguments)]
pub fn crop_bgra_to_rgba_scaled(
    src_bgra: &[u8],
    src_stride_bytes: usize,
    src_width: u32,
    src_height: u32,
    crop_x: u32,
    crop_y: u32,
    crop_w: u32,
    crop_h: u32,
    dst_w: u32,
    dst_h: u32,
) -> Result<Vec<u8>, PlatformError> {
    if src_width == 0 || src_height == 0 || crop_w == 0 || crop_h == 0 || dst_w == 0 || dst_h == 0 {
        return Err(PlatformError::ReadFailed(
            "invalid zero dimension in frame crop/scale".to_owned(),
        ));
    }
    let crop_right = crop_x
        .checked_add(crop_w)
        .ok_or_else(|| PlatformError::ReadFailed("crop_x overflow".to_owned()))?;
    let crop_bottom = crop_y
        .checked_add(crop_h)
        .ok_or_else(|| PlatformError::ReadFailed("crop_y overflow".to_owned()))?;
    if crop_right > src_width || crop_bottom > src_height {
        return Err(PlatformError::ReadFailed(
            "crop rectangle exceeds source frame bounds".to_owned(),
        ));
    }
    let min_stride = (src_width as usize)
        .checked_mul(4)
        .ok_or_else(|| PlatformError::ReadFailed("stride overflow".to_owned()))?;
    if src_stride_bytes < min_stride {
        return Err(PlatformError::ReadFailed(
            "source stride smaller than row width".to_owned(),
        ));
    }
    let required_bytes = ((crop_bottom - 1) as usize)
        .checked_mul(src_stride_bytes)
        .and_then(|off| off.checked_add((crop_right as usize) * 4))
        .ok_or_else(|| PlatformError::ReadFailed("source slice bounds overflow".to_owned()))?;
    if src_bgra.len() < required_bytes {
        return Err(PlatformError::ReadFailed(
            "source buffer shorter than required stride rows".to_owned(),
        ));
    }

    let out_len = (dst_w as usize)
        .checked_mul(dst_h as usize)
        .and_then(|px| px.checked_mul(4))
        .ok_or_else(|| PlatformError::ReadFailed("output RGBA buffer overflow".to_owned()))?;
    let mut out = vec![0u8; out_len];

    // 1:1 零缩放快路径：逐行 BGRA -> RGBA（Alpha 固定 255 避免桌面透明像素发黑）
    if crop_w == dst_w && crop_h == dst_h {
        let crop_x_bytes = (crop_x as usize) * 4;
        let row_bytes = (crop_w as usize) * 4;
        for y in 0..(crop_h as usize) {
            let src_row_start = ((crop_y as usize) + y) * src_stride_bytes + crop_x_bytes;
            let dst_row_start = y * row_bytes;
            let src_slice = &src_bgra[src_row_start..src_row_start + row_bytes];
            let dst_slice = &mut out[dst_row_start..dst_row_start + row_bytes];
            for (s, d) in src_slice
                .as_chunks::<4>()
                .0
                .iter()
                .zip(dst_slice.as_chunks_mut::<4>().0.iter_mut())
            {
                d[0] = s[2];
                d[1] = s[1];
                d[2] = s[0];
                d[3] = 255;
            }
        }
        return Ok(out);
    }

    // 面积盒式（缩小时）与双线性（放大/非整数比）平滑采样，避免桌面文字出现锯齿闪烁
    let scale_x = f64::from(crop_w) / f64::from(dst_w);
    let scale_y = f64::from(crop_h) / f64::from(dst_h);
    let use_box = dst_w < crop_w || dst_h < crop_h;

    if use_box {
        for dy in 0..dst_h {
            let sy0 = f64::from(dy) * scale_y;
            let sy1 = f64::from(dy + 1) * scale_y;
            let y_start = (sy0.floor() as u32).min(crop_h - 1);
            let y_end = (sy1.ceil() as u32).clamp(y_start + 1, crop_h);

            for dx in 0..dst_w {
                let sx0 = f64::from(dx) * scale_x;
                let sx1 = f64::from(dx + 1) * scale_x;
                let x_start = (sx0.floor() as u32).min(crop_w - 1);
                let x_end = (sx1.ceil() as u32).clamp(x_start + 1, crop_w);

                let mut r_acc = 0.0f64;
                let mut g_acc = 0.0f64;
                let mut b_acc = 0.0f64;
                let mut w_acc = 0.0f64;

                for sy in y_start..y_end {
                    let wy = (f64::from(sy + 1).min(sy1) - f64::from(sy).max(sy0)).max(0.0);
                    let row_off = ((crop_y + sy) as usize) * src_stride_bytes;
                    for sx in x_start..x_end {
                        let wx = (f64::from(sx + 1).min(sx1) - f64::from(sx).max(sx0)).max(0.0);
                        let weight = wx * wy;
                        if weight <= 0.0 {
                            continue;
                        }
                        let off = row_off + ((crop_x + sx) as usize) * 4;
                        b_acc += f64::from(src_bgra[off]) * weight;
                        g_acc += f64::from(src_bgra[off + 1]) * weight;
                        r_acc += f64::from(src_bgra[off + 2]) * weight;
                        w_acc += weight;
                    }
                }

                let inv = if w_acc > 0.0 { 1.0 / w_acc } else { 1.0 };
                let dst_off = ((dy as usize) * (dst_w as usize) + (dx as usize)) * 4;
                out[dst_off] = (r_acc * inv).round().clamp(0.0, 255.0) as u8;
                out[dst_off + 1] = (g_acc * inv).round().clamp(0.0, 255.0) as u8;
                out[dst_off + 2] = (b_acc * inv).round().clamp(0.0, 255.0) as u8;
                out[dst_off + 3] = 255;
            }
        }
    } else {
        for dy in 0..dst_h {
            let fy = ((f64::from(dy) + 0.5) * scale_y - 0.5).clamp(0.0, f64::from(crop_h - 1));
            let y0 = fy.floor() as u32;
            let y1 = (y0 + 1).min(crop_h - 1);
            let ty = fy - f64::from(y0);

            let row0 = ((crop_y + y0) as usize) * src_stride_bytes;
            let row1 = ((crop_y + y1) as usize) * src_stride_bytes;

            for dx in 0..dst_w {
                let fx = ((f64::from(dx) + 0.5) * scale_x - 0.5).clamp(0.0, f64::from(crop_w - 1));
                let x0 = fx.floor() as u32;
                let x1 = (x0 + 1).min(crop_w - 1);
                let tx = fx - f64::from(x0);

                let i00 = row0 + ((crop_x + x0) as usize) * 4;
                let i10 = row0 + ((crop_x + x1) as usize) * 4;
                let i01 = row1 + ((crop_x + x0) as usize) * 4;
                let i11 = row1 + ((crop_x + x1) as usize) * 4;

                let w00 = (1.0 - tx) * (1.0 - ty);
                let w10 = tx * (1.0 - ty);
                let w01 = (1.0 - tx) * ty;
                let w11 = tx * ty;

                let b = f64::from(src_bgra[i00]) * w00
                    + f64::from(src_bgra[i10]) * w10
                    + f64::from(src_bgra[i01]) * w01
                    + f64::from(src_bgra[i11]) * w11;
                let g = f64::from(src_bgra[i00 + 1]) * w00
                    + f64::from(src_bgra[i10 + 1]) * w10
                    + f64::from(src_bgra[i01 + 1]) * w01
                    + f64::from(src_bgra[i11 + 1]) * w11;
                let r = f64::from(src_bgra[i00 + 2]) * w00
                    + f64::from(src_bgra[i10 + 2]) * w10
                    + f64::from(src_bgra[i01 + 2]) * w01
                    + f64::from(src_bgra[i11 + 2]) * w11;

                let dst_off = ((dy as usize) * (dst_w as usize) + (dx as usize)) * 4;
                out[dst_off] = r.round().clamp(0.0, 255.0) as u8;
                out[dst_off + 1] = g.round().clamp(0.0, 255.0) as u8;
                out[dst_off + 2] = b.round().clamp(0.0, 255.0) as u8;
                out[dst_off + 3] = 255;
            }
        }
    }

    Ok(out)
}

/// 录制活跃时长时钟：严格扣除暂停期间的耗时，确保恢复录制后 GIF 中不出现冻结停顿。
#[derive(Debug, Clone)]
pub struct RecordingClock {
    started_at: Instant,
    paused_total: Duration,
    paused_since: Option<Instant>,
}

impl RecordingClock {
    pub fn new(started_at: Instant) -> Self {
        Self {
            started_at,
            paused_total: Duration::ZERO,
            paused_since: None,
        }
    }

    pub fn pause(&mut self, now: Instant) {
        if self.paused_since.is_none() {
            self.paused_since = Some(now);
        }
    }

    pub fn resume(&mut self, now: Instant) {
        if let Some(since) = self.paused_since.take() {
            self.paused_total += now.saturating_duration_since(since);
        }
    }

    pub fn is_paused(&self) -> bool {
        self.paused_since.is_some()
    }

    pub fn active_elapsed(&self, now: Instant) -> Duration {
        let effective_now = self.paused_since.unwrap_or(now);
        effective_now
            .saturating_duration_since(self.started_at)
            .saturating_sub(self.paused_total)
    }

    pub fn active_elapsed_ms(&self, now: Instant) -> u64 {
        u64::try_from(self.active_elapsed(now).as_millis()).unwrap_or(u64::MAX)
    }
}

/// 帧率节流器：按目标 FPS 间隔接收帧，防止高刷屏幕向编码器洪泛重复帧。
#[derive(Debug, Clone)]
pub struct FramePacer {
    interval: Duration,
    last_accepted: Option<Duration>,
}

impl FramePacer {
    pub fn new(fps: RecordFps) -> Self {
        Self {
            interval: fps.frame_interval(),
            last_accepted: None,
        }
    }

    pub fn remaining(&self, active_elapsed: Duration) -> Duration {
        self.last_accepted.map_or(Duration::ZERO, |last| {
            self.interval
                .saturating_sub(active_elapsed.saturating_sub(last))
        })
    }

    pub fn should_accept(&mut self, active_elapsed: Duration) -> bool {
        match self.last_accepted {
            None => {
                self.last_accepted = Some(active_elapsed);
                true
            }
            Some(prev) => {
                if active_elapsed.saturating_sub(prev) >= self.interval {
                    self.last_accepted = Some(active_elapsed);
                    true
                } else {
                    false
                }
            }
        }
    }
}

#[cfg(windows)]
pub use crate::windows::recording::hollow_recording_frame;

/// 设置指定窗口对屏幕捕获隐身（Windows 下调用 `SetWindowDisplayAffinity` 设置 `WDA_EXCLUDEFROMCAPTURE` / `WDA_NONE`）。
pub fn set_window_exclude_from_capture(hwnd: isize, exclude: bool) -> bool {
    #[cfg(target_os = "windows")]
    {
        crate::windows::recording::set_window_exclude_from_capture(hwnd, exclude)
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = (hwnd, exclude);
        false
    }
}

/// 跨平台录屏会话句柄。
/// - 支持暂停/继续、实时快照、带进度的停止并编码交付、立即取消清理；
/// - 若持有者在未调用 `stop_and_encode` 或 `cancel` 的情况下直接丢弃，自动执行安全取消并回收全部资源。
pub struct RecordingSession {
    #[cfg(target_os = "windows")]
    inner: crate::windows::recording::WindowsRecordingSession,
}

impl RecordingSession {
    /// 启动选区录屏会话；达到 `config.max_duration_secs` 时自动停止抓帧并触发 `on_auto_stop`。
    pub fn start(
        config: RecordConfig,
        on_auto_stop: impl FnOnce() + Send + 'static,
    ) -> Result<Self, PlatformError> {
        Self::start_with_tick(config, |_| {}, on_auto_stop)
    }

    /// 启动选区录屏会话，支持录制中定期回传 [`RecordSnapshot`] 与超时自动停止回调。
    pub fn start_with_tick(
        config: RecordConfig,
        on_tick: impl Fn(RecordSnapshot) + Send + 'static,
        on_auto_stop: impl FnOnce() + Send + 'static,
    ) -> Result<Self, PlatformError> {
        Self::start_cancellable(config, Arc::default(), on_tick, on_auto_stop)
    }

    /// 外部取消信号在启动、抓帧及停止后的编码收尾期间均有效。
    pub fn start_cancellable(
        config: RecordConfig,
        cancelled: Arc<AtomicBool>,
        on_tick: impl Fn(RecordSnapshot) + Send + 'static,
        on_auto_stop: impl FnOnce() + Send + 'static,
    ) -> Result<Self, PlatformError> {
        #[cfg(target_os = "windows")]
        {
            let inner = crate::windows::recording::WindowsRecordingSession::start(
                config,
                cancelled,
                Box::new(on_tick),
                Box::new(on_auto_stop),
            )?;
            Ok(Self { inner })
        }
        #[cfg(not(target_os = "windows"))]
        {
            let _ = (config, cancelled, on_tick, on_auto_stop);
            Err(PlatformError::Unsupported)
        }
    }

    pub fn pause(&self) {
        #[cfg(target_os = "windows")]
        self.inner.pause();
    }

    pub fn resume(&self) {
        #[cfg(target_os = "windows")]
        self.inner.resume();
    }

    pub fn is_paused(&self) -> bool {
        #[cfg(target_os = "windows")]
        {
            self.inner.is_paused()
        }
        #[cfg(not(target_os = "windows"))]
        {
            false
        }
    }

    pub fn snapshot(&self) -> RecordSnapshot {
        #[cfg(target_os = "windows")]
        {
            self.inner.snapshot()
        }
        #[cfg(not(target_os = "windows"))]
        {
            RecordSnapshot {
                elapsed_ms: 0,
                frames: 0,
                paused: false,
                estimated_bytes: 0,
                encoding_progress: None,
            }
        }
    }

    pub fn stop_and_encode(
        self,
        on_progress: &mut dyn FnMut(f32),
    ) -> Result<RecordOutput, PlatformError> {
        #[cfg(target_os = "windows")]
        {
            self.inner.stop_and_encode(on_progress)
        }
        #[cfg(not(target_os = "windows"))]
        {
            let _ = on_progress;
            Err(PlatformError::Unsupported)
        }
    }

    pub fn cancel(self) {
        #[cfg(target_os = "windows")]
        self.inner.cancel();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(not(windows))]
    #[test]
    fn recording_is_explicitly_unsupported_without_windows() {
        let config = RecordConfig {
            region: ScreenRect {
                x: 0,
                y: 0,
                width: 16,
                height: 16,
            },
            fps: RecordFps::default(),
            scale: RecordScale::default(),
            capture_cursor: false,
            max_duration_secs: 1,
            output_path: PathBuf::new(),
        };
        assert!(matches!(
            RecordingSession::start(config, || {}),
            Err(PlatformError::Unsupported)
        ));
    }

    fn synthetic_rgba_frame(width: u32, height: u32, step: u32) -> Vec<u8> {
        let mut buf = Vec::with_capacity((width * height * 4) as usize);
        for y in 0..height {
            for x in 0..width {
                let r = ((x * 5 + step * 37) % 256) as u8;
                let g = ((y * 7 + step * 23) % 256) as u8;
                let b = (((x + y) * 3 + step * 51) % 256) as u8;
                buf.extend_from_slice(&[r, g, b, 255]);
            }
        }
        buf
    }

    #[test]
    fn gifski_encoder_end_to_end_produces_valid_gif89a_with_monotonic_progress() {
        let dir = tempfile::tempdir().unwrap_or_else(|e| panic!("tempdir: {e}"));
        let out_path = dir.path().join("demo.gif");
        let (width, height) = (64, 48);

        let mut encoder = Box::new(
            GifskiEncoder::new(out_path.clone(), width, height, DEFAULT_GIF_QUALITY)
                .unwrap_or_else(|e| panic!("GifskiEncoder::new: {e}")),
        );
        let tmp_path = encoder.temp_path().to_path_buf();
        assert!(tmp_path.exists());

        for i in 0..6u32 {
            let rgba = synthetic_rgba_frame(width, height, i);
            let ts = f64::from(i) / 12.0;
            encoder
                .push_frame(rgba, ts)
                .unwrap_or_else(|e| panic!("push_frame {i}: {e}"));
        }

        let mut progress_samples = Vec::new();
        let output = encoder
            .finish(&mut |p| progress_samples.push(p))
            .unwrap_or_else(|e| panic!("finish: {e}"));

        assert_eq!(output.path, out_path);
        assert_eq!((output.width, output.height), (width, height));
        assert_eq!(output.frames, 6);
        assert!(output.bytes > 0);
        assert!(output.duration_ms >= 400);
        assert!(!tmp_path.exists(), "temp file must be atomically renamed");

        let raw = fs::read(&out_path).unwrap_or_else(|e| panic!("read gif: {e}"));
        assert_eq!(raw.len() as u64, output.bytes);
        assert!(raw.starts_with(b"GIF89a"), "must start with GIF89a header");
        // Logical Screen Descriptor 宽高（little-endian u16 @ bytes 6..10）
        let gif_w = u32::from(u16::from_le_bytes([raw[6], raw[7]]));
        let gif_h = u32::from(u16::from_le_bytes([raw[8], raw[9]]));
        assert_eq!((gif_w, gif_h), (width, height));

        assert!(!progress_samples.is_empty());
        for pair in progress_samples.windows(2) {
            assert!(
                pair[1] >= pair[0],
                "progress must be monotonic: {progress_samples:?}"
            );
        }
        assert_eq!(progress_samples.last().copied(), Some(1.0));
    }

    #[test]
    fn gifski_encoder_cancel_removes_temporary_file_and_writes_no_output() {
        let dir = tempfile::tempdir().unwrap_or_else(|e| panic!("tempdir: {e}"));
        let out_path = dir.path().join("cancelled.gif");

        let mut encoder = Box::new(
            GifskiEncoder::new(out_path.clone(), 48, 32, DEFAULT_GIF_QUALITY)
                .unwrap_or_else(|e| panic!("GifskiEncoder::new: {e}")),
        );
        let tmp_path = encoder.temp_path().to_path_buf();
        assert!(tmp_path.exists());

        encoder
            .push_frame(synthetic_rgba_frame(48, 32, 0), 0.0)
            .unwrap_or_else(|e| panic!("push_frame: {e}"));
        encoder
            .push_frame(synthetic_rgba_frame(48, 32, 1), 0.1)
            .unwrap_or_else(|e| panic!("push_frame: {e}"));

        encoder.cancel();

        assert!(!tmp_path.exists(), "cancel must delete temporary file");
        assert!(!out_path.exists(), "cancel must not produce final file");
    }

    #[test]
    fn recording_clock_deducts_paused_intervals_accurately() {
        let t0 = Instant::now();
        let mut clock = RecordingClock::new(t0);

        assert!(!clock.is_paused());
        assert_eq!(
            clock.active_elapsed(t0 + Duration::from_millis(500)),
            Duration::from_millis(500)
        );

        // 500ms 时暂停，停顿 2000ms，期间活跃时长保持冻结在 500ms
        clock.pause(t0 + Duration::from_millis(500));
        assert!(clock.is_paused());
        assert_eq!(
            clock.active_elapsed_ms(t0 + Duration::from_millis(1200)),
            500
        );
        assert_eq!(
            clock.active_elapsed_ms(t0 + Duration::from_millis(2500)),
            500
        );

        // 2500ms 时恢复，到 3000ms 时总活跃时长应严格等于 1000ms（扣除 2000ms 暂停）
        clock.resume(t0 + Duration::from_millis(2500));
        assert!(!clock.is_paused());
        assert_eq!(
            clock.active_elapsed_ms(t0 + Duration::from_millis(3000)),
            1000
        );

        // 二次暂停/恢复叠加扣除
        clock.pause(t0 + Duration::from_millis(3000));
        clock.resume(t0 + Duration::from_millis(4500));
        assert_eq!(
            clock.active_elapsed_ms(t0 + Duration::from_millis(5000)),
            1500
        );
    }

    #[test]
    fn compute_scaled_dimensions_enforces_even_and_clamped_bounds() {
        assert_eq!(
            compute_scaled_dimensions(1920, 1080, RecordScale::Full100),
            (1920, 1080)
        );
        assert_eq!(
            compute_scaled_dimensions(1920, 1080, RecordScale::Compact75),
            (1440, 810)
        );
        // 奇数输入必须向下取偶
        assert_eq!(
            compute_scaled_dimensions(301, 199, RecordScale::Full100),
            (300, 198)
        );
        assert_eq!(
            compute_scaled_dimensions(301, 199, RecordScale::Compact75),
            (226, 148)
        );
        // 极小尺寸保护为 16x16
        assert_eq!(
            compute_scaled_dimensions(5, 7, RecordScale::Compact75),
            (16, 16)
        );
        assert_eq!(
            compute_scaled_dimensions(0, 0, RecordScale::Full100),
            (16, 16)
        );
        // 超大尺寸钳位为 4096x4096
        assert_eq!(
            compute_scaled_dimensions(9000, 6000, RecordScale::Full100),
            (4096, 4096)
        );
    }

    #[test]
    fn frame_pacer_throttles_according_to_fps() {
        let mut pacer = FramePacer::new(RecordFps::Fps10);
        // 第 1 帧立即放行
        assert!(pacer.should_accept(Duration::from_millis(0)));
        // 间隔不足 100ms 拒绝
        assert!(!pacer.should_accept(Duration::from_millis(50)));
        assert!(!pacer.should_accept(Duration::from_millis(99)));
        // 达到 100ms 放行
        assert!(pacer.should_accept(Duration::from_millis(100)));
        assert!(!pacer.should_accept(Duration::from_millis(180)));
        assert!(pacer.should_accept(Duration::from_millis(205)));
    }

    #[test]
    fn crop_bgra_to_rgba_scaled_handles_stride_crop_and_box_downscale() {
        // 4x4 源图，stride 含 8 字节行尾填充（4*4 + 8 = 24 字节/行）
        let src_w = 4u32;
        let src_h = 4u32;
        let stride = 24usize;
        let mut bgra = vec![0u8; stride * (src_h as usize)];
        // 填充裁剪区 [1..3, 1..3] 为统一 BGRA=(30, 120, 210, 0)（故意置 alpha=0 验证输出置 255）
        for y in 1..3usize {
            for x in 1..3usize {
                let off = y * stride + x * 4;
                bgra[off] = 30; // B
                bgra[off + 1] = 120; // G
                bgra[off + 2] = 210; // R
                bgra[off + 3] = 0; // A
            }
        }

        // 1:1 裁剪
        let cropped = crop_bgra_to_rgba_scaled(&bgra, stride, src_w, src_h, 1, 1, 2, 2, 2, 2)
            .unwrap_or_else(|e| panic!("crop 1:1: {e}"));
        assert_eq!(cropped.len(), 2 * 2 * 4);
        for px in cropped.as_chunks::<4>().0 {
            assert_eq!(px, &[210, 120, 30, 255]);
        }

        // 2x2 盒式缩小到 1x1
        let down = crop_bgra_to_rgba_scaled(&bgra, stride, src_w, src_h, 1, 1, 2, 2, 1, 1)
            .unwrap_or_else(|e| panic!("downscale: {e}"));
        assert_eq!(down, vec![210, 120, 30, 255]);
    }

    #[test]
    fn clamp_region_to_monitor_handles_negative_secondary_screen_coords() {
        let monitor = ScreenRect {
            x: -1920,
            y: -200,
            width: 1920,
            height: 1080,
        };
        let region = ScreenRect {
            x: -1520,
            y: -100,
            width: 600,
            height: 400,
        };
        let clamped = clamp_region_to_monitor(region, monitor, 1920, 1080);
        assert_eq!(clamped, Some((400, 100, 600, 400)));

        // 超出右边界时安全截断，绝不越界
        let overflow = ScreenRect {
            x: -200,
            y: 700,
            width: 500,
            height: 400,
        };
        assert_eq!(
            clamp_region_to_monitor(overflow, monitor, 1920, 1080),
            Some((1720, 900, 200, 180))
        );
    }

    #[test]
    fn recording_drop_empty_and_late_name_collision_leave_no_temp()
    -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("race.gif");
        let new = || GifskiEncoder::new(path.clone(), 16, 16, DEFAULT_GIF_QUALITY);
        let empty = Box::new(new()?);
        let tmp = empty.temp_path().to_owned();
        assert!(empty.finish(&mut |_| {}).is_err());
        assert!(!tmp.exists());
        let mut encoder = new()?;
        let tmp = encoder.temp_path().to_owned();
        encoder.push_frame(synthetic_rgba_frame(16, 16, 1), 0.)?;
        drop(encoder);
        assert!(!tmp.exists());
        let mut encoder = Box::new(new()?);
        let tmp = encoder.temp_path().to_owned();
        encoder.push_frame(synthetic_rgba_frame(16, 16, 2), 0.)?;
        fs::write(&path, b"existing")?;
        assert!(encoder.finish(&mut |_| {}).is_err());
        assert_eq!(fs::read(path)?, b"existing");
        assert!(!tmp.exists());
        Ok(())
    }

    #[test]
    fn recording_pts_reject_invalid_and_advance_on_repeated_timestamps()
    -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let mut enc = GifskiEncoder::new(dir.path().join("repeat.gif"), 16, 16, 90)?;
        let frame = synthetic_rgba_frame(16, 16, 0);
        assert!(enc.push_frame(frame.clone(), f64::NAN).is_err());
        for (i, time) in [2., 2., 1.5, 2.1].into_iter().enumerate() {
            let prev = enc.last_pts_secs;
            enc.push_frame(frame.clone(), time)?;
            if i == 0 {
                assert_eq!(enc.last_pts_secs, 0.)
            } else {
                assert!(enc.last_pts_secs > prev)
            }
        }
        Ok(())
    }

    #[test]
    fn recording_box_clips_to_actual_texture_before_scaling() {
        let monitor = ScreenRect {
            x: -2560,
            y: -120,
            width: 2560,
            height: 1440,
        };
        let region = ScreenRect {
            x: -2561,
            y: -119,
            width: 2600,
            height: 1500,
        };
        assert_eq!(
            clamp_region_to_monitor(region, monitor, 301, 100),
            Some((0, 1, 301, 99))
        );
        assert_eq!(clamp_region_to_monitor(region, monitor, 301, 1), None);
        assert_eq!(clamp_region_to_monitor(region, monitor, 0, 100), None);
    }
}
