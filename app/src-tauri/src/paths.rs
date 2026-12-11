//! 应用数据与日志目录解析，实现开发版（Orava Dev）与正式版（Orava）数据隔离。

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use tauri::{AppHandle, Manager, Runtime};

/// 正式版数据目录名。
pub const PROD_DATA_DIR_NAME: &str = "Orava";
/// 开发版数据目录名，避免开发测试污染正式版剪贴板历史。
pub const DEV_DATA_DIR_NAME: &str = "Orava Dev";

/// 按是否开发构建返回对应的数据目录名。
pub fn data_dir_name(is_dev: bool) -> &'static str {
    if is_dev {
        DEV_DATA_DIR_NAME
    } else {
        PROD_DATA_DIR_NAME
    }
}

/// 在给定的系统数据根目录下拼出 Orava 的数据目录路径。
pub fn resolve_data_dir(base_dir: &Path, is_dev: bool) -> PathBuf {
    base_dir.join(data_dir_name(is_dev))
}

/// 解析日志目录（`<data_dir>/logs`）。
pub fn logs_dir(data_dir: &Path) -> PathBuf {
    data_dir.join("logs")
}

/// 解析并确保应用数据目录存在。
pub fn ensure_data_dir<R: Runtime>(app: &AppHandle<R>, is_dev: bool) -> Result<PathBuf> {
    let base_dir = app
        .path()
        .data_dir()
        .context("failed to resolve system data directory")?;
    let dir = resolve_data_dir(&base_dir, is_dev);
    fs::create_dir_all(&dir)
        .with_context(|| format!("failed to create app data directory at {}", dir.display()))?;
    Ok(dir)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dev_and_prod_data_dirs_are_isolated() {
        let base = Path::new("data-root");
        let prod = resolve_data_dir(base, false);
        let dev = resolve_data_dir(base, true);

        assert_eq!(prod, base.join("Orava"));
        assert_eq!(dev, base.join("Orava Dev"));
        assert_ne!(prod, dev);
        assert_eq!(logs_dir(&dev), dev.join("logs"));
    }
}
