//! 隔离实验版系统钥匙串密钥管理：使用独立服务名 `io.github.xinqisong.orava.gpui-exp`，
//! 绝不读取或覆盖正式版 (`io.github.xinqisong.orava`) 与开发版 (`io.github.xinqisong.orava.dev`) 凭据。

use orava_mailbox::MailboxCredentials;
use orava_sync::{DeviceIdentity, GroupKey};
use serde::{Deserialize, Serialize};
use zeroize::{Zeroize, Zeroizing};

/// GPUI 隔离实验版专用钥匙串服务名（Option 3A）。
pub const SERVICE_GPUI_EXP: &str = "io.github.xinqisong.orava.gpui-exp";

const ACCOUNT_IDENTITY: &str = "device_identity_secret_v1";
const ACCOUNT_GROUP_KEY: &str = "device_group_key_v1";
const ACCOUNT_MAILBOX_S3: &str = "mailbox_s3_credentials_v1";

pub fn load_or_create_identity() -> DeviceIdentity {
    match read_key_32(SERVICE_GPUI_EXP, ACCOUNT_IDENTITY) {
        Ok(Some(secret)) => DeviceIdentity::from_secret_bytes(secret),
        Ok(None) => {
            let generated = DeviceIdentity::generate();
            if write_key_32(
                SERVICE_GPUI_EXP,
                ACCOUNT_IDENTITY,
                &generated.secret_bytes(),
            )
            .is_err()
            {
                tracing::warn!("failed to store GPUI device identity in isolated keyring");
            }
            generated
        }
        Err(_) => {
            tracing::warn!("isolated keyring unavailable for device identity; using ephemeral key");
            DeviceIdentity::generate()
        }
    }
}

pub fn load_or_create_group_key() -> GroupKey {
    match read_key_32(SERVICE_GPUI_EXP, ACCOUNT_GROUP_KEY) {
        Ok(Some(bytes)) => GroupKey::from_bytes(bytes),
        Ok(None) => {
            let generated = GroupKey::generate();
            if write_key_32(SERVICE_GPUI_EXP, ACCOUNT_GROUP_KEY, generated.as_bytes()).is_err() {
                tracing::warn!("failed to store GPUI group key in isolated keyring");
            }
            generated
        }
        Err(_) => {
            tracing::warn!("isolated keyring unavailable for group key; using ephemeral key");
            GroupKey::generate()
        }
    }
}

pub fn store_group_key(key: &GroupKey) -> Result<(), ()> {
    write_key_32(SERVICE_GPUI_EXP, ACCOUNT_GROUP_KEY, key.as_bytes()).map_err(|_| {
        tracing::warn!("failed to update GPUI group key in isolated keyring");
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
    let entry = keyring::Entry::new(SERVICE_GPUI_EXP, ACCOUNT_MAILBOX_S3)
        .map_err(|_| "keyring unavailable".to_owned())?;
    match entry.get_password() {
        Ok(raw) => {
            let raw = Zeroizing::new(raw);
            decode_mailbox_credentials_json(&raw).map(Some)
        }
        Err(keyring::Error::NoEntry) => Ok(None),
        Err(_) => Err("failed to read mailbox credentials from isolated keyring".to_owned()),
    }
}

pub fn save_mailbox_credentials(creds: &MailboxCredentials) -> Result<(), String> {
    let encoded = encode_mailbox_credentials_json(creds)?;
    let entry = keyring::Entry::new(SERVICE_GPUI_EXP, ACCOUNT_MAILBOX_S3)
        .map_err(|_| "keyring unavailable".to_owned())?;
    entry
        .set_password(&encoded)
        .map_err(|_| "failed to save mailbox credentials to isolated keyring".to_owned())
}

pub fn clear_mailbox_credentials() -> Result<(), String> {
    let entry = keyring::Entry::new(SERVICE_GPUI_EXP, ACCOUNT_MAILBOX_S3)
        .map_err(|_| "keyring unavailable".to_owned())?;
    match entry.delete_credential() {
        Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
        Err(_) => Err("failed to clear mailbox credentials from isolated keyring".to_owned()),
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
    fn keyring_service_is_isolated_from_prod_and_dev() {
        assert_ne!(SERVICE_GPUI_EXP, "io.github.xinqisong.orava");
        assert_ne!(SERVICE_GPUI_EXP, "io.github.xinqisong.orava.dev");
    }

    #[test]
    fn mailbox_credentials_roundtrip() {
        let creds = MailboxCredentials::new("AKIAEXAMPLE01", "super-secret-value");
        let encoded = encode_mailbox_credentials_json(&creds).unwrap();
        let decoded = decode_mailbox_credentials_json(&encoded).unwrap();
        assert_eq!(decoded, creds);
    }
}
