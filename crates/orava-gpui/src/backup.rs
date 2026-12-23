//! 与正式版完全兼容的 ORAVABAK v1 加密备份（PBKDF2-HMAC-SHA256 600k + AES-256-GCM）。

use std::fs::{self, File};
use std::io::{Read, Write};
use std::num::NonZeroU32;
use std::path::Path;

use orava_store::{
    BACKUP_MAX_DATA_BYTES, BACKUP_MAX_FORMAT_BYTES, BACKUP_MAX_ITEMS, BackupEntry, BackupFormat,
    BackupScope, valid_format,
};
use ring::{
    aead, pbkdf2,
    rand::{SecureRandom, SystemRandom},
};
use zeroize::{Zeroize, Zeroizing};

const MAGIC: &[u8; 8] = b"ORAVABAK";
const VERSION: u8 = 1;
const SALT_SIZE: usize = 16;
const NONCE_SIZE: usize = 12;
const HEADER_SIZE: usize = MAGIC.len() + 1 + SALT_SIZE + NONCE_SIZE;
const TAG_SIZE: usize = 16;
const MAX_PAYLOAD_BYTES: usize = BACKUP_MAX_DATA_BYTES + BACKUP_MAX_ITEMS * 14 + 5;
const MAX_FILE_BYTES: usize = HEADER_SIZE + MAX_PAYLOAD_BYTES + TAG_SIZE;
const WORK_FACTOR: NonZeroU32 = match NonZeroU32::new(600_000) {
    Some(n) => n,
    None => unreachable!(),
};

pub const ERR_INVALID: &str = "这不是受支持的 Orava 加密备份文件";
pub const ERR_WRONG: &str = "密码不正确，或备份文件已损坏";
pub const ERR_IO: &str = "无法读写备份文件，请检查路径权限与磁盘空间";
pub const ERR_TOO_LARGE: &str = "备份超出当前版本支持的大小上限";
pub const ERR_DEST_EXISTS: &str = "目标文件已存在，请选择其他文件名";
pub const ERR_UNSUPPORTED: &str = "此版本不支持该备份格式版本";

fn encode_payload(scope: BackupScope, entries: &[BackupEntry]) -> Option<Vec<u8>> {
    if entries.len() > BACKUP_MAX_ITEMS {
        return None;
    }
    let size = entries.iter().try_fold(5, |sum: usize, e| {
        sum.checked_add(14)?.checked_add(e.data.len())
    })?;
    if size > MAX_PAYLOAD_BYTES {
        return None;
    }
    let mut payload = Vec::with_capacity(size);
    payload.push(match scope {
        BackupScope::All => 0,
        BackupScope::Pinned => 1,
    });
    payload.extend_from_slice(&(entries.len() as u32).to_le_bytes());
    for entry in entries {
        payload.extend_from_slice(&entry.captured_ms.to_le_bytes());
        payload.push(u8::from(entry.pinned));
        payload.push(match entry.format {
            BackupFormat::Text => 0,
            BackupFormat::Png => 1,
        });
        payload.extend_from_slice(&(entry.data.len() as u32).to_le_bytes());
        payload.extend_from_slice(&entry.data);
    }
    Some(payload)
}

fn decode_payload(mut payload: &[u8]) -> Option<(BackupScope, Vec<BackupEntry>)> {
    if payload.len() > MAX_PAYLOAD_BYTES {
        return None;
    }
    let [scope] = take::<1>(&mut payload)?;
    let scope = match scope {
        0 => BackupScope::All,
        1 => BackupScope::Pinned,
        _ => return None,
    };
    let count = u32::from_le_bytes(take(&mut payload)?) as usize;
    if count > BACKUP_MAX_ITEMS || payload.len() < count * 14 {
        return None;
    }
    struct Pending(Vec<BackupEntry>);
    impl Drop for Pending {
        fn drop(&mut self) {
            for entry in &mut self.0 {
                entry.data.zeroize();
            }
        }
    }
    let mut entries = Pending(Vec::with_capacity(count));
    let mut data_total = 0_usize;
    for _ in 0..count {
        let captured_ms = u64::from_le_bytes(take(&mut payload)?);
        let [pin] = take::<1>(&mut payload)?;
        let pinned = match pin {
            0 => false,
            1 => true,
            _ => return None,
        };
        if scope == BackupScope::Pinned && !pinned {
            return None;
        }
        let [format] = take::<1>(&mut payload)?;
        let format = match format {
            0 => BackupFormat::Text,
            1 => BackupFormat::Png,
            _ => return None,
        };
        let size = u32::from_le_bytes(take(&mut payload)?) as usize;
        data_total = data_total.checked_add(size)?;
        if size > BACKUP_MAX_FORMAT_BYTES || data_total > BACKUP_MAX_DATA_BYTES {
            return None;
        }
        let (raw, rest) = payload.split_at_checked(size)?;
        if !valid_format(format, raw) {
            return None;
        }
        entries.0.push(BackupEntry {
            captured_ms,
            pinned,
            format,
            data: raw.to_vec(),
        });
        payload = rest;
    }
    payload
        .is_empty()
        .then(|| (scope, std::mem::take(&mut entries.0)))
}

fn take<const N: usize>(payload: &mut &[u8]) -> Option<[u8; N]> {
    let (prefix, rest) = payload.split_first_chunk::<N>()?;
    *payload = rest;
    Some(*prefix)
}

fn derive_key(password: &[u8], salt: &[u8]) -> Result<aead::LessSafeKey, &'static str> {
    let mut bytes = Zeroizing::new([0u8; 32]);
    pbkdf2::derive(
        pbkdf2::PBKDF2_HMAC_SHA256,
        WORK_FACTOR,
        salt,
        password,
        bytes.as_mut(),
    );
    let key = aead::UnboundKey::new(&aead::AES_256_GCM, bytes.as_ref()).map_err(|_| ERR_IO)?;
    Ok(aead::LessSafeKey::new(key))
}

fn seal(
    scope: BackupScope,
    entries: &[BackupEntry],
    password: &[u8],
) -> Result<Vec<u8>, &'static str> {
    let mut payload = Zeroizing::new(encode_payload(scope, entries).ok_or(ERR_TOO_LARGE)?);
    let random = SystemRandom::new();
    let mut salt = [0u8; SALT_SIZE];
    let mut nonce = [0u8; NONCE_SIZE];
    random.fill(&mut salt).map_err(|_| ERR_IO)?;
    random.fill(&mut nonce).map_err(|_| ERR_IO)?;
    let mut out = Vec::with_capacity(HEADER_SIZE + payload.len() + TAG_SIZE);
    out.extend_from_slice(MAGIC);
    out.push(VERSION);
    out.extend_from_slice(&salt);
    out.extend_from_slice(&nonce);
    let tag = derive_key(password, &salt)?
        .seal_in_place_separate_tag(
            aead::Nonce::assume_unique_for_key(nonce),
            aead::Aad::from(out.as_slice()),
            payload.as_mut_slice(),
        )
        .map_err(|_| ERR_IO)?;
    out.extend_from_slice(&payload);
    out.extend_from_slice(tag.as_ref());
    Ok(out)
}

fn read_header(bytes: &[u8]) -> Result<(&[u8], &[u8]), &'static str> {
    if bytes.len() > MAX_FILE_BYTES {
        return Err(ERR_TOO_LARGE);
    }
    if !bytes.starts_with(MAGIC) || bytes.len() < HEADER_SIZE + TAG_SIZE + 5 {
        return Err(ERR_INVALID);
    }
    if bytes[MAGIC.len()] != VERSION {
        return Err(ERR_UNSUPPORTED);
    }
    bytes.split_at_checked(HEADER_SIZE).ok_or(ERR_INVALID)
}

pub fn open_bytes(
    bytes: &[u8],
    password: &[u8],
) -> Result<(BackupScope, Vec<BackupEntry>), &'static str> {
    let (header, data) = read_header(bytes)?;
    let (salt, nonce) = header[MAGIC.len() + 1..].split_at(SALT_SIZE);
    let nonce = aead::Nonce::try_assume_unique_for_key(nonce).map_err(|_| ERR_INVALID)?;
    let mut in_out = Zeroizing::new(data.to_vec());
    let plain = derive_key(password, salt)?
        .open_in_place(nonce, aead::Aad::from(header), in_out.as_mut_slice())
        .map_err(|_| ERR_WRONG)?;
    decode_payload(plain).ok_or(ERR_INVALID)
}

fn is_supported_path(path: &Path) -> bool {
    if !crate::runtime::safe_user_file(path) {
        return false;
    }
    let s = path.as_os_str().to_string_lossy().to_ascii_uppercase();
    if s.starts_with(r"\\.\") || s.starts_with(r"\\?\GLOBALROOT\") || s.starts_with(r"\\?\PIPE\") {
        return false;
    }
    path.extension()
        .and_then(|p| p.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("oravabackup"))
}

pub fn read_file(path: &Path) -> Result<Vec<u8>, &'static str> {
    if !is_supported_path(path) {
        return Err(ERR_INVALID);
    }
    let meta = fs::metadata(path).map_err(|_| ERR_IO)?;
    if !meta.is_file() {
        return Err(ERR_INVALID);
    }
    if meta.len() > MAX_FILE_BYTES as u64 {
        return Err(ERR_TOO_LARGE);
    }
    let file = File::open(path).map_err(|_| ERR_IO)?;
    let mut bytes = Vec::new();
    file.take(MAX_FILE_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| ERR_IO)?;
    read_header(&bytes)?;
    Ok(bytes)
}

pub fn write_new_file(
    path: &Path,
    scope: BackupScope,
    entries: &[BackupEntry],
    password: &[u8],
) -> Result<(), &'static str> {
    if !is_supported_path(path) {
        return Err(ERR_INVALID);
    }
    if path.try_exists().map_err(|_| ERR_IO)? {
        return Err(ERR_DEST_EXISTS);
    }
    let data = seal(scope, entries, password)?;
    let dir = path.parent().ok_or(ERR_INVALID)?;
    let mut tmp = tempfile::NamedTempFile::new_in(dir).map_err(|_| ERR_IO)?;
    tmp.write_all(&data).map_err(|_| ERR_IO)?;
    tmp.as_file_mut().sync_all().map_err(|_| ERR_IO)?;
    let _ = tmp.persist_noclobber(path).map_err(|e| {
        if e.error.kind() == std::io::ErrorKind::AlreadyExists {
            ERR_DEST_EXISTS
        } else {
            ERR_IO
        }
    })?;
    Ok(())
}

pub fn validate_export_password(password: &str) -> Result<(), &'static str> {
    if password.chars().count() < 12 || password.len() > 256 || password.trim().is_empty() {
        return Err("密码至少 12 个字符、不超过 256 字节，且不能全为空白");
    }
    Ok(())
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn encrypted_backup_roundtrip_and_wrong_password() {
        let entry = BackupEntry {
            captured_ms: 1_700_000_000_000,
            pinned: true,
            format: BackupFormat::Text,
            data: b"orava-gpui-backup-test".to_vec(),
        };
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("test.oravabackup");
        let pw = b"correct-horse-battery";
        write_new_file(&path, BackupScope::Pinned, &[entry], pw).unwrap();
        let raw = read_file(&path).unwrap();
        let (scope, entries) = open_bytes(&raw, pw).unwrap();
        assert!(scope == BackupScope::Pinned);
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].data, b"orava-gpui-backup-test");
        assert!(open_bytes(&raw, b"wrong-password-123").is_err());
    }
}
