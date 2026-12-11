//! Orava 核心领域层：领域模型、纯逻辑规则（捕获管线、去重、敏感过滤、防回环、HLC、淘汰策略）与平台端口 trait。
//!
//! 依赖规则：
//! - 不依赖 workspace 内的其他 crate。
//! - 不做任何 IO，不读取系统时钟，也不出现平台条件编译或 `unsafe` 代码。

#[cfg(test)]
mod tests {
    #[test]
    fn smoke() {
        assert_eq!(env!("CARGO_PKG_NAME"), "orava-core");
    }
}
