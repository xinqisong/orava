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
| `ClipboardWatcher` / `ClipboardWriter` / `Paster`（本文改名为 `ClipboardSource` / `ClipboardSink` / `Paster`） | Windows、非 Windows 通用 fallback、测试替身 | **保留 trait**，是真正的接缝 |
| `Transport` | iroh、内存测试实现 | **保留 trait**（在 `orava-sync`） |
| `MailboxObjectStore` | `S3ObjectStore`（R2 / S3）、内存故障注入测试替身、规划 WebDAV | **保留 trait**（在 `orava-mailbox`） |
| `ClipRepo` / `BlobStore` | 只有 SQLite + 磁盘目录 | **不抽 trait**，`orava-store` 直接提供具体的 `Store` 类型；测试用临时目录里的真实 SQLite |
| `SearchIndex` | 字节候选预过滤 + SQLite `LIKE` | **不抽 trait**，并且**并入 `orava-store`**（见下） |

**调整一：搜索并入 `orava-store`。**
`search_candidate.rs` 提供字节候选预过滤，`query_search` 与分页共用 SQLite 读连接池。当前没有需要单独维护的全文索引。

**调整二：存储和搜索不定义端口 trait。**
这样 `orava-core` 里的端口只剩平台相关的三个，接口更少。同步引擎 `orava-sync` 直接依赖 `orava-store` 的具体类型（sync-design.md 本来就写的是依赖 core 和 store）。

## 3. Crate 一览（当前已落地）

```mermaid
flowchart TD
  app["app/src-tauri（组装、Command、窗口、托盘、热键、截图、同步运行时、orava:// 协议）"]
  core["orava-core（纯逻辑 + 平台端口 trait）"]
  store["orava-store（SQLite + Blob + LIKE 搜索）"]
  platform["orava-platform（Windows / 非 Windows fallback + 窗口与截图适配）"]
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

一个入口函数 `prepare`（内部拆分为无锁纯计算 `analyze_raw` 与短锁提交 `finalize_analyzed`）完成"这条剪贴板内容要不要入库、以什么形式入库"的全部判断：

```rust
pub fn analyze_raw(raw: RawClip, policy: &CapturePolicy) -> Result<AnalyzedClip, SkipReason>;
pub fn finalize_analyzed(analyzed: AnalyzedClip, ctx: &mut CaptureContext) -> CaptureOutcome;
pub fn prepare(raw: RawClip, ctx: &mut CaptureContext) -> CaptureOutcome;
pub fn compute_primary_hash(formats: &[Format]) -> Option<ContentHash>; // 直接借用切片跳过空格式，零克隆

pub enum CaptureOutcome {
    Skip(SkipReason),          // 敏感标记 / 忽略的应用 / 空内容 / 超出大小上限 / 自己写入的回声
    New(PreparedClip),         // 需要入库（是否与已有记录重复，由 store 按哈希判断）
}
```

内部依次做：敏感标记检查 → 忽略应用检查 → 去空与体积检查 → 选主格式 → 规范化（换行统一为 LF、去掉首尾空白用于哈希、HTML 先保留原文）→ 计算哈希与识别类型（链接 / 颜色等）→ 截断生成预览文本 → 查回声守卫 → 推进时钟。应用层捕获任务在 `capture_ctx` 锁外执行 `analyze_raw`（`>= 256 KiB` 卸载到 `spawn_blocking`），仅短暂加锁检查 `EchoGuard` 与推进共享 `HlcClock`。

### 4.3 其他纯逻辑模块

| 模块 | 接口 | 说明 |
| --- | --- | --- |
| `EchoGuard` | `remember(hash, now)`、`is_echo(hash, now) -> bool` | 防回环：任何写入系统剪贴板的路径都先 `remember`，监听到变化时 `prepare` 用它跳过自己写入的内容。带 TTL 的小 LRU |
| `Hlc` | `tick(now_ms) -> Hlc`、`observe(remote, now_ms)` | 捕获、截图、元数据、P2P、信箱共享进程内唯一的 `Arc<Mutex<HlcClock>>`，只在取时和观察时加锁 |
| `retention` | `select_evictions(candidates, policy, now_ms) -> Vec<ClipId>` | 超出"保留条数 / 天数"时选出要淘汰的记录，置顶的永不淘汰 |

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

`orava-platform::dock` 负责屏幕选择、缩放、窗口样式、收起态与展开抽屉的无焦点拖动几何计算（含 `window_rect`、`drawer_drag_preview`、`drawer_drag_drop`）及事件钩子（`Watch::drop` 自动注销 WinEvent 钩子）。`app/src-tauri/src/edge_dock.rs` 管理窗口和 IPC，并按当前模式分流收起松鼠拖动与展开抽屉整窗平移：当 `edgeDockEnabled` 变为 `false` 时，通常直接销毁。通过悬浮条菜单关闭时，等待 2 秒鼠标穿透提示结束（全屏时可跳过），仅当前代次仍有效且未重新启用时销毁 `edge-dock` 窗口释放 WebView 资源（仅启用态下的临时隐藏或全屏自动隐藏保持 `hide()` 以维持退出全屏监听）；重新启用时按保存的停靠/悬浮坐标与尺寸重建窗口。设置、托盘与抽屉通过同一设置写锁保存并广播。直贴复用剪贴板回写、附件下载与防回环登记，等待期间目标改变就只复制，不恢复旧窗口焦点。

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
    pub async fn evict(&self, policy: &RetentionPolicy, now_ms: u64) -> Result<usize, StoreError>;
    pub fn blob_path_for_preview(&self, hash: &ContentHash) -> Option<PathBuf>;  // 兼容图片预览的可见性校验
}
```

### 5.2 内部藏起来的东西

- **单写线程**：一个专用 OS 线程持有唯一的写连接，从通道里按顺序取命令执行；调用方通过 `tokio::sync::oneshot` 异步拿结果，不阻塞 Tauri 主线程。
- **读连接池**：自己实现的小连接池（4 个连接，WAL 模式），读操作在 `spawn_blocking` 里执行。
- **迁移**：`migrations/0001_init.sql` 等文件用 `include_str!` 嵌入，按 `PRAGMA user_version` 顺序执行；已发布的迁移文件不再修改。
- **Blob 目录**：小于 64 KB 的内容内联在 `clip_formats` 表里；更大的内容写入 `blobs/ab/cd/<hash>`，先写临时文件再原子重命名，按哈希去重并维护引用计数。
- **搜索**：`orava_search_candidate` 对预览文本和来源应用做字节候选预过滤，SQLite `LIKE` 复核转义后的子串，排除敏感和已删除记录。FTS5 trigram 与 `nucleo` 仍在规划中。
- **分页**：首屏直接取最新记录，后续用 `(sort_hlc, id) < (?, ?)` 在 `clips_sort` 上定位，两列都按降序排列。类型以 `classified_clips` 的本地分类为准。
- **淘汰**：无限制时跳过写队列。SQL 排除置顶与已删除项，先按物理时间选出超期 ID，再从未过期项中按分页顺序跳过保留配额。用 `orava-core::select_evictions` 作为等价性测试基准。
- 表结构按 sync-design.md §2.2 建好并持续演进（含 `oplog`、`clip_meta`、`devices` 本地端点缓存列迁移 `0006` 等）。

同步开启时，`SyncEngine::insert_clip` 和 `change_meta` 把编码回调交给 Store。单写线程在同一 SQLite 事务内判断去重、更新业务行和 Blob 引用、按设备主键分配序号、编码并追加 oplog。提交成功后才广播、通知信箱。普通捕获和截图共用 `commit_capture`，关闭同步或无引擎时只写本地。备份恢复记录及其后续变更保持本地。事务范围不包括按哈希独立落盘的 Blob 文件和系统剪贴板。

原始 HTML 随格式存储供回写，前端只显示文本摘要。`ammonia` 清洗和沙箱富文本预览尚未启用。`orava://localhost/clip-image/{id}/thumb` 提供缩略图。兼容路径 `orava://blob/{hash}` 在 `spawn_blocking` 中用 `fs::read` 读取整张图片，读前读后均校验可见性，最终返回 `Response<Vec<u8>>`。

### 5.3 "最近复制"的排序（已确认）

再次复制一条已有的内容时，它应该跳到最前面。`clips` 表是不可变的，所以"最后使用时间"作为可变字段 `touched` 放进 `clip_meta`，按 LWW 规则同步，多台设备上的排序一致。为了让分页查询走索引，`clips` 表另加一个本地派生列 `sort_hlc = max(created_hlc, touched)`（不同步，写 `touched` 时在同一个事务里更新），列表按它倒序。

## 6. orava-platform：平台适配

`autostart.rs` 封装 `status`、`set_enabled`、`sync_registered_path_if_enabled`。Windows 使用 HKCU 下的 `Run` 和 `Explorer\StartupApproved\Run` 的 Orava 值。仅 Run 存在且二进制标记首字节为奇数时报告系统阻止。用户明确开启可清除阻止标记，路径修正只写 Run。真实读写测试限定到独立的 `Software\OravaTest\<UUID>`，由 Drop 清理。

剪贴板入口按平台返回实现了 core 端口的对象：

```rust
pub fn clipboard() -> Result<SystemClipboard, PlatformError>;  // 实现 ClipboardSource + ClipboardSink
```

系统 API 与 `unsafe` 归属 `crates/orava-platform`。`app/src-tauri` 只允许少量与 Tauri 窗口句柄或构造强相关的 `target_os` 分支。

| 实现 | 监听与来源 | 原生敏感标记 | 自动回贴 |
| --- | --- | --- | --- |
| Windows | `AddClipboardFormatListener` 和剪贴板所有者进程 | `ExcludeClipboardContentFromMonitorProcessing` 等 | 支持 |
| macOS / Linux 的 `fallback.rs` | `clipboard-rs` 通用监听与读写，来源为空 | 占位，`is_sensitive = false` | 记忆目标为空操作，回贴返回 `Unavailable` |

解析剪贴板格式的部分（例如识别敏感标记、选主格式）写成纯函数并测试；调用系统 API 的部分不测（AGENTS.md 第四节）。

## 7. app/src-tauri：组装层

### 登录自启

仅 settings 窗口可调用 `autostart_status()` 和 `autostart_set_enabled(enabled)`，返回 `{ supported, enabled, blockedBySystem, devBuild }`。宿主通过 `spawn_blocking` 执行注册表读写与启动路径自愈，提供当前可执行路径，写后回读，开发构建提前返回。通用页挂载及窗口聚焦时刷新，写入期间屏蔽重复操作和过期查询，并将写入中收到的聚焦刷新延后补发。

`nsis/hooks.nsh` 在模板删除 Run 值前，仅对正式包按非静默且 `$EXEPATH == "$INSTDIR\uninstall.exe"` 识别升级向导通过 `_?=` 原地调用的卸载器，并设置 `$UpdateMode = 1`。静默安装 `/S` 覆盖文件，独立卸载（含 `/S` 与 `/S _?=`）仍按真卸载清理两值。更新 Tauri CLI 时需复核生成的 installer.nsi 和 pages/reinstall.nsh。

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
├── capture.rs         # 捕获循环：有界背压队列（32 条 / 128 MiB，小文本优先）→ 锁外 analyze_raw → commit_capture → 提交后发事件
├── lifecycle.rs       # 统一后台任务注册与优雅退出协调器（2 s 总预算 + Store::flush 落盘）
├── sync_runtime.rs    # 同步运行时：桥接 orava-sync、orava-net、系统钥匙串与前端事件；按设备隔离地址更新锁
├── mailbox_runtime.rs # 离线加密信箱运行时（含 mailbox_runtime/{config.rs, peers.rs}）：引擎生命周期、防抖推送、轮询退避、缩短写锁临界区的配置原子提交与 orava-cfg/1 收发
├── screenshot.rs      # Windows 截图会话、透明无闪编辑窗与提交输出
├── screenshot/pin.rs  # 独立钉图置顶窗管理
├── backup_crypto.rs   # 加密备份口令派生与加解密
├── backup_format.rs   # 加密备份导出 / 预览 / 追加恢复格式处理
├── image_preview.rs   # 图片缩略图生成与预览缓存
├── secrets.rs         # 系统钥匙串读写（设备私钥、设备组密钥、离线信箱 S3/R2 凭据）
├── commands/
│   ├── app.rs         # app_info 等应用级命令
│   ├── autostart.rs   # autostart_status / autostart_set_enabled（仅 settings 窗口，开发版隔离）
│   ├── backup.rs      # 加密备份导出、预览与恢复命令
│   ├── clips.rs       # clips_page / clips_search / clips_get / clips_copy / clips_delete 等
│   ├── mailbox.rs     # mailbox_test_connection / mailbox_save_config / mailbox_sync_now / mailbox_status
│   ├── panel.rs       # panel_hide / 布局定位等
│   ├── settings.rs    # settings_get / settings_patch / 存储统计等
│   ├── support.rs     # 日志目录与支持信息
│   ├── sync.rs        # 同步状态、配对邀请、加入设备、手动直连地址、路径探测、移除设备等
│   └── updater.rs     # update_snapshot / update_check / update_download_and_install / update_open_release_page
├── updater/           # 稳定版比较、GitHub HTTPS 白名单与重定向校验、流式 SHA-256 下载与磁盘复核
├── error.rs           # 带类型的 IPC 错误枚举（specta 导出），不返回 String
├── panel.rs           # 面板与设置窗口：Panel 预创建永不销毁；Settings 关闭即销毁（在途 settings_patch 隐藏排空后再销毁）
├── tray.rs            # 托盘菜单（含 tray/brand.rs 图标配色适配）
├── hotkey.rs          # 全局快捷键注册与冲突反馈
├── protocol.rs        # 图片、缩略图和截图资源，校验窗口及参数，不提供 HTML
├── paths.rs           # 数据目录：正式版 Orava，开发版 Orava Dev
└── logging.rs         # tracing + 按天滚动
```

`settings_patch(patch)` 接受白名单字段，返回完整 `AppSettings`。设置页和面板只传改动项，Dock 拖动和开关继续走受限原生命令。托盘、Dock、普通设置和信箱共用异步 writer 锁，在锁内取最新快照、合并校验、持久化，再发布运行时状态和事件。缺省键保留原值，显式 null 清除可空项。两个保留上限的 null 按旧格式保存为 0（不限）。普通补丁拒绝信箱字段。[字段与验收规则](specs/2026-12-20-sync-consistency-and-settings-patch.md)。

### 7.1 线程、任务与优雅退出

| 执行者 | 做什么 |
| --- | --- |
| Tauri 主线程 | 只处理窗口、托盘、热键事件 |
| 平台监听线程 | 每个平台一个，只负责把 `RawClip` 送进通道 |
| 捕获桥接与消费任务 | `orava-capture-bridge` 非阻塞投递到有界 `CaptureQueue`（上限 32 条 / 128 MiB，过载优先保 `<= 256 KiB` 非图片文本并记录脱敏告警）；消费任务锁外执行 `analyze_raw`，短锁执行 `finalize_analyzed`，移交所有权给 `commit_capture` |
| Store 写线程 | 唯一写连接，顺序执行写命令；提供 FIFO `Store::flush()`（含非阻塞 `PRAGMA wal_checkpoint(PASSIVE)`） |
| `spawn_blocking` | 读查询、大内容（`>= 256 KiB`）分析哈希、钥匙串读写、写 blob |
| 优雅退出协调器（`lifecycle.rs`） | 托盘退出、更新安装和 `ExitRequested` 共享一次异步退出任务。2 秒总预算内并行发起停止监听、关闭队列、退役信箱和撤销同步许可，广播取消后等待在途任务，预留最多 300 ms 给 `Store::flush()`。超时中止可取消任务并按类别告警。已进入不可拦截的 `Exit` 时仅异步兜底，无法保证进程等待完成 |

跨 IO 锁约束：设备移除只持配置锁登记租约、轮换密钥和退役信箱。地址写入回读后复核租约，撤销落库后只锁目标槽清理。通过 `SyncEngine::begin_device_removal` 租约在锁外完成 250 ms 在线踢出等待；设备地址学习与手动直连地址按 `DeviceId` 隔离槽锁，无等待者和延迟写入后回收槽。端点重启清表和快照发布都持发布写锁。信箱 `commit_config` 仅在快照合并与 `set_settings_pair` 的最小临界区持有全局设置写锁，钥匙串 IO 与引擎重建均在该锁外执行。重建结束按当前通用设置发布引擎及通知，避免补丁被晚到快照覆盖。详见 [2026-12-20-memory-and-lifecycle.md](specs/2026-12-20-memory-and-lifecycle.md)。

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
  CAP->>ST: commit_capture（同事务写库与 oplog）
  ST-->>CAP: LocalClipCommit { inserted, synced }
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

- **clips store** 保存 `ids` 顺序与 `byId` 索引，置顶与删除直接修补本地状态，其余列表变更通过防抖刷新首屏；组件用窄 selector 订阅单条记录，减少无关重渲染。
- **列表刷新**：远端 `Touched` 发出 `clips_changed`。广播积压丢事件时同时发出 `sync_changed` 和全量列表刷新通知。信箱批次应用后或拉取出错时刷新，覆盖已部分提交的情况。
- **并发请求与窗口节流**：Panel 的置顶和删除操作立即使旧查询失效；Panel 隐藏期间收到普通 `clips_changed` / `clips_updated` / `clips_removed` / `clips_restored` / `clip_blob_arrived` 仅置脏不触发 IPC 与重绘，隐藏时失效在途查询并保留已排队刷新，待下次 `panel_shown` 时按最新筛选统一刷新，而敏感隐藏/清空与敏感预览关闭仍零延迟即时擦除前端缓存。Settings 非首屏重面板（同步、隐私/备份、实验室、关于更新）采用 `React.lazy` + `Suspense` 按标签页懒加载，标题栏关闭前最多等待保存链 1.5 秒，宿主再为在途补丁等待最多 2 秒。重开取消旧代次，已投递销毁消息则待旧窗口注销后重建。托盘检查更新由顶层 `useUpdates` 先订阅再读取请求快照。同步设置先订阅事件，再读取一次状态快照。
- **前端不做业务判断**：类型识别、预览截断、搜索都由 Rust 端返回结果，前端只负责显示和键盘交互。

## 9. 错误处理

- 库 crate 用 `thiserror` 定义各自的错误（`StoreError`、`PlatformError`、`CaptureError`），app 用 `anyhow` 串起来。
- 跨 IPC 的错误统一转成 `IpcError` 枚举（`NotFound`、`InvalidArgument`、`Storage`、`Platform`、`Internal`），由 specta 导出 TS 类型；错误信息里**不包含剪贴板内容**。
- 捕获循环里单条内容失败只记 `tracing::warn!`（只记 id、类型、大小），不中断监听。

## 10. 测试分布

| 模块 | 测什么 | 怎么测 |
| --- | --- | --- |
| `orava-core` | `prepare` 的每种跳过原因、规范化与去重、类型识别、`EchoGuard` 的 TTL、HLC 单调性、淘汰策略 | 单元测试 + proptest（HLC、去重） |
| `orava-store` | 迁移、插入去重、分页游标、字节预过滤 + LIKE 搜索、删除与 blob 引用计数、淘汰 | 临时目录里的真实 SQLite |
| `orava-platform` | 敏感标记识别、主格式选择、窗口几何边界等纯函数，以及登录自启隔离注册表生命周期测试（`HKCU\Software\OravaTest\<UUID>`，`Drop` 清理） | 单元测试 |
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
