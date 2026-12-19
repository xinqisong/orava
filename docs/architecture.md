# Orava · 整体架构设计

> Tauri 2 + Rust 核心 + React 19 ｜ v0.2 · 2026-12-17 ｜ 同步细节见 [sync-design.md](./sync-design.md)

## 1. 设计目标与约束

| 目标 | 指标（预算） | 对架构的影响 |
| --- | --- | --- |
| 低占用 | 空闲内存 ≤ 60 MB，CPU 空闲时接近 0 | 后台工作全部在 Rust 里做，WebView 只管显示，可以随时销毁 |
| 高性能 | 热键到窗口可见 < 100 ms；1 万条中搜索 < 16 ms；文本从捕获到入库 < 50 ms | 面板预先创建好并隐藏；搜索在 Rust 端做；图片走自定义协议，不走 IPC |
| 富文本 | HTML / RTF 原样预览 | 预览放在 WebView 的沙箱 iframe 里；入库前在 Rust 端清洗 |
| 跨平台 | Win / macOS / Linux（X11 + Wayland） | 平台差异限定在适配层里，核心代码不出现 `#[cfg(target_os)]` |
| 可演进 | 后续加同步、CLI、MCP、移动端 | 六边形架构：领域层是纯逻辑；会变的外部能力（平台、传输）定义成端口（trait），做成可替换的适配器 |

## 2. 分层架构

```mermaid
flowchart TB
  subgraph UI["表现层 · React 19（WebView）"]
    P["主面板：搜索 / 卡片 / 富文本预览"]
    S["设置 / 设备配对"]
  end
  subgraph IPC["接口层 · Tauri"]
    C["Commands / Events"]
    U["orava:// 自定义协议（图片、HTML 直接从磁盘读）"]
  end
  subgraph APP["应用层 · app crate"]
    UC["用例：捕获 / 搜索 / 回贴 / 置顶 / 配对"]
  end
  subgraph CORE["领域层 · orava-core（纯逻辑 + 平台端口）"]
    D["Clip / Op / 去重 / 敏感策略 / HLC"]
  end
  subgraph AD["适配层"]
    PL["orava-platform：Win / Mac / X11 / Wayland"]
    ST["orava-store：SQLite + Blob + 搜索"]
    SY["orava-sync + orava-net：iroh（含 orava-cfg/1）"]
    MB["orava-mailbox：R2 / S3 离线加密信箱"]
  end
  UI --> IPC --> APP --> CORE
  AD -. "依赖" .-> CORE
```

| 层 | 内容 |
| --- | --- |
| 表现层（React 19，WebView） | 主面板（搜索 / 筛选 / 卡片列表）、富文本预览（沙箱 iframe）、设置窗口、设备与配对；zustand 状态；shadcn + Tailwind v4 + tokens |
| 接口层（Tauri IPC） | Commands（请求 / 响应）、Events（Rust 向前端推送）、`orava://` 自定义协议（图片、缩略图、HTML）、tauri-specta 生成 TS 类型 |
| 应用层（app crate） | 用例编排：CaptureClip、SearchClips、PasteClip、UpdateMeta、PairDevice；事件总线；窗口与热键管理 |
| 领域层（orava-core） | Clip / Format / Device / Op、规范化与去重、敏感内容策略、保留策略、HLC、平台端口（trait）定义；纯逻辑，不做 IO |
| 适配层 | orava-platform、orava-store（含搜索）、orava-sync / orava-net、orava-mailbox |

依赖方向只允许从上往下、从外往里：适配层依赖领域层，领域层不依赖任何适配层。只有 `app` crate 知道所有具体实现，并负责把它们组装起来。各模块的具体接口见 [code-architecture.md](./code-architecture.md)。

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

- 一个主进程（Rust）：常驻托盘，负责所有后台工作。
- WebView 进程：由系统管理。Windows 上的 WebView2 是多进程的。
- 不单独拆出守护进程：Tauri 应用在没有窗口时也能继续运行，"省内存模式"直接销毁窗口就行。

**线程和任务**

- 监听线程（每个平台一个）：Windows 是一个只收消息的隐藏窗口的消息循环；macOS 是自适应轮询，空闲时 500 ms、活跃时 150 ms；Wayland 是事件循环。
- 写入线程：SQLite 只用一个写连接，按顺序写入。
- 读连接池：WAL 模式下并发读，给搜索和分页用。
- tokio 运行时：网络同步和 IPC。
- rayon 线程池：生成缩略图、算哈希、清洗 HTML 这类 CPU 密集的活。

## 4. 三条关键链路

**捕获**：系统剪贴板变化 → 读出所有格式 → 敏感内容 / 黑名单过滤 → 规范化并算 blake3 → 是否命中远端写回记录（防回环）→ 去重（重复则只更新时间）→ 清洗 HTML、生成缩略图（异步）→ 写库并更新 FTS + oplog → 发事件通知 UI 和同步模块

**呼出与搜索**：全局热键 → 记住当前前台窗口 → 显示预先创建好的面板 → 前端用缓存的第一屏数据立即渲染 → 输入关键词触发 search 命令 → FTS5 召回 + nucleo 打分 → 返回 ID 和摘要，虚拟列表渲染

**回贴**：回车或双击卡片 → 隐藏面板 → 把焦点还给原来的窗口 → 写入系统剪贴板（并标记为自己写入）→ 模拟 Ctrl/⌘+V → 可选：恢复用户原来的剪贴板内容

## 5. 前端架构

- **窗口**
  - `panel`：启动时创建，平时隐藏。无边框、透明、置顶、不在任务栏显示。macOS 上转成 NSPanel，可以浮在全屏应用上方。
  - `settings`：用到时才创建，关闭就销毁。
  - `screenshot`（Windows 截图编辑窗）：按需在截屏定格后创建，完成复制/钉图或取消后立即销毁释放像素与 WebView。
  - `pin`（钉图置顶窗，前端入口 `screenshot-pin`）：按需创建，独立置顶显示已钉住的截图，单独关闭并销毁。
  - `edge-dock`（Windows 桌面悬浮条）：启用时创建独立透明置顶窗。原生窗口不激活，按收起/展开状态切换物理尺寸，支持点击展开与整窗拖移落位。监听前台、窗口边界和显示配置变化，不轮询指针。仅授权事件订阅，宿主另行限制应用命令和缩略图读取。
  - 以上窗口是同一个 Vite 工程的多入口，各自按需加载代码。
- **数据怎么传**
  - 小数据（列表摘要、设置）走 Command 和 Event。
  - 大数据走自定义协议：`orava://thumb/{hash}`、`orava://blob/{hash}`、`orava://html/{id}`，由 Rust 从磁盘直接流式返回，不转 base64。
  - 用 tauri-specta 从 Rust 生成 TS 类型，前后端契约在编译期就能检查。
- **富文本预览**
  - `<iframe sandbox src="orava://html/{id}">`，响应头带上严格的 CSP：禁止脚本，只允许加载 `orava:` 协议下的图片。
  - 卡片里只显示截断后的片段，展开后再加载完整内容。
  - 屏幕外的 iframe 由虚拟列表回收。
- **状态与样式**
  - zustand 分成几个 store：clips（分页缓存）、query、selection、settings、devices。
  - 设计变量集中在 `tokens.css`，用 lint 禁止其他文件出现颜色字面量。
  - 动画用 motion，并尊重系统的"减少动态效果"设置。

## 6. 本地存储布局

```text
{AppData}/
├─ orava.db           -- SQLite（WAL）：剪贴记录 / 格式 / 元数据 / oplog / 设备 / 设置 / FTS
├─ blobs/ab/cd/<hash> -- 原图、文件、大段 HTML，按内容哈希存放并去重
├─ thumbs/<hash>.webp -- 缩略图
└─ logs/              -- tracing 日志，按天滚动，保留 7 天
```

设备私钥、设备组密钥与离线加密信箱 S3 / R2 凭据（`mailbox_s3_credentials_v1`）均存放在系统钥匙串，不落盘。

## 7. 平台适配一览

| | Windows | macOS | Linux |
| --- | --- | --- | --- |
| 监听 | AddClipboardFormatListener | 轮询 NSPasteboard.changeCount | X11：XFixes；Wayland：data-control 协议 |
| 记住目标窗口 | GetForegroundWindow | NSWorkspace.frontmostApplication | X11：_NET_ACTIVE_WINDOW；Wayland：受限 |
| 回贴 | SendInput | CGEvent（需要辅助功能权限） | XTest；Wayland：虚拟键盘协议或 portal |
| 默认热键 | `Alt+V`（RegisterHotKey） | `⌘⇧V` | `Alt+V`；Wayland：GlobalShortcuts portal（M1） |
| 鼠标中键触发（M1） | 低级鼠标钩子 WH_MOUSE_LL（独立线程，回调必须快速返回）+ SendInput 回放 | CGEventTap（需要辅助功能权限；新增 `objc2-core-graphics`，M1 时审批） | X11：XInput2 + XTest 回放；Wayland：不支持 |
| 窗口效果 | Mica / Acrylic | NSVisualEffectView + NSPanel | 半透明（取决于合成器） |
| 敏感内容标记 | ExcludeClipboardContentFromMonitorProcessing | org.nspasteboard.ConcealedType | x-kde-passwordManagerHint |
| 打包 | MSI / NSIS + 代码签名 | DMG + 公证 | AppImage / deb / rpm / Flatpak |

Wayland 下"记住目标窗口并自动回贴"受合成器限制。兜底方案是只写入剪贴板，提示用户自己按 Ctrl+V。

## 8. 横切关注点

| 方面 | 方案 |
| --- | --- |
| 配置 | 存在 SQLite 的 settings 表里，按 schema 做版本迁移；导出 / 导入用 JSON |
| 日志 | tracing + 按天滚动的文件；日志里不记录剪贴板内容 |
| 更新 | [公开稳定版更新](specs/2026-12-19-in-app-updater.md)。默认手动检查，可选启动时仅查一次。宿主访问 GitHub Releases 并校验 SHA-256，Windows x64 平台层等待退出后静默安装并重启。其他平台使用浏览器。清单与安装包同源，信任边界包括发布账号。 |
| 崩溃报告 | 默认关闭，用户同意后才上报，内容脱敏 |
| 遥测 | 不做 |
| 国际化 | i18next（前端）；托盘菜单等原生部分用简单的字符串表 |
| 安全 | Tauri capability 白名单只开放必要命令；全局 CSP；HTML 在 Rust 端用 ammonia 清洗；密钥放在系统钥匙串 |

Windows 打包版仅在 connect-src 中允许 http://ipc.localhost：这是 Tauri WebView2 内部的二进制 IPC，截图提交需要原始 PNG 与请求头。其它远程源仍禁止连接，截图窗口的命令白名单不变。

## 9. 仓库结构

```text
orava/
├─ Cargo.toml                 # workspace
├─ crates/
│  ├─ orava-core/             # 领域模型 + 纯逻辑 + 平台端口 trait（无 IO）
│  ├─ orava-store/            # SQLite + Blob + 搜索（FTS5 + nucleo）
│  ├─ orava-platform/         # windows/ macos/ x11/ wayland/
│  ├─ orava-sync/             # 同步引擎（网络只通过 Transport）
│  ├─ orava-net/              # iroh 传输
│  ├─ orava-mailbox/          # 离线加密信箱：Cloudflare R2 / S3（已落地）+ MailboxObjectStore trait（预留 WebDAV）
│  └─ orava-cli/              # 命令行工具（后续）
├─ app/
│  ├─ src-tauri/              # 组装、命令、窗口、托盘、热键、orava:// 协议
│  └─ src/                    # React 前端
│     ├─ windows/panel/  windows/settings/  windows/screenshot/  windows/screenshot-pin/
│     ├─ components/ui/       # shadcn 组件源码
│     ├─ features/            # clips / preview / search / devices
│     ├─ stores/  lib/ipc.ts  # tauri-specta 生成的类型
│     └─ styles/tokens.css
├─ docs/
├─ relay/                     # 自建中继的 Docker 配置（P2）
└─ .github/workflows/         # 三平台构建、签名、发布
```

## 10. 演进路线

| 阶段 | 状态 | 架构上要落地的部分 |
| --- | --- | --- |
| M0 骨架 | 已落地 | workspace、端口定义、Windows / macOS / Linux X11 的监听、SQLite 入库、热键呼出、卡片列表 |
| M1 MVP | 已落地 | FTS5 + nucleo 搜索、富文本预览、缩略图、回贴、置顶、敏感内容过滤、加密备份、Windows 截图与钉图 |
| M2 P2P 同步 | 已落地 | `orava-sync` + `orava-net`（`iroh` 1.7）：局域网发现、跨网打洞与可控中继、`orava-blob/1` 大对象拉取、通用剪贴板与防回环 |
| M3 生态 | 进行中 | S3 / R2 离线加密信箱（`orava-mailbox` + `orava-cfg/1` 配置同步）与 Windows x64 手动升级已落地。后续规划包含 WebDAV 后端、CLI、MCP 服务（让 AI 工具读取剪贴板历史）、移动端与三平台完善 |
