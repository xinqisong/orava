//! 防回环守卫（`EchoGuard`）：记录应用自己写入系统剪贴板的内容哈希。
//!
//! 任何写入系统剪贴板的路径都必须先调用 `remember(hash, now_ms)`；
//! 当平台监听器随后捕获到剪贴板变化时，`prepare` 通过 `is_echo` 识别并跳过自己引发的回声，
//! 避免重复入库与多设备同步死循环。

use std::collections::VecDeque;

use crate::model::ContentHash;

/// 默认最大缓存条数。
pub const DEFAULT_ECHO_CAPACITY: usize = 64;
/// 默认回声抑制窗口（10 秒，见 sync-design.md §6）。
pub const DEFAULT_ECHO_TTL_MS: u64 = 10_000;

#[derive(Debug, Clone, Copy, Eq, PartialEq)]
struct Entry {
    hash: ContentHash,
    recorded_at_ms: u64,
}

/// 带 TTL 与容量上限的小型 LRU 回声守卫（纯逻辑，时间由调用方传入）。
#[derive(Debug, Clone)]
pub struct EchoGuard {
    capacity: usize,
    ttl_ms: u64,
    // 队尾为最近写入/命中项，队头为最旧项
    entries: VecDeque<Entry>,
}

impl Default for EchoGuard {
    fn default() -> Self {
        Self::new(DEFAULT_ECHO_CAPACITY, DEFAULT_ECHO_TTL_MS)
    }
}

impl EchoGuard {
    /// 创建指定容量和 TTL（毫秒）的回声守卫。容量为 0 时不缓存任何条目。
    pub fn new(capacity: usize, ttl_ms: u64) -> Self {
        Self {
            capacity,
            ttl_ms,
            entries: VecDeque::with_capacity(capacity.min(128)),
        }
    }

    /// 登记一条由本应用（本地回贴或远端同步）写入系统剪贴板的内容哈希。
    pub fn remember(&mut self, hash: ContentHash, now_ms: u64) {
        self.prune_expired(now_ms);
        if self.capacity == 0 {
            return;
        }

        if let Some(pos) = self.entries.iter().position(|e| e.hash == hash) {
            self.entries.remove(pos);
        } else if self.entries.len() >= self.capacity {
            self.entries.pop_front();
        }

        self.entries.push_back(Entry {
            hash,
            recorded_at_ms: now_ms,
        });
    }

    /// 判断给定哈希在当前时刻是否属于尚未过期的回声。
    ///
    /// 命中后在 TTL 窗口内保持有效，以屏蔽 Windows / X11 单次写入触发多次剪贴板通知的情况。
    pub fn is_echo(&mut self, hash: &ContentHash, now_ms: u64) -> bool {
        self.prune_expired(now_ms);
        self.peek_is_echo(hash, now_ms)
    }

    /// 只读检查是否命中未过期回声，不修改内部队列。
    pub fn peek_is_echo(&self, hash: &ContentHash, now_ms: u64) -> bool {
        self.entries
            .iter()
            .any(|e| &e.hash == hash && is_within_ttl(e.recorded_at_ms, now_ms, self.ttl_ms))
    }

    /// 当前未清理的缓存条目数。
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// 缓存是否为空。
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    fn prune_expired(&mut self, now_ms: u64) {
        // 仅清理确实超过 TTL 的历史项；若因异步排队出现 now_ms < recorded_at_ms，不得误删刚登记的回声
        self.entries
            .retain(|e| now_ms.saturating_sub(e.recorded_at_ms) <= self.ttl_ms);
    }
}

fn is_within_ttl(recorded_at_ms: u64, now_ms: u64, ttl_ms: u64) -> bool {
    now_ms
        .checked_sub(recorded_at_ms)
        .is_some_and(|elapsed| elapsed <= ttl_ms)
}
