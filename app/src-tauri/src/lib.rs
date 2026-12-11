//! Orava Tauri 应用组装层：注册 Command、初始化数据目录与日志，以及导出前端 IPC 类型绑定。

mod commands;
pub mod error;
mod logging;
mod paths;

use anyhow::{Context, Result};
// M0 骨架阶段尚未接入业务模块，显式声明对内部 crate 的组装依赖
use orava_core as _;
use orava_platform as _;
use orava_store as _;
use tauri::Manager;
use tauri_specta::{Builder, collect_commands};

/// 判断当前进程是否为开发构建（`tauri dev` 或 debug 编译）。
pub fn is_dev_build() -> bool {
    tauri::is_dev() || cfg!(debug_assertions)
}

/// 构建带全部 IPC Command 的 `tauri-specta` 构造器，供运行时和类型导出复用。
fn specta_builder() -> Builder<tauri::Wry> {
    Builder::<tauri::Wry>::new().commands(collect_commands![commands::app::app_info])
}

/// 启动 Orava 桌面应用。
pub fn run() -> Result<()> {
    let specta = specta_builder();
    let is_dev = is_dev_build();

    tauri::Builder::default()
        .invoke_handler(specta.invoke_handler())
        .setup(move |app| {
            specta
                .mount_events(app)
                .context("failed to mount tauri-specta events")?;

            let data_dir = paths::ensure_data_dir(app.handle(), is_dev)?;
            let logs_dir = paths::logs_dir(&data_dir);
            let log_guard = logging::init(&logs_dir, is_dev)?;

            // 将日志守卫交由 Tauri 应用状态托管，保证退出前日志完整落盘。
            app.manage(log_guard);

            tracing::info!(
                app_name = app
                    .config()
                    .product_name
                    .as_deref()
                    .unwrap_or(env!("CARGO_PKG_NAME")),
                version = env!("CARGO_PKG_VERSION"),
                is_dev,
                data_dir = %data_dir.display(),
                "Orava initialized"
            );

            Ok(())
        })
        .run(tauri::generate_context!())
        .context("error while running Orava Tauri application")
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use specta_typescript::Typescript;

    use super::*;

    /// 供 `pnpm gen:ipc` 调用，导出最新的前端 IPC 绑定文件 `app/src/lib/ipc.ts`。
    #[test]
    #[ignore = "invoked explicitly by `pnpm gen:ipc` to regenerate app/src/lib/ipc.ts"]
    fn export_ipc_bindings() {
        let out_path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../src/lib/ipc.ts");
        specta_builder()
            .export(Typescript::default(), &out_path)
            .expect("failed to export TypeScript IPC bindings");
    }

    #[test]
    fn specta_builder_initializes() {
        let _builder = specta_builder();
    }
}
