//! 单张本地图片文件（`.png` / `.jpg` / `.jpeg` / `.webp` / `.bmp` / `.gif`）解析、安全读取与图片解码工具。
//!
//! 安全边界：
//! - 严格仅放行本地磁盘绝对路径，拒绝 UNC 网络路径与设备路径；
//! - 读取前校验 `symlink_metadata` 为普通文件且非重解析点（拒绝符号链接/目录联接），体积上限 20 MiB；
//! - 文件缺失、无权限或解码失败一律优雅返回 `None`，回退为普通文件展示。

use image::{AnimationDecoder, ImageDecoder};
use orava_core::{ClipSummary, Kind};
use orava_store::ClipDetail;
use std::{
    io::{Cursor, Read},
    path::{Component, Path, PathBuf, Prefix},
};
use url::Url;

/// 单张本地图片文件读取上限（20 MiB），防止超大文件或异常流阻塞后台解码。
pub const MAX_IMAGE_FILE_BYTES: u64 = 20 * 1024 * 1024;
const MAX_DECODE_ALLOC_BYTES: u64 = 128 * 1024 * 1024;
/// 多帧 GIF 预览保留帧数上限。
pub const MAX_GIF_PREVIEW_FRAMES: usize = 180;
/// 多帧 GIF 预览总 BGRA 像素缓冲预算（64 MiB）。
pub const MAX_GIF_PIXEL_BUDGET_BYTES: usize = 64 * 1024 * 1024;
/// 浏览器规范帧延迟下限（毫秒）。
pub const MIN_GIF_FRAME_DELAY_MS: u32 = 20;
/// 浏览器规范帧延迟上限（毫秒）。
pub const MAX_GIF_FRAME_DELAY_MS: u32 = 5_000;
/// 原帧延迟 `< 20ms` 时规整为 100ms（对齐 WHATWG / Chromium 规范）。
pub const DEFAULT_GIF_FRAME_DELAY_MS: u32 = 100;

/// 单帧解码完成的 GIF 动图帧，预转为 GPUI `RenderImage` 所需的 BGRA 字节序。
#[derive(Clone)]
pub struct DecodedGifFrame {
    pub width: u32,
    pub height: u32,
    /// 预转换为 GPUI RenderImage 所需的 BGRA 像素缓冲，避免 UI 线程重复换通道。
    pub bgra: Vec<u8>,
    /// 抽帧后累计播放时长（毫秒），仅对合并前的各源帧钳位。
    pub delay_ms: u32,
}

/// 悬停与独立大图预览共用的统一媒体载荷（静态 PNG 或预解码多帧 BGRA GIF）。
#[derive(Clone)]
pub enum PreviewMedia {
    StaticPng(Vec<u8>),
    AnimatedGif {
        frames: Vec<DecodedGifFrame>,
        #[allow(dead_code)] // 第 2 棒大图帧数指示器 UI 接入
        total_frames: usize,
    },
}

#[allow(dead_code)] // 第 2 棒动图播放控制 UI 接入
impl PreviewMedia {
    pub fn is_animated(&self) -> bool {
        matches!(self, Self::AnimatedGif { frames, .. } if frames.len() >= 2)
    }

    pub fn frame_count(&self) -> usize {
        match self {
            Self::StaticPng(_) => 1,
            Self::AnimatedGif { frames, .. } => frames.len(),
        }
    }

    pub fn total_frames(&self) -> usize {
        match self {
            Self::StaticPng(_) => 1,
            Self::AnimatedGif { total_frames, .. } => *total_frames,
        }
    }
}

/// 判定文件扩展名是否为 `.gif`（忽略大小写）。
pub fn is_gif_extension(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("gif"))
}

/// 判定字节流是否带有 `GIF87a` / `GIF89a` 文件头。
pub fn is_gif_bytes(bytes: &[u8]) -> bool {
    bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a")
}

/// 按浏览器规范规整单帧 GIF 延迟：`< 20ms` 规整为 `100ms`，其余钳位到 `20..=5000ms`。
pub fn normalize_gif_delay_ms(raw_ms: u64) -> u32 {
    if raw_ms < u64::from(MIN_GIF_FRAME_DELAY_MS) {
        DEFAULT_GIF_FRAME_DELAY_MS
    } else {
        raw_ms.min(u64::from(MAX_GIF_FRAME_DELAY_MS)) as u32
    }
}

/// 判定文件扩展名是否为受支持的本地图片格式（忽略大小写；`.gif` 缩略图使用首帧）。
pub fn is_supported_image_extension(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| {
            ext.eq_ignore_ascii_case("png")
                || ext.eq_ignore_ascii_case("jpg")
                || ext.eq_ignore_ascii_case("jpeg")
                || ext.eq_ignore_ascii_case("webp")
                || ext.eq_ignore_ascii_case("bmp")
                || ext.eq_ignore_ascii_case("gif")
        })
}

/// 判定路径是否为本地磁盘绝对路径（拒绝 UNC 网络共享、相对路径与非法盘符）。
fn is_local_disk_absolute_path(path: &Path) -> bool {
    if !path.is_absolute() {
        return false;
    }
    #[cfg(windows)]
    {
        matches!(
            path.components().next(),
            Some(Component::Prefix(p))
                if matches!(p.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_))
        )
    }
    #[cfg(not(windows))]
    {
        let _ = (Component::RootDir, Prefix::Disk(b'C'));
        true
    }
}

/// 解析单行文件路径或 `file:///` URI（支持百分号编码、中文路径、空格与 Windows 盘符路径）。
pub fn parse_local_file_entry(raw_entry: &str) -> Option<PathBuf> {
    let trimmed = raw_entry.trim().trim_matches('"');
    if trimmed.is_empty() || trimmed.starts_with('#') {
        return None;
    }

    let path = if trimmed
        .as_bytes()
        .get(..7)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case(b"file://"))
    {
        // 兼容含反斜杠的非规范 file:///C:\foo\bar.png
        let normalized = if trimmed.contains('\\') {
            trimmed.replace('\\', "/")
        } else {
            trimmed.to_owned()
        };
        let parsed = Url::parse(&normalized).ok()?;
        if !parsed.scheme().eq_ignore_ascii_case("file") {
            return None;
        }
        // 仅允许空 host 或 localhost，拒绝 file://server/share UNC 网络路径
        match parsed.host_str() {
            None | Some("") | Some("localhost") => {}
            Some(_) => return None,
        }
        parsed.to_file_path().ok()?
    } else {
        PathBuf::from(trimmed)
    };

    if !is_local_disk_absolute_path(&path) {
        return None;
    }
    Some(path)
}

/// 解析多行 `text/uri-list` 或路径文本为本地文件路径列表（供列表与文件条目展示）。
pub fn parse_file_list(raw_text: &str) -> Vec<PathBuf> {
    raw_text
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .filter_map(|line| {
            parse_local_file_entry(line).or_else(|| {
                let s = line.trim_matches('"');
                (!s.is_empty()).then(|| PathBuf::from(s))
            })
        })
        .collect()
}

/// 纯函数：当文本仅包含 **1 个** 本地绝对路径且扩展名为 `.png/.jpg/.jpeg/.webp/.bmp/.gif`（忽略大小写）时返回 `Some(PathBuf)`。
pub fn parse_single_image_uri_or_path(raw_text: &str) -> Option<PathBuf> {
    let mut entries = raw_text
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'));
    let first = entries.next()?;
    if entries.next().is_some() {
        return None;
    }
    let path = parse_local_file_entry(first)?;
    is_supported_image_extension(&path).then_some(path)
}

/// 纯函数：判定 `ClipSummary` 是否为单张受支持的本地图片文件，并返回其路径。
pub fn single_image_file_path(clip: &ClipSummary) -> Option<PathBuf> {
    if clip.kind != Kind::Files {
        return None;
    }
    parse_single_image_uri_or_path(&clip.preview_text)
}

/// 从完整 `ClipDetail` 提取单张受支持的本地图片文件路径（优先完整 `text/uri-list`，防止超长路径在 `preview_text` 中被截断）。
/// 若存在权威 `text/uri-list` / `application/x-orava-files` 格式，绝不回退到可能被截断的 `preview_text`，防止多文件被误判为单图。
pub fn single_image_file_path_from_detail(detail: &ClipDetail) -> Option<PathBuf> {
    if detail.summary.kind != Kind::Files {
        return None;
    }
    if let Some(fmt) = detail.formats.iter().find(|f| {
        let m = f.normalized_mime();
        m == "text/uri-list" || m == "application/x-orava-files"
    }) {
        let raw = String::from_utf8_lossy(&fmt.bytes);
        return parse_single_image_uri_or_path(&raw);
    }
    parse_single_image_uri_or_path(&detail.summary.preview_text)
}

/// 判定 `ClipSummary` 是否为单张受支持的本地图片文件。
pub fn is_single_image_file(clip: &ClipSummary) -> bool {
    single_image_file_path(clip).is_some()
}

/// 判定 `ClipSummary` 是否属于图片类展示条目（含原生图片与单张本地图片文件）。
pub fn is_image_like_clip(clip: &ClipSummary) -> bool {
    clip.kind == Kind::Image || is_single_image_file(clip)
}

/// 提取单张本地图片文件的文件名（例如 `报销发票.jpg`）。
pub fn single_image_file_name(clip: &ClipSummary) -> Option<String> {
    let path = single_image_file_path(clip)?;
    let name = path.file_name()?.to_string_lossy().trim().to_owned();
    (!name.is_empty()).then_some(name)
}

/// 安全读取本地图片文件：校验普通文件、拒绝符号链接/重解析点、体积 ≤ 20 MiB。
/// Windows 下同时以 `FILE_FLAG_OPEN_REPARSE_POINT` 打开句柄并复核句柄元数据，消除检查与打开之间的 TOCTOU 竞态。
pub fn read_safe_image_file(path: &Path) -> Option<Vec<u8>> {
    if !is_local_disk_absolute_path(path) || !is_supported_image_extension(path) {
        return None;
    }
    // 文件句柄的 OPEN_REPARSE_POINT 不覆盖祖先目录，先从盘根逐层拒绝联接与符号链接。
    for parent in path
        .ancestors()
        .skip(1)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
    {
        let meta = std::fs::symlink_metadata(parent).ok()?;
        if !meta.is_dir() {
            return None;
        }
        #[cfg(windows)]
        {
            use std::os::windows::fs::MetadataExt;
            if meta.file_attributes() & 0x400 != 0 {
                return None;
            }
        }
    }
    let sym_meta = std::fs::symlink_metadata(path).ok()?;
    if !sym_meta.is_file() {
        return None;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        // 拒绝重解析点（符号链接 / 挂载点 / 云占位重解析点）
        if sym_meta.file_attributes() & 0x400 != 0 {
            return None;
        }
    }
    let size = sym_meta.len();
    if size == 0 || size > MAX_IMAGE_FILE_BYTES {
        return None;
    }
    let file = {
        #[cfg(windows)]
        {
            use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
            const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
            let f = std::fs::OpenOptions::new()
                .read(true)
                .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
                .open(path)
                .ok()?;
            let handle_meta = f.metadata().ok()?;
            if !handle_meta.is_file()
                || handle_meta.file_attributes() & 0x400 != 0
                || handle_meta.len() == 0
                || handle_meta.len() > MAX_IMAGE_FILE_BYTES
            {
                return None;
            }
            f
        }
        #[cfg(not(windows))]
        {
            std::fs::File::open(path).ok()?
        }
    };
    let mut buf = Vec::with_capacity(usize::try_from(size).unwrap_or(0).min(4 * 1024 * 1024));
    let mut limited = file.take(MAX_IMAGE_FILE_BYTES + 1);
    limited.read_to_end(&mut buf).ok()?;
    if buf.is_empty() || (buf.len() as u64) > MAX_IMAGE_FILE_BYTES {
        return None;
    }
    Some(buf)
}

/// 解码任意受支持图片字节流（PNG / JPEG / WebP / BMP / GIF 首帧）为缩略图 PNG，并返回原图分辨率 `(width, height)`。
pub fn decode_scaled_png_with_dims(
    bytes: &[u8],
    max_w: u32,
    max_h: u32,
) -> Option<(Vec<u8>, u32, u32)> {
    let mut reader = image::ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .ok()?;
    let mut limits = image::Limits::default();
    limits.max_alloc = Some(MAX_DECODE_ALLOC_BYTES);
    reader.limits(limits);
    let img = reader.decode().ok()?;
    let (orig_w, orig_h) = (img.width(), img.height());
    if orig_w == 0 || orig_h == 0 {
        return None;
    }
    let scaled = if orig_w > max_w || orig_h > max_h {
        img.thumbnail(max_w.max(1), max_h.max(1))
    } else {
        img
    };
    let mut out = Cursor::new(Vec::new());
    scaled.write_to(&mut out, image::ImageFormat::Png).ok()?;
    Some((out.into_inner(), orig_w, orig_h))
}

/// 解码任意受支持图片字节流为完整原分辨率 PNG，并返回 `(png_bytes, width, height)`。
pub fn decode_full_png_with_dims(bytes: &[u8]) -> Option<(Vec<u8>, u32, u32)> {
    if let Ok((w, h)) = image::ImageReader::with_format(Cursor::new(bytes), image::ImageFormat::Png)
        .into_dimensions()
        && w > 0
        && h > 0
        && u64::from(w).saturating_mul(u64::from(h)).saturating_mul(4) <= MAX_DECODE_ALLOC_BYTES
    {
        return Some((bytes.to_vec(), w, h));
    }
    let mut reader = image::ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .ok()?;
    let mut limits = image::Limits::default();
    limits.max_alloc = Some(MAX_DECODE_ALLOC_BYTES);
    reader.limits(limits);
    let img = reader.decode().ok()?;
    let (w, h) = (img.width(), img.height());
    if w == 0 || h == 0 {
        return None;
    }
    let mut out = Cursor::new(Vec::new());
    img.write_to(&mut out, image::ImageFormat::Png).ok()?;
    Some((out.into_inner(), w, h))
}

/// 轻量扫描 GIF 二进制块头估算总帧数（零堆分配），用于流式等步长抽帧预算规划。
fn count_gif_image_descriptors(bytes: &[u8]) -> Option<usize> {
    if bytes.len() < 13 || !is_gif_bytes(bytes) {
        return None;
    }
    let mut pos = 13usize;
    let packed = bytes[10];
    if (packed & 0x80) != 0 {
        let gct_entries = 1usize << ((packed & 0x07) + 1);
        pos = pos.checked_add(gct_entries.checked_mul(3)?)?;
    }

    let mut frames = 0usize;
    while pos < bytes.len() {
        match bytes[pos] {
            0x3B => return Some(frames), // Trailer
            0x21 => {
                // Extension introducer + label + sub-blocks
                pos = pos.checked_add(2)?;
                while pos < bytes.len() {
                    let sub_len = usize::from(bytes[pos]);
                    pos += 1;
                    if sub_len == 0 {
                        break;
                    }
                    pos = pos.checked_add(sub_len)?;
                }
            }
            0x2C => {
                // Image Descriptor (9 bytes following 0x2C)
                frames = frames.saturating_add(1);
                if pos.checked_add(10)? > bytes.len() {
                    break;
                }
                let img_packed = bytes[pos + 9];
                pos += 10;
                if (img_packed & 0x80) != 0 {
                    let lct_entries = 1usize << ((img_packed & 0x07) + 1);
                    pos = pos.checked_add(lct_entries.checked_mul(3)?)?;
                }
                // LZW minimum code size
                pos = pos.checked_add(1)?;
                while pos < bytes.len() {
                    let sub_len = usize::from(bytes[pos]);
                    pos += 1;
                    if sub_len == 0 {
                        break;
                    }
                    pos = pos.checked_add(sub_len)?;
                }
            }
            0x00 => {
                // 容错跳过偶发填充零字节
                pos += 1;
            }
            _ => break,
        }
    }
    None // 没有完整的 Trailer，不能按残缺的帧数规划播放。
}

fn fit_scaled_dims(orig_w: u32, orig_h: u32, max_w: u32, max_h: u32) -> (u32, u32) {
    let mw = max_w.max(1);
    let mh = max_h.max(1);
    if orig_w <= mw && orig_h <= mh {
        return (orig_w, orig_h);
    }
    let scale = (f64::from(mw) / f64::from(orig_w)).min(f64::from(mh) / f64::from(orig_h));
    let out_w = ((f64::from(orig_w) * scale).round() as u32).clamp(1, mw);
    let out_h = ((f64::from(orig_h) * scale).round() as u32).clamp(1, mh);
    (out_w, out_h)
}

/// 面向悬停与独立大图的安全多帧 GIF 解码器：
/// - 0 或 1 帧自动返回 `None`，供调用方降级为静态图处理；
/// - 严格执行 `MAX_GIF_PREVIEW_FRAMES = 180`、`MAX_GIF_PIXEL_BUDGET_BYTES = 64 MiB` 与 `128 MiB` 解码上限；
/// - 按 `max_w × max_h`（悬停 `640×480`、大图 `1280×960`）等比缩放每帧并预转换为 BGRA；
/// - 若总帧数超过上限或预算，按均匀等步长抽帧并将跳过帧的 `delay_ms` 累加到保留帧上，保持总时长不加速。
pub fn decode_gif_animation_frames(
    bytes: &[u8],
    max_w: u32,
    max_h: u32,
) -> Option<(Vec<DecodedGifFrame>, u32, u32, usize)> {
    if bytes.len() as u64 > MAX_IMAGE_FILE_BYTES || !is_gif_bytes(bytes) {
        return None;
    }
    let pre_count = count_gif_image_descriptors(bytes)?;
    if pre_count <= 1 {
        return None;
    }

    let mut decoder = image::codecs::gif::GifDecoder::new(Cursor::new(bytes)).ok()?;
    let mut limits = image::Limits::default();
    limits.max_alloc = Some(MAX_DECODE_ALLOC_BYTES);
    decoder.set_limits(limits).ok()?;

    let (orig_w, orig_h) = decoder.dimensions();
    if orig_w == 0
        || orig_h == 0
        || u64::from(orig_w)
            .saturating_mul(u64::from(orig_h))
            .saturating_mul(4)
            > MAX_DECODE_ALLOC_BYTES
    {
        return None;
    }

    let (out_w, out_h) = fit_scaled_dims(orig_w, orig_h, max_w, max_h);
    let bytes_per_frame = (out_w as usize)
        .checked_mul(out_h as usize)?
        .checked_mul(4)?;
    if bytes_per_frame == 0 {
        return None;
    }
    let max_kept = (MAX_GIF_PIXEL_BUDGET_BYTES / bytes_per_frame).min(MAX_GIF_PREVIEW_FRAMES);
    if max_kept < 2 {
        return None;
    }

    // 即使大量子帧只有一个像素，解码器仍须逐帧合成整个画布。限制总像素工作量。
    const MAX_CANVAS_PIXELS: u64 = 1_000_000_000;
    if u64::from(orig_w) * u64::from(orig_h) * pre_count as u64 > MAX_CANVAS_PIXELS {
        return None;
    }
    let planned_total = pre_count;
    let mut kept: Vec<DecodedGifFrame> = Vec::with_capacity(planned_total.min(max_kept));
    let mut actual_total = 0usize;

    for frame_res in decoder.into_frames() {
        let frame = frame_res.ok()?;
        let idx = actual_total;
        actual_total = actual_total.saturating_add(1);

        let (numer, denom) = frame.delay().numer_denom_ms();
        let raw_ms = if denom == 0 {
            0
        } else {
            (u64::from(numer) + u64::from(denom) / 2) / u64::from(denom)
        };
        let delay_ms = normalize_gif_delay_ms(raw_ms);

        let should_keep = if kept.len() >= max_kept {
            false
        } else if planned_total <= max_kept {
            true
        } else {
            idx == 0
                || ((idx * max_kept) / planned_total) > (((idx - 1) * max_kept) / planned_total)
        };

        if should_keep {
            let rgba = frame.into_buffer();
            let resized = if rgba.width() != out_w || rgba.height() != out_h {
                image::imageops::resize(&rgba, out_w, out_h, image::imageops::FilterType::Triangle)
            } else {
                rgba
            };
            let mut bgra = resized.into_raw();
            for px in bgra.as_chunks_mut::<4>().0 {
                px.swap(0, 2);
            }
            kept.push(DecodedGifFrame {
                width: out_w,
                height: out_h,
                bgra,
                delay_ms,
            });
        } else if let Some(last) = kept.last_mut() {
            last.delay_ms = last.delay_ms.checked_add(delay_ms)?;
        }
    }

    if kept.len() < 2 || actual_total != planned_total {
        return None;
    }
    Some((kept, orig_w, orig_h, actual_total))
}

/// 从 `ClipDetail` 提取原始图片字节（兼容 `Kind::Image` 与单张本地图片文件 `Kind::Files`）。
pub fn extract_image_bytes_from_detail(detail: &ClipDetail) -> Option<Vec<u8>> {
    if detail.summary.kind == Kind::Image {
        return detail
            .formats
            .iter()
            .find(|f| f.normalized_mime() == "image/png")
            .or_else(|| {
                detail
                    .formats
                    .iter()
                    .find(|f| f.normalized_mime().starts_with("image/"))
            })
            .map(|f| f.bytes.clone());
    }
    let path = single_image_file_path_from_detail(detail)?;
    read_safe_image_file(&path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use orava_core::{ClipId, Hlc};

    fn make_files_clip(preview: &str) -> ClipSummary {
        let hlc = Hlc::new(1000, 0).unwrap_or_else(|e| panic!("hlc: {e}"));
        ClipSummary {
            id: ClipId::from_bytes([2; 16]),
            kind: Kind::Files,
            preview_text: preview.to_owned(),
            source_app: Some("explorer.exe".to_owned()),
            created_hlc: hlc,
            sort_hlc: hlc,
            total_size: preview.len() as u64,
            pinned: false,
            sensitive: false,
            title: None,
            board: None,
        }
    }

    #[test]
    fn parses_single_image_uri_and_windows_paths_with_cjk_spaces_and_mixed_case() {
        // 1. file:/// URI 含空格与中文百分号编码
        let uri_clip = make_files_clip(
            "file:///C:/Users/Alice/My%20Pictures/%E6%8A%A5%E9%94%80%E5%8F%91%E7%A5%A8.JPG",
        );
        let parsed =
            single_image_file_path(&uri_clip).unwrap_or_else(|| panic!("should parse encoded URI"));
        assert_eq!(
            parsed,
            PathBuf::from(r"C:\Users\Alice\My Pictures\报销发票.JPG")
        );
        assert_eq!(
            single_image_file_name(&uri_clip).as_deref(),
            Some("报销发票.JPG")
        );

        // 2. 直接 Windows 盘符路径（含多种受支持扩展名与大小写）
        for (raw, want_name) in [
            (r"D:\截图\测试 图片.png", "测试 图片.png"),
            (r"C:\Photos\photo.jpeg", "photo.jpeg"),
            (r"E:\Assets\hero.WebP", "hero.WebP"),
            (r"F:\Legacy\banner.BMP", "banner.BMP"),
            (
                r"C:\Users\Alice\Pictures\Orava Recordings\orava-20261229-160000.gif",
                "orava-20261229-160000.gif",
            ),
            ("file:///D:/work/sub%20dir/icon.png\r\n", "icon.png"),
            ("file:///D:/work/demo.GIF\r\n", "demo.GIF"),
        ] {
            let clip = make_files_clip(raw);
            assert!(
                is_single_image_file(&clip),
                "expected single image file for {raw:?}"
            );
            assert_eq!(single_image_file_name(&clip).as_deref(), Some(want_name));
        }
    }

    #[test]
    fn rejects_multiple_files_non_images_unc_and_wrong_kind() {
        // 多文件排除
        let multi = make_files_clip("file:///C:/a.png\nfile:///C:/b.jpg");
        assert!(single_image_file_path(&multi).is_none());
        assert_eq!(parse_file_list(&multi.preview_text).len(), 2);

        // 非图片文件排除
        for raw in [
            r"C:\Docs\report.pdf",
            r"C:\Docs\archive.zip",
            r"C:\Docs\notes.txt",
            r"C:\Docs\vector.svg",
            r"\\server\share\remote.png",
            "file://server/share/remote.png",
            "relative/path.png",
            "https://example.com/a.png",
            "",
        ] {
            let clip = make_files_clip(raw);
            assert!(
                single_image_file_path(&clip).is_none(),
                "expected rejection for {raw:?}"
            );
        }

        // 非 Files 类型（例如纯文本里的路径）绝不误识别为图片文件
        let mut text_clip = make_files_clip(r"C:\Photos\pic.png");
        text_clip.kind = Kind::Text;
        assert!(single_image_file_path(&text_clip).is_none());
        assert!(!is_image_like_clip(&text_clip));
    }

    #[test]
    fn read_safe_image_file_and_decode_formats_work_and_guard_limits() {
        let dir = tempfile::tempdir().unwrap_or_else(|e| panic!("tempdir: {e}"));
        let img = image::RgbaImage::from_pixel(24, 16, image::Rgba([242, 140, 105, 255]));

        // PNG / JPEG / BMP / GIF 真实落盘读取与解码（含原图分辨率与 GIF 首帧缩略图返回）
        for (name, fmt) in [
            ("test.png", image::ImageFormat::Png),
            ("test.jpg", image::ImageFormat::Jpeg),
            ("test.bmp", image::ImageFormat::Bmp),
            ("test.gif", image::ImageFormat::Gif),
        ] {
            let path = dir.path().join(name);
            let dyn_img = if fmt == image::ImageFormat::Jpeg {
                image::DynamicImage::ImageRgb8(
                    image::DynamicImage::ImageRgba8(img.clone()).to_rgb8(),
                )
            } else {
                image::DynamicImage::ImageRgba8(img.clone())
            };
            dyn_img
                .save_with_format(&path, fmt)
                .unwrap_or_else(|e| panic!("save {name}: {e}"));

            let bytes = read_safe_image_file(&path).unwrap_or_else(|| panic!("read {name}"));
            let (thumb_png, w, h) = decode_scaled_png_with_dims(&bytes, 12, 12)
                .unwrap_or_else(|| panic!("decode thumb {name}"));
            assert!(!thumb_png.is_empty());
            assert_eq!((w, h), (24, 16));

            let (full_png, fw, fh) =
                decode_full_png_with_dims(&bytes).unwrap_or_else(|| panic!("decode full {name}"));
            assert!(!full_png.is_empty());
            assert_eq!((fw, fh), (24, 16));
        }

        // 不存在的文件优雅返回 None
        assert!(read_safe_image_file(&dir.path().join("missing.png")).is_none());

        // 超过 20 MiB 上限拒绝读取
        let huge = dir.path().join("huge.png");
        let f = std::fs::File::create(&huge).unwrap_or_else(|e| panic!("create huge: {e}"));
        f.set_len(MAX_IMAGE_FILE_BYTES + 1)
            .unwrap_or_else(|e| panic!("set_len: {e}"));
        assert!(read_safe_image_file(&huge).is_none());

        // 权威 text/uri-list 包含多文件时，即便 preview_text 被截断为单行图片路径，也必须严格拒绝
        let detail = ClipDetail {
            summary: make_files_clip(r"C:\Users\Alice\first.png"),
            content_hash: orava_core::ContentHash::compute(b"multi"),
            formats: vec![orava_core::Format::new(
                "text/uri-list",
                b"file:///C:/Users/Alice/first.png\r\nfile:///C:/Users/Alice/second.pdf\r\n"
                    .to_vec(),
            )],
            formats_meta: Vec::new(),
        };
        assert!(single_image_file_path_from_detail(&detail).is_none());

        // 拒绝扩展 UNC / 设备命名空间路径
        for bad in [r"\\?\UNC\server\share\a.png", r"\\.\PhysicalDrive0\a.png"] {
            assert!(
                single_image_file_path(&make_files_clip(bad)).is_none(),
                "expected rejection for {bad:?}"
            );
        }

        // 伪造超大尺寸 PNG IHDR 头必须被像素内存上限拒绝，防止解压缩炸弹
        let mut forged_png = vec![
            0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, // signature
            0x00, 0x00, 0x00, 0x0D, // IHDR len = 13
            b'I', b'H', b'D', b'R', // IHDR
            0x00, 0x00, 0xFF, 0xFF, // width = 65535
            0x00, 0x00, 0xFF, 0xFF, // height = 65535
            8, 6, 0, 0, 0, // RGBA8
            0, 0, 0, 0, // dummy crc
        ];
        forged_png.extend_from_slice(&[0, 0, 0, 0, b'I', b'E', b'N', b'D', 0, 0, 0, 0]);
        assert!(decode_full_png_with_dims(&forged_png).is_none());
    }

    fn encode_test_gif(width: u32, height: u32, frames_spec: &[([u8; 4], u32)]) -> Vec<u8> {
        let mut out = Vec::new();
        {
            let mut encoder = image::codecs::gif::GifEncoder::new(&mut out);
            for &(rgba, delay_ms) in frames_spec {
                let buf = image::RgbaImage::from_pixel(width, height, image::Rgba(rgba));
                let frame = image::Frame::from_parts(
                    buf,
                    0,
                    0,
                    image::Delay::from_numer_denom_ms(delay_ms, 1),
                );
                encoder
                    .encode_frame(frame)
                    .unwrap_or_else(|e| panic!("encode test gif frame: {e}"));
            }
        }
        out
    }

    #[test]
    fn gif_sampling_preserves_long_holds_and_rejects_truncated_tail() {
        let bytes = encode_test_gif(2, 1, &vec![([32, 64, 128, 255], 5000); 361]);
        let (frames, _, _, total) = decode_gif_animation_frames(&bytes, 2, 1).unwrap();
        assert_eq!(total, 361);
        assert_eq!(frames.len(), MAX_GIF_PREVIEW_FRAMES);
        assert_eq!(frames.iter().map(|f| f.delay_ms).sum::<u32>(), 361 * 5000);
        assert!(decode_gif_animation_frames(&bytes[..bytes.len() - 1], 2, 1).is_none());
    }

    #[test]
    fn gif_subframes_restore_previous_and_clear_background() {
        // 2×1 画布，全局色表为透明黑、红、蓝、绿。逐帧只更新一个像素。
        let mut bytes = b"GIF89a\x02\0\x01\0\x81\0\0\0\0\0\xff\0\0\0\0\xff\0\xff\0".to_vec();
        for (x, index, disposal) in [(0, 1, 1), (0, 2, 3), (1, 3, 2), (0, 0, 1)] {
            bytes.extend([0x21, 0xf9, 4, disposal * 4 + 1, 5, 0, 0, 0]);
            bytes.extend([
                0x2c,
                x,
                0,
                0,
                0,
                1,
                0,
                1,
                0,
                0,
                2,
                2,
                4 | (index << 3) | 64,
                1,
                0,
            ]);
        }
        bytes.push(0x3b);
        let (frames, w, h, _) = decode_gif_animation_frames(&bytes, 2, 1).unwrap();
        assert_eq!((w, h), (2, 1));
        let red = [0, 0, 255, 255];
        let clear = [0; 4];
        assert_eq!(frames[0].bgra, [red, clear].concat());
        assert_eq!(frames[1].bgra, [[255, 0, 0, 255], clear].concat());
        assert_eq!(frames[2].bgra, [red, [0, 255, 0, 255]].concat());
        assert_eq!(frames[3].bgra, [red, clear].concat());
    }

    #[test]
    fn decode_gif_animation_frames_handles_multiframe_bgra_scaling_delays_subsampling_and_static_fallback()
     {
        // 1. 延迟规范化纯函数
        assert_eq!(normalize_gif_delay_ms(0), 100);
        assert_eq!(normalize_gif_delay_ms(10), 100);
        assert_eq!(normalize_gif_delay_ms(19), 100);
        assert_eq!(normalize_gif_delay_ms(20), 20);
        assert_eq!(normalize_gif_delay_ms(80), 80);
        assert_eq!(normalize_gif_delay_ms(9_000), 5_000);

        // 2. 正常多帧 GIF：缩放、BGRA 预转、原图宽高与帧延迟规范化
        let gif = encode_test_gif(
            40,
            20,
            &[
                ([240, 80, 30, 255], 0),    // <20ms -> 100ms
                ([30, 180, 220, 255], 60),  // 60ms
                ([90, 200, 60, 255], 6000), // >5000ms -> 5000ms
            ],
        );
        let (frames, orig_w, orig_h, total) = decode_gif_animation_frames(&gif, 20, 20)
            .unwrap_or_else(|| panic!("should decode 3-frame GIF"));
        assert_eq!((orig_w, orig_h, total), (40, 20, 3));
        assert_eq!(frames.len(), 3);
        assert_eq!((frames[0].width, frames[0].height), (20, 10));
        assert_eq!(frames[0].bgra.len(), 20 * 10 * 4);
        // 第 1 帧原 RGBA=(240,80,30,255)，转 BGRA 后 B < R（且 B≈30, R≈240）
        assert!(frames[0].bgra[2] > 200 && frames[0].bgra[0] < 60);
        assert_eq!(frames[0].delay_ms, 100);
        assert_eq!(frames[1].delay_ms, 60);
        assert_eq!(frames[2].delay_ms, 5_000);

        // 3. 超帧（240 帧 × 40ms = 9600ms）：均匀抽帧至 <= 180 帧且累加跳过帧延迟保持总时长不变
        let many_spec: Vec<([u8; 4], u32)> = (0..240)
            .map(|i| ([((i * 7) % 255) as u8, 120, 90, 255], 40))
            .collect();
        let many_gif = encode_test_gif(16, 16, &many_spec);
        let (sub_frames, sw, sh, sub_total) = decode_gif_animation_frames(&many_gif, 640, 480)
            .unwrap_or_else(|| panic!("should subsample 240-frame GIF"));
        assert_eq!((sw, sh, sub_total), (16, 16, 240));
        assert_eq!(sub_frames.len(), MAX_GIF_PREVIEW_FRAMES);
        let total_duration_ms: u64 = sub_frames.iter().map(|f| u64::from(f.delay_ms)).sum();
        assert_eq!(total_duration_ms, 240 * 40);

        // 4. 单帧静态 GIF 自动返回 None 降级为静态 PNG
        let single_gif = encode_test_gif(24, 24, &[([100, 150, 200, 255], 100)]);
        assert!(decode_gif_animation_frames(&single_gif, 640, 480).is_none());

        // 5. 非法或截断字节流安全返回 None
        assert!(decode_gif_animation_frames(b"not a gif", 640, 480).is_none());
        assert!(decode_gif_animation_frames(&gif[..12], 640, 480).is_none());
    }
}
