//! 离线信箱密码学原语：
//! - 从 256-bit `GroupKey` 经 HKDF-SHA256 派生 4 把用途隔离的子密钥（`group_id`、`ops_key`、`blobs_key`、`cfg_key`）
//! - 统一 `AES-256-GCM` 密文帧（5 字节版本头 + 12 字节随机 nonce + 密文与 16 字节认证标签）与路径/用途 AAD
//! - `blob_key = keyed_blake3(blobs_key, content_hash)` 隐藏云端明文内容哈希
//! - `MailboxConfigEnvelope` 供第 2 棒 P2P `orava-cfg/1` 直接复用加解密

use orava_core::{ContentHash, DeviceId, Hlc};
use orava_sync::GroupKey;
use ring::aead::{AES_256_GCM, Aad, LessSafeKey, NONCE_LEN, Nonce, UnboundKey};
use ring::hkdf::{self, HKDF_SHA256, KeyType};
use ring::rand::{SecureRandom, SystemRandom};
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

use crate::config::{MailboxConfig, MailboxCredentials};
use crate::error::MailboxError;

/// 密文帧魔数与版本号（`ORMB` + `v1`）。
pub const CIPHER_HEADER_V1: [u8; 5] = *b"ORMB\x01";
/// 配置信封协议版本号。
pub const CONFIG_ENVELOPE_VERSION: u8 = 1;

const HKDF_SALT: &[u8] = b"orava:mailbox:hkdf:v1";
const INFO_GROUP_ID: &[u8] = b"orava:mailbox:group-id:v1";
const INFO_OPS_KEY: &[u8] = b"orava:mailbox:ops-key:v1";
const INFO_BLOBS_KEY: &[u8] = b"orava:mailbox:blobs-key:v1";
const INFO_CFG_KEY: &[u8] = b"orava:mailbox:cfg-key:v1";

/// `ring::hkdf::Okm::expand` 所需的固定 32 字节长度标记。
struct KeyLen32;

impl KeyType for KeyLen32 {
    fn len(&self) -> usize {
        32
    }
}

/// 基于设备组密钥派生的离线信箱密码学上下文。
#[derive(Clone)]
pub struct MailboxCrypto {
    group_id: String,
    ops_key: Zeroizing<[u8; 32]>,
    blobs_key: Zeroizing<[u8; 32]>,
    cfg_key: Zeroizing<[u8; 32]>,
    rng: SystemRandom,
}

impl std::fmt::Debug for MailboxCrypto {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MailboxCrypto")
            .field("group_id", &self.group_id)
            .field("keys", &"<redacted>")
            .finish()
    }
}

impl MailboxCrypto {
    /// 从已配对设备共享的 256-bit `GroupKey` 派生 4 把独立子密钥。
    pub fn from_group_key(group_key: &GroupKey) -> Result<Self, MailboxError> {
        let salt = hkdf::Salt::new(HKDF_SHA256, HKDF_SALT);
        let prk = salt.extract(group_key.as_bytes());

        let group_id_bytes = expand_32(&prk, INFO_GROUP_ID)?;
        let ops_key = expand_32(&prk, INFO_OPS_KEY)?;
        let blobs_key = expand_32(&prk, INFO_BLOBS_KEY)?;
        let cfg_key = expand_32(&prk, INFO_CFG_KEY)?;

        Ok(Self {
            group_id: encode_hex(&*group_id_bytes),
            ops_key,
            blobs_key,
            cfg_key,
            rng: SystemRandom::new(),
        })
    }

    /// 返回云端命名空间目录名（64 位小写 hex）。
    pub fn group_id(&self) -> &str {
        &self.group_id
    }

    /// 计算云端 Blob 对象名：`keyed_blake3(blobs_key, content_hash)`，避免向云端泄露真实内容哈希。
    pub fn blob_key(&self, content_hash: ContentHash) -> String {
        blake3::keyed_hash(&self.blobs_key, content_hash.as_bytes())
            .to_hex()
            .to_string()
    }

    /// 生成指定字节数的密码学安全随机十六进制串（用于探针对象名等）。
    pub fn random_hex(&self, byte_len: usize) -> Result<String, MailboxError> {
        let mut buf = vec![0u8; byte_len];
        self.rng
            .fill(&mut buf)
            .map_err(|_| MailboxError::CryptoMismatch)?;
        Ok(encode_hex(&buf))
    }

    /// 构造 Head 对象 AAD，绑定组 ID 与设备 ID，防止跨路径/跨设备替换。
    pub fn head_aad(&self, device_id: DeviceId) -> String {
        format!("orava:v1:head:{}/{}", self.group_id, device_id.to_hex())
    }

    /// 构造 Ops 批次对象 AAD，绑定组 ID、设备 ID 与精确序号区间。
    pub fn ops_aad(&self, device_id: DeviceId, seq_from: u64, seq_to: u64) -> String {
        format!(
            "orava:v1:ops:{}/{}/{seq_from:012}-{seq_to:012}",
            self.group_id,
            device_id.to_hex()
        )
    }

    /// 构造 Blob 对象 AAD，绑定组 ID 与派生 `blob_key`。
    pub fn blob_aad(&self, blob_key: &str) -> String {
        format!("orava:v1:blob:{}/{blob_key}", self.group_id)
    }

    /// 构造连接探针对象 AAD。
    pub fn probe_aad(&self, probe_id: &str) -> String {
        format!("orava:v1:probe:{}/{probe_id}", self.group_id)
    }

    /// 构造 P2P 配置同步信封 AAD。
    pub fn cfg_aad(&self, config_hlc: Hlc) -> String {
        format!("orava:v1:cfg:{}:{}", self.group_id, config_hlc.to_i64())
    }

    /// 使用 `ops_key` 加密 Head / Ops / Probe 载荷。
    pub fn seal_ops(&self, plaintext: &[u8], aad: &str) -> Result<Vec<u8>, MailboxError> {
        self.seal_with_key(&self.ops_key, plaintext, aad.as_bytes())
    }

    /// 使用 `ops_key` 解密并校验 Head / Ops / Probe 载荷。
    pub fn open_ops(&self, ciphertext: &[u8], aad: &str) -> Result<Vec<u8>, MailboxError> {
        self.open_with_key(&self.ops_key, ciphertext, aad.as_bytes())
    }

    /// 使用 `blobs_key` 加密 Blob 大对象。
    pub fn seal_blob(&self, plaintext: &[u8], aad: &str) -> Result<Vec<u8>, MailboxError> {
        self.seal_with_key(&self.blobs_key, plaintext, aad.as_bytes())
    }

    /// 使用 `blobs_key` 解密并校验 Blob 大对象。
    pub fn open_blob(&self, ciphertext: &[u8], aad: &str) -> Result<Vec<u8>, MailboxError> {
        self.open_with_key(&self.blobs_key, ciphertext, aad.as_bytes())
    }

    /// 使用 `cfg_key` 封装用于 `orava-cfg/1` 的加密配置同步信封。
    pub fn seal_config_envelope(
        &self,
        payload: &MailboxConfigPayload,
    ) -> Result<MailboxConfigEnvelope, MailboxError> {
        payload.config.validate()?;
        payload.credentials.validate()?;
        if payload.config_hlc > Hlc::MAX {
            return Err(MailboxError::InvalidConfig(
                "invalid configuration HLC".into(),
            ));
        }
        let wire = WireConfigPayload {
            enabled: payload.enabled,
            config: payload.config.clone(),
            access_key_id: payload.credentials.access_key_id(),
            secret_access_key: payload.credentials.secret_access_key(),
            config_hlc: payload.config_hlc,
            sender: payload.sender,
        };
        // 字段在序列化前均已限长。固定缓冲区避免 Vec 扩容留下未擦除的凭据副本。
        let mut scratch = Zeroizing::new([0u8; 4096]);
        let encoded = postcard::to_slice(&wire, &mut *scratch)
            .map_err(|_| MailboxError::Codec("config encoding failed".into()))?;
        let aad = self.cfg_aad(payload.config_hlc);
        let ciphertext = self.seal_with_key(&self.cfg_key, encoded, aad.as_bytes())?;
        Ok(MailboxConfigEnvelope {
            version: CONFIG_ENVELOPE_VERSION,
            config_hlc: payload.config_hlc,
            sender: payload.sender,
            ciphertext,
        })
    }

    /// 解密并校验来自 `orava-cfg/1` 的加密配置同步信封，同时复验公网 HTTPS 与凭据格式。
    pub fn open_config_envelope(
        &self,
        envelope: &MailboxConfigEnvelope,
    ) -> Result<MailboxConfigPayload, MailboxError> {
        if envelope.version != CONFIG_ENVELOPE_VERSION || envelope.config_hlc > Hlc::MAX {
            return Err(MailboxError::CryptoMismatch);
        }
        let aad = self.cfg_aad(envelope.config_hlc);
        let plaintext = Zeroizing::new(self.open_with_key(
            &self.cfg_key,
            &envelope.ciphertext,
            aad.as_bytes(),
        )?);
        let (wire, rest) = postcard::take_from_bytes::<WireConfigPayload>(&plaintext)
            .map_err(|_| MailboxError::CryptoMismatch)?;
        if !rest.is_empty()
            || wire.config_hlc != envelope.config_hlc
            || wire.sender != envelope.sender
        {
            return Err(MailboxError::CryptoMismatch);
        }
        let credentials = MailboxCredentials::new(wire.access_key_id, wire.secret_access_key);
        wire.config.validate()?;
        credentials.validate()?;
        Ok(MailboxConfigPayload {
            enabled: wire.enabled,
            config: wire.config,
            credentials,
            config_hlc: wire.config_hlc,
            sender: wire.sender,
        })
    }

    fn seal_with_key(
        &self,
        raw_key: &[u8; 32],
        plaintext: &[u8],
        aad: &[u8],
    ) -> Result<Vec<u8>, MailboxError> {
        let unbound =
            UnboundKey::new(&AES_256_GCM, raw_key).map_err(|_| MailboxError::CryptoMismatch)?;
        let key = LessSafeKey::new(unbound);

        let mut nonce_bytes = [0u8; NONCE_LEN];
        self.rng
            .fill(&mut nonce_bytes)
            .map_err(|_| MailboxError::CryptoMismatch)?;
        let nonce = Nonce::assume_unique_for_key(nonce_bytes);

        let offset = CIPHER_HEADER_V1.len() + NONCE_LEN;
        let mut frame = Zeroizing::new(Vec::with_capacity(
            offset + plaintext.len() + AES_256_GCM.tag_len(),
        ));
        frame.extend_from_slice(&CIPHER_HEADER_V1);
        frame.extend_from_slice(&nonce_bytes);
        frame.extend_from_slice(plaintext);
        let tag = key
            .seal_in_place_separate_tag(nonce, Aad::from(aad), &mut frame[offset..])
            .map_err(|_| MailboxError::CryptoMismatch)?;
        frame.extend_from_slice(tag.as_ref());
        Ok(std::mem::take(&mut *frame))
    }

    fn open_with_key(
        &self,
        raw_key: &[u8; 32],
        frame: &[u8],
        aad: &[u8],
    ) -> Result<Vec<u8>, MailboxError> {
        let min_len = CIPHER_HEADER_V1.len() + NONCE_LEN + AES_256_GCM.tag_len();
        if frame.len() < min_len || frame[..CIPHER_HEADER_V1.len()] != CIPHER_HEADER_V1 {
            return Err(MailboxError::CryptoMismatch);
        }
        let nonce_start = CIPHER_HEADER_V1.len();
        let nonce_end = nonce_start + NONCE_LEN;
        let nonce_arr: [u8; NONCE_LEN] = frame[nonce_start..nonce_end]
            .try_into()
            .map_err(|_| MailboxError::CryptoMismatch)?;
        let nonce = Nonce::assume_unique_for_key(nonce_arr);

        let unbound =
            UnboundKey::new(&AES_256_GCM, raw_key).map_err(|_| MailboxError::CryptoMismatch)?;
        let key = LessSafeKey::new(unbound);

        let mut buf = Zeroizing::new(frame[nonce_end..].to_vec());
        let plain = key
            .open_in_place(nonce, Aad::from(aad), &mut buf)
            .map_err(|_| MailboxError::CryptoMismatch)?;
        let plain_len = plain.len();
        buf.truncate(plain_len);
        Ok(std::mem::take(&mut *buf))
    }
}

/// P2P `orava-cfg/1` 解密后的完整信箱配置载荷（含受 `Zeroizing` 保护的凭据）。
#[derive(Debug, Clone, Eq, PartialEq)]
pub struct MailboxConfigPayload {
    pub enabled: bool,
    pub config: MailboxConfig,
    pub credentials: MailboxCredentials,
    pub config_hlc: Hlc,
    pub sender: DeviceId,
}

/// P2P `orava-cfg/1` 在线传输的加密配置信封，凭据仅以密文形式存在。
#[derive(Debug, Clone, Eq, PartialEq, Serialize, Deserialize)]
pub struct MailboxConfigEnvelope {
    pub version: u8,
    pub config_hlc: Hlc,
    pub sender: DeviceId,
    pub ciphertext: Vec<u8>,
}

impl MailboxConfigEnvelope {
    pub fn encode(&self) -> Result<Vec<u8>, MailboxError> {
        postcard::to_allocvec(self).map_err(|e| MailboxError::Codec(e.to_string()))
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, MailboxError> {
        let (envelope, rest) = postcard::take_from_bytes::<Self>(bytes)
            .map_err(|_| MailboxError::Codec("invalid configuration envelope".into()))?;
        if !rest.is_empty() || envelope.config_hlc > Hlc::MAX {
            return Err(MailboxError::Codec("invalid configuration envelope".into()));
        }
        Ok(envelope)
    }
}

/// 仅用于信封内部序列化后立即加密的临时结构，绝不对外暴露或落盘。
#[derive(Serialize, Deserialize)]
struct WireConfigPayload<'a> {
    enabled: bool,
    config: MailboxConfig,
    access_key_id: &'a str,
    secret_access_key: &'a str,
    config_hlc: Hlc,
    sender: DeviceId,
}

fn expand_32(prk: &hkdf::Prk, info: &[u8]) -> Result<Zeroizing<[u8; 32]>, MailboxError> {
    let info_slices = [info];
    let okm = prk
        .expand(&info_slices, KeyLen32)
        .map_err(|_| MailboxError::CryptoMismatch)?;
    let mut out = Zeroizing::new([0u8; 32]);
    okm.fill(&mut *out)
        .map_err(|_| MailboxError::CryptoMismatch)?;
    Ok(out)
}

pub(crate) fn encode_hex(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}
