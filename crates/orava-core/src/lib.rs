//! Orava 核心领域层：领域模型、纯逻辑规则（捕获管线、去重、敏感过滤、防回环、HLC、淘汰策略）与平台端口 trait。
//!
//! 依赖规则：
//! - 不依赖 workspace 内的其他 crate。
//! - 不做任何 IO，不读取系统时钟，也不出现平台条件编译或 `unsafe` 代码。

pub mod capture;
pub mod echo;
#[cfg(any(test, feature = "fake"))]
pub mod fake;
pub mod hlc;
pub mod model;
pub mod port;
pub mod retention;

pub use capture::{
    AnalyzedClip, CaptureContext, CaptureOutcome, CapturePolicy, DEFAULT_MAX_CLIP_BYTES,
    DEFAULT_MAX_PREVIEW_CHARS, SkipReason, analyze_raw, compute_primary_hash, finalize_analyzed,
    prepare,
};
pub use echo::{DEFAULT_ECHO_CAPACITY, DEFAULT_ECHO_TTL_MS, EchoGuard};
#[cfg(any(test, feature = "fake"))]
pub use fake::FakeClipboard;
pub use hlc::{
    DEFAULT_MAX_DRIFT_MS, Hlc, HlcClock, HlcError, MAX_LOGICAL, MAX_PHYSICAL_MS, compare_lww,
};
pub use model::{
    ClipId, ClipSummary, ContentHash, DeviceId, Format, Kind, MAX_CLIP_BOARD_CHARS,
    MAX_CLIP_TITLE_CHARS, ParseKindError, PreparedClip, RawClip, normalize_clip_board,
    normalize_clip_title,
};
pub use port::{ClipboardSink, ClipboardSource, Paster, PlatformError, WatchHandle};
pub use retention::{
    DEFAULT_MAX_AGE_MS, DEFAULT_MAX_ITEMS, RetentionCandidate, RetentionPolicy, select_evictions,
};

pub use capture::is_ignored_app as source_is_ignored;
