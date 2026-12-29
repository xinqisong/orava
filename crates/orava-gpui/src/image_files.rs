//! 单张本地图片文件（`.png` / `.jpg` / `.jpeg` / `.webp` / `.bmp` / `.gif`）解析、安全读取与图片解码工具。
//!
//! 安全边界：
//! - 严格仅放行本地磁盘绝对路径，拒绝 UNC 网络路径与设备路径；
//! - 读取前校验 `symlink_metadata` 为普通文件且非重解析点（拒绝符号链接/目录联接），体积上限 20 MiB；
//! - 文件缺失、无权限或解码失败一律优雅返回 `None`，回退为普通文件展示。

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

/// 判定文件扩展名是否为受支持的本地图片格式（忽略大小写；`.gif` 解码首帧用于缩略图与预览）。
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
}
