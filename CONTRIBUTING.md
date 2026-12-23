# 参与开发指南（CONTRIBUTING.md）

欢迎参与 Orava 的开发。开工前请先通读 [AGENTS.md](./AGENTS.md)（本项目的唯一开发规范来源），以及 [docs/code-architecture.md](./docs/code-architecture.md) 和 [docs/ui-design.md](./docs/ui-design.md)。

## 一、环境准备

自 `v0.1.6` 起，Orava 为**纯 Rust + GPUI** 工作区，不再需要 Node.js、pnpm 或 WebView2 Runtime。

所有平台都需要：

- **Rust（stable）**：建议通过 [rustup](https://rustup.rs/) 安装，仓库根目录的 `rust-toolchain.toml` 会自动选择 `stable` 并要求 `rustfmt` 与 `clippy` 组件。

### Windows

1. 安装 **Visual Studio Build Tools 2022**（或 Visual Studio），勾选 **“使用 C++ 的桌面开发”** 工作负载（包含 MSVC 工具集和 Windows 10/11 SDK）。
2. 如需本地打包正式 NSIS 安装包，安装 **NSIS 3.x**（提供 `makensis.exe`）。

### macOS

1. 安装 Xcode Command Line Tools：

   ```bash
   xcode-select --install
   ```

2. 后续涉及自动回贴和全局快捷键的调试时，需要在“系统设置 → 隐私与安全性 → 辅助功能”中为终端或开发版应用授权。

### Linux（Ubuntu / Debian 示例）

安装基础 C/C++ 编译工具链（`build-essential`、`pkg-config`）即可运行 workspace 检查与测试。

## 二、常用命令

```bash
# 运行开发版（debug 构建自动进入 Orava Dev 隔离模式，不触碰正式版数据/钥匙串/自启）
cargo run -p orava-gpui

# 构建 Windows 正式可执行文件（产出 target/release/Orava.exe）
cargo build --release -p orava-gpui

# 本地打包 Windows x64 正式 NSIS 安装包（产出 Orava_<version>_x64-setup.exe）
pwsh -File .github/release/build-windows.ps1 -TargetDir <temp-target> -ArtifactDir <temp-artifacts>

# Rust 格式化、Clippy 与全仓测试
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

## 三、开发版与正式版数据隔离

为了避免本地调试影响已安装的正式版剪贴板历史，开发构建（`cfg!(debug_assertions)`）与正式发布构建完全隔离，可以同时运行：

| 构建类型 | 产品名 | 钥匙串 Service | 应用数据目录 | 默认热键 / 同步端口 |
| --- | --- | --- | --- | --- |
| 正式版（`release`） | `Orava` | `io.github.xinqisong.orava` | `%APPDATA%\Orava` | `Alt+V` / `41842` |
| 开发版（`debug` / `cargo test`） | `Orava Dev` | `io.github.xinqisong.orava.dev` | `%APPDATA%\Orava Dev` | `Ctrl+Alt+Shift+V` / `41843` |

开发构建同时禁用正式版自启注册表写入与自动升级覆盖安装。

## 四、提交规范与代码检查

- 提交信息、分支命名、语言规则、性能预算、安全约束与完成标准（Definition of Done）全部以 [AGENTS.md](./AGENTS.md) 为准。
- 提交前请确认以下检查全部通过：
  - `cargo fmt --all -- --check`
  - `cargo clippy --workspace --all-targets -- -D warnings`
  - `cargo test --workspace`
