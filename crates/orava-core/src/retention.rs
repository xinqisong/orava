//! 本地保留与淘汰策略（纯逻辑）。
//!
//! 规则（见 code-architecture.md §4.3、sync-design.md §2.3）：
//! - 置顶（`pinned == true`）的记录永不淘汰，也不挤占普通历史条数配额。
//! - 超出 `max_age_ms` 的非置顶记录会被淘汰。
//! - 剩余非置顶记录按 `sort_hlc` 倒序保留前 `max_items` 条，超出部分淘汰。
//! - 本地淘汰只删除本地数据，不产生同步 Op。

use crate::hlc::Hlc;
use crate::model::ClipId;

/// 默认最大保留条数。
pub const DEFAULT_MAX_ITEMS: usize = 1_000;
/// 默认最大保留天数对应的毫秒数（30 天）。
pub const DEFAULT_MAX_AGE_MS: u64 = 30 * 24 * 60 * 60 * 1_000;

/// 保留策略配置。
#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub struct RetentionPolicy {
    /// 非置顶记录的最大保留条数；`None` 表示不限条数。
    pub max_items: Option<usize>,
    /// 非置顶记录的最大保留时长（毫秒）；`None` 表示不限时长。
    pub max_age_ms: Option<u64>,
}

impl Default for RetentionPolicy {
    fn default() -> Self {
        Self {
            max_items: Some(DEFAULT_MAX_ITEMS),
            max_age_ms: Some(DEFAULT_MAX_AGE_MS),
        }
    }
}

/// 参与淘汰评估的记录轻量快照。
#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub struct RetentionCandidate {
    pub id: ClipId,
    pub sort_hlc: Hlc,
    pub pinned: bool,
}

/// 按给定保留策略与当前时间戳选出应淘汰的记录 ID 列表。
pub fn select_evictions(
    candidates: &[RetentionCandidate],
    policy: &RetentionPolicy,
    now_ms: u64,
) -> Vec<ClipId> {
    let mut evicted = Vec::new();
    let mut survivors: Vec<RetentionCandidate> = Vec::new();

    for &item in candidates {
        if item.pinned {
            continue;
        }
        if let Some(max_age) = policy.max_age_ms {
            let age = now_ms.saturating_sub(item.sort_hlc.physical_ms());
            if age > max_age {
                evicted.push(item.id);
                continue;
            }
        }
        survivors.push(item);
    }

    if let Some(max_items) = policy.max_items
        && survivors.len() > max_items
    {
        // 最新记录排前面；HLC 相同则以 ClipId 倒序打破平局，保证确定性
        survivors.sort_by(|a, b| b.sort_hlc.cmp(&a.sort_hlc).then_with(|| b.id.cmp(&a.id)));
        for item in survivors.into_iter().skip(max_items) {
            evicted.push(item.id);
        }
    }

    evicted
}
