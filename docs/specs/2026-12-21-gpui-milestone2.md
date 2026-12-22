# Orava GPUI Milestone 2 验收报告

## 2026-12-22 评审修订

下文产物、数字和截图仅对应 M2 原提交。后续版本有以下变化。

- 数据根目录由 Windows 已知文件夹 LocalAppData 定位。`--data-dir=` 仅接受实验根目录及其子目录的绝对路径，拒绝路径跳转、目录联接与共享数据库硬链接。覆盖目录仅隔离 Store，实验身份仍共用 gpui-exp 服务。文件对话框拒绝设备路径、联接、硬链接与名为 Orava 的目录。
- 正式端口 41842 保留。设置增量提交，快捷键先注册新组合再释放旧组合。自启只读探测移至后台。系统语言根据 Windows UI 语言选择中文或英文。全屏隐藏由前台窗口切换及其位置和尺寸变化事件驱动。
- 旧版信箱检查间隔、配置同步仅保存选项。现由 `src/runtime/mailbox.rs` 按间隔执行带退避的自动同步，关闭总同步时停止。配置共享默认关闭，旧版勾选不会授权传输。手动开启并保存后，保存与停用会向在线受信、同步模式非 Off 的设备发送加密配置（含凭据）。接收端也须明确开启。仅接收直接发送者的新版本，未实现离线配置补发。清除凭据只作用于本机。不同端点需重新输入凭据。
- GitHub 更新状态仅表示清单中存在对应安装包摘要。限制响应大小、下载路径及重定向域名，不下载安装包、不验证其实际内容、不执行更新。启动检查结果可在打开设置后查看。

## 原始验收记录

- **基线 Commit**：`f42b7433dfafee395377e7f0545b8800289fca96`（`kettu/gpui-milestone-1-1-1-4-neon`）
- **当前分支**：`kettu/gpui-milestone-2-2a-3a-1-1-5-gemini-4`
- **确认口径**：选项 2A（5 标签页，不设「实验室」页）+ 选项 3A（严格隔离数据、钥匙串、同步端口与自启注册表）+ 保持当前主面板和悬浮红松鼠样式不变。
- **发布产物**：`target/release/orava-gpui.exe`（本地 release 构建产物，不随公开仓库提交）
  - SHA-256：`201B8911DDB2205128E4F9C8F7EA7B4DA066107066C27DB516897FAAD0E5D801`

---

## 一、架构与模块拆分

在 `crates/orava-gpui` 内按职责清晰拆分，未改动 `app/` 与既有 6 个 workspace crate：

| 模块 | 职责 |
| --- | --- |
| `src/settings_window.rs` | 独立单例「Orava 设置」GPUI 窗口（`880×600`，最小 `720×480`，关闭即销毁释放资源不退出主进程）；自绘一体化标题栏 + 左侧磨砂玻璃侧边栏 + 右侧独立滚动区 + 二次确认弹窗与加密备份弹窗 |
| `src/settings/mod.rs` | 5 标签导航定义与共享液态玻璃控件（`glass_card`、`setting_row`、`glass_switch`、`segmented_rail`、`glass_button`、`alert_banner`、`badge`） |
| `src/settings/general.rs` | 通用页：自启只读保护、外观主题、面板布局（带 SVG 示意）、界面密度、界面语言、桌面悬浮红松鼠（开关/样式/40–96 px 滑块/停靠边缘/全屏隐藏） |
| `src/settings/shortcuts.rs` | 快捷键页：主面板快捷键与截图快捷键录入器（组合键捕获、冲突校验、实时重注册、恢复默认/移除）+ 面板内常用快捷键一览 |
| `src/settings/privacy.rs` | 隐私与存储页：暂停记录、敏感预览开关、保留上限（支持切换不限）、忽略应用增删、实时隔离库统计（记录数/Blob 数/占用/路径）、清空全部历史（二次确认弹窗）、加密备份导出/恢复 |
| `src/settings/sync.rs` | 同步页：P2P 同步（总开关、本机设备名与 ID、邀请码生成与配对、已配对设备列表、通用剪贴板、图片自动拉取上限、中继策略、局域网发现、隔离 UDP 端口默认 `41843`）+ 离线加密信箱（Cloudflare R2 / 自定义 S3、最小权限提醒、AK/SK 显隐小眼睛、保留天数、检查间隔、配置同步、测试连接、保存并启用、关闭、清除凭据） |
| `src/settings/about.rs` | 关于页：软件更新卡片（真实 GitHub Releases 查询与 `SHA256SUMS.txt` 校验状态，实验版不覆盖安装正式版，自动检查默认关闭）+ 品牌页（64×64 全彩栗红松鼠、`Orava`、`v0.1.5`、许可证与仓库链接） |
| `src/runtime.rs` | 独立多工作线程 Tokio 后台运行时：持久化隔离 SQLite `settings` 表、捕获策略与保留淘汰、存储统计、备份编排、真实 `orava-sync` + `orava-net` P2P 引擎、真实 `orava-mailbox` 客户端、更新检查 |
| `src/secrets.rs` | 独立隔离系统钥匙串管理（服务名 `io.github.xinqisong.orava.gpui-exp`），隔离设备身份、设备组密钥与信箱 S3 凭据，绝不落盘 SQLite |
| `src/backup.rs` | 与正式版兼容的 `ORAVABAK` v1 加密格式（PBKDF2-HMAC-SHA256 600k + AES-256-GCM） |
| `src/updater.rs` | 真实 GitHub Releases (`xinqisong/orava`) 检查与 `SHA256SUMS.txt` 解析校验（`rustls-ring` + 公网 IP 过滤） |
| `src/settings_model.rs` | 持久化设置 Schema、默认值隔离约束、DTO 与组合键解析/冲突校验 |
| `src/panel.rs` / `src/native.rs` | 移除主面板临时快捷设置弹框；统一将主面板右上角齿轮、托盘菜单「设置」、悬浮松鼠右键「设置」接入独立设置窗；支持动态重注册热键与悬浮红松鼠样式/大小/停靠边缘实时联动 |

---

## 二、选项 3A 隔离保护核验

| 隔离边界 | 正式版 | GPUI 实验版（本次） | 验证结果 |
| --- | --- | --- | --- |
| 数据目录 | `%APPDATA%\Orava` | `%LOCALAPPDATA%\Orava GPUI Experiment`（支持 `--data-dir=` 覆盖） | 隔离，重启完整保留 `settings` 表 |
| 系统钥匙串服务名 | `io.github.xinqisong.orava` | `io.github.xinqisong.orava.gpui-exp` | 单测断言不相等，AK/SK 绝不写 SQLite |
| 默认 P2P UDP 端口 | `41842` | `41843` | 单测断言不冲突，已实机绑定 `iroh` 在线 |
| 默认呼出快捷键 | `Alt+V` | `Ctrl+Alt+Shift+V` | 单测断言不冲突，支持录入并实时重注册 |
| 开机自启注册表 | `HKCU\...\Run\Orava` | 只读探测 `orava_platform::autostart::status()`，开关禁用锁定 | 绝不改写正式版注册表 |
| 软件更新安装 | 允许覆盖安装 | 仅查询 GitHub Releases 与 `SHA256SUMS.txt`，禁用自动覆盖安装 | 不干扰正式版安装目录 |

---

## 三、5 个标签页实现与后端接通矩阵

| 标签页 | 视觉元素（1:1 对齐蓝本） | 真实后端接通 |
| --- | --- | --- |
| **1. 通用** | 自启只读保护行、外观主题、底部卡片/居中列表 SVG 布局选择器、紧凑/默认/宽松密度、跟随系统/简体中文/English 语言、桌面悬浮红松鼠卡片（开关/红松鼠·极简样式/40–96 px 滑块 + 恢复默认 60 px/左侧·右侧停靠/全屏隐藏） | SQLite `settings` 实时持久化；亮/暗主题实时联动主面板、设置窗与抽屉；滑块/样式/停靠边缘实时驱动 Win32 分层悬浮窗 |
| **2. 快捷键** | 主面板快捷键录入器、截图卡片与快捷键录入器、面板内常用快捷键 `<kbd>` 参照表 | 捕获键盘组合键、冲突校验、通过 Win32 `RegisterHotKey` 实时注销并重注册生效（冲突自动回滚）、持久化 |
| **3. 隐私与存储** | 暂停记录、显示敏感预览、最大保留条数/天数（含「不限」一键切换）、忽略应用芯片列表增删、隔离存储统计卡（记录数/Blob 数/磁盘占用/目录）、清空全部历史二次确认弹窗、加密备份卡片与导出/恢复/预览弹窗 | `orava-store` 实时统计、`clear_history(false)` 清空隔离库并刷新主面板/抽屉、`CapturePolicy.ignored_apps` 与 `RetentionPolicy` 实时生效、`orava_platform::pick_backup_path` + `ORAVABAK` v1 真实加解密导入导出 |
| **4. 同步** | 顶部实时状态胶囊、P2P 常规/本机身份复制、配对面板（输入/生成邀请码）、已配对设备列表（模式切换/移除）、通用剪贴板与图片拉取上限、中继策略/自建中继测活/LAN 发现/隔离 UDP 端口与监听地址、离线加密信箱（R2/自定义 S3、最小权限横幅、AK/SK 掩码与小眼睛显隐、保留天数、检查间隔、配置同步、测试连接/保存并启用/关闭/清除凭据） | 真实 `orava-sync` + `orava-net` (`IrohTransport::bind_probing`) 实机在线启动、真实 `PairingInvite` 与 `test_relay_url`；真实 `orava-mailbox` (`S3ObjectStore` + `MailboxEngine::test_connection` / `sync_now`) 与隔离钥匙串凭据读写 |
| **5. 关于** | 软件更新卡片（版本号、`SHA256SUMS.txt` 校验状态胶囊、检查更新按钮、启动自动检查开关默认关）+ 品牌页（64×64 全彩栗红松鼠、`Orava`、`v0.1.5`、许可证、可点击 GitHub 仓库链接） | 真实 `reqwest` (`rustls-ring`) 查询 `api.github.com/repos/xinqisong/orava/releases/latest` 并拉取校验 `SHA256SUMS.txt`；`ShellExecuteW` 打开浏览器链接 |

---

## 四、5 页真机截屏核验（Release 实拍）

全部截图已通过 `target/release/orava-gpui.exe` 真机渲染捕获（125% DPI，`1118×759` 物理像素）并逐张目检排版、间距、滚轮滚动与明暗对比度（另发现暗色模式关闭态开关滑块对比度偏低，已即时修正并重拍）。为避免将含本机桌面环境信息的原始截屏提交到公开仓库，原始截屏目录已从本分支移除，仅保留验收结论：

- 通用（浅色 / 深色）：`settings-general-light.png` / `settings-general-dark.png`（本地留存，未入库）
- 快捷键：`settings-shortcuts.png`（本地留存，未入库）
- 隐私与存储：`settings-privacy.png`（本地留存，未入库）
- 同步（P2P + 离线信箱）：`settings-sync.png`（本地留存，未入库）
- 关于：`settings-about.png`（本地留存，未入库）

---

## 五、门禁与 Release 单进程性能复测

### 1. 静态检查与测试门禁

- `cargo fmt --all -- --check`：通过
- `cargo clippy -p orava-gpui --all-targets -- -D warnings`：通过（0 warnings）
- `cargo test -p orava-gpui`：14 passed, 0 failed
- `cargo test --workspace`：364 passed, 0 failed, 1 ignored（所有既有 crate 与 `app` 零回归）
- `cargo build --release -p orava-gpui`：通过

### 2. Release 单进程内存实测（125% DPI，含真实 `iroh` P2P 与后台 Tokio 运行时）

| 阶段 | 样本数 | 进程数 | Private 峰值 (MiB) | Working Set 峰值 (MiB) |
| --- | ---: | ---: | ---: | ---: |
| 隐藏空闲（15s） | 5 | 1 | **84.63** | **83.92** |
| 主面板展开 | 10 | 1 | **94.50** | **85.43** |
| 独立设置窗打开并切满 5 页峰值 | 21 | 1 | **114.82** | **90.45** |
| 关闭设置窗 15s 后回落 | 5 | 1 | **98.49**（回落 -16.33 MiB） | **87.18** |

> 说明：关闭独立设置窗仅销毁设置窗（主进程保持存活且 Private 回落 16.33 MiB），不退出常驻进程；单进程空闲内存目前仍高于项目 60 MB 长期预算（与 M1 空闲 85.75 MiB 基本持平，新增完整 `iroh` P2P 运行时后空闲仅约 84.63 MiB），后续里程碑将继续探索按需销毁图形上下文以压低空闲占用。

### 3. 主面板 10 次快捷键呼出延迟实测

- 10 次样本（ms）：`17.36, 19.45, 19.08, 20.62, 18.09, 17.96, 20.70, 20.29, 17.43, 20.13`
- **P50**：**19.26 ms**
- **P95**：**20.70 ms**
- **Max**：**20.70 ms**（远低于 `< 100 ms` 预算）
