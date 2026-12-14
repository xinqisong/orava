//! V1 envelope: immutable tag + version + crypto salt/nonce are authenticated as AAD.
//! Standard ring PBKDF2-HMAC-SHA256 / AES-256-GCM. No algorithm negotiation or unchecked KDF cost.
use std::fs::{self, File};
use std::io::{Read, Write};
use std::num::NonZeroU32;
use std::path::Path;

use orava_store::{BackupEntry, BackupScope};
use ring::{
    aead, pbkdf2,
    rand::{SecureRandom, SystemRandom},
};
use zeroize::Zeroizing;

use crate::backup_format::{MAX_PAYLOAD_BYTES, decode_payload, encode_payload};

const MAGIC: &[u8; 8] = b"ORAVABAK";
const VERSION: u8 = 1;
const SALT_SIZE: usize = 16;
const NONCE_SIZE: usize = 12;
const HEADER_SIZE: usize = MAGIC.len() + 1 + SALT_SIZE + NONCE_SIZE;
const TAG_SIZE: usize = 16;
const MAX_FILE_BYTES: usize = HEADER_SIZE + MAX_PAYLOAD_BYTES + TAG_SIZE;
const WORK_FACTOR: NonZeroU32 = match NonZeroU32::new(600_000) {
    Some(n) => n,
    None => unreachable!(),
};

pub(crate) const INVALID: &str = "backup_invalid_format";
pub(crate) const WRONG: &str = "backup_wrong_password_or_damaged";
pub(crate) const IO: &str = "backup_io_failed";
pub(crate) const TOO_LARGE: &str = "backup_too_large";
pub(crate) const DEST_EXISTS: &str = "backup_destination_exists";
pub(crate) const UNSUPPORTED: &str = "backup_unsupported";

fn key(password: &[u8], salt: &[u8]) -> Result<aead::LessSafeKey, &'static str> {
    let mut bytes = Zeroizing::new([0u8; 32]);
    pbkdf2::derive(
        pbkdf2::PBKDF2_HMAC_SHA256,
        WORK_FACTOR,
        salt,
        password,
        bytes.as_mut(),
    );
    let key = aead::UnboundKey::new(&aead::AES_256_GCM, bytes.as_ref()).map_err(|_| IO)?;
    Ok(aead::LessSafeKey::new(key))
}

pub(crate) fn random_token() -> Result<String, &'static str> {
    let mut bytes = [0u8; 16];
    SystemRandom::new().fill(&mut bytes).map_err(|_| IO)?;
    let mut token = String::with_capacity(32);
    const HEX: &[u8; 16] = b"0123456789abcdef";
    for byte in bytes {
        token.push(char::from(HEX[usize::from(byte >> 4)]));
        token.push(char::from(HEX[usize::from(byte & 0x0f)]));
    }
    Ok(token)
}

fn seal(
    scope: BackupScope,
    entries: &[BackupEntry],
    password: &[u8],
) -> Result<Vec<u8>, &'static str> {
    let mut payload = Zeroizing::new(encode_payload(scope, entries).ok_or(TOO_LARGE)?);
    let random = SystemRandom::new();
    let mut salt = [0u8; SALT_SIZE];
    let mut nonce = [0u8; NONCE_SIZE];
    random.fill(&mut salt).map_err(|_| IO)?;
    random.fill(&mut nonce).map_err(|_| IO)?;
    let mut out = Vec::with_capacity(HEADER_SIZE + payload.len() + TAG_SIZE);
    out.extend_from_slice(MAGIC);
    out.push(VERSION);
    out.extend_from_slice(&salt);
    out.extend_from_slice(&nonce);
    let tag = key(password, &salt)?
        .seal_in_place_separate_tag(
            aead::Nonce::assume_unique_for_key(nonce),
            aead::Aad::from(out.as_slice()),
            payload.as_mut_slice(),
        )
        .map_err(|_| IO)?;
    out.extend_from_slice(&payload);
    out.extend_from_slice(tag.as_ref());
    Ok(out)
}

fn read_header(bytes: &[u8]) -> Result<(&[u8], &[u8]), &'static str> {
    if bytes.len() > MAX_FILE_BYTES {
        return Err(TOO_LARGE);
    }
    if !bytes.starts_with(MAGIC) || bytes.len() < HEADER_SIZE + TAG_SIZE + 5 {
        return Err(INVALID);
    }
    if bytes[MAGIC.len()] != VERSION {
        return Err(UNSUPPORTED);
    }
    bytes.split_at_checked(HEADER_SIZE).ok_or(INVALID)
}

pub(crate) fn open(
    bytes: &[u8],
    password: &[u8],
) -> Result<(BackupScope, Vec<BackupEntry>), &'static str> {
    let (header, data) = read_header(bytes)?;
    let (salt, nonce) = header[MAGIC.len() + 1..].split_at(SALT_SIZE);
    let nonce = aead::Nonce::try_assume_unique_for_key(nonce).map_err(|_| INVALID)?;
    let mut in_out = Zeroizing::new(data.to_vec());
    let plain = key(password, salt)?
        .open_in_place(nonce, aead::Aad::from(header), in_out.as_mut_slice())
        .map_err(|_| WRONG)?;
    decode_payload(plain).ok_or(INVALID)
}

fn is_supported_path(path: &Path) -> bool {
    if !path.is_absolute() {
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

pub(crate) fn read_snapshot(path: &Path) -> Result<Vec<u8>, &'static str> {
    if !is_supported_path(path) {
        return Err(INVALID);
    }
    let meta = fs::metadata(path).map_err(|_| IO)?;
    if !meta.is_file() {
        return Err(INVALID);
    }
    if meta.len() > MAX_FILE_BYTES as u64 {
        return Err(TOO_LARGE);
    }
    let file = File::open(path).map_err(|_| IO)?;
    if !file.metadata().map_err(|_| IO)?.is_file() {
        return Err(INVALID);
    }
    let mut bytes = Vec::new();
    file.take(MAX_FILE_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| IO)?;
    read_header(&bytes)?;
    Ok(bytes)
}

pub(crate) fn write_new(
    path: &Path,
    scope: BackupScope,
    entries: &[BackupEntry],
    password: &[u8],
) -> Result<(), &'static str> {
    if !is_supported_path(path) {
        return Err(INVALID);
    }
    if path.try_exists().map_err(|_| IO)? {
        return Err(DEST_EXISTS);
    }
    let data = seal(scope, entries, password)?;
    let dir = path.parent().ok_or(INVALID)?;
    // Only authenticated ciphertext goes on disk. A cancelled/failed write never
    // modifies an existing destination. Same-directory no-clobber install.
    let mut tmp = tempfile::NamedTempFile::new_in(dir).map_err(|_| IO)?;
    tmp.write_all(&data).map_err(|_| IO)?;
    tmp.as_file_mut().sync_all().map_err(|_| IO)?;
    let _ = tmp.persist_noclobber(path).map_err(|e| {
        if e.error.kind() == std::io::ErrorKind::AlreadyExists {
            DEST_EXISTS
        } else {
            IO
        }
    })?;
    Ok(())
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use orava_store::BackupFormat;
    #[test]
    fn crypto_rejects_wrong_password_and_authenticated_changes() {
        let entry = BackupEntry {
            captured_ms: 1000,
            pinned: true,
            format: BackupFormat::Text,
            data: b"synthetic-fixture-text".to_vec(),
        };
        let entries = [entry];
        let password = b"synthetic-passphrase";
        let package = seal(BackupScope::Pinned, &entries, password).unwrap();
        assert!(
            !package
                .windows(entries[0].data.len())
                .any(|v| v == entries[0].data)
        );
        assert_ne!(
            seal(BackupScope::Pinned, &entries, password).unwrap(),
            package
        );
        let (scope, restored) = open(&package, password).ok().unwrap();
        assert!(scope == BackupScope::Pinned && restored[0].pinned);
        assert_eq!(restored[0].data, entries[0].data);
        assert_eq!(open(&package, b"incorrect").err(), Some(WRONG));
        let mut tampered = package.clone();
        *tampered.last_mut().unwrap() ^= 1;
        assert_eq!(open(&tampered, password).err(), Some(WRONG));
        let mut version = package.clone();
        version[8] = 42;
        assert_eq!(open(&version, password).err(), Some(UNSUPPORTED));
        let mut salt = package.clone();
        salt[9] ^= 1;
        assert_eq!(open(&salt, password).err(), Some(WRONG));

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("fixture.oravabackup");
        write_new(&path, BackupScope::Pinned, &entries, password).unwrap();
        assert_eq!(
            write_new(&path, BackupScope::Pinned, &entries, password).err(),
            Some(DEST_EXISTS)
        );
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
        assert_eq!(
            open(&read_snapshot(&path).unwrap(), password)
                .ok()
                .unwrap()
                .1[0]
                .data,
            entries[0].data
        );
    }
}
