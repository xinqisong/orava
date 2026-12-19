# Orava · 代码架构与模块设计

> v0.3 · 2026-12-19 ｜ 反映当前 M0–M2 与 P3 S3/R2 离线加密信箱已落地代码结构 ｜ 上位文档：[architecture.md](./architecture.md)（分层与路线）、[sync-design.md](./sync-design.md)（同步）、[ui-design.md](./ui-design.md)（界面）、[screenshot-design.md](./screenshot-design.md)（Windows 截图）
>
> 本文回答"代码具体怎么组织"：每个模块对外暴露什么、内部藏什么、模块之间怎么传数据、怎么测试。

## 1. 设计原则

1. **深模块**：每个模块对外只暴露很小的接口，把复杂度藏在里面。调用方要学的东西越少越好。
2. **只在真的会变的地方放 trait**：一个接口有两个以上实现（含测试替身）才抽 trait；只有一个实现时直接用具体类型，测试也直接测真实实现（例如 SQLite 用临时目录）。
3. **纯逻辑和 IO 分开**：能写成"输入 → 输出"的规则（去重、敏感过滤、HLC、淘汰策略）全部放进 `orava-core`，不碰文件、数据库和系统 API，单元测试最便宜。
4. **app 只做组装和转发**：Tauri Command 是薄薄一层，参数校验后直接调用下层模块，不写业务规则。

## 2. 对 architecture.md 端口设计的两处调整（已确认，见 decisions.md 第 11 条）

按原则 2 重新审视 architecture.md §2 列出的端口：

| 端口 | 实现个数 | 结论 |
| --- | --- | --- |
| `ClipboardWatcher` / `ClipboardWriter` / `Paster`（本文改名为 `ClipboardSource` / `ClipboardSink` / `Paster`） | Windows、macOS、X11、Wayland + 测试替身 | **保留 trait**，是真正的接缝 |
| `Transport` | iroh、内存测试实现 | **保留 trait**（在 `orava-sync`） |
| `MailboxObjectStore` | `S3ObjectStore`（R2 / S3）、内存故障注入测试替身、规划 WebDAV | **保留 trait**（在 `orava-mailbox`） |
| `ClipRepo` / `BlobStore` | 只有 SQLite + 磁盘目录 | **不抽 trait**，`orava-store` 直接提供具体的 `Store` 类型；测试用临时目录里的真实 SQLite |
| `SearchIndex` | 只有 SQLite FTS5 + nucleo | **不抽 trait**，并且**并入 `orava-store`**（见下） |

**调整一：`orava-search` 并入 `orava-store`，作为其中的 `search` 模块。**
FTS5 索引和剪贴记录在同一个数据库里、同一个事务里更新，用同一个读连接池。拆成两个 crate，就要把连接和事务跨 crate 传来传去，接口反而变复杂。以后如果 nucleo 打分、拼音匹配等逻辑变重，再拆出去也不迟。

**调整二：存储和搜索不定义端口 trait。**
这样 `orava-core` 里的端口只剩平台相关的三个，接口更少。同步引擎 `orava-sync` 直接依赖 `orava-store` 的具体类型（sync-design.md 本来就写的是依赖 core 和 store）。

## 3. Crate 一览（当前已落地）

```mermaid
flowchart TD
  app["app/src-tauri（组装、Command、窗口、托盘、热键、截图、同步运行时、orava:// 协议）"]
  core["orava-core（纯逻辑 + 平台端口 trait）"]
  store["orava-store（SQLite + Blob + FTS5/nucleo 搜索）"]
  platform["orava-platform（Win / macOS / X11 / Wayland + 窗口与截图适配）"]
  sync["orava-sync（同步引擎 + Transport trait）"]
  net["orava-net（iroh 1.7：orava-sync/1 + orava-blob/1 + orava-pair/1 + orava-cfg/1）"]
  mailbox["orava-mailbox（R2 / S3 离线加密信箱 + MailboxObjectStore trait）"]
  app --> core
  app --> store
  app --> platform
  app --> sync
  app --> net
  app --> mailbox
  store --> core
  platform --> core
  sync --> core
  sync --> store
  net --> core
  net --> sync
  mailbox --> core
  mailbox --> store
  mailbox --> sync
```

后续规划按需新增 WebDAV `MailboxObjectStore` 实现与 `orava-cli`。

## 4. orava-core：纯逻辑

不做任何 IO；外部依赖只有 `thiserror`、`uuid`、`blake3`、`serde`（decisions.md 第 9 条）。时间由调用方传入，不读系统时钟，保证测试可重复。

### 4.1 领域类型

| 类型 | 说明 |
| --- | --- |
| `ClipId` | UUIDv7，按时间有序 |
| `ContentHash` | 32 字节 blake3，对**规范化后的主格式**计算 |
| `Kind` | `Text` / `RichText` / `Link` / `Image` / `Files` / `Color` / `Code` |
| `Format` | `{ mime, bytes }`，一条记录可以有多种格式 |
| `RawClip` | 平台层读到的原始内容：所有格式 + 来源应用 + 平台敏感标记 + 读取时间 |
| `PreparedClip` | 通过检查、规范化后的待入库内容：头部、格式列表、预览文本、哈希、类型 |
| `ClipSummary` | 给列表用的摘要：id、类型、预览文本（截断）、来源应用、时间、大小、是否置顶 |
| `Hlc` | 混合逻辑时钟（M0 就用它给记录打时间戳，M2 同步时不用迁移数据） |

### 4.2 捕获管线（核心深模块）

一个函数完成"这条剪贴板内容要不要入库、以什么形式入库"的全部判断：

```rust
pub fn prepare(raw: RawClip, ctx: &CaptureContext) -> CaptureOutcome;

pub enum CaptureOutcome {
    Skip(SkipReason),          // 敏感标记 / 忽略的应用 / 空内容 / 超出大小上限 / 自己写入的回声
    New(PreparedClip),         // 需要入库（是否与已有记录重复，由 store 按哈希判断）
}
```

内部依次做：敏感标记检查 → 忽略应用检查 → 选主格式 → 规范化（换行统一为 LF、去掉首尾空白用于哈希、HTML 先保留原文）→ 计算哈希 → 查回声守卫 → 识别类型（链接 / 颜色等）→ 截断生成预览文本。调用方只需要知道输入和两种结果。

### 4.3 其他纯逻辑模块

| 模块 | 接口 | 说明 |
| --- | --- | --- |
| `EchoGuard` | `remember(hash, now)`、`is_echo(hash, now) -> bool` | 防回环：任何写入系统剪贴板的路径都先 `remember`，监听到变化时 `prepare` 用它跳过自己写入的内容。带 TTL 的小 LRU |
| `Hlc` | `tick(now_ms) -> Hlc`、`observe(remote, now_ms)` | M0 只用 `tick` |
| `retention` | `select_evictions(stats, policy) -> Vec<ClipId>` | 超出"保留条数 / 天数"时选出要淘汰的记录，置顶的永不淘汰 |

### 4.4 平台端口

```rust
pub trait ClipboardSource: Send {
    /// 开始监听，每次剪贴板变化送出一个 RawClip；返回的句柄 drop 时停止监听
    fn watch(&self, tx: std::sync::mpsc::Sender<RawClip>) -> Result<WatchHandle, PlatformError>;
}
pub trait ClipboardSink: Send + Sync {
    fn write(&self, formats: &[Format]) -> Result<(), PlatformError>;
}
pub trait Paster: Send + Sync {           // M1
    fn remember_target(&self);
    fn paste_into_target(&self) -> Result<(), PlatformError>;
}
```

core 里同时提供一个 `FakeClipboard`（`#[cfg(any(test, feature = "fake"))]`），供 app 层的集成测试使用。

### Windows 桌面悬浮条

`orava-platform::dock` 负责屏幕选择、缩放、窗口样式、收起态与展开抽屉的无焦点拖动几何计算（含 `window_rect`、`drawer_drag_preview`、`drawer_drag_drop`）及事件钩子。`app/src-tauri/src/edge_dock.rs` 管理窗口和 IPC，并按当前模式分流收起松鼠拖动与展开抽屉整窗平移。设置、托盘与抽屉通过同一设置写锁保存并广播。直贴复用剪贴板回写、附件下载与防回环登记，等待期间目标改变就只复制，不恢复旧窗口焦点。

## 5. orava-store：存储与搜索

### 5.1 对外接口

只暴露一个 `Store` 句柄（可 `Clone`，内部是 `Arc`）：

```rust
impl Store {
    pub fn open(dir: &Path) -> Result<Store, StoreError>;           // 建目录、跑迁移、启动写线程
    pub async fn insert(&self, clip: PreparedClip) -> Result<Inserted, StoreError>;  // 重复则只刷新时间
    pub async fn page(&self, q: PageQuery) -> Result<Page<ClipSummary>, StoreError>;
    pub async fn search(&self, q: SearchQuery) -> Result<Vec<ClipSummary>, StoreError>;
    pub async fn get(&self, id: ClipId) -> Result<ClipDetail, StoreError>;
    pub async fn delete(&self, id: ClipId) -> Result<(), StoreError>;
    pub async fn set_pinned(&self, id: ClipId, pinned: bool) -> Result<(), StoreError>;  // M1
    pub async fn evict(&self, policy: &RetentionPolicy) -> Result<usize, StoreError>;
    pub fn blob_path(&self, hash: &ContentHash) -> Option<PathBuf>;  // 给 orava:// 协议流式读取
}
```

### 5.2 内部藏起来的东西

- **单写线程**：一个专用 OS 线程持有唯一的写连接，从通道里按顺序取命令执行；调用方通过 `tokio::sync::oneshot` 异步拿结果，不阻塞 Tauri 主线程。
- **读连接池**：自己实现的小连接池（4 个连接，WAL 模式），读操作在 `spawn_blocking` 里执行。
- **迁移**：`migrations/0001_init.sql` 等文件用 `include_str!` 嵌入，按 `PRAGMA user_version` 顺序执行；已发布的迁移文件不再修改。
- **Blob 目录**：小于 64 KB 的内容内联在 `clip_formats` 表里；更大的内容写入 `blobs/ab/cd/<hash>`，先写临时文件再原子重命名，按哈希去重并维护引用计数。
- **搜索**：已切换为 **SQLite FTS5 trigram 召回 + `nucleo` 模糊打分**，中英文子串与模糊匹配均在 Rust 端完成。
- 表结构按 sync-design.md §2.2 建好并持续演进（含 `oplog`、`clip_meta`、`devices` 本地端点缓存列迁移 `0006` 等）。

### 5.3 "最近复制"的排序（已确认）

再次复制一条已有的内容时，它应该跳到最前面。`clips` 表是不可变的，所以"最后使用时间"作为可变字段 `touched` 放进 `clip_meta`，按 LWW 规则同步，多台设备上的排序一致。为了让分页查询走索引，`clips` 表另加一个本地派生列 `sort_hlc = max(created_hlc, touched)`（不同步，写 `touched` 时在同一个事务里更新），列表按它倒序。

## 6. orava-platform：平台适配

对外只有一个入口，按平台返回实现了 core 端口的对象：

```rust
pub fn clipboard() -> Result<SystemClipboard, PlatformError>;  // 实现 ClipboardSource + ClipboardSink
```

内部按平台分目录，`#[cfg(target_os)]` 和 `unsafe` 只出现在这个 crate 里：

| 目录 | 监听 | 读写内容 | 敏感标记 |
| --- | --- | --- | --- |
| `windows/` | 独立线程上的只收消息隐藏窗口 + `AddClipboardFormatListener`，收到 `WM_CLIPBOARDUPDATE` 后读取 | `clipboard-rs` | `ExcludeClipboardContentFromMonitorProcessing`、`CanIncludeInClipboardHistory = 0`、`Clipboard Viewer Ignore` |
| `macos/` | 独立线程轮询 `NSPasteboard.changeCount`，空闲 500 ms、活跃 150 ms | `clipboard-rs` | `org.nspasteboard.ConcealedType`、`TransientType` |
| `x11/` | `x11rb` + XFixes 订阅 CLIPBOARD 选区变化 | `clipboard-rs` | `x-kde-passwordManagerHint` |

来源应用：Windows 用剪贴板所有者窗口找到进程名；macOS 用前台应用；X11 用 `_NET_ACTIVE_WINDOW` 的 `WM_CLASS`。拿不到时留空，不影响入库。

解析剪贴板格式的部分（例如识别敏感标记、选主格式）写成纯函数并测试；调用系统 API 的部分不测（AGENTS.md 第四节）。

## 7. app/src-tauri：组装层

### 客户端更新

`updater/` 解析稳定版、限定 GitHub HTTPS 下载域和每次跳转、复用信箱的 DNS 地址策略，流式下载并复核磁盘文件。`commands/updater.rs` 管理单飞任务、内存缓存和本机启动偏好 `autoCheckUpdates`。宿主仅允许 settings 窗口调用 `update_*`，沿用现有事件权限与 CSP。

- `update_check` 返回版本状态和可展示信息。安装 URL 仅保留在 Rust。
- `update_snapshot` 读取缓存并消费一次托盘请求。设置窗先监听 `update_changed` 再取快照，兼容新建和已打开的窗口。
- `update_download_and_install(expectedVersion)` 匹配缓存版本，发出 `update_progress`（phase、downloadedBytes、totalBytes），交给 `orava-platform::updater` 后退出。
- `update_open_release_page(url)` 仅允许项目稳定版标签页。协议、失败路径和校验边界见[规格](specs/2026-12-19-in-app-updater.md)。

```text
app/src-tauri/src/
├── main.rs            # 只调用 lib::run()
├── lib.rs             # Builder：插件、Command 注册、setup 里组装 AppState
├── state.rs           # AppState、AppSettings 与跨 IPC DTO 定义
├── capture.rs         # 捕获循环：RawClip → core::prepare → store.insert → 发事件 & 写 oplog
├── sync_runtime.rs    # 同步运行时：桥接 orava-sync、orava-net、系统钥匙串与前端事件
├── mailbox_runtime.rs # 离线加密信箱运行时（含 mailbox_runtime/{config.rs, peers.rs}）：引擎生命周期、防抖推送、轮询退避、配置原子提交与 orava-cfg/1 收发
├── screenshot.rs      # Windows 截图会话、透明无闪编辑窗与提交输出
├── screenshot/pin.rs  # 独立钉图置顶窗管理
├── backup_crypto.rs   # 加密备份口令派生与加解密
├── backup_format.rs   # 加密备份导出 / 预览 / 追加恢复格式处理
├── image_preview.rs   # 图片缩略图生成与预览缓存
├── secrets.rs         # 系统钥匙串读写（设备私钥、设备组密钥、离线信箱 S3/R2 凭据）
├── commands/
│   ├── app.rs         # app_info 等应用级命令
│   ├── backup.rs      # 加密备份导出、预览与恢复命令
│   ├── clips.rs       # clips_page / clips_search / clips_get / clips_copy / clips_delete 等
│   ├── mailbox.rs     # mailbox_test_connection / mailbox_save_config / mailbox_sync_now / mailbox_status
│   ├── panel.rs       # panel_hide / 布局定位等
│   ├── settings.rs    # settings_get / settings_set / 存储统计等
│   ├── support.rs     # 日志目录与支持信息
│   ├── sync.rs        # 同步状态、配对邀请、加入设备、手动直连地址、路径探测、移除设备等
│   └── updater.rs     # update_snapshot / update_check / update_download_and_install / update_open_release_page
├── updater/           # 稳定版比较、GitHub HTTPS 白名单与重定向校验、流式 SHA-256 下载与磁盘复核
├── error.rs           # 带类型的 IPC 错误枚举（specta 导出），不返回 String
├── panel.rs           # 面板窗口：启动时创建并隐藏、定位到鼠标所在显示器的工作区、失焦关闭
├── tray.rs            # 托盘菜单（含 tray/brand.rs 图标配色适配）
├── hotkey.rs          # 全局快捷键注册与冲突反馈
├── protocol.rs        # orava://blob、thumb、html、screenshot；校验参数、设置 CSP 响应头
├── paths.rs           # 数据目录：正式版 Orava，开发版 Orava Dev
└── logging.rs         # tracing + 按天滚动
```

### 7.1 线程与任务

| 执行者 | 做什么 |
| --- | --- |
| Tauri 主线程 | 只处理窗口、托盘、热键事件 |
| 平台监听线程 | 每个平台一个，只负责把 `RawClip` 送进通道 |
| 捕获任务（tokio） | 从通道取 `RawClip`，调用 `prepare` 和 `store.insert`，发事件 |
| Store 写线程 | 唯一写连接，顺序执行写命令 |
| `spawn_blocking` | 读查询、大内容哈希、写 blob |

### 7.2 两条主链路

```mermaid
sequenceDiagram
  participant OS as 系统剪贴板
  participant PL as 平台监听线程
  participant CAP as 捕获任务
  participant CORE as core::prepare
  participant ST as Store 写线程
  participant UI as 前端面板
  OS->>PL: 剪贴板变化
  PL->>CAP: RawClip（通道）
  CAP->>CORE: prepare(raw, ctx)
  CORE-->>CAP: New(PreparedClip) 或 Skip
  CAP->>ST: insert
  ST-->>CAP: Inserted { id, deduped }
  CAP-->>UI: 事件 clips_changed（只带摘要）
```

```mermaid
sequenceDiagram
  participant U as 用户
  participant HK as 热键（主线程）
  participant P as 面板窗口
  participant UI as 前端
  participant CMD as Command
  U->>HK: Alt+V / ⌘⇧V
  HK->>P: 定位并显示（窗口预先创建好）
  P-->>UI: 事件 panel_shown
  UI->>UI: 立即用缓存的第一屏渲染
  UI->>CMD: clips_page（后台刷新）
  U->>UI: Enter
  UI->>CMD: clips_copy(id)
  CMD->>CMD: echo_guard.remember → clipboard.write → 隐藏面板
```

## 8. 前端：app/src

```text
app/src/
├── windows/
│   ├── panel/           main.tsx、Panel.tsx、usePanelLayout.ts（顶栏 + 卡片条 / 居中列表 + 时间轴）
│   ├── settings/        main.tsx、Settings.tsx、SettingsTitleBar.tsx
│   ├── screenshot/      main.tsx、index.html（Windows 截图编辑窗入口）
│   ├── edge-dock/       main.tsx、index.html、Dock.tsx、logic.ts（Windows 桌面悬浮条）
│   └── screenshot-pin/  main.tsx、index.html（钉图置顶窗入口）
├── features/
│   ├── clips/           ClipStrip（虚拟列表）、ClipCard、ClipTimeline、useClipKeyboard、敏感内容确认等
│   ├── screenshot/      Screenshot、CaptureEditor、CaptureChrome、ScreenshotPin、captureReady 等
│   ├── search/          SearchBox（处理输入法组合状态）、KindFilter、LightKindSelect
│   └── settings/        SyncSettings、MailboxSettings、EdgeDockSettings、GlassLabSettings、BackupSettings、ScreenshotSettings、ShortcutRecorder 等
├── stores/              clips.ts、query.ts、selection.ts、settings.ts（zustand，每个领域一个）
├── components/
│   ├── glass/           轻量纯 CSS 控件与可选 WebGL2 液态玻璃适配层（默认纯 CSS，实验室开启 WebGL2）
│   ├── glass-upstream/  上游 Liquid Glass 组件入口
│   └── ui/              shadcn 组件与通用基础组件
├── lib/                 ipc.ts（tauri-specta 生成）、events.ts（类型化的事件订阅）、theme.ts、time.ts、cn.ts
├── i18n/                zh-CN.json、en.json
└── styles/              tokens.css、globals.css、panel.css、settings.css、screenshot.css、screenshotPin.css
```

- **clips store** 保存 `ids: ClipId[]` 和 `byId: Map`，事件来了只插入或更新一条，不整表重拉；组件用窄 selector 订阅单条记录，新内容到达时只有新卡片重新渲染。
- **前端不做业务判断**：类型识别、预览截断、搜索都由 Rust 端返回结果，前端只负责显示和键盘交互。

## 9. 错误处理

- 库 crate 用 `thiserror` 定义各自的错误（`StoreError`、`PlatformError`、`CaptureError`），app 用 `anyhow` 串起来。
- 跨 IPC 的错误统一转成 `IpcError` 枚举（`NotFound`、`InvalidArgument`、`Storage`、`Platform`、`Internal`），由 specta 导出 TS 类型；错误信息里**不包含剪贴板内容**。
- 捕获循环里单条内容失败只记 `tracing::warn!`（只记 id、类型、大小），不中断监听。

## 10. 测试分布

| 模块 | 测什么 | 怎么测 |
| --- | --- | --- |
| `orava-core` | `prepare` 的每种跳过原因、规范化与去重、类型识别、`EchoGuard` 的 TTL、HLC 单调性、淘汰策略 | 单元测试 + proptest（HLC、去重） |
| `orava-store` | 迁移、插入去重、分页游标、FTS5 + nucleo 搜索、删除与 blob 引用计数、淘汰 | 临时目录里的真实 SQLite |
| `orava-platform` | 敏感标记识别、主格式选择、窗口几何边界等纯函数 | 单元测试 |
| `orava-sync` | 同步收敛、乱序缓冲、防回环、成员变更 LWW 与重配对保护、退避与大对象拉取策略 | 内存 `Transport` + 单元测试 / proptest |
| `orava-net` | 分帧限额、配对挑战应答与失败次数限制、`orava-blob/1` 复用与断连恢复、`orava-cfg/1` 授权与确认 | 本地回环 QUIC 集成测试 |
| `orava-mailbox` | HKDF 域隔离与 AES-256-GCM 封装、AWS SigV4 测试向量与 ListObjectsV2 分页、公网 HTTPS/DNS 校验、双设备离线互通、3 步原子性、大图解耦、断点续拉、熔断/退避与过期清理 | 单元测试 + 内存 `FakeObjectStore` 故障注入集成测试 |
| `app` | 捕获循环（FakeClipboard → Store）、IPC 参数校验、信箱运行时配置锁/LWW/网络恢复/密钥轮换与旧引擎退役、加密备份、热键与截图状态机 | 单元测试 + 集成测试 |
| 前端 | 核心纯逻辑（如状态归约、同步配置映射、截图首帧就绪编排、时间轴尺度）；纯 UI 样式、布局、文案不写单测（AGENTS.md 第四节） | `node --test` |

## 11. M0 实施顺序

1. workspace 骨架、工具链、CI（fmt / clippy / test / typecheck）
2. `orava-core`：类型、`prepare`、`EchoGuard`、HLC，连同测试
3. `orava-store`：迁移、写线程、读连接池、insert / page / get / delete，连同测试
4. `orava-platform`：Windows 监听 → macOS → X11
5. app：捕获循环、面板窗口、热键、托盘、Command、`orava://blob`
6. 前端：tokens、面板布局、卡片条、键盘导航、各状态
7. 三平台实测内存和热键响应，结果写回 decisions.md
