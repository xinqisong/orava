//! 同步安全密码学原语：
//! - 设备 Ed25519 密钥对（公钥即 `DeviceId`）与成员 Op（`DeviceAdded`/`DeviceRemoved`）签名验签
//! - 256-bit 设备组密钥（用于配对下发与未来离线信箱派生）
//! - 扫码 / 邀请码配对的一次性 128-bit 密钥与 HMAC-SHA256 挑战应答

use ed25519_dalek::{Signature, Signer, SigningKey, Verifier, VerifyingKey};
use hmac::{Hmac, KeyInit, Mac};
use orava_core::{DeviceId, Hlc};
use rand::Rng;
use serde::{Deserialize, Serialize};
use sha2::Sha256;

use crate::error::SyncError;
use crate::protocol::{DeviceInfo, SignatureBytes};

type HmacSha256 = Hmac<Sha256>;

const DOMAIN_DEVICE_ADDED: &[u8] = b"orava:member:add:v1:";
const DOMAIN_DEVICE_REMOVED: &[u8] = b"orava:member:remove:v1:";
const DOMAIN_PAIR_CHALLENGE: &[u8] = b"orava:pair:hmac:v1:";

/// 本机设备 Ed25519 身份（私钥由 `app` 存放在系统钥匙串中，绝不明文落盘）。
#[derive(Clone)]
pub struct DeviceIdentity {
    signing_key: SigningKey,
}

impl DeviceIdentity {
    /// 生成新的随机 Ed25519 设备身份。
    pub fn generate() -> Self {
        let mut secret = [0u8; 32];
        rand::rng().fill_bytes(&mut secret);
        Self::from_secret_bytes(secret)
    }

    /// 从 32 字节私钥种子恢复设备身份。
    pub fn from_secret_bytes(secret: [u8; 32]) -> Self {
        Self {
            signing_key: SigningKey::from_bytes(&secret),
        }
    }

    /// 导出 32 字节私钥种子（仅用于存入系统钥匙串或传递给 `iroh::SecretKey`）。
    pub fn secret_bytes(&self) -> [u8; 32] {
        self.signing_key.to_bytes()
    }

    /// 返回 32 字节 Ed25519 公钥作为全网唯一的 [`DeviceId`]。
    pub fn device_id(&self) -> DeviceId {
        DeviceId::from_bytes(self.signing_key.verifying_key().to_bytes())
    }

    /// 对 `DeviceAdded` 成员变更进行域分离签名。
    pub fn sign_device_added(&self, device: &DeviceInfo, hlc: Hlc) -> SignatureBytes {
        let msg = device_added_signing_bytes(device, hlc);
        let sig = self.signing_key.sign(&msg);
        SignatureBytes::from_array(sig.to_bytes())
    }

    /// 对 `DeviceRemoved` 成员变更进行域分离签名。
    pub fn sign_device_removed(&self, target: DeviceId, hlc: Hlc) -> SignatureBytes {
        let msg = device_removed_signing_bytes(target, hlc);
        let sig = self.signing_key.sign(&msg);
        SignatureBytes::from_array(sig.to_bytes())
    }
}

/// 校验 `DeviceAdded` 成员 Op 的 Ed25519 签名。
pub fn verify_device_added(
    signer: DeviceId,
    device: &DeviceInfo,
    hlc: Hlc,
    signature: &SignatureBytes,
) -> bool {
    let Some(sig_arr) = signature.to_array() else {
        return false;
    };
    let Ok(vk) = VerifyingKey::from_bytes(signer.as_bytes()) else {
        return false;
    };
    let sig = Signature::from_bytes(&sig_arr);
    let msg = device_added_signing_bytes(device, hlc);
    vk.verify(&msg, &sig).is_ok()
}

/// 校验 `DeviceRemoved` 成员 Op 的 Ed25519 签名。
pub fn verify_device_removed(
    signer: DeviceId,
    target: DeviceId,
    hlc: Hlc,
    signature: &SignatureBytes,
) -> bool {
    let Some(sig_arr) = signature.to_array() else {
        return false;
    };
    let Ok(vk) = VerifyingKey::from_bytes(signer.as_bytes()) else {
        return false;
    };
    let sig = Signature::from_bytes(&sig_arr);
    let msg = device_removed_signing_bytes(target, hlc);
    vk.verify(&msg, &sig).is_ok()
}

fn device_added_signing_bytes(device: &DeviceInfo, hlc: Hlc) -> Vec<u8> {
    let mut buf = Vec::with_capacity(128);
    buf.extend_from_slice(DOMAIN_DEVICE_ADDED);
    buf.extend_from_slice(device.device_id.as_bytes());
    buf.extend_from_slice(&hlc.to_i64().to_be_bytes());
    buf.extend_from_slice(&(device.name.len() as u32).to_be_bytes());
    buf.extend_from_slice(device.name.as_bytes());
    buf.extend_from_slice(&(device.platform.len() as u32).to_be_bytes());
    buf.extend_from_slice(device.platform.as_bytes());
    buf
}

fn device_removed_signing_bytes(target: DeviceId, hlc: Hlc) -> Vec<u8> {
    let mut buf = Vec::with_capacity(64);
    buf.extend_from_slice(DOMAIN_DEVICE_REMOVED);
    buf.extend_from_slice(target.as_bytes());
    buf.extend_from_slice(&hlc.to_i64().to_be_bytes());
    buf
}

/// 256-bit 设备组共享密钥（第一台设备生成，配对时经 QUIC 加密通道分发）。
#[derive(Clone, Eq, PartialEq)]
pub struct GroupKey([u8; 32]);

impl GroupKey {
    pub fn generate() -> Self {
        let mut bytes = [0u8; 32];
        rand::rng().fill_bytes(&mut bytes);
        Self(bytes)
    }

    pub const fn from_bytes(bytes: [u8; 32]) -> Self {
        Self(bytes)
    }

    pub const fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }
}

/// 默认配对邀请有效期（5 分钟，见 sync-design.md §3.1）。
pub const DEFAULT_INVITE_TTL_MS: u64 = 5 * 60 * 1_000;

/// 一次性扫码 / 邀请码配对载荷。
#[derive(Debug, Clone, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PairingInvite {
    pub node_id: DeviceId,
    pub device_name: String,
    pub platform: String,
    pub relay_url: Option<String>,
    pub direct_addrs: Vec<String>,
    pub secret: [u8; 16],
    pub expires_at_ms: u64,
}

impl PairingInvite {
    /// 生成一条新的 128-bit 随机一次性配对邀请。
    pub fn generate(
        node_id: DeviceId,
        device_name: impl Into<String>,
        platform: impl Into<String>,
        relay_url: Option<String>,
        direct_addrs: Vec<String>,
        now_ms: u64,
    ) -> Self {
        let mut secret = [0u8; 16];
        rand::rng().fill_bytes(&mut secret);
        Self {
            node_id,
            device_name: device_name.into(),
            platform: platform.into(),
            relay_url,
            direct_addrs,
            secret,
            expires_at_ms: now_ms.saturating_add(DEFAULT_INVITE_TTL_MS),
        }
    }

    pub fn is_expired(&self, now_ms: u64) -> bool {
        now_ms > self.expires_at_ms
    }

    /// 编码为紧凑的 `orava-pair:v1:<hex>` 文本，便于二维码或直接复制粘贴配对。
    pub fn encode_token(&self) -> Result<String, SyncError> {
        let raw = postcard::to_allocvec(self).map_err(|e| SyncError::Codec(e.to_string()))?;
        Ok(format!("orava-pair:v1:{}", encode_hex(&raw)))
    }

    /// 解析 `orava-pair:v1:<hex>` 配对码。
    pub fn decode_token(token: &str) -> Result<Self, SyncError> {
        let trimmed = token.trim();
        let hex = trimmed
            .strip_prefix("orava-pair:v1:")
            .ok_or_else(|| SyncError::Pairing("invalid pairing token prefix".to_owned()))?;
        let bytes = decode_hex(hex)
            .ok_or_else(|| SyncError::Pairing("invalid hex in pairing token".to_owned()))?;
        postcard::from_bytes(&bytes).map_err(|e| SyncError::Pairing(e.to_string()))
    }
}

/// 配对握手消息（ALPN `orava-pair/1`）。
#[derive(Debug, Clone, Eq, PartialEq, Serialize, Deserialize)]
pub enum PairWireMsg {
    /// 加入方发起配对流（QUIC 双向流需由客户端先写字节触发对端 accept_bi）。
    Hello,
    /// 邀请方发送随机 128-bit 挑战 nonce。
    Challenge { nonce: [u8; 16] },
    /// 加入方回复自己的设备信息 + `HMAC(secret, domain || nonce || joiner_id)`。
    Response { joiner: DeviceInfo, mac: [u8; 32] },
    /// 邀请方验证通过后返回自己的设备信息、256-bit 设备组密钥与签名的 `DeviceAdded` 通知。
    Accepted {
        inviter: DeviceInfo,
        group_key: [u8; 32],
    },
    /// 验证失败或邀请过期。
    Rejected { reason: String },
}

/// 生成 128-bit 配对随机挑战 nonce。
pub fn random_challenge_nonce() -> [u8; 16] {
    let mut nonce = [0u8; 16];
    rand::rng().fill_bytes(&mut nonce);
    nonce
}

/// 计算配对挑战应答 HMAC-SHA256。
pub fn compute_pairing_mac(
    secret: &[u8; 16],
    nonce: &[u8; 16],
    joiner_id: DeviceId,
) -> Result<[u8; 32], SyncError> {
    let mut mac = <HmacSha256 as KeyInit>::new_from_slice(secret)
        .map_err(|e| SyncError::Pairing(e.to_string()))?;
    mac.update(DOMAIN_PAIR_CHALLENGE);
    mac.update(nonce);
    mac.update(joiner_id.as_bytes());
    let tag = mac.finalize().into_bytes();
    <[u8; 32]>::try_from(tag.as_slice())
        .map_err(|_| SyncError::Pairing("unexpected HMAC output length".to_owned()))
}

/// 常量时间校验配对挑战应答 MAC。
pub fn verify_pairing_mac(
    secret: &[u8; 16],
    nonce: &[u8; 16],
    joiner_id: DeviceId,
    candidate: &[u8; 32],
) -> bool {
    let Ok(mut mac) = <HmacSha256 as KeyInit>::new_from_slice(secret) else {
        return false;
    };
    mac.update(DOMAIN_PAIR_CHALLENGE);
    mac.update(nonce);
    mac.update(joiner_id.as_bytes());
    mac.verify_slice(candidate).is_ok()
}

fn encode_hex(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

fn decode_hex(hex: &str) -> Option<Vec<u8>> {
    let raw = hex.as_bytes();
    if !raw.len().is_multiple_of(2) {
        return None;
    }
    let mut out = Vec::with_capacity(raw.len() / 2);
    let (chunks, _) = raw.as_chunks::<2>();
    for pair in chunks {
        let hi = nibble(pair[0])?;
        let lo = nibble(pair[1])?;
        out.push((hi << 4) | lo);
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
