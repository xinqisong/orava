# Orava · 整体架构设计

> 纯 Rust + GPUI 原生桌面应用 ｜ v0.3 · 2026-12-23 ｜ 同步细节见 [sync-design.md](./sync-design.md) ｜ `v0.1.6` 转正规格见 [2026-12-23-gpui-v0.1.6-production-cutover.md](./specs/2026-12-23-gpui-v0.1.6-production-cutover.md)

## 1. 设计目标与约束

| 目标 | 指标（预算） | 对架构的影响 |
| --- | --- | --- |
| 低占用 | 空闲内存 ≤ 60 MB，CPU 空闲时接近 0 | 纯 Rust 单进程 + GPUI 原生 GPU 渲染，彻底移除 WebView2/Node 多进程开销 |
| 高性能 | 热键到窗口可见 < 100 ms；1 万条中搜索 < 16 ms；文本从捕获到入库 < 50 ms | 主面板预先创建并隐藏；存储/搜索在后台线程执行，图片缩略图内存按需解码 |
| 富文本 | 保留 HTML / RTF 原格式 | 当前仅展示文本摘要，沙箱预览待实现 |
| 跨平台 | Win / macOS / Linux（X11 + Wayland） | 系统 API 限于平台适配层，核心代码不出现 `#[cfg(target_os)]` |
| 可演进 | 后续加同步、CLI、MCP、移动端 | 六边形架构：领域层是纯逻辑；会变的外部能力（平台、传输）定义成端口（trait），做成可替换的适配器 |

## 2. 分层架构

```mermaid
flowchart TB
  subgraph UI["表现与组装层 · orava-gpui（GPUI + gpui-component）"]
    P["主面板 / 悬浮红松鼠与抽屉 / 设置窗 / 截图与钉图"]
    RT["Runtime：剪贴板捕获 / 加密备份 / 同步与信箱 / 单实例 / 自启 / 更新"]
  end
  subgraph CORE["领域层 · orava-core（纯逻辑 + 平台端口）"]
    D["Clip / Op / 去重 / 敏感策略 / HLC"]
  end
  subgraph AD["适配层"]
    PL["orava-platform：Windows / 非 Windows fallback"]
    ST["orava-store：SQLite + Blob + 搜索"]
    SY["orava-sync + orava-net：iroh（含 orava-cfg/1）"]
    MB["orava-mailbox：R2 / S3 离线加密信箱"]
  end
  P --> RT --> CORE
  RT --> AD
  AD -. "依赖" .-> CORE
```

| 层 | 内容 |
| --- | --- |
| 表现与组装层（`orava-gpui`） | GPUI 原生窗口（主面板、悬浮红松鼠/极简边条与抽屉、独立设置窗、截图编辑窗与钉图窗）、系统托盘、全局热键、单实例与异步后台 `Runtime` |
| 领域层（`orava-core`） | Clip / Format / Device / Op、规范化与去重、敏感内容策略、保留策略、HLC、平台端口（trait）定义；纯逻辑，不做 IO |
| 适配层 | `orava-platform`、`orava-store`（含搜索）、`orava-sync` / `orava-net`、`orava-mailbox` |

依赖方向只允许从上往下、从外往里：适配层依赖领域层，领域层不依赖任何适配层。只有 `orava-gpui` 知道所有具体实现，并负责把它们组装起来。各模块的具体接口见 [code-architecture.md](./code-architecture.md)。

### 端口

只在有两个以上实现（含测试替身）的地方定义 trait。存储和搜索只有 SQLite 一个实现，`orava-store` 直接提供具体的 `Store` 类型，不定义端口（见 decisions.md 第 11 条）。

```rust
// 平台端口：定义在 orava-core，由 orava-platform 的各平台实现和测试用的 FakeClipboard 实现
trait ClipboardSource { fn watch(&self, tx: Sender<RawClip>) -> Result<WatchHandle>; }      // 监听剪贴板变化
trait ClipboardSink   { fn write(&self, formats: &[Format]) -> Result<()>; }               // 写入系统剪贴板
trait Paster          { fn remember_target(&self); fn paste_into_target(&self) -> Result<()>; } // 记住目标窗口并回贴
```

`Transport` 定义在 `orava-sync` 中，由 `orava-net`（iroh，承载 `orava-sync/1`、`orava-blob/1`、`orava-pair/1`、`orava-cfg/1`）实现；离线加密信箱位于 `orava-mailbox`，内部定义 `MailboxObjectStore` 端口 trait（首版内置 `S3ObjectStore`，为后续 WebDAV 预留接缝），并与 `orava-store` 共享版本向量，见 [sync-design.md](./sync-design.md)。

## 3. 进程与线程模型

**进程**

- 单进程纯 Rust 应用（`Orava.exe`）：同时承担 GPUI 原生渲染、系统托盘、全局热键、剪贴板监听、SQLite 持久化与 P2P/信箱后台同步，无 WebView2 子进程。
- Windows 启动最早阶段通过命名互斥锁保护单实例（正式版 `Local\io.github.xinqisong.orava.single-instance`，开发版 `.dev` 隔离）；重复启动在非 `--autostart` 模式下唤醒既有实例面板并退出。

**线程、任务与优雅退出**

- Windows 监听线程运行隐藏窗口的消息循环。macOS / Linux 通过 `clipboard-rs` 的通用监听器接收变化。
- 捕获有界背压队列：平台监听器仍通过标准库通道向桥接线程发送原始事件。桥接线程不等待容量，推入有界队列（上限 32 条 / 128 MiB），过载时优先保留 `<= 256 KiB` 非图片载荷，按到达顺序淘汰非优先项，必要时再淘汰最旧的小文本（记录脱敏计数）；大载荷规范化与 `blake3` 哈希在锁外及 `spawn_blocking` 中执行。
- 写入线程：SQLite 只用一个写连接，按顺序写入，退出时通过 `Store::flush()` 屏障落盘。
- 读连接池：WAL 模式下并发读，给搜索和分页用。
- tokio 运行时：网络同步、信箱轮询、捕获消费与更新下载由 `crates/orava-gpui/src/runtime.rs` 统一托管；退出时按有界超时依次停止同步、取消信箱/备份任务、关闭 iroh 端点并执行 `Store::flush()` 屏障落盘，确保满足自动升级退出窗口。
- 图片解码、缩略图生成、钥匙串读写等耗时任务移出主线程且不长期持有全局异步锁。

## 4. 三条关键链路

**捕获**：系统剪贴板变化 → 读出所有格式 → 敏感内容 / 黑名单过滤 → 规范化并算 blake3 → 是否命中远端写回记录（防回环）→ 去重（重复则只更新时间）→ 写库 → 同步启用时另行记录 oplog → 发事件通知 UI 和同步模块

**呼出与搜索**：全局热键 → 记住当前前台窗口 → 显示预先创建好的面板 → 前端用缓存的第一屏数据立即渲染 → 输入关键词触发 search 命令 → 字节候选预过滤 + SQLite `LIKE` → 返回 ID 和摘要，虚拟列表渲染

**回贴**：Windows 记住前台窗口，粘贴时恢复焦点并模拟 Ctrl+V。其他平台只写入剪贴板，用户手动粘贴。

FTS5 trigram + `nucleo` 模糊打分属于后续规划，当前未启用。

## 5. 界面与窗口架构（GPUI）

- **窗口**
  - `panel`（主面板 / 悬浮抽屉 / 托盘菜单共用宿主窗）：启动时预创建并保持驻留，确保热键呼出 `< 100 ms`；无边框 DirectComposition 透明圆角，关闭 DWM 矩形边框与阴影避免纯白底拖影；支持底部卡片与居中列表双布局与时间轴定位。
  - `settings`（独立设置窗）：按需创建、单例聚焦，关闭即销毁释放窗口资源，涵盖通用、快捷键、隐私与加密备份、P2P 同步与离线信箱、关于与一键更新五个标签页。
  - `screenshot`（Windows 截图编辑窗）：按需全屏定格创建，支持窗口识别、框选、标注、马赛克、复制/保存与桌面钉图，结束后立即释放像素资源。
  - `screenshot_pin`（桌面钉图置顶窗）：独立透明置顶窗口，闭窗回调统一归还钉图配额。
  - `edge_dock`（Windows 桌面悬浮红松鼠 / 极简边条）：独立 Win32 分层窗（`WS_EX_LAYERED | WS_EX_NOACTIVATE`），贴边半藏、悬停探出、拖动自由悬浮或边缘吸附，全屏时自动隐藏。
- **数据流**：UI 线程与后台 `Runtime` 通过无锁/有界通道解耦（`Action` 下行、`Event` 广播上行），图片缩略图按需在后台线程解码后交付 GPUI `Image`，杜绝阻塞主 UI 线程。
- **富文本处理**：HTML 原格式存储供回写，界面只展示纯文本摘要，不引入不可信 HTML 渲染。
- **配色与字体**：统一遵循 `docs/ui-design.md` 暖灰亮/暗双主题色板与 §5.2.1 嵌套圆角公式，内置 Inter 字体并自动回退系统 CJK 字体。

## 6. 本地存储布局

```text
{AppData}/
├─ orava.db           -- SQLite（WAL）：剪贴记录 / 格式 / 元数据 / oplog / 设备 / 设置
├─ blobs/ab/cd/<hash> -- 原图、文件、大段 HTML，按内容哈希存放并去重
├─ updates/           -- 应用内更新临时安装包目录（校验失败自动删除，升级后由辅助脚本清理）
└─ logs/              -- tracing 日志目录（规划按天滚动）
```

设备私钥、设备组密钥与离线加密信箱 S3 / R2 凭据（`mailbox_s3_credentials_v1`）均存放在系统钥匙串，不落盘。

## 7. 平台适配一览

当前仅 Windows 完整实现原生敏感标记识别、自动回贴与 GPUI 桌面外壳。通用系统 API 位于 `crates/orava-platform`，Windows GPUI 壳层句柄封装位于 `crates/orava-gpui/src/native.rs`。

| | Windows | macOS | Linux |
| --- | --- | --- | --- |
| 监听 | AddClipboardFormatListener | clipboard-rs fallback | clipboard-rs fallback |
| 登录自启 | 当前用户 Run 项，保留系统禁用状态 | 暂不支持 | 暂不支持 |
| 记住目标窗口 | GetForegroundWindow | fallback 空操作 | fallback 空操作 |
| 回贴 | SendInput | 手动粘贴 | 手动粘贴 |
| 默认热键 | `Alt+V`（RegisterHotKey） | `⌘⇧V` | `Alt+V`；Wayland：GlobalShortcuts portal（M1） |
| 鼠标中键触发（M1） | 低级鼠标钩子 WH_MOUSE_LL（独立线程，回调必须快速返回）+ SendInput 回放 | CGEventTap（需要辅助功能权限；新增 `objc2-core-graphics`，M1 时审批） | X11：XInput2 + XTest 回放；Wayland：不支持 |
| 窗口效果 | Mica / Acrylic | NSVisualEffectView + NSPanel | 半透明（取决于合成器） |
| 敏感内容标记 | ExcludeClipboardContentFromMonitorProcessing 等 | fallback 未识别 | fallback 未识别 |
| 打包 | MSI / NSIS + 代码签名 | DMG + 公证 | AppImage / deb / rpm / Flatpak |

Wayland 下"记住目标窗口并自动回贴"受合成器限制。兜底方案是只写入剪贴板，提示用户自己按 Ctrl+V。

### Windows 登录自启

设置 → 通用中的开关以当前用户注册表为准，独立于 AppSettings、SQLite 和设备同步。正式版启动时仅修正已有 Orava.exe 自启项的旧路径。登录启动参数 `--autostart` 使首次和重复启动均不呼出面板。开发版和非 Windows 平台禁用此开关。

NSIS 覆盖升级保留用户选择，真正卸载清理注册和系统禁用标记。详见[冻结规格](./specs/2026-12-21-windows-autostart.md)。

## 8. 横切关注点

| 方面 | 方案 |
| --- | --- |
| 配置 | 存在 SQLite 的 settings 表里，按 schema 做版本迁移；导出 / 导入用 JSON |
| 日志 | tracing + 按天滚动的文件；日志里不记录剪贴板内容 |
| 更新 | [公开稳定版更新](specs/2026-12-19-in-app-updater.md) 与 [v0.1.6 转正规格](specs/2026-12-23-gpui-v0.1.6-production-cutover.md)。通过 `/releases/latest` 302 跳转解析最新版本（避开 API 匿名限流），严格校验 GitHub HTTPS 域名白名单、同域重定向、公网 DNS、128 MiB 上限与 `SHA256SUMS.txt` 流式+落盘双重摘要；Windows x64 正式版由 `orava-platform::updater` 静默覆盖安装并重启。 |
| 崩溃报告 | 默认关闭，用户同意后才上报，内容脱敏 |
| 遥测 | 不做 |
| 国际化 | 内置简体中文 / 英文双语表（跟随系统或手动切换） |
| 安全 | 无 WebView/HTML 注入攻击面；下载与信箱严格限制公网 HTTPS 白名单；备份使用 PBKDF2-HMAC-SHA256 + AES-256-GCM；密钥仅存系统钥匙串 |

## 9. 仓库结构

```text
orava/
├─ Cargo.toml                 # 纯 Rust 7-crate workspace
├─ crates/
│  ├─ orava-core/             # 领域模型 + 纯逻辑 + 平台端口 trait（无 IO）
│  ├─ orava-gpui/             # GPUI 原生应用（主面板、设置窗、悬浮红松鼠、截图与钉图、Runtime、assets/）
│  ├─ orava-store/            # SQLite + Blob + 搜索（字节预过滤 + LIKE）
│  ├─ orava-platform/         # windows/ 与非 Windows 的 fallback.rs
│  ├─ orava-sync/             # 同步引擎（P2P 通过 Transport）
│  ├─ orava-net/              # iroh 传输
│  └─ orava-mailbox/          # 离线加密信箱：Cloudflare R2 / S3（已落地）+ MailboxObjectStore trait（预留 WebDAV）
├─ packaging/
│  └─ windows/orava.nsi       # 独立 NSIS 正式安装与静默升级脚本
├─ docs/                      # 架构、同步、UI、决策与冻结 specs/
├─ scripts/                   # 性能/内存采样等辅助脚本
└─ .github/                   # 三平台纯 Rust CI 与 Windows NSIS 发版工作流
```

## 10. 演进路线

| 阶段 | 状态 | 架构上要落地的部分 |
| --- | --- | --- |
| M0 骨架 | 已落地 | workspace、端口定义、Windows 与非 Windows fallback 的监听、SQLite 入库、热键呼出、卡片列表 |
| M1 MVP | 已落地 | 字节预过滤 + LIKE 搜索、文本摘要、缩略图、置顶、Windows 自动回贴与原生敏感标记过滤、加密备份、Windows 截图与钉图 |
| M2 P2P 同步 | 已落地 | `orava-sync` + `orava-net`（`iroh` 1.7）：局域网发现、跨网打洞与可控中继、`orava-blob/1` 大对象拉取、通用剪贴板与防回环 |
| M3 生态 | 进行中 | S3 / R2 离线加密信箱（`orava-mailbox` + `orava-cfg/1` 配置同步）与 Windows x64 手动升级已落地。后续规划包含 WebDAV 后端、CLI、MCP 服务（让 AI 工具读取剪贴板历史）、移动端与三平台完善 |
