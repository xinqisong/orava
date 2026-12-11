//! Orava 存储与搜索层：SQLite（单写线程 + 读连接池）、Blob 文件目录、迁移与本地搜索（FTS5 + nucleo）。
//!
//! 依赖规则：
//! - 仅依赖 workspace 内的 `orava-core`。
//! - 直接对外提供具体的 `Store` 类型，不定义多余的存储/搜索端口 trait。
//! - 不包含平台条件编译或 `unsafe` 代码。

// M0 骨架阶段尚未接入领域类型，显式声明依赖以固定 crate 依赖方向
use orava_core as _;

#[cfg(test)]
mod tests {
    #[test]
    fn smoke() {
        assert_eq!(env!("CARGO_PKG_NAME"), "orava-store");
    }
}
