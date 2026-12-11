# 参与开发指南（CONTRIBUTING.md）

欢迎参与 Orava 的开发。开工前请先通读 [AGENTS.md](./AGENTS.md)（本项目的唯一开发规范来源），以及 [docs/code-architecture.md](./docs/code-architecture.md) 和 [docs/ui-design.md](./docs/ui-design.md)。

## 一、环境准备

所有平台都需要：

- **Rust（stable）**：建议通过 [rustup](https://rustup.rs/) 安装，仓库根目录的 `rust-toolchain.toml` 会自动选择 `stable` 并要求 `rustfmt` 与 `clippy` 组件。
- **Node.js**：22 LTS 及以上。
- **pnpm**：推荐通过 Corepack（`corepack enable`）或官方安装脚本安装，版本与根 `package.json` 的 `packageManager` 字段保持一致。

### Windows

1. 安装 **Visual Studio Build Tools 2022**（或 Visual Studio），勾选 **“使用 C++ 的桌面开发”** 工作负载（包含 MSVC 工具集和 Windows 10/11 SDK）。
2. 确保系统已安装 **Microsoft Edge WebView2 Runtime**（Windows 11 默认自带，Windows 10 可从微软官网下载）。

### macOS

1. 安装 Xcode Command Line Tools：

   ```bash
   xcode-select --install
   ```

2. 后续涉及自动回贴和全局快捷键的调试时，需要在“系统设置 → 隐私与安全性 → 辅助功能”中为终端或开发版应用授权。

### Linux（Ubuntu / Debian 示例）

安装 Tauri 2 所需的系统开发库（含 WebKitGTK 4.1）：

```bash
sudo apt-get update
sudo apt-get install -y \
  libwebkit2gtk-4.1-dev \
  build-essential \
  curl \
  wget \
  file \
  libxdo-dev \
  libssl-dev \
  libayatana-appindicator3-dev \
  librsvg2-dev
```

其他发行版请参考 [Tauri 2 官方前置依赖文档](https://v2.tauri.app/start/prerequisites/#linux)。

## 二、常用命令

所有前端与 Tauri 命令都可以在仓库根目录直接执行（由根 `package.json` 转发至 `app/`），也可以在 `app/` 目录下执行：

```bash
# 安装前端依赖
pnpm install

# 启动开发模式（自动合并 src-tauri/tauri.dev.conf.json，使用 Orava Dev 配置）
pnpm tauri dev

# 构建正式版安装包
pnpm tauri build

# 重新生成 TypeScript IPC 绑定（app/src/lib/ipc.ts）
pnpm gen:ipc

# 前端格式化、检查、Lint 与类型检查
pnpm format
pnpm format:check
pnpm lint
pnpm typecheck

# Rust 格式化、Clippy 与测试
cargo fmt --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

## 三、开发版与正式版数据隔离

为了避免本地调试影响已安装的正式版剪贴板历史，开发版与正式版完全隔离，可以同时运行：

| 构建类型 | 产品名 | 应用标识符（Identifier） | 应用数据目录 |
| --- | --- | --- | --- |
| 正式版（`pnpm tauri build`） | `Orava` | `io.github.xinqisong.orava` | `<系统数据目录>/Orava` |
| 开发版（`pnpm tauri dev`） | `Orava Dev` | `io.github.xinqisong.orava.dev` | `<系统数据目录>/Orava Dev` |

各平台 `<系统数据目录>` 位置：

- **Windows**：`%APPDATA%`（`C:\Users\<用户名>\AppData\Roaming\Orava Dev`）
- **macOS**：`~/Library/Application Support/Orava Dev`
- **Linux**：`$XDG_DATA_HOME/Orava Dev`（默认 `~/.local/share/Orava Dev`）

日志文件按天滚动写入对应数据目录下的 `logs/` 目录；开发版同时输出到控制台。日志禁止记录任何剪贴板内容。

## 四、提交规范与代码检查

- 提交信息、分支命名、语言规则、性能预算、安全约束与完成标准（Definition of Done）全部以 [AGENTS.md](./AGENTS.md) 为准。
- 提交前请确认以下检查全部通过：
  - `cargo fmt --check`
  - `cargo clippy --workspace --all-targets -- -D warnings`
  - `cargo test --workspace`
  - `pnpm format:check`
  - `pnpm lint`
  - `pnpm typecheck`
- 修改 Rust 端 IPC Command 后，务必运行 `pnpm gen:ipc` 更新 `app/src/lib/ipc.ts` 并一并提交。
