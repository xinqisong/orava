//! 混合逻辑时钟（Hybrid Logical Clock, HLC）。
//!
//! 打包布局（63 位无符号，天然适配 SQLite 有符号 64 位 `INTEGER` 且可直接走索引排序）：
//! - 高 48 位：物理毫秒时间戳（覆盖 0..=281_474_976_710_655 ms，约 8925 年）
//! - 低 15 位：同毫秒内的逻辑计数器（0..=32_767）
//! - 最高位恒为 0，确保转换为 `i64` 时始终非负，且整数大小顺序与 `(physical_ms, logical)` 字典序完全一致。

use std::cmp::Ordering;
use std::fmt;

use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::model::DeviceId;

const LOGICAL_BITS: u32 = 15;
const LOGICAL_MASK: u64 = (1u64 << LOGICAL_BITS) - 1;

/// 物理时间戳最大值（48 位无符号整数）。
pub const MAX_PHYSICAL_MS: u64 = (1u64 << 48) - 1;
/// 逻辑计数器最大值（15 位无符号整数，32767）。
pub const MAX_LOGICAL: u16 = LOGICAL_MASK as u16;
/// 默认允许的远端时钟超前上限（60 秒）。
pub const DEFAULT_MAX_DRIFT_MS: u64 = 60_000;

/// HLC 构造或推进错误。
#[derive(Debug, Error, Clone, Eq, PartialEq)]
pub enum HlcError {
    #[error("physical timestamp {0} exceeds 48-bit limit")]
    PhysicalOverflow(u64),
    #[error("logical counter {0} exceeds 15-bit limit")]
    LogicalOverflow(u16),
    #[error("raw HLC integer {0} must be non-negative")]
    NegativeRaw(i64),
    #[error("remote HLC drifts ahead by {drift_ms} ms (max {max_drift_ms} ms)")]
    ExcessiveDrift { drift_ms: u64, max_drift_ms: u64 },
}

/// 混合逻辑时钟时间戳（值类型，支持直接全序比较与 SQLite 整数持久化）。
#[derive(Copy, Clone, Eq, PartialEq, Ord, PartialOrd, Hash, Default, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Hlc(u64);

impl Hlc {
    pub const ZERO: Self = Self(0);
    pub const MAX: Self = Self((MAX_PHYSICAL_MS << LOGICAL_BITS) | LOGICAL_MASK);

    /// 从物理毫秒与逻辑计数器构造 HLC。
    pub fn new(physical_ms: u64, logical: u16) -> Result<Self, HlcError> {
        if physical_ms > MAX_PHYSICAL_MS {
            return Err(HlcError::PhysicalOverflow(physical_ms));
        }
        if logical > MAX_LOGICAL {
            return Err(HlcError::LogicalOverflow(logical));
        }
        Ok(Self((physical_ms << LOGICAL_BITS) | u64::from(logical)))
    }

    /// 提取 48 位物理毫秒时间戳。
    pub const fn physical_ms(self) -> u64 {
        self.0 >> LOGICAL_BITS
    }

    /// 提取 15 位逻辑计数器。
    pub const fn logical(self) -> u16 {
        (self.0 & LOGICAL_MASK) as u16
    }

    /// 转为非负 `i64`（用于 SQLite `INTEGER` 列与索引排序）。
    pub const fn to_i64(self) -> i64 {
        self.0 as i64
    }

    /// 从 SQLite 读取的 `i64` 还原 HLC。
    pub fn from_i64(raw: i64) -> Result<Self, HlcError> {
        if raw < 0 {
            return Err(HlcError::NegativeRaw(raw));
        }
        Ok(Self(raw as u64))
    }

    /// 返回底层 63 位无符号整数表示。
    pub const fn as_u64(self) -> u64 {
        self.0
    }
}

impl fmt::Debug for Hlc {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Hlc({}:{})", self.physical_ms(), self.logical())
    }
}

impl fmt::Display for Hlc {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}:{}", self.physical_ms(), self.logical())
    }
}

/// 本地 HLC 时钟状态机；所有时间由调用方显式传入，保证确定性与可测性。
#[derive(Debug, Clone, Eq, PartialEq)]
pub struct HlcClock {
    last: Hlc,
    max_drift_ms: Option<u64>,
}

impl Default for HlcClock {
    fn default() -> Self {
        Self::new(Hlc::ZERO)
    }
}

impl HlcClock {
    /// 以给定的初始 HLC 构造时钟（例如启动时从数据库加载的最大 HLC）。
    pub const fn new(initial: Hlc) -> Self {
        Self {
            last: initial,
            max_drift_ms: Some(DEFAULT_MAX_DRIFT_MS),
        }
    }

    /// 设置远端时钟允许的最大超前漂移（`None` 表示不做漂移限制）。
    pub const fn with_max_drift_ms(mut self, max_drift_ms: Option<u64>) -> Self {
        self.max_drift_ms = max_drift_ms;
        self
    }

    /// 返回最近一次生成的 HLC。
    pub const fn last(&self) -> Hlc {
        self.last
    }

    /// 生成一个新的本地事件 HLC，保证严格单调递增（`next > self.last`）。
    pub fn tick(&mut self, now_ms: u64) -> Result<Hlc, HlcError> {
        if now_ms > MAX_PHYSICAL_MS {
            return Err(HlcError::PhysicalOverflow(now_ms));
        }

        let last_pt = self.last.physical_ms();
        let next = if now_ms > last_pt {
            Hlc::new(now_ms, 0)?
        } else {
            let next_logical = self
                .last
                .logical()
                .checked_add(1)
                .ok_or(HlcError::LogicalOverflow(MAX_LOGICAL))?;
            Hlc::new(last_pt, next_logical)?
        };

        self.last = next;
        Ok(next)
    }

    /// 吸收远端事件 HLC 并推进本地时钟，保证 `next > self.last` 且 `next > remote`。
    pub fn observe(&mut self, remote: Hlc, now_ms: u64) -> Result<Hlc, HlcError> {
        if now_ms > MAX_PHYSICAL_MS {
            return Err(HlcError::PhysicalOverflow(now_ms));
        }

        let remote_pt = remote.physical_ms();
        if let Some(limit) = self.max_drift_ms {
            let drift = remote_pt.saturating_sub(now_ms);
            if drift > limit {
                return Err(HlcError::ExcessiveDrift {
                    drift_ms: drift,
                    max_drift_ms: limit,
                });
            }
        }

        let last_pt = self.last.physical_ms();
        let next_pt = now_ms.max(last_pt).max(remote_pt);

        let next_logical = if next_pt == last_pt && next_pt == remote_pt {
            self.last
                .logical()
                .max(remote.logical())
                .checked_add(1)
                .ok_or(HlcError::LogicalOverflow(MAX_LOGICAL))?
        } else if next_pt == last_pt {
            self.last
                .logical()
                .checked_add(1)
                .ok_or(HlcError::LogicalOverflow(MAX_LOGICAL))?
        } else if next_pt == remote_pt {
            remote
                .logical()
                .checked_add(1)
                .ok_or(HlcError::LogicalOverflow(MAX_LOGICAL))?
        } else {
            0
        };

        let next = Hlc::new(next_pt, next_logical)?;
        self.last = next;
        Ok(next)
    }
}

/// 同步元数据 LWW 比较规则：先比 HLC，再以 `DeviceId` 打破平局（见 sync-design.md §2.1）。
pub fn compare_lww(a_hlc: Hlc, a_dev: DeviceId, b_hlc: Hlc, b_dev: DeviceId) -> Ordering {
    a_hlc.cmp(&b_hlc).then_with(|| a_dev.cmp(&b_dev))
}
