//! Orava 平台适配层：Windows、macOS、X11 与 Wayland 的剪贴板监听、读写、敏感标记识别与来源应用采集。
//!
//! 依赖规则：
//! - 仅依赖 workspace 内的 `orava-core`，并实现其定义的平台端口 trait。
//! - 所有 `#[cfg(target_os = ...)]` 平台差异和必要的 `unsafe` 代码均收口于本 crate；
//!   任何 `unsafe` 块都必须在所在模块显式放行并写明 `// SAFETY:` 注释。

// M0 骨架阶段尚未接入平台端口实现，显式声明依赖以固定 crate 依赖方向
use orava_core as _;

#[cfg(test)]
mod tests {
    #[test]
    fn smoke() {
        assert_eq!(env!("CARGO_PKG_NAME"), "orava-platform");
    }
}
