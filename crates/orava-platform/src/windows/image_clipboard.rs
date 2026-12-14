//! Windows 图片回贴：在打开剪贴板前准备好 PNG 和兼容位图，缩短独占时间。
use std::sync::atomic::{AtomicIsize, AtomicU32, Ordering};
use std::thread;
use std::time::Duration;

use clipboard_rs::RustImageData;
use clipboard_rs::common::{RustImage, RustImageBuffer};
use orava_core::{DEFAULT_MAX_CLIP_BYTES, Format, PlatformError};
use windows::Win32::Foundation::{GlobalFree, HANDLE, HGLOBAL, HWND};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, GetClipboardOwner, OpenClipboard, RegisterClipboardFormatW,
    SetClipboardData,
};
use windows::Win32::System::Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock};
use windows::Win32::System::Threading::GetCurrentProcessId;
use windows::Win32::UI::WindowsAndMessaging::GetWindowThreadProcessId;
use windows::core::w;

use crate::screenshot::ScreenshotError;

static LISTENER: AtomicIsize = AtomicIsize::new(0);
static LAST_WRITE: AtomicU32 = AtomicU32::new(0);

pub(super) fn attach(hwnd: HWND) {
    LISTENER.store(hwnd.0 as isize, Ordering::Release);
}

pub(super) fn detach(hwnd: HWND) {
    let _ = LISTENER.compare_exchange(hwnd.0 as isize, 0, Ordering::AcqRel, Ordering::Acquire);
}

/// 只跳过本次发布的确切序号和所有者；其他写入仍走敏感检测与哈希防回环。
pub(super) fn is_own_write(hwnd: HWND, sequence: u32) -> bool {
    if sequence == 0 || sequence != LAST_WRITE.load(Ordering::Acquire) {
        return false;
    }
    // SAFETY: 只查询当前剪贴板所有者，不访问剪贴板内容。
    unsafe { GetClipboardOwner().is_ok_and(|owner| owner == hwnd) }
}

fn single_png(formats: &[Format]) -> Option<&[u8]> {
    // 保留混合格式的完整回贴行为，不把带 HTML、文本或文件的项目降级成单张图片。
    let [fmt] = formats else { return None };
    let png = &fmt.bytes;
    if fmt.normalized_mime() != "image/png"
        || png.len() as u64 > DEFAULT_MAX_CLIP_BYTES
        || !png.starts_with(b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR")
        || !png.ends_with(b"\0\0\0\0IEND\xaeB\x60\x82")
    {
        return None;
    }
    Some(png)
}

fn prepare_dib(png: &[u8]) -> Result<RustImageBuffer, PlatformError> {
    // 必须完整解码后再发布，不能只信任 MIME 或 PNG 签名。
    RustImageData::from_bytes(png)
        .and_then(|image| image.to_bitmap())
        .map_err(|_| PlatformError::WriteFailed("invalid PNG or bitmap".to_owned()))
}

struct PreparedClipboard {
    png: ClipboardBlock,
    dib: ClipboardBlock,
}

fn prepare_history(png: &[u8]) -> Result<PreparedClipboard, PlatformError> {
    let bitmap = prepare_dib(png)?;
    let dib = bitmap
        .get_bytes()
        .get(14..)
        .filter(|bytes| bytes.len() >= 40)
        .ok_or_else(|| PlatformError::WriteFailed("invalid DIB header".to_owned()))?;
    let allocation_failed = |_| PlatformError::WriteFailed("image allocation failed".to_owned());
    Ok(PreparedClipboard {
        png: ClipboardBlock::new(png).map_err(allocation_failed)?,
        dib: ClipboardBlock::new(dib).map_err(allocation_failed)?,
    })
}

pub(crate) fn try_write(formats: &[Format]) -> Option<Result<(), PlatformError>> {
    let png = single_png(formats)?;
    let owner = LISTENER.load(Ordering::Acquire);
    if owner == 0 {
        return None;
    }
    Some(prepare_history(png).and_then(|ready| publish(owner, ready)))
}

fn publish(owner: isize, mut image: PreparedClipboard) -> Result<(), PlatformError> {
    let fail = || PlatformError::WriteFailed("Windows image clipboard unavailable".to_owned());
    let hwnd = HWND(owner as *mut _);
    let mut pid = 0;
    // SAFETY: HWND 仅作为系统句柄使用；确认解码期间监听窗口未被销毁或被其他进程复用。
    unsafe {
        if LISTENER.load(Ordering::Acquire) != owner
            || GetWindowThreadProcessId(hwnd, Some(&mut pid)) == 0
            || pid != GetCurrentProcessId()
        {
            return Err(fail());
        }
        let format = RegisterClipboardFormatW(w!("PNG"));
        if format == 0 {
            return Err(fail());
        }
        for attempt in 0..=5 {
            if OpenClipboard(Some(hwnd)).is_ok() {
                break;
            }
            if attempt == 5 {
                return Err(fail());
            }
            thread::sleep(Duration::from_millis(2));
        }
        // CF_DIB 可由系统按需派生 CF_BITMAP。两个句柄都已填充，锁内没有解码、编码或分配。
        let result = (|| {
            EmptyClipboard().map_err(|_| fail())?;
            image.png.publish(format).map_err(|_| fail())?;
            image.dib.publish(8).map_err(|_| fail())?;
            LAST_WRITE.store(super::clipboard_sequence(), Ordering::Release);
            Ok(())
        })();
        CloseClipboard().map_err(|_| fail())?;
        result
    }
}

pub(super) struct BlockError;

impl From<BlockError> for ScreenshotError {
    fn from(_: BlockError) -> Self {
        ScreenshotError
    }
}

pub(super) struct ClipboardBlock(Option<HGLOBAL>);

impl ClipboardBlock {
    pub(super) fn new(bytes: &[u8]) -> Result<Self, BlockError> {
        // SAFETY: allocation is sized for the source, pointers are used only until unlock.
        unsafe {
            let owned = Self(Some(
                GlobalAlloc(GMEM_MOVEABLE, bytes.len()).map_err(|_| BlockError)?,
            ));
            let handle = owned.0.ok_or(BlockError)?;
            let ptr = GlobalLock(handle);
            if ptr.is_null() {
                return Err(BlockError);
            }
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), ptr.cast::<u8>(), bytes.len());
            let _ = GlobalUnlock(handle);
            Ok(owned)
        }
    }

    pub(super) fn publish(&mut self, format: u32) -> Result<(), BlockError> {
        let handle = self.0.ok_or(BlockError)?;
        // SAFETY: locally allocated movable handle, with this thread holding OpenClipboard.
        // Windows assumes ownership only when SetClipboardData succeeds.
        unsafe { SetClipboardData(format, Some(HANDLE(handle.0))) }.map_err(|_| BlockError)?;
        self.0 = None;
        Ok(())
    }
}

impl Drop for ClipboardBlock {
    fn drop(&mut self) {
        if let Some(handle) = self.0.take() {
            // SAFETY: ownership was not transferred, so only we can free this handle.
            let _ = unsafe { GlobalFree(Some(handle)) };
        }
    }
}

#[cfg(test)]
mod paste_regression {
    use crate::screenshot::{ScreenRect, opaque_bmp};
    use clipboard_rs::{RustImageData, common::RustImage};
    use orava_core::Format;

    fn png() -> Vec<u8> {
        let rect = ScreenRect {
            x: 0,
            y: 0,
            width: 2,
            height: 1,
        };
        let bmp = opaque_bmp(rect, &[11, 22, 33, 255, 44, 55, 66, 255])
            .unwrap_or_else(|_| panic!("test pattern"));
        let frame = RustImageData::from_bytes(&bmp).unwrap_or_else(|_| panic!("test BMP"));
        let mut rgba = frame.to_rgba8().unwrap_or_else(|_| panic!("test RGBA"));
        rgba.get_pixel_mut(1, 0).0[3] = 96;
        let image = RustImageData::from_dynamic_image(rgba.into());
        let png = image.to_png().unwrap_or_else(|_| panic!("test PNG"));
        png.get_bytes().to_vec()
    }

    #[test]
    fn history_reuses_source_png_and_provides_compatible_dib() {
        let input = png();
        let formats = [Format::new("image/png", input.clone())];
        let bytes = super::single_png(&formats)
            .unwrap_or_else(|| panic!("must bypass clipboard-rs set(Image)"));
        assert!(std::ptr::eq(bytes, formats[0].bytes.as_slice()));
        let dib = super::prepare_dib(bytes).unwrap_or_else(|_| panic!("DIB"));
        let payload = &dib.get_bytes()[14..];
        assert_eq!(&payload[4..8], &2u32.to_le_bytes());
        assert_eq!(&payload[8..12], &1u32.to_le_bytes());
        assert_eq!(&payload[14..16], &32u16.to_le_bytes());
        assert_eq!(
            &payload[payload.len() - 8..],
            &[11, 22, 33, 255, 44, 55, 66, 96]
        );
    }

    #[test]
    fn rejects_corrupt_png_before_publication() {
        let mut data = png();
        data[16..20].fill(0);
        assert!(super::prepare_history(&data).is_err());
    }

    #[test]
    fn unsupported_or_mixed_formats_use_existing_writer() {
        let bytes = png();
        let image = Format::new("image/png", bytes.clone());
        assert!(super::single_png(&[image, Format::html("<b>sample</b>")]).is_none());
        assert!(super::single_png(&[Format::text("text")]).is_none());
        assert!(super::single_png(&[Format::new("image/jpeg", bytes.clone())]).is_none());
        assert!(super::single_png(&[]).is_none());
        let mut trailing = bytes;
        trailing.push(42);
        assert!(super::single_png(&[Format::new("image/png", trailing)]).is_none());
        assert!(super::prepare_dib(b"not an image").is_err());
    }
}
