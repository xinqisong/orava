//! Bounded local screenshot interface; never captures on a background schedule.
use clipboard_rs::RustImageData;
use clipboard_rs::common::RustImage;

pub const PIXELS_MAX: u32 = 16 * 1024 * 1024;
pub const PNG_MAX: usize = 32 * 1024 * 1024;

#[derive(Debug)]
pub struct ScreenshotError;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ScreenRect {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}

impl ScreenRect {
    pub fn from_edges(x: i32, y: i32, right: i32, bottom: i32) -> Result<Self, ScreenshotError> {
        let width = u32::try_from(right.checked_sub(x).ok_or(ScreenshotError)?)
            .map_err(|_| ScreenshotError)?;
        let height = u32::try_from(bottom.checked_sub(y).ok_or(ScreenshotError)?)
            .map_err(|_| ScreenshotError)?;
        checked_pixels(width, height)?;
        Ok(Self {
            x,
            y,
            width,
            height,
        })
    }
}

pub struct ScreenFrame {
    pub rect: ScreenRect,
    pub bmp: Vec<u8>,
}

fn checked_pixels(width: u32, height: u32) -> Result<u32, ScreenshotError> {
    if width == 0 || height == 0 || width > 8192 || height > 8192 {
        return Err(ScreenshotError);
    }
    width
        .checked_mul(height)
        .filter(|value| *value <= PIXELS_MAX)
        .ok_or(ScreenshotError)
}

#[cfg(target_os = "windows")]
pub use crate::windows::screenshot::{
    capture_cursor_monitor, confirm_capture_panel_hidden, copy_locally,
};

#[cfg(not(target_os = "windows"))]
pub fn capture_cursor_monitor(
    _: Option<isize>,
    _: impl Fn() -> bool,
) -> Result<ScreenFrame, ScreenshotError> {
    Err(ScreenshotError)
}

#[cfg(not(target_os = "windows"))]
pub fn copy_locally(_: isize, _: &[u8]) -> Result<(), ScreenshotError> {
    Err(ScreenshotError)
}

#[cfg(not(target_os = "windows"))]
pub fn confirm_capture_panel_hidden(_: isize) -> Result<(), ScreenshotError> {
    Err(ScreenshotError)
}

/// Check the signature and bounded allocation geometry before invoking the decoder.
pub fn validate_png(
    bytes: &[u8],
    max_width: u32,
    max_height: u32,
) -> Result<(u32, u32), ScreenshotError> {
    if bytes.len() > PNG_MAX || !bytes.starts_with(b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR") {
        return Err(ScreenshotError);
    }
    let width = u32::from_be_bytes(
        bytes
            .get(16..20)
            .ok_or(ScreenshotError)?
            .try_into()
            .map_err(|_| ScreenshotError)?,
    );
    let height = u32::from_be_bytes(
        bytes
            .get(20..24)
            .ok_or(ScreenshotError)?
            .try_into()
            .map_err(|_| ScreenshotError)?,
    );
    checked_pixels(width, height)?;
    if width > max_width || height > max_height || bytes.get(24) != Some(&8) {
        return Err(ScreenshotError);
    }
    let image = RustImageData::from_bytes(bytes).map_err(|_| ScreenshotError)?;
    if image.get_size() != (width, height) {
        return Err(ScreenshotError);
    }
    Ok((width, height))
}

#[cfg(any(windows, test))]
pub(crate) fn opaque_bmp(rect: ScreenRect, pixels: &[u8]) -> Result<Vec<u8>, ScreenshotError> {
    let byte_len = checked_pixels(rect.width, rect.height)? * 4;
    if usize::try_from(byte_len).ok() != Some(pixels.len()) {
        return Err(ScreenshotError);
    }
    let mut bmp = Vec::with_capacity(pixels.len() + 54);
    bmp.extend_from_slice(b"BM");
    bmp.extend_from_slice(&(byte_len + 54).to_le_bytes());
    bmp.extend_from_slice(&[0; 4]);
    bmp.extend_from_slice(&54u32.to_le_bytes());
    bmp.extend_from_slice(&40u32.to_le_bytes());
    bmp.extend_from_slice(&rect.width.to_le_bytes());
    bmp.extend_from_slice(&(-(rect.height as i32)).to_le_bytes());
    bmp.extend_from_slice(&1u16.to_le_bytes());
    bmp.extend_from_slice(&32u16.to_le_bytes());
    bmp.extend_from_slice(&[0; 4]);
    bmp.extend_from_slice(&byte_len.to_le_bytes());
    bmp.extend_from_slice(&[0; 16]);
    bmp.extend_from_slice(pixels);
    for alpha in bmp[54..].iter_mut().skip(3).step_by(4) {
        *alpha = 255;
    }
    Ok(bmp)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cursor_monitor_geometry_is_physical_signed_and_bounded() {
        let rect = ScreenRect::from_edges(-2560, -1440, 0, 0)
            .unwrap_or_else(|_| panic!("valid rectangle"));
        assert_eq!(
            (rect.x, rect.y, rect.width, rect.height),
            (-2560, -1440, 2560, 1440)
        );
        assert!(ScreenRect::from_edges(i32::MIN, 0, i32::MAX, 1).is_err());
        assert!(ScreenRect::from_edges(0, 0, 8192, 8192).is_err());
        assert!(ScreenRect::from_edges(0, 0, 0, 10).is_err());
    }

    #[test]
    fn synthetic_bmp_preview_and_bounded_png_roundtrip() {
        let rect = ScreenRect {
            x: -3,
            y: 1,
            width: 1,
            height: 2,
        };
        let bytes =
            opaque_bmp(rect, &[1, 2, 3, 0, 4, 5, 6, 0]).unwrap_or_else(|_| panic!("valid BMP"));
        assert_eq!(&bytes[54..], &[1, 2, 3, 255, 4, 5, 6, 255]);
        let image = RustImageData::from_bytes(&bytes).unwrap_or_else(|_| panic!("decoded BMP"));
        let png = image.to_png().unwrap_or_else(|_| panic!("encoded PNG"));
        assert!(matches!(validate_png(png.get_bytes(), 1, 2), Ok((1, 2))));
        assert!(validate_png(png.get_bytes(), 2, 1).is_err());
        assert!(validate_png(&png.get_bytes()[..25], 1, 2).is_err());
        assert!(opaque_bmp(rect, &[0; 4]).is_err());
    }
}
