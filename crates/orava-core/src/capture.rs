//! 剪贴板捕获管线（核心深模块）。
//!
//! 对外只暴露一个主入口 [`prepare`]，完成“这条剪贴板快照要不要入库、以什么形式入库”的全部纯逻辑判断：
//! 敏感标记检查 → 忽略应用检查 → 空内容与体积上限检查 → 选主格式与类型识别 →
//! 规范化并计算 blake3 哈希 → 回声守卫检查 → 生成预览文本 → 分配 HLC 与 ClipId。

mod code;
use std::sync::{Arc, Mutex};

use crate::echo::EchoGuard;
use crate::hlc::{HlcClock, HlcError};
use crate::model::{ClipId, ContentHash, DeviceId, Format, Kind, PreparedClip, RawClip};
use code::looks_like_code;

/// 单条记录默认体积上限（50 MiB）。
pub const DEFAULT_MAX_CLIP_BYTES: u64 = 50 * 1024 * 1024;
/// 列表预览文本默认最大字符数。
pub const DEFAULT_MAX_PREVIEW_CHARS: usize = 512;

/// 捕获策略配置。
#[derive(Debug, Clone, Eq, PartialEq)]
pub struct CapturePolicy {
    /// 忽略的来源应用名称列表（忽略大小写，并兼容 Windows 的 `.exe` 后缀）。
    pub ignored_apps: Vec<String>,
    /// 单条剪贴记录全部格式合计字节数上限。
    pub max_clip_bytes: u64,
    /// `preview_text` 最大保留字符数（按 Unicode 标量值截断，避免切坏多字节字符）。
    pub max_preview_chars: usize,
}

impl Default for CapturePolicy {
    fn default() -> Self {
        Self {
            ignored_apps: Vec::new(),
            max_clip_bytes: DEFAULT_MAX_CLIP_BYTES,
            max_preview_chars: DEFAULT_MAX_PREVIEW_CHARS,
        }
    }
}

/// 捕获管线运行上下文（聚合设备标识、策略、回声守卫与本地 HLC 时钟）。
#[derive(Debug, Clone)]
pub struct CaptureContext {
    pub device_id: DeviceId,
    pub policy: CapturePolicy,
    pub echo_guard: EchoGuard,
    pub clock: Arc<Mutex<HlcClock>>,
}

impl CaptureContext {
    pub fn new(device_id: DeviceId) -> Self {
        Self {
            device_id,
            policy: CapturePolicy::default(),
            echo_guard: EchoGuard::default(),
            clock: Arc::default(),
        }
    }

    pub fn with_policy(mut self, policy: CapturePolicy) -> Self {
        self.policy = policy;
        self
    }

    pub fn with_echo_guard(mut self, echo_guard: EchoGuard) -> Self {
        self.echo_guard = echo_guard;
        self
    }

    pub fn with_clock(mut self, clock: Arc<Mutex<HlcClock>>) -> Self {
        self.clock = clock;
        self
    }
}

/// 跳过一条剪贴板快照的原因。
#[derive(Debug, Clone, Eq, PartialEq)]
pub enum SkipReason {
    /// 平台标记了敏感/密码管理器内容，禁止入库与同步。
    Sensitive,
    /// 来源应用命中用户配置的忽略名单。
    IgnoredApp,
    /// 没有有效内容（无格式、零字节或仅空白字符）。
    Empty,
    /// 所有格式合计字节数超过上限。
    TooLarge { size: u64, limit: u64 },
    /// 命中防回环守卫（应用自己刚刚写入系统剪贴板的内容）。
    Echo,
    /// 调用方传入的时间戳异常或逻辑时钟溢出。
    ClockError(HlcError),
}

/// 捕获管线输出结果。
#[derive(Debug, Clone, Eq, PartialEq)]
pub enum CaptureOutcome {
    Skip(SkipReason),
    New(PreparedClip),
}

/// 阶段一纯计算产物：已完成敏感过滤、忽略应用检查、体积检查、规范化、类型识别与主哈希计算，
/// 不需要持有 [`CaptureContext`] 互斥锁。
#[derive(Debug, Clone, Eq, PartialEq)]
pub struct AnalyzedClip {
    pub content_hash: ContentHash,
    pub kind: Kind,
    pub formats: Vec<Format>,
    pub preview_text: String,
    pub source_app: Option<String>,
    pub total_size: u64,
    pub captured_at_ms: u64,
}

/// 捕获管线阶段一（无锁纯计算）：仅读取策略快照，执行过滤、规范化、分类与 `blake3` 主哈希计算。
pub fn analyze_raw(raw: RawClip, policy: &CapturePolicy) -> Result<AnalyzedClip, SkipReason> {
    if raw.is_sensitive {
        return Err(SkipReason::Sensitive);
    }

    if let Some(app) = raw.source_app.as_deref()
        && is_ignored_app(app, &policy.ignored_apps)
    {
        return Err(SkipReason::IgnoredApp);
    }

    let formats: Vec<Format> = raw
        .formats
        .into_iter()
        .filter(|f| !f.bytes.is_empty())
        .collect();
    if formats.is_empty() {
        return Err(SkipReason::Empty);
    }

    let total_size = formats
        .iter()
        .fold(0u64, |acc, f| acc.saturating_add(f.bytes.len() as u64));
    if total_size > policy.max_clip_bytes {
        return Err(SkipReason::TooLarge {
            size: total_size,
            limit: policy.max_clip_bytes,
        });
    }

    let Some(analyzed) = analyze_formats(&formats, policy.max_preview_chars) else {
        return Err(SkipReason::Empty);
    };

    let source_app = raw
        .source_app
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty());

    Ok(AnalyzedClip {
        content_hash: analyzed.content_hash,
        kind: analyzed.kind,
        formats,
        preview_text: analyzed.preview_text,
        source_app,
        total_size,
        captured_at_ms: raw.captured_at_ms,
    })
}

/// 捕获管线阶段二（短锁提交）：校验防回环守卫、推进共享 HLC 时钟并生成 [`PreparedClip`]。
pub fn finalize_analyzed(analyzed: AnalyzedClip, ctx: &mut CaptureContext) -> CaptureOutcome {
    if ctx
        .echo_guard
        .is_echo(&analyzed.content_hash, analyzed.captured_at_ms)
    {
        return CaptureOutcome::Skip(SkipReason::Echo);
    }

    let created_hlc = match ctx
        .clock
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .tick(analyzed.captured_at_ms)
    {
        Ok(hlc) => hlc,
        Err(err) => return CaptureOutcome::Skip(SkipReason::ClockError(err)),
    };

    CaptureOutcome::New(PreparedClip {
        id: ClipId::new_v7(analyzed.captured_at_ms),
        content_hash: analyzed.content_hash,
        origin_device: ctx.device_id,
        created_hlc,
        kind: analyzed.kind,
        formats: analyzed.formats,
        preview_text: analyzed.preview_text,
        source_app: analyzed.source_app,
        total_size: analyzed.total_size,
    })
}

/// 捕获管线唯一入口：决定一条 [`RawClip`] 应被跳过还是转换为可入库的 [`PreparedClip`]。
pub fn prepare(raw: RawClip, ctx: &mut CaptureContext) -> CaptureOutcome {
    match analyze_raw(raw, &ctx.policy) {
        Ok(analyzed) => finalize_analyzed(analyzed, ctx),
        Err(reason) => CaptureOutcome::Skip(reason),
    }
}

/// 按与 [`prepare`] 完全一致的规范化规则计算格式集合的主内容哈希。
///
/// 供写入系统剪贴板前登记 [`EchoGuard::remember`] 使用，确保写回与捕获侧哈希一致。
/// 直接借用输入切片跳过空格式，不克隆大图或格式缓冲区。
pub fn compute_primary_hash(formats: &[Format]) -> Option<ContentHash> {
    analyze_formats(formats, 0).map(|a| a.content_hash)
}

struct Analyzed {
    kind: Kind,
    content_hash: ContentHash,
    preview_text: String,
}

fn analyze_formats(formats: &[Format], max_preview_chars: usize) -> Option<Analyzed> {
    if formats.is_empty() {
        return None;
    }

    // 1. 文件列表（text/uri-list 或内部文件列表格式）
    if let Some(files_fmt) = find_format(formats, |m| {
        m == "text/uri-list" || m == "application/x-orava-files"
    }) {
        let text = String::from_utf8_lossy(&files_fmt.bytes);
        let entries: Vec<&str> = text
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty() && !line.starts_with('#'))
            .collect();
        if !entries.is_empty() {
            let canonical = entries.join("\n");
            let content_hash = ContentHash::compute(canonical.as_bytes());
            let preview_text = truncate_chars(&canonical, max_preview_chars);
            return Some(Analyzed {
                kind: Kind::Files,
                content_hash,
                preview_text,
            });
        }
    }

    // 2. 图片（优先 PNG，其次任意 image/*）
    if let Some(img_fmt) = find_format(formats, |m| m == "image/png")
        .or_else(|| find_format(formats, |m| m.starts_with("image/")))
    {
        let content_hash = ContentHash::compute(&img_fmt.bytes);
        return Some(Analyzed {
            kind: Kind::Image,
            content_hash,
            preview_text: String::new(),
        });
    }

    // 3. 富文本（HTML / RTF，原文保留在 formats 中，清洗推迟到入库/预览）
    if let Some(rich_fmt) = find_format(formats, |m| m == "text/html")
        .or_else(|| find_format(formats, |m| m == "text/rtf" || m == "application/rtf"))
    {
        let raw_rich = String::from_utf8_lossy(&rich_fmt.bytes);
        let normalized_rich = normalize_text_for_hash(&raw_rich);
        if !normalized_rich.is_empty() {
            let content_hash = ContentHash::compute(normalized_rich.as_bytes());
            let plain_preview = find_format(formats, |m| m == "text/plain")
                .map(|p| normalize_newlines(&String::from_utf8_lossy(&p.bytes)))
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty());
            // 编辑器常同时提供 HTML/RTF 与源码。仅用纯文本判断，保留主格式和哈希。
            let kind = if plain_preview.as_deref().is_some_and(looks_like_code) {
                Kind::Code
            } else {
                Kind::RichText
            };
            let plain_preview =
                plain_preview.unwrap_or_else(|| strip_html_for_preview(&normalized_rich));
            let preview_text = truncate_chars(&plain_preview, max_preview_chars);
            return Some(Analyzed {
                kind,
                content_hash,
                preview_text,
            });
        }
    }

    // 4. 纯文本（含链接、颜色和代码识别）
    if let Some(plain_fmt) = find_format(formats, |m| m == "text/plain")
        .or_else(|| find_format(formats, |m| m.starts_with("text/")))
    {
        let raw_text = String::from_utf8_lossy(&plain_fmt.bytes);
        let canonical = normalize_text_for_hash(&raw_text);
        if canonical.is_empty() {
            return None;
        }
        let kind = classify_plain_text(&canonical);
        let content_hash = ContentHash::compute(canonical.as_bytes());
        let preview_text = truncate_chars(&canonical, max_preview_chars);
        return Some(Analyzed {
            kind,
            content_hash,
            preview_text,
        });
    }

    // 5. 兜底：未知二进制格式按原始字节哈希（跳过空格式，与 prepare 保持一致）
    let first = formats.iter().find(|f| !f.bytes.is_empty())?;
    Some(Analyzed {
        kind: Kind::Text,
        content_hash: ContentHash::compute(&first.bytes),
        preview_text: String::new(),
    })
}

fn find_format(formats: &[Format], predicate: impl Fn(&str) -> bool) -> Option<&Format> {
    formats
        .iter()
        .find(|f| !f.bytes.is_empty() && predicate(&f.normalized_mime()))
}

pub fn is_ignored_app(app_name: &str, ignored_apps: &[String]) -> bool {
    let target = normalize_app_name(app_name);
    if target.is_empty() {
        return false;
    }
    ignored_apps.iter().any(|pattern| {
        let norm = normalize_app_name(pattern);
        !norm.is_empty() && norm == target
    })
}

/// 统一去掉空白、转小写，并剥离 Windows 可执行文件 `.exe` 后缀，便于跨平台匹配。
fn normalize_app_name(name: &str) -> String {
    let lowered = name.trim().to_ascii_lowercase();
    lowered.strip_suffix(".exe").unwrap_or(&lowered).to_owned()
}

/// 换行统一为 LF（`\n`）。
pub(crate) fn normalize_newlines(input: &str) -> String {
    if !input.contains('\r') {
        return input.to_owned();
    }
    let mut out = String::with_capacity(input.len());
    let mut chars = input.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\r' {
            if chars.peek() == Some(&'\n') {
                chars.next();
            }
            out.push('\n');
        } else {
            out.push(ch);
        }
    }
    out
}

/// 换行统一为 LF 并去掉首尾空白，用于稳定去重哈希。
pub(crate) fn normalize_text_for_hash(input: &str) -> String {
    normalize_newlines(input).trim().to_owned()
}

/// 对规范化后的纯文本识别类型（颜色 / 链接 / 代码 / 普通文本）。
fn classify_plain_text(trimmed: &str) -> Kind {
    if is_css_color(trimmed) {
        return Kind::Color;
    }
    if is_http_url(trimmed) {
        return Kind::Link;
    }
    if looks_like_code(trimmed) {
        return Kind::Code;
    }
    Kind::Text
}

fn is_css_color(s: &str) -> bool {
    if s.len() > 64 || s.contains('\n') {
        return false;
    }
    if let Some(hex) = s.strip_prefix('#') {
        return matches!(hex.len(), 3 | 4 | 6 | 8) && hex.bytes().all(|b| b.is_ascii_hexdigit());
    }

    let lower = s.to_ascii_lowercase();
    let Some(inner) = lower
        .strip_prefix("rgb(")
        .or_else(|| lower.strip_prefix("rgba("))
        .or_else(|| lower.strip_prefix("hsl("))
        .or_else(|| lower.strip_prefix("hsla("))
        .or_else(|| lower.strip_prefix("oklch("))
        .and_then(|rest| rest.strip_suffix(')'))
    else {
        return false;
    };

    let inner = inner.trim();
    if inner.is_empty() || !inner.bytes().any(|b| b.is_ascii_digit()) {
        return false;
    }

    inner.bytes().all(|b| {
        b.is_ascii_digit()
            || matches!(
                b,
                b' ' | b','
                    | b'/'
                    | b'%'
                    | b'.'
                    | b'-'
                    | b'+'
                    | b'd'
                    | b'e'
                    | b'g'
                    | b'r'
                    | b'a'
                    | b't'
                    | b'u'
                    | b'n'
            )
    })
}

fn is_http_url(s: &str) -> bool {
    if s.is_empty() || s.chars().any(char::is_whitespace) {
        return false;
    }
    let bytes = s.as_bytes();
    let rest = if bytes
        .get(..7)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case(b"http://"))
    {
        &s[7..]
    } else if bytes
        .get(..8)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case(b"https://"))
    {
        &s[8..]
    } else {
        return false;
    };

    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    if authority.is_empty() {
        return false;
    }
    // 跳过可能存在的 userinfo@
    let host_port = authority.rsplit('@').next().unwrap_or("");
    if host_port.is_empty() {
        return false;
    }

    // IPv6 字面量：[::1] 或 [::1]:8080
    if let Some(after_open) = host_port.strip_prefix('[') {
        let Some((ipv6, tail)) = after_open.split_once(']') else {
            return false;
        };
        if ipv6.is_empty() || !ipv6.bytes().all(|b| b.is_ascii_hexdigit() || b == b':') {
            return false;
        }
        return tail.is_empty()
            || tail
                .strip_prefix(':')
                .is_some_and(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()));
    }

    let (host, port) = match host_port.split_once(':') {
        Some((h, p)) => (h, Some(p)),
        None => (host_port, None),
    };
    if let Some(p) = port
        && (p.is_empty() || !p.bytes().all(|b| b.is_ascii_digit()))
    {
        return false;
    }

    if host.eq_ignore_ascii_case("localhost") {
        return true;
    }

    // 域名或 IPv4：至少含有一个点，每段非空且仅含合法主机名字符
    if !host.contains('.') || host.starts_with('.') || host.ends_with('.') {
        return false;
    }
    host.split('.').all(|label| {
        !label.is_empty()
            && !label.starts_with('-')
            && !label.ends_with('-')
            && label
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-')
    })
}

/// 从 HTML 片段提取纯文本用于列表预览（仅做展示摘要，安全清洗另由 `ammonia` 负责）。
fn strip_html_for_preview(html: &str) -> String {
    let mut out = String::with_capacity(html.len().min(512));
    let mut in_tag = false;
    let mut last_was_space = false;

    for ch in html.chars() {
        match ch {
            '<' => {
                in_tag = true;
                if !last_was_space && !out.is_empty() {
                    out.push(' ');
                    last_was_space = true;
                }
            }
            '>' => {
                in_tag = false;
            }
            _ if !in_tag => {
                if ch.is_whitespace() {
                    if !last_was_space && !out.is_empty() {
                        out.push(' ');
                        last_was_space = true;
                    }
                } else {
                    out.push(ch);
                    last_was_space = false;
                }
            }
            _ => {}
        }
    }

    out.replace("&nbsp;", " ")
        .replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .trim()
        .to_owned()
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    if max_chars == 0 {
        return String::new();
    }
    let mut iter = text.chars();
    let prefix: String = iter.by_ref().take(max_chars).collect();
    if iter.next().is_some() {
        format!("{prefix}…")
    } else {
        prefix
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn borrowed_compute_primary_hash_matches_prepare_across_formats() {
        let cases: Vec<Vec<Format>> = vec![
            vec![],
            vec![
                Format::new("text/plain", vec![]),
                Format::new("image/png", vec![]),
            ],
            vec![
                Format::new("image/png", vec![]),
                Format::text("  hello\r\nworld  "),
            ],
            vec![
                Format::new("text/plain", b"fallback".to_vec()),
                Format::new("image/jpeg", vec![1, 2, 3, 4]),
                Format::new("image/png", vec![9, 8, 7, 6]),
            ],
            vec![
                Format::new("text/html", vec![]),
                Format::new("text/html", b"  <b>Hi</b>\r\n".to_vec()),
                Format::text("fn main() { println!(\"ok\"); }"),
            ],
            vec![
                Format::new(
                    "text/uri-list",
                    b"# comment\r\nfile:///a.txt\r\nfile:///b.txt\r\n".to_vec(),
                ),
                Format::text("ignored when files present"),
            ],
            vec![
                Format::new("application/octet-stream", vec![]),
                Format::new("application/octet-stream", vec![0xDE, 0xAD, 0xBE, 0xEF]),
            ],
        ];

        for (idx, formats) in cases.into_iter().enumerate() {
            let direct = compute_primary_hash(&formats);
            let mut ctx = CaptureContext::new(DeviceId::from_bytes([idx as u8 + 1; 32]));
            let outcome = prepare(
                RawClip {
                    formats,
                    source_app: None,
                    is_sensitive: false,
                    captured_at_ms: 10_000 + idx as u64,
                },
                &mut ctx,
            );
            match outcome {
                CaptureOutcome::New(clip) => {
                    assert_eq!(direct, Some(clip.content_hash), "case {idx} hash mismatch");
                }
                CaptureOutcome::Skip(SkipReason::Empty) => {
                    assert_eq!(direct, None, "case {idx} expected None for empty formats");
                }
                other => panic!("unexpected outcome for case {idx}: {other:?}"),
            }
        }
    }
}
