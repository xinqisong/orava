//! Windows native file picker. File paths never pass through the WebView.
#![allow(unsafe_code)]

use std::ffi::OsString;
use std::os::windows::ffi::OsStringExt;
use std::path::PathBuf;

use windows::Win32::Foundation::HWND;
use windows::Win32::UI::Controls::Dialogs::{
    CommDlgExtendedError, GetOpenFileNameW, GetSaveFileNameW, OFN_DONTADDTORECENT, OFN_EXPLORER,
    OFN_FILEMUSTEXIST, OFN_NOCHANGEDIR, OFN_NODEREFERENCELINKS, OFN_PATHMUSTEXIST, OPENFILENAMEW,
};
use windows::core::{PWSTR, w};

pub fn pick_backup_path(
    owner: isize,
    save: bool,
) -> Result<Option<PathBuf>, crate::BackupPickerError> {
    // SAFETY: OPENFILENAMEW borrows UTF-16 NUL-terminated buffers for the duration
    // of a synchronous system dialog. All pointers point to independently owned
    // buffers that remain alive until return; the supplied owner is the settings HWND.
    let mut buffer = vec![0u16; 32_768];
    if save {
        for (dst, src) in buffer
            .iter_mut()
            .zip("Orava-backup.oravabackup".encode_utf16())
        {
            *dst = src;
        }
    }
    let mut input = OPENFILENAMEW {
        lStructSize: size_of::<OPENFILENAMEW>() as u32,
        hwndOwner: HWND(owner as *mut core::ffi::c_void),
        lpstrFilter: w!("Orava encrypted backup (*.oravabackup)\0*.oravabackup\0\0"),
        lpstrFile: PWSTR(buffer.as_mut_ptr()),
        nMaxFile: buffer.len() as u32,
        lpstrDefExt: w!("oravabackup"),
        Flags: OFN_DONTADDTORECENT
            | OFN_EXPLORER
            | OFN_NOCHANGEDIR
            | OFN_NODEREFERENCELINKS
            | OFN_PATHMUSTEXIST,
        ..Default::default()
    };
    if !save {
        input.Flags |= OFN_FILEMUSTEXIST;
    }
    let success = unsafe {
        if save {
            GetSaveFileNameW(&mut input)
        } else {
            GetOpenFileNameW(&mut input)
        }
    }
    .as_bool();
    if !success {
        // SAFETY: this thread has just returned from the common dialog API.
        return if unsafe { CommDlgExtendedError() }.0 == 0 {
            Ok(None)
        } else {
            Err(crate::BackupPickerError)
        };
    }
    let end = buffer
        .iter()
        .position(|&c| c == 0)
        .ok_or(crate::BackupPickerError)?;
    let path = PathBuf::from(OsString::from_wide(&buffer[..end]));
    if !path.is_absolute()
        || !path
            .extension()
            .and_then(|s| s.to_str())
            .is_some_and(|s| s.eq_ignore_ascii_case("oravabackup"))
    {
        return Err(crate::BackupPickerError);
    }
    Ok(Some(path))
}
