//! 领域基础类型定义：`ClipId`、`DeviceId`、`ContentHash`、`Kind`、`Format`、`RawClip`、`PreparedClip`、`ClipSummary`。
//!
//! 安全约束：所有可能携带剪贴板原文的类型（`Format`、`RawClip`、`PreparedClip`、`ClipSummary`）均自定义 `Debug`，
//! 仅输出 ID、类型、MIME 与字节大小，绝不打印正文或原始字节，防止日志意外泄露隐私。

use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};
use thiserror::Error;
use uuid::{NoContext, Timestamp, Uuid};

use crate::hlc::Hlc;

/// 剪贴记录唯一标识（UUIDv7，按时间有序）。
#[derive(Copy, Clone, Eq, PartialEq, Ord, PartialOrd, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ClipId(Uuid);

impl ClipId {
    /// 使用调用方传入的毫秒时间戳生成 UUIDv7，不读取系统时钟。
    pub fn new_v7(now_ms: u64) -> Self {
        let secs = now_ms / 1_000;
        let subsec_nanos = u32::try_from((now_ms % 1_000) * 1_000_000).unwrap_or(0);
        let ts = Timestamp::from_unix(NoContext, secs, subsec_nanos);
        Self(Uuid::new_v7(ts))
    }

    /// 从已有 `Uuid` 构造。
    pub const fn from_uuid(uuid: Uuid) -> Self {
        Self(uuid)
    }

    /// 从 16 字节原始数据构造（供 SQLite BLOB 读取使用）。
    pub const fn from_bytes(bytes: [u8; 16]) -> Self {
        Self(Uuid::from_bytes(bytes))
    }

    /// 返回 16 字节原始表示。
    pub const fn as_bytes(&self) -> &[u8; 16] {
        self.0.as_bytes()
    }

    /// 返回底层 `Uuid`。
    pub const fn as_uuid(&self) -> Uuid {
        self.0
    }
}

impl fmt::Debug for ClipId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "ClipId({})", self.0)
    }
}

impl fmt::Display for ClipId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

impl FromStr for ClipId {
    type Err = uuid::Error;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Ok(Self(Uuid::parse_str(s)?))
    }
}

/// 设备唯一标识（32 字节 Ed25519 公钥 / iroh NodeId）。
#[derive(Copy, Clone, Eq, PartialEq, Ord, PartialOrd, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct DeviceId([u8; 32]);

impl DeviceId {
    /// 本地默认占位设备标识（M0 尚未启用多设备同步时可用）。
    pub const LOCAL_PLACEHOLDER: Self = Self([0u8; 32]);

    pub const fn from_bytes(bytes: [u8; 32]) -> Self {
        Self(bytes)
    }

    pub const fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }

    /// 转为 64 字符小写十六进制字符串。
    pub fn to_hex(&self) -> String {
        encode_hex(&self.0)
    }

    /// 从 64 字符十六进制字符串解析设备标识。
    pub fn from_hex(hex: &str) -> Option<Self> {
        let bytes = decode_hex_32(hex)?;
        Some(Self(bytes))
    }
}

impl fmt::Debug for DeviceId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "DeviceId({})", encode_hex(&self.0[..8]))
    }
}

impl fmt::Display for DeviceId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_hex())
    }
}

/// 内容哈希（32 字节 blake3，对规范化后的主格式计算）。
#[derive(Copy, Clone, Eq, PartialEq, Ord, PartialOrd, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ContentHash([u8; 32]);

impl ContentHash {
    /// 对给定字节切片计算 blake3 哈希。
    pub fn compute(bytes: &[u8]) -> Self {
        Self(*blake3::hash(bytes).as_bytes())
    }

    pub const fn from_bytes(bytes: [u8; 32]) -> Self {
        Self(bytes)
    }

    pub const fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }

    /// 转为 64 字符小写十六进制字符串（用于 Blob 目录分片与日志）。
    pub fn to_hex(&self) -> String {
        encode_hex(&self.0)
    }

    /// 从 64 字符十六进制字符串解析哈希。
    pub fn from_hex(hex: &str) -> Option<Self> {
        let bytes = decode_hex_32(hex)?;
        Some(Self(bytes))
    }
}

impl fmt::Debug for ContentHash {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "ContentHash({})", self.to_hex())
    }
}

impl fmt::Display for ContentHash {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_hex())
    }
}

/// 解析 `Kind` 字符串失败时的错误。
#[derive(Debug, Error, Eq, PartialEq)]
#[error("unknown clip kind: {0}")]
pub struct ParseKindError(pub String);

/// 剪贴记录的内容类型。
#[derive(Copy, Clone, Eq, PartialEq, Hash, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Text,
    RichText,
    Link,
    Image,
    Files,
    Color,
    Code,
}

impl Kind {
    /// 返回稳定的持久化字符串表示，用于 SQLite 存储。
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Text => "text",
            Self::RichText => "rich_text",
            Self::Link => "link",
            Self::Image => "image",
            Self::Files => "files",
            Self::Color => "color",
            Self::Code => "code",
        }
    }
}

impl fmt::Display for Kind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for Kind {
    type Err = ParseKindError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "text" => Ok(Self::Text),
            "rich_text" | "html" | "rtf" => Ok(Self::RichText),
            "link" => Ok(Self::Link),
            "image" => Ok(Self::Image),
            "files" => Ok(Self::Files),
            "color" => Ok(Self::Color),
            "code" => Ok(Self::Code),
            other => Err(ParseKindError(other.to_owned())),
        }
    }
}

/// 一条剪贴记录中的单个格式载体（如 `text/plain`、`text/html`、`image/png`）。
#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
pub struct Format {
    pub mime: String,
    pub bytes: Vec<u8>,
}

impl Format {
    pub fn new(mime: impl Into<String>, bytes: impl Into<Vec<u8>>) -> Self {
        Self {
            mime: mime.into(),
            bytes: bytes.into(),
        }
    }

    pub fn text(content: impl Into<String>) -> Self {
        Self::new("text/plain", content.into().into_bytes())
    }

    pub fn html(content: impl Into<String>) -> Self {
        Self::new("text/html", content.into().into_bytes())
    }

    /// 返回去掉参数并转为小写的基础 MIME 类型（如 `"text/plain; charset=utf-8"` -> `"text/plain"`）。
    pub fn normalized_mime(&self) -> String {
        self.mime
            .split(';')
            .next()
            .unwrap_or(&self.mime)
            .trim()
            .to_ascii_lowercase()
    }
}

impl fmt::Debug for Format {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Format")
            .field("mime", &self.mime)
            .field("bytes_len", &self.bytes.len())
            .finish()
    }
}

/// 平台监听层读取到的原始剪贴板快照。
#[derive(Clone, Eq, PartialEq)]
pub struct RawClip {
    pub formats: Vec<Format>,
    pub source_app: Option<String>,
    /// 平台层识别出的敏感/排除监控标记（如密码管理器写入的内容）。
    pub is_sensitive: bool,
    /// 调用方传入的 Unix 毫秒时间戳。
    pub captured_at_ms: u64,
}

impl fmt::Debug for RawClip {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RawClip")
            .field("formats", &self.formats)
            .field("source_app", &self.source_app)
            .field("is_sensitive", &self.is_sensitive)
            .field("captured_at_ms", &self.captured_at_ms)
            .finish()
    }
}

/// 通过捕获管线检查与规范化后的待入库记录。
#[derive(Clone, Eq, PartialEq)]
pub struct PreparedClip {
    pub id: ClipId,
    pub content_hash: ContentHash,
    pub origin_device: DeviceId,
    pub created_hlc: Hlc,
    pub kind: Kind,
    pub formats: Vec<Format>,
    pub preview_text: String,
    pub source_app: Option<String>,
    pub total_size: u64,
}

impl fmt::Debug for PreparedClip {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PreparedClip")
            .field("id", &self.id)
            .field("content_hash", &self.content_hash)
            .field("origin_device", &self.origin_device)
            .field("created_hlc", &self.created_hlc)
            .field("kind", &self.kind)
            .field("formats", &self.formats)
            .field("preview_chars", &self.preview_text.chars().count())
            .field("source_app", &self.source_app)
            .field("total_size", &self.total_size)
            .finish()
    }
}

/// 剪贴记录备注名（`title`）最大 Unicode 字符数。
pub const MAX_CLIP_TITLE_CHARS: usize = 40;
/// 剪贴记录自定义分组名（`board`）最大 Unicode 字符数。
pub const MAX_CLIP_BOARD_CHARS: usize = 20;

/// 规范化剪贴备注名：去除首尾空白、将控制字符折叠为空格并截断至 40 字符；空字符串返回 `None`。
pub fn normalize_clip_title(raw: Option<&str>) -> Option<String> {
    normalize_bounded_meta_text(raw, MAX_CLIP_TITLE_CHARS)
}

/// 规范化自定义分组名：去除首尾空白、将控制字符折叠为空格并截断至 20 字符；空字符串返回 `None`。
pub fn normalize_clip_board(raw: Option<&str>) -> Option<String> {
    normalize_bounded_meta_text(raw, MAX_CLIP_BOARD_CHARS)
}

fn normalize_bounded_meta_text(raw: Option<&str>, max_chars: usize) -> Option<String> {
    let raw = raw?.trim();
    if raw.is_empty() {
        return None;
    }
    let mut cleaned = String::with_capacity(raw.len().min(max_chars * 4));
    for ch in raw.chars().take(max_chars) {
        if ch.is_control() {
            cleaned.push(' ');
        } else {
            cleaned.push(ch);
        }
    }
    let trimmed = cleaned.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

/// 列表展示用的剪贴记录摘要。
#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
pub struct ClipSummary {
    pub id: ClipId,
    pub kind: Kind,
    pub preview_text: String,
    pub source_app: Option<String>,
    pub created_hlc: Hlc,
    pub sort_hlc: Hlc,
    pub total_size: u64,
    pub pinned: bool,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub board: Option<String>,
    /// Local-only display preference; never serialized into the sync protocol.
    #[serde(skip)]
    pub sensitive: bool,
}

impl fmt::Debug for ClipSummary {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ClipSummary")
            .field("id", &self.id)
            .field("kind", &self.kind)
            .field("preview_chars", &self.preview_text.chars().count())
            .field("source_app", &self.source_app)
            .field("created_hlc", &self.created_hlc)
            .field("sort_hlc", &self.sort_hlc)
            .field("total_size", &self.total_size)
            .field("pinned", &self.pinned)
            .field(
                "title_chars",
                &self.title.as_ref().map(|s| s.chars().count()),
            )
            .field(
                "board_chars",
                &self.board.as_ref().map(|s| s.chars().count()),
            )
            .finish()
    }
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

fn decode_hex_32(hex: &str) -> Option<[u8; 32]> {
    let raw = hex.as_bytes();
    if raw.len() != 64 {
        return None;
    }
    let mut out = [0u8; 32];
    for (i, slot) in out.iter_mut().enumerate() {
        let hi = hex_nibble(raw[i * 2])?;
        let lo = hex_nibble(raw[i * 2 + 1])?;
        *slot = (hi << 4) | lo;
    }
    Some(out)
}

fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_title_and_board_enforce_trim_and_char_limits() {
        assert_eq!(normalize_clip_title(None), None);
        assert_eq!(normalize_clip_title(Some("   \n\t  ")), None);
        assert_eq!(
            normalize_clip_title(Some("  项目\n备注  ")),
            Some("项目 备注".to_owned())
        );

        let long_title = "松".repeat(55);
        let norm_title = normalize_clip_title(Some(&long_title)).unwrap_or_default();
        assert_eq!(norm_title.chars().count(), MAX_CLIP_TITLE_CHARS);

        let long_board = "分".repeat(30);
        let norm_board = normalize_clip_board(Some(&long_board)).unwrap_or_default();
        assert_eq!(norm_board.chars().count(), MAX_CLIP_BOARD_CHARS);
    }

    #[test]
    fn clip_summary_debug_redacts_preview_title_and_board() {
        let summary = ClipSummary {
            id: ClipId::new_v7(1_700_000_000_000),
            kind: Kind::Text,
            preview_text: "SECRET_BODY_TEXT".to_owned(),
            source_app: Some("notepad.exe".to_owned()),
            created_hlc: Hlc::ZERO,
            sort_hlc: Hlc::ZERO,
            total_size: 16,
            pinned: true,
            title: Some("SECRET_TITLE_NOTE".to_owned()),
            board: Some("SECRET_GROUP_NAME".to_owned()),
            sensitive: false,
        };
        let rendered = format!("{summary:?}");
        assert!(!rendered.contains("SECRET_BODY_TEXT"));
        assert!(!rendered.contains("SECRET_TITLE_NOTE"));
        assert!(!rendered.contains("SECRET_GROUP_NAME"));
        assert!(rendered.contains("title_chars: Some(17)"));
        assert!(rendered.contains("board_chars: Some(17)"));
    }
}
