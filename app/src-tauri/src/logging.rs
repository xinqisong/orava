//! 日志初始化：使用 `tracing` 与 `tracing-appender` 按天滚动写入 `<data_dir>/logs/`，
//! 开发构建下同时输出到控制台。
//!
//! 安全约束：所有日志禁止打印剪贴板内容，只允许记录 ID、类型、大小等元信息。

use std::fs;
use std::path::Path;

use anyhow::{Context, Result};
use tracing_appender::non_blocking::WorkerGuard;
use tracing_subscriber::EnvFilter;
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::util::SubscriberInitExt;

/// 初始化全局日志订阅器并返回后台写入守卫；调用方必须持有守卫直至进程退出。
pub fn init(logs_dir: &Path, is_dev: bool) -> Result<WorkerGuard> {
    fs::create_dir_all(logs_dir)
        .with_context(|| format!("failed to create logs directory at {}", logs_dir.display()))?;

    let file_appender = tracing_appender::rolling::daily(logs_dir, "orava.log");
    let (non_blocking, guard) = tracing_appender::non_blocking(file_appender);

    let default_level = if is_dev { "debug" } else { "info" };
    let env_filter =
        EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new(default_level));

    let file_layer = tracing_subscriber::fmt::layer()
        .with_ansi(false)
        .with_writer(non_blocking);

    let console_layer = is_dev.then(|| tracing_subscriber::fmt::layer().with_target(true));

    // 如果测试环境里已初始化过全局 subscriber，忽略重复初始化错误，避免影响测试隔离。
    let _ = tracing_subscriber::registry()
        .with(env_filter)
        .with(file_layer)
        .with(console_layer)
        .try_init();

    Ok(guard)
}
