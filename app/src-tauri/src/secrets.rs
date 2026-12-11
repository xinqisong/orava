//! 系统钥匙串密钥管理：存放设备 Ed25519 私钥与 256-bit 设备组密钥，绝不明文落盘（AGENTS.md §3）。

use orava_sync::{DeviceIdentity, GroupKey};

const SERVICE_PROD: &str = "io.github.xinqisong.orava";
const SERVICE_DEV: &str = "io.github.xinqisong.orava.dev";

const ACCOUNT_IDENTITY: &str = "device_identity_secret_v1";
const ACCOUNT_GROUP_KEY: &str = "device_group_key_v1";

fn service_name(is_dev: bool) -> &'static str {
    if is_dev { SERVICE_DEV } else { SERVICE_PROD }
}

/// 从系统钥匙串加载或首次生成本机 Ed25519 设备身份。
///
/// 若当前环境无可用系统钥匙串（如无头 Linux 容器），仅回退为内存临时身份并记录告警，绝不落盘明文。
pub fn load_or_create_identity(is_dev: bool) -> DeviceIdentity {
    let service = service_name(is_dev);
    match read_key_32(service, ACCOUNT_IDENTITY) {
        Ok(Some(secret)) => DeviceIdentity::from_secret_bytes(secret),
        Ok(None) => {
            let generated = DeviceIdentity::generate();
            if let Err(err) = write_key_32(service, ACCOUNT_IDENTITY, &generated.secret_bytes()) {
                tracing::warn!(error = %err, "failed to store device identity in OS keyring");
            }
            generated
        }
        Err(err) => {
            tracing::warn!(error = %err, "OS keyring unavailable for device identity; using ephemeral key");
            DeviceIdentity::generate()
        }
    }
}

/// 从系统钥匙串加载或首次生成 256-bit 设备组密钥。
pub fn load_or_create_group_key(is_dev: bool) -> GroupKey {
    let service = service_name(is_dev);
    match read_key_32(service, ACCOUNT_GROUP_KEY) {
        Ok(Some(bytes)) => GroupKey::from_bytes(bytes),
        Ok(None) => {
            let generated = GroupKey::generate();
            if let Err(err) = write_key_32(service, ACCOUNT_GROUP_KEY, generated.as_bytes()) {
                tracing::warn!(error = %err, "failed to store group key in OS keyring");
            }
            generated
        }
        Err(err) => {
            tracing::warn!(error = %err, "OS keyring unavailable for group key; using ephemeral key");
            GroupKey::generate()
        }
    }
}

/// 更新系统钥匙串中的设备组密钥（配对加入或移除设备轮换密钥时调用）。
pub fn store_group_key(is_dev: bool, key: &GroupKey) {
    let service = service_name(is_dev);
    if let Err(err) = write_key_32(service, ACCOUNT_GROUP_KEY, key.as_bytes()) {
        tracing::warn!(error = %err, "failed to update group key in OS keyring");
    }
}

fn read_key_32(service: &str, account: &str) -> Result<Option<[u8; 32]>, String> {
    let entry = keyring::Entry::new(service, account).map_err(|e| e.to_string())?;
    match entry.get_password() {
        Ok(hex) => decode_hex_32(&hex)
            .map(Some)
            .ok_or_else(|| "corrupted 32-byte key in keyring".to_owned()),
        Err(keyring::Error::NoEntry) => Ok(None),
        Err(err) => Err(err.to_string()),
    }
}

fn write_key_32(service: &str, account: &str, bytes: &[u8; 32]) -> Result<(), String> {
    let entry = keyring::Entry::new(service, account).map_err(|e| e.to_string())?;
    entry
        .set_password(&encode_hex(bytes))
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
