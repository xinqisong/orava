//! 系统钥匙串密钥管理：存放设备 Ed25519 私钥、256-bit 设备组密钥与离线信箱 S3 凭据，绝不明文落盘（AGENTS.md §3）。
//! - 正式构建：`io.github.xinqisong.orava`（与 `v0.1.5` 100% 一致，无缝继承既有配对与信箱凭据）
//! - 开发 / 测试构建：`io.github.xinqisong.orava.dev`（与正式版严格隔离）

use orava_mailbox::MailboxCredentials;
use orava_sync::{DeviceIdentity, GroupKey};
use serde::{Deserialize, Serialize};
use zeroize::{Zeroize, Zeroizing};

/// 正式版系统钥匙串服务名（与 `v0.1.5` 100% 一致）。
pub const SERVICE_PROD: &str = "io.github.xinqisong.orava";
/// 开发 / 测试构建系统钥匙串服务名。
pub const SERVICE_DEV: &str = "io.github.xinqisong.orava.dev";

/// 钥匙串账号名（与 `v0.1.5` `app/src-tauri/src/secrets.rs` 逐字一致）。
pub const ACCOUNT_IDENTITY: &str = "device_identity_secret_v1";
pub const ACCOUNT_GROUP_KEY: &str = "device_group_key_v1";
pub const ACCOUNT_MAILBOX_S3: &str = "mailbox_s3_credentials_v1";

pub const fn service_name_for(is_dev: bool) -> &'static str {
    if is_dev { SERVICE_DEV } else { SERVICE_PROD }
}

pub const fn current_service_name() -> &'static str {
    service_name_for(crate::is_dev_build())
}

pub fn load_or_create_identity() -> DeviceIdentity {
    let service = current_service_name();
    match read_key_32(service, ACCOUNT_IDENTITY) {
        Ok(Some(secret)) => DeviceIdentity::from_secret_bytes(secret),
        Ok(None) => {
            let generated = DeviceIdentity::generate();
            if write_key_32(service, ACCOUNT_IDENTITY, &generated.secret_bytes()).is_err() {
                tracing::warn!("failed to store device identity in OS keyring");
            }
            generated
        }
        Err(_) => {
            tracing::warn!("OS keyring unavailable for device identity; using ephemeral key");
            DeviceIdentity::generate()
        }
    }
}

pub fn load_or_create_group_key() -> GroupKey {
    let service = current_service_name();
    match read_key_32(service, ACCOUNT_GROUP_KEY) {
        Ok(Some(bytes)) => GroupKey::from_bytes(bytes),
        Ok(None) => {
            let generated = GroupKey::generate();
            if write_key_32(service, ACCOUNT_GROUP_KEY, generated.as_bytes()).is_err() {
                tracing::warn!("failed to store group key in OS keyring");
            }
            generated
        }
        Err(_) => {
            tracing::warn!("OS keyring unavailable for group key; using ephemeral key");
            GroupKey::generate()
        }
    }
}

pub fn store_group_key(key: &GroupKey) -> Result<(), ()> {
    write_key_32(current_service_name(), ACCOUNT_GROUP_KEY, key.as_bytes()).map_err(|_| {
        tracing::warn!("failed to update group key in OS keyring");
    })
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct StoredMailboxCredentials {
    access_key_id: String,
    secret_access_key: String,
}

impl Drop for StoredMailboxCredentials {
    fn drop(&mut self) {
        self.access_key_id.zeroize();
        self.secret_access_key.zeroize();
    }
}

pub fn encode_mailbox_credentials_json(
    creds: &MailboxCredentials,
) -> Result<Zeroizing<String>, String> {
    creds
        .validate()
        .map_err(|_| "invalid mailbox credentials".to_owned())?;
    let payload = StoredMailboxCredentials {
        access_key_id: creds.access_key_id().to_owned(),
        secret_access_key: creds.secret_access_key().to_owned(),
    };
    serde_json::to_string(&payload)
        .map(Zeroizing::new)
        .map_err(|_| "failed to encode mailbox credentials".to_owned())
}

pub fn decode_mailbox_credentials_json(raw: &str) -> Result<MailboxCredentials, String> {
    let mut parsed: StoredMailboxCredentials = serde_json::from_str(raw)
        .map_err(|_| "corrupted mailbox credentials in keyring".to_owned())?;
    let creds = MailboxCredentials::new(
        std::mem::take(&mut parsed.access_key_id),
        std::mem::take(&mut parsed.secret_access_key),
    );
    creds
        .validate()
        .map_err(|_| "corrupted mailbox credentials in keyring".to_owned())?;
    Ok(creds)
}

pub fn load_mailbox_credentials() -> Result<Option<MailboxCredentials>, String> {
    let entry = keyring::Entry::new(current_service_name(), ACCOUNT_MAILBOX_S3)
        .map_err(|_| "keyring unavailable".to_owned())?;
    match entry.get_password() {
        Ok(raw) => {
            let raw = Zeroizing::new(raw);
            decode_mailbox_credentials_json(&raw).map(Some)
        }
        Err(keyring::Error::NoEntry) => Ok(None),
        Err(_) => Err("failed to read mailbox credentials from keyring".to_owned()),
    }
}

pub fn save_mailbox_credentials(creds: &MailboxCredentials) -> Result<(), String> {
    let encoded = encode_mailbox_credentials_json(creds)?;
    let entry = keyring::Entry::new(current_service_name(), ACCOUNT_MAILBOX_S3)
        .map_err(|_| "keyring unavailable".to_owned())?;
    entry
        .set_password(&encoded)
        .map_err(|_| "failed to save mailbox credentials to keyring".to_owned())
}

pub fn clear_mailbox_credentials() -> Result<(), String> {
    let entry = keyring::Entry::new(current_service_name(), ACCOUNT_MAILBOX_S3)
        .map_err(|_| "keyring unavailable".to_owned())?;
    match entry.delete_credential() {
        Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
        Err(_) => Err("failed to clear mailbox credentials from keyring".to_owned()),
    }
}

fn read_key_32(service: &str, account: &str) -> Result<Option<[u8; 32]>, String> {
    let entry = keyring::Entry::new(service, account).map_err(|e| e.to_string())?;
    match entry.get_password() {
        Ok(hex) => decode_hex_32(&Zeroizing::new(hex))
            .map(Some)
            .ok_or_else(|| "corrupted 32-byte key in keyring".to_owned()),
        Err(keyring::Error::NoEntry) => Ok(None),
        Err(err) => Err(err.to_string()),
    }
}

fn write_key_32(service: &str, account: &str, bytes: &[u8; 32]) -> Result<(), String> {
    let entry = keyring::Entry::new(service, account).map_err(|e| e.to_string())?;
    entry
        .set_password(&Zeroizing::new(encode_hex(bytes)))
        .map_err(|e| e.to_string())
}

fn encode_hex(bytes: &[u8; 32]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(64);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

fn decode_hex_32(hex: &str) -> Option<[u8; 32]> {
    let raw = hex.trim().as_bytes();
    if raw.len() != 64 {
        return None;
    }
    let mut out = [0u8; 32];
    for (i, slot) in out.iter_mut().enumerate() {
        let hi = nibble(raw[i * 2])?;
        let lo = nibble(raw[i * 2 + 1])?;
        *slot = (hi << 4) | lo;
    }
    Some(out)
}

fn nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn keyring_service_and_accounts_align_with_v015_and_isolate_dev() {
        assert_eq!(service_name_for(false), "io.github.xinqisong.orava");
        assert_eq!(service_name_for(true), "io.github.xinqisong.orava.dev");
        assert_ne!(service_name_for(false), service_name_for(true));
        // 单元测试处于 debug 构建，运行时必须指向隔离开发服务名。
        assert_eq!(current_service_name(), "io.github.xinqisong.orava.dev");
        // 账号名与 v0.1.5 100% 逐字对齐，升级零重配对。
        assert_eq!(ACCOUNT_IDENTITY, "device_identity_secret_v1");
        assert_eq!(ACCOUNT_GROUP_KEY, "device_group_key_v1");
        assert_eq!(ACCOUNT_MAILBOX_S3, "mailbox_s3_credentials_v1");
    }

    #[test]
    fn mailbox_credentials_roundtrip() {
        let creds = MailboxCredentials::new("AKIAEXAMPLE01", "super-secret-value");
        let encoded = encode_mailbox_credentials_json(&creds).unwrap();
        let decoded = decode_mailbox_credentials_json(&encoded).unwrap();
        assert_eq!(decoded, creds);
    }
}
