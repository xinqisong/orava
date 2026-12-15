//! Losslessly encoded 256 px derivatives for the compact clip rail.
//! The original byte stream is never altered and incompatible PNG features pass through.

use clipboard_rs::RustImageData;
use clipboard_rs::common::RustImage;

const EDGE: u32 = 256;
const MAX_SOURCE_BYTES: usize = 24 * 1024 * 1024;
const MAX_SOURCE_PIXELS: u64 = 12_000_000;

pub fn is_thumbnail_candidate(bytes: &[u8]) -> bool {
    png_source_size(bytes).is_some()
}

fn png_source_size(bytes: &[u8]) -> Option<(u32, u32)> {
    if bytes.len() > MAX_SOURCE_BYTES
        || !bytes.starts_with(b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR")
        || bytes.get(24) != Some(&8)
    {
        return None;
    }
    let width = u32::from_be_bytes(bytes.get(16..20)?.try_into().ok()?);
    let height = u32::from_be_bytes(bytes.get(20..24)?.try_into().ok()?);
    if width == 0
        || height == 0
        || width.max(height) <= EDGE
        || width.max(height) > 8192
        || u64::from(width) * u64::from(height) > MAX_SOURCE_PIXELS
    {
        return None;
    }
    let mut remaining = bytes.get(8..)?;
    for _ in 0..4096 {
        let len = u32::from_be_bytes(remaining.get(..4)?.try_into().ok()?) as usize;
        let kind = remaining.get(4..8)?;
        let data = remaining.get(8..8usize.checked_add(len)?)?;
        remaining = remaining.get(12usize.checked_add(len)?..)?;
        match kind {
            // Only convert known basic sRGB PNG. Leave APNG, ICC, orientation, wide-gamut and
            // unknown metadata on the original browser decoder without flattening or recoloring.
            b"IHDR" | b"IDAT" | b"PLTE" | b"pHYs" | b"tIME" | b"sRGB" => {}
            b"gAMA" if data == 45_455_u32.to_be_bytes() => {}
            b"IEND" if len == 0 && remaining.is_empty() => return Some((width, height)),
            _ => return None,
        }
    }
    None
}

pub fn make_compact_thumbnail(bytes: &[u8]) -> Option<Vec<u8>> {
    let dims = png_source_size(bytes)?;
    let decoded = RustImageData::from_bytes(bytes).ok()?;
    if decoded.get_size() != dims {
        return None;
    }
    // Alpha interpolation without premultiplication can show halos. Retain real transparency
    // unchanged; common clipboard RGBA screenshots with opaque alpha still take the fast path.
    if matches!(*bytes.get(25)?, 4 | 6)
        && decoded
            .to_rgba8()
            .ok()?
            .pixels()
            .any(|pixel| pixel.0[3] != 255)
    {
        return None;
    }
    let image = decoded.thumbnail(EDGE, EDGE).ok()?;
    let png = image.to_png().ok()?;
    let small = png.get_bytes();
    if small.len() >= bytes.len() {
        return None;
    }
    Some(small.to_vec())
}

#[cfg(all(test, target_os = "windows"))]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    // Build a deterministic 32-bit BMP in memory; no third-party fixtures.
    pub(super) fn synthetic_png(width: u32, height: u32) -> Vec<u8> {
        let size = 4 * width * height;
        let mut bmp = vec![0; (54 + size) as usize];
        bmp[..2].copy_from_slice(b"BM");
        bmp[2..6].copy_from_slice(&(54_u32 + size).to_le_bytes());
        bmp[10..14].copy_from_slice(&54_u32.to_le_bytes());
        bmp[14..18].copy_from_slice(&40_u32.to_le_bytes());
        bmp[18..22].copy_from_slice(&width.to_le_bytes());
        bmp[22..26].copy_from_slice(&height.to_le_bytes());
        bmp[26..28].copy_from_slice(&1_u16.to_le_bytes());
        bmp[28..30].copy_from_slice(&32_u16.to_le_bytes());
        for (i, pixel) in bmp[54..].chunks_exact_mut(4).enumerate() {
            let a = (i as u32 + 4123)
                .wrapping_mul(2_654_435_761)
                .rotate_right((i % 29) as u32);
            pixel.copy_from_slice(&[(a >> 4) as u8, (a >> 13) as u8, (a >> 20) as u8, 255]);
        }
        RustImageData::from_bytes(&bmp)
            .unwrap()
            .to_png()
            .unwrap()
            .get_bytes()
            .to_vec()
    }

    #[test]
    fn ratio_and_original_dimensions_are_unmodified() {
        let source = synthetic_png(1024, 576);
        let scaled = make_compact_thumbnail(&source).unwrap();
        assert_eq!(
            RustImageData::from_bytes(&scaled).unwrap().get_size(),
            (256, 144)
        );
        assert_eq!(png_source_size(&source), Some((1024, 576)));
        assert_eq!(
            RustImageData::from_bytes(&source).unwrap().get_size(),
            (1024, 576)
        );
    }

    #[test]
    fn small_non_png_apng_and_nonstandard_color_pass_through() {
        let small = synthetic_png(32, 30);
        assert!(make_compact_thumbnail(&small).is_none());
        assert!(make_compact_thumbnail(b"GIF89a").is_none());
        assert!(make_compact_thumbnail(b"RIFF\0\0\0\0WEBP").is_none());
        let source = synthetic_png(1024, 576);
        for marker in [b"acTL", b"iCCP", b"eXIf"] {
            let mut special = source.clone();
            special.splice(
                33..33,
                [0, 0, 0, 0]
                    .into_iter()
                    .chain(marker.iter().copied())
                    .chain([0; 4]),
            );
            assert!(make_compact_thumbnail(&special).is_none());
        }
        let mut huge = source.clone();
        huge[16..20].copy_from_slice(&99_999_u32.to_be_bytes());
        assert!(make_compact_thumbnail(&huge).is_none());
    }
}
