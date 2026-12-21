# Orava

[English](./README.md) | 简体中文

> **随处复制，处处可用。**

**Orava** 是一款跨平台剪贴板管理器，支持 Windows、macOS 和 Linux。目标是占用低、呼出快、好看好用，能预览富文本，并在你的多台设备之间端到端加密同步。

> [!NOTE]
> Orava 当前处于早期版本阶段（`v0.1.x`），已提供 Windows x64 安装包；macOS 与 Linux 安装包将在后续阶段提供。

## 当前已实现功能

- 在**设置 → 通用 → 开机自动启动**中开启后，Orava 会在登录 Windows 时自动在后台运行。该设置仅在本机生效。
- Windows 桌面悬浮条。单击展开抽屉，拖动顶栏可自由悬浮或贴边磁吸，单击粘贴，Shift 单击粘贴纯文本。在设置 → 通用调整图标大小（40–96 px）、外观和位置，也可从托盘重新开启。
- 记录文本、富文本（HTML / RTF）、链接、代码、颜色、图片和文件的剪贴历史
- 全局热键即时呼出，支持 FTS5 + `nucleo` 快速模糊搜索与分类筛选
- 沙箱隔离的富文本预览、图片缩略图与独立口令加密本地备份
- 自动识别并排除敏感内容（如密码管理器复制的密码），不入库、不同步
- 本地优先的 P2P 跨设备端到端加密同步（基于 `iroh`，无需账号）：支持局域网发现、三档连接策略（自动 / 自建中继 / 仅直连）、图片自动/按需同步与可选通用剪贴板
- 可选离线加密信箱同步（Cloudflare R2 极简预设与自定义公网 HTTPS S3 兼容存储）：凭据托管于系统钥匙串、支持已上传图片的「P2P 优先 + 信箱回退」、最小权限 Token 引导，以及与 `v0.1.2` 旧版节点兼容的 `orava-cfg/1` 加密配置同步
- 内置 Windows 截图、标注编辑与独立置顶钉图窗口
- 默认采用轻量纯 CSS 界面，可在「设置 → 实验室」按需实时开启液态玻璃 WebGL2 动效
- 不做任何遥测

## 后续规划

- macOS 与 Linux 正式安装包（含 Wayland 体验完善与自动更新）
- 离线加密信箱 WebDAV 后端扩展
- SPAKE2 6 位数字码配对
- CLI、MCP 集成与移动端

## 设计文档

- [整体架构](./docs/architecture.md)
- [同步设计](./docs/sync-design.md)
- [界面设计](./docs/ui-design.md)
- [Windows 截图设计](./docs/screenshot-design.md)
- [关键决策](./docs/decisions.md)

## Windows x64 安装包

在**设置 → 关于 → 检查更新**或托盘菜单查询 GitHub 公开版本。启动检查默认关闭，开启后每次启动只查一次，下载仍需手动确认。Windows x64 选择**下载并升级**后，Orava 使用同一版本的 `SHA256SUMS.txt` 校验安装包，退出后静默安装并重启。其他平台可打开发布页。校验和能发现文件损坏，无法验证发布者身份。

打开 **Actions → Release Windows x64 → Run workflow**，选择 `main`。留空 `version` 会读取源码版本。填写时须与 `Cargo.toml`、`app/package.json` 和 `app/src-tauri/tauri.conf.json` 完全一致。手动构建只上传 Actions 构件，保留 14 天。

推送与源码版本一致的 `vX.Y.Z` 标签还会创建 GitHub Release 或更新已有附件。两种方式都生成当前用户安装的未签名安装包 `Orava_<version>_x64-setup.exe`、`SHA256SUMS.txt` 和 `build-info.txt`。

两种安装包都使用正式版 **Orava** 身份，可能覆盖现有安装，并沿用其历史目录和凭据。本地 `pnpm tauri dev` 仍使用独立的 **Orava Dev** 身份。

## 许可证

[AGPL-3.0](./LICENSE)
