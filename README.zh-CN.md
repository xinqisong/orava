# Orava

[English](./README.md) | 简体中文

> **随处复制，处处可用。**

**Orava** 是一款纯 Rust 编写、采用原生 GPU 渲染界面（`GPUI` + `gpui-component`）的轻量高性能剪贴板管理器。目标是极低内存占用、毫秒级呼出、好看好用，并在你的多台设备之间端到端加密同步。

> [!NOTE]
> Orava 当前处于早期版本阶段（`v0.1.x`），已提供纯 Rust + GPUI 的 Windows x64 NSIS 正式安装包；macOS 与 Linux GPUI 安装包将在后续阶段提供。

## 当前已实现功能

- 纯 Rust 原生桌面界面（基于 **GPUI**，彻底移除 WebView2 / Chromium / Node 运行时）
- 在**设置 → 通用 → 开机自动启动**中开启后，Orava 会在登录 Windows 时静默运行于系统托盘。该设置仅在本机生效。
- Windows 桌面悬浮红松鼠 / 极简边条。单击展开抽屉，拖动可自由悬浮或贴边磁吸，单击粘贴，Shift 单击粘贴纯文本。在设置 → 通用调整图标大小（40–96 px）、外观和位置，也可从托盘重新开启。
- 记录文本、富文本（保留 HTML / RTF 原格式供回写，界面展示纯文本摘要）、链接、代码、颜色、图片和文件的剪贴历史
- 全局热键即时呼出（默认 `Alt+V`），支持底部卡片 / 紧凑 `640px` 居中列表双布局、严格按最新时间倒序（重复制与复用自动顶回第 1 位）、时间轴刻度与分类筛选搜索
- 原生图片与单张本地图片文件（`.png`/`.jpg`/`.jpeg`/`.webp`/`.bmp`/`.gif`）缩略图、分辨率与真实体积展示，三形态统一满幅无留白高清点击穿透预览浮窗（居中列表悬停或 `↑/↓` 选中在外侧弹出，最大 `640×480`；底部横卡上方与红松鼠抽屉内侧弹出，最大 `560×380`）、敏感条目保护与独立口令加密本地备份（`.oravabackup`，PBKDF2-HMAC-SHA256 + AES-256-GCM）
- 自动识别并排除敏感内容（如密码管理器复制的密码），不入库、不同步
- 本地优先的 P2P 跨设备端到端加密同步（基于 `iroh`，无需账号）：支持局域网发现、三档连接策略（自动 / 自建中继 / 仅直连）、图片自动/按需同步与可选通用剪贴板
- 可选离线加密信箱同步（Cloudflare R2 极简预设与自定义公网 HTTPS S3 兼容存储）：凭据托管于系统钥匙串、支持已上传图片的「P2P 优先 + 信箱回退」、最小权限 Token 引导，以及 `orava-cfg/1` 加密配置同步
- 内置 Windows 截图、标注编辑（含序号标注 ①②③ 与选区双击直接复制）、独立置顶钉图窗口、屏幕取色器（截图工具栏直切吸管、11×11 像素放大镜，支持 HEX / RGB / HSL 实时切换）与纯画面选区 GIF 录屏（截图选区按 `R` 或点击「录屏」，控制条聚焦时按 `Enter` 开始或停止、按 `Esc` 取消，WGC/D3D11 硬件抓帧 + 内置纯 Rust `gifski` 流式编码，录完直出剪贴板即贴即发，附 4.5 秒结果轻条与自定义保存目录）
- 本地离线 OCR 识字（截图编辑器、桌面钉图、大图预览与图片卡片一键提字，默认弹出独立「识别结果」选字浮窗不覆盖剪贴板，支持划选复制与合并换行）、图片按 `Space` 高清大图预览、按内容类型的智能卡片动作（浏览器打开链接、色值 HEX/RGB/HSL 循环复制、JSON 格式化与全文查看编辑）以及支持跨设备同步的「自定义」备注名与分组管理
- 不做任何遥测

## 后续规划

- macOS 与 Linux GPUI 正式安装包（含 Wayland 体验完善与自动更新）
- 离线加密信箱 WebDAV 后端扩展
- SPAKE2 6 位数字码配对
- CLI、MCP 集成与移动端

## 设计文档

- [整体架构](./docs/architecture.md)
- [代码架构](./docs/code-architecture.md)
- [同步设计](./docs/sync-design.md)
- [界面设计](./docs/ui-design.md)
- [Windows 截图设计](./docs/screenshot-design.md)
- [关键决策](./docs/decisions.md)

## Windows x64 安装包

在**设置 → 关于 → 检查更新**中查询 GitHub 公开版本（通过 `/releases/latest` 网页跳转解析，避免匿名 API 限流）。启动检查默认关闭，开启后每次启动只查一次，下载仍需手动确认。Windows x64 选择**下载并安装**后，Orava 使用同一版本的 `SHA256SUMS.txt` 严格校验安装包，优雅退出释放文件句柄，静默覆盖安装并自动重启。校验和能发现文件损坏，无法验证发布者身份。

打开 **Actions → Release Windows x64 → Run workflow**，选择 `main`。留空 `version` 会读取根 `Cargo.toml` 的版本号。手动构建只上传 Actions 构件，保留 14 天。

推送与源码版本一致的 `vX.Y.Z` 标签还会创建 GitHub Release 或更新已有附件。两种方式都由纯 Rust 与 NSIS 生成当前用户安装的未签名安装包 `Orava_<version>_x64-setup.exe`、`SHA256SUMS.txt` 和 `build-info.txt`。

安装包使用稳定的正式版 **Orava** 身份（`%APPDATA%\Orava`、钥匙串 `io.github.xinqisong.orava`、`$LOCALAPPDATA\Orava`），可直接覆盖升级现有 `v0.1.5` 安装，无缝保留历史记录、设置、自启状态与已配对设备。本地 `cargo run -p orava-gpui`（debug 构建）仍使用完全隔离的 **Orava Dev** 身份。

## 许可证

[AGPL-3.0](./LICENSE)
