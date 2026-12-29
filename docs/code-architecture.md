# Orava · 代码架构与模块设计

> v0.4 · 2026-12-23 ｜ 反映 `v0.1.6` 纯 Rust + GPUI 7-crate workspace 已落地代码结构 ｜ 上位文档：[architecture.md](./architecture.md)（分层与路线）、[sync-design.md](./sync-design.md)（同步）、[ui-design.md](./ui-design.md)（界面）、[screenshot-design.md](./screenshot-design.md)（Windows 截图）、[2026-12-23-gpui-v0.1.6-production-cutover.md](./specs/2026-12-23-gpui-v0.1.6-production-cutover.md)
>
> 本文回答"代码具体怎么组织"：每个模块对外暴露什么、内部藏什么、模块之间怎么传数据、怎么测试。

## 1. 设计原则

1. **深模块**：每个模块对外只暴露很小的接口，把复杂度藏在里面。调用方要学的东西越少越好。
2. **只在真的会变的地方放 trait**：一个接口有两个以上实现（含测试替身）才抽 trait；只有一个实现时直接用具体类型，测试也直接测真实实现（例如 SQLite 用临时目录）。
3. **纯逻辑和 IO 分开**：能写成"输入 → 输出"的规则（去重、敏感过滤、HLC、淘汰策略）全部放进 `orava-core`，不碰文件、数据库和系统 API，单元测试最便宜。
4. **`orava-gpui` 只做组装、原生窗口与运行时编排**：业务规则与协议状态机保留在下层库 crate 中，UI 线程与后台 `Runtime` 通过通道解耦。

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
  gpui["crates/orava-gpui（GPUI 原生界面、悬浮红松鼠、设置窗、截图与钉图、Runtime、单实例、自启与更新）"]
  core["orava-core（纯逻辑 + 平台端口 trait）"]
  store["orava-store（SQLite + Blob + LIKE 搜索）"]
  platform["orava-platform（Windows / 非 Windows fallback + 窗口、自启、更新与截图适配）"]
  sync["orava-sync（同步引擎 + Transport trait）"]
  net["orava-net（iroh 1.7：orava-sync/1 + orava-blob/1 + orava-pair/1 + orava-cfg/1）"]
  mailbox["orava-mailbox（R2 / S3 离线加密信箱 + MailboxObjectStore trait）"]
  gpui --> core
  gpui --> store
  gpui --> platform
  gpui --> sync
  gpui --> net
  gpui --> mailbox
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

`orava-platform::dock` 负责屏幕选择、缩放、贴边吸附与自由悬浮几何计算；`crates/orava-gpui/src/native.rs` 与 `native/bitmap.rs` 管理独立的 Win32 分层窗（`WS_EX_LAYERED | WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOACTIVATE`），提供贴边半藏、悬停探出、极简边条、拖动自由悬浮或边缘吸附以及全屏自动隐藏（通过 `SetWinEventHook` 监听前台与位置变化，退出时统一注销）。单击悬浮红松鼠展开 `panel.rs` 的抽屉视图，直贴复用剪贴板回写与防回环登记，支持固定抽屉连续粘贴。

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

- **单写线程**：一个专用 OS 线程持有唯一的写连接，从通道里按顺序取命令执行；调用方通过 `tokio::sync::oneshot` 异步拿结果，不阻塞 GPUI UI 线程。
- **读连接池**：自己实现的小连接池（4 个连接，WAL 模式），读操作在 `spawn_blocking` 里执行。
- **迁移**：`migrations/0001_init.sql` 等文件用 `include_str!` 嵌入，按 `PRAGMA user_version` 顺序执行；已发布的迁移文件不再修改。
- **Blob 目录**：小于 64 KB 的内容内联在 `clip_formats` 表里；更大的内容写入 `blobs/ab/cd/<hash>`，先写临时文件再原子重命名，按哈希去重并维护引用计数。
- **搜索**：`orava_search_candidate` 对预览文本和来源应用做字节候选预过滤，SQLite `LIKE` 复核转义后的子串，排除敏感和已删除记录。FTS5 trigram 与 `nucleo` 仍在规划中。
- **分页**：首屏直接取最新记录，后续用 `(sort_hlc, id) < (?, ?)` 在 `clips_sort` 上定位，两列都按降序排列。类型以 `classified_clips` 的本地分类为准。
- **淘汰**：无限制时跳过写队列。SQL 排除置顶与已删除项，先按物理时间选出超期 ID，再从未过期项中按分页顺序跳过保留配额。用 `orava-core::select_evictions` 作为等价性测试基准。
- 表结构按 sync-design.md §2.2 建好并持续演进（含 `oplog`、`clip_meta`、`devices` 本地端点缓存列迁移 `0006` 等）。

同步开启时，`SyncEngine::insert_clip` 和 `change_meta` 把编码回调交给 Store。单写线程在同一 SQLite 事务内判断去重、更新业务行和 Blob 引用、按设备主键分配序号、编码并追加 oplog。提交成功后才广播、通知信箱。普通捕获和截图共用 `commit_capture`，关闭同步或无引擎时只写本地。备份恢复记录及其后续变更保持本地。事务范围不包括按哈希独立落盘的 Blob 文件和系统剪贴板。

原始 HTML 随格式存储供回写，界面只展示纯文本摘要。`ammonia` 清洗和沙箱富文本预览尚未启用。图片缩略图由 `orava-gpui` 后台 `Runtime` 按需读取 `Store::get_for_preview_with_policy` 并在内存中缩放解码后交付 GPUI `Image`。

### 5.3 "最近复制"的排序（已确认）

再次复制一条已有的内容时，它应该跳到最前面。`clips` 表是不可变的，所以"最后使用时间"作为可变字段 `touched` 放进 `clip_meta`，按 LWW 规则同步，多台设备上的排序一致。为了让分页查询走索引，`clips` 表另加一个本地派生列 `sort_hlc = max(created_hlc, touched)`（不同步，写 `touched` 时在同一个事务里更新），列表按它倒序。

## 6. orava-platform：平台适配

`autostart.rs` 封装 `status`、`set_enabled`、`sync_registered_path_if_enabled`。Windows 使用 HKCU 下的 `Run` 和 `Explorer\StartupApproved\Run` 的 Orava 值。仅 Run 存在且二进制标记首字节为奇数时报告系统阻止。用户明确开启可清除阻止标记，路径修正只写 Run。真实读写测试限定到独立的 `Software\OravaTest\<UUID>`，由 Drop 清理。

剪贴板入口按平台返回实现了 core 端口的对象：

```rust
pub fn clipboard() -> Result<SystemClipboard, PlatformError>;  // 实现 ClipboardSource + ClipboardSink
```

通用系统 API 与 `unsafe` 归属 `crates/orava-platform`；`crates/orava-gpui` 仅允许在 `native.rs` 封装与 GPUI 窗口句柄强绑定的 Windows 外壳逻辑。

| 实现 | 监听与来源 | 原生敏感标记 | 自动回贴 |
| --- | --- | --- | --- |
| Windows | `AddClipboardFormatListener` 和剪贴板所有者进程 | `ExcludeClipboardContentFromMonitorProcessing` 等 | 支持 |
| macOS / Linux 的 `fallback.rs` | `clipboard-rs` 通用监听与读写，来源为空 | 占位，`is_sensitive = false` | 记忆目标为空操作，回贴返回 `Unavailable` |

解析剪贴板格式的部分（例如识别敏感标记、选主格式）写成纯函数并测试；调用系统 API 的部分不测（AGENTS.md 第四节）。

## 7. `crates/orava-gpui`：原生界面与应用组装层

`crates/orava-gpui` 编译产出正式可执行文件 `Orava.exe`，同时托管 GPUI 原生 UI 线程与异步后台 `Runtime`：

```text
crates/orava-gpui/
├── build.rs                 # Windows 图标与 PE 版本元数据（Orava / Orava.exe）
├── assets/                  # icon.ico、tray-mascot-32.png、mascot-squirrel.png、empty-history.png、no-results.png、app-icon-128.png
├── fonts/                   # 内嵌 Inter 字体
└── src/
    ├── main.rs              # is_dev_build()、单实例互斥锁、--autostart 参数、GPUI 应用入口
    ├── native.rs            # Windows 原生壳：热键、系统托盘、单实例唤醒、透明圆角、悬浮红松鼠、roaming_data_root
    ├── native/bitmap.rs     # 分层窗预乘 BGRA、贴边半藏/极简耳片绘制、ICO/PNG 图标解码
    ├── panel.rs             # 主面板（底部卡片 / 居中列表）、悬浮抽屉、托盘/松鼠菜单、键盘导航与搜索
    ├── timeline.rs          # 时间轴刻度计算与拖动定位
    ├── cards.rs             # 卡片模型、事件/动作通道枚举、缩略图生成
    ├── theme.rs             # 暖灰亮/暗双主题色板与 §5.2.1 嵌套圆角公式
    ├── icons.rs             # 内嵌 SVG 矢量图标常量
    ├── settings_model.rs    # GpuiSettings（兼容 v0.1.5 app_settings_v1）、快捷键解析、状态快照
    ├── settings_window.rs   # 独立单例设置窗外壳、弹窗与运行时事件订阅
    ├── settings/            # 通用（含正式版自启）、快捷键、隐私与加密备份、P2P 同步与信箱、关于与一键更新
    ├── runtime.rs           # 异步 Runtime：Store、捕获、同步、信箱、加密备份、自启自愈与更新编排
    ├── runtime/mailbox.rs   # 离线加密信箱轮询、LWW 版本控制与 orava-cfg/1 收发
    ├── secrets.rs           # 系统钥匙串（正式版 io.github.xinqisong.orava / 开发版 .dev 隔离）
    ├── backup.rs            # ORAVABAK v1 加密备份（PBKDF2-HMAC-SHA256 600k + AES-256-GCM）
    ├── updater.rs           # releases/latest 302 检查、SHA256SUMS.txt 校验、流式+落盘复核下载与静默升级
    ├── screenshot/          # Windows 全屏截图定格、窗口识别、标注/马赛克编辑与渲染
    └── screenshot_pin.rs    # 独立桌面置顶钉图窗
```

### 选区 GIF 录屏（v0.1.11）

截图编辑器将物理选区交给 `recording_overlay`。进入就绪态后，截图和取色入口共用忙碌守卫，直到录屏完成或后台确认取消。录屏框用两个物理矩形的差集排除选区内部，让其他进程直接接收鼠标输入。控制条和边框窗都必须成功设置捕获排除，定位消息异步投递。关闭控制条会取消任务，关闭结果轻条只销毁本窗。

Runtime 在目录分配前登记会话，每轮使用独立命令通道。手动停止与超时共用一个停止出口。取消信号贯穿启动、抓帧与编码收尾，退出时等待临时文件和工作线程回收。Windows 抓帧线程在 WinRT 作用域内管理 WGC 事件令牌、会话、帧池和 D3D11 暂存纹理。首帧超过一秒或初始化、读帧失败时降级 GDI。暂停时释放帧池，恢复时重新采集。编码器按活跃时长补偿静态末帧，提交时禁止覆盖录制期间新出现的同名文件。

保存目录仅允许本地安全路径。GIF 按 Windows 原始文件路径生成单项 `text/uri-list`，通过核心层的 `compute_primary_hash` 一次放行自身回采。写入失败撤销放行，轻条保留文件操作并明确提示复制失败。历史保留 `Kind::Files`，沿用单图文件预览的 20 MiB 文件和 128 MiB 解码上限。

### 登录自启、单实例与客户端更新

- **单实例保护**：启动最早期获取 `Local\io.github.xinqisong.orava.single-instance`（开发构建为 `.dev`），已存在实例时，非 `--autostart` 启动通过注册消息唤醒既有面板并退出；`--autostart` 重复启动则静默退出。
- **登录自启**：正式构建在后台启动时调用 `orava_platform::autostart::sync_registered_path_if_enabled` 自愈安装路径，并在「设置 → 通用」开放真实开关；开发构建保持锁定只读。`packaging/windows/orava.nsi` 在 `/S` 静默升级时完整保留 `Run\Orava`，仅在真正卸载时清理 `Run\Orava` 与 `StartupApproved\Run\Orava`。
- **客户端更新**：通过 `releases/latest` 302 跳转解析最新稳定版（避开 API 匿名限流），严格校验 GitHub HTTPS 白名单、最多 5 跳同域重定向、公网 DNS、128 MiB 上限与 `SHA256SUMS.txt`；流式计算并落盘复核 SHA-256 后，经 `orava_platform::updater::launch` 启动静默升级并发出 `Event::QuitForUpdate` 优雅退出释放句柄。开发构建禁用自动安装按钮。

## 8. 打包与发布（`packaging/windows/orava.nsi`）

Windows x64 正式安装包由 `.github/release/build-windows.ps1` 调用 `cargo build --release --locked --target x86_64-pc-windows-msvc -p orava-gpui` 与 `makensis` 直接编译产出 `Orava_<version>_x64-setup.exe`、`SHA256SUMS.txt` 与 `build-info.txt`，彻底脱离 Node / pnpm / Tauri CLI 依赖。

## 9. 错误处理

- 库 crate 用 `thiserror` 定义各自的错误（`StoreError`、`PlatformError`、`CaptureError`），`orava-gpui` 用 `anyhow` 串起来。
- UI 与 `Runtime` 之间的通道反馈只传递用户可读的脱敏错误消息或错误码，**不包含剪贴板内容或凭据明文**。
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
| `orava-gpui` | `v0.1.5` 设置反序列化兼容、正式/开发隔离矩阵（数据目录/钥匙串/端口/热键/单实例）、`--autostart`、更新器安全下载校验、截图状态机与渲染、悬浮红松鼠几何与像素预乘、加密备份 | 单元测试 + 集成测试 |

## 11. M0 实施顺序

1. workspace 骨架、工具链、CI（fmt / clippy / test / typecheck）
2. `orava-core`：类型、`prepare`、`EchoGuard`、HLC，连同测试
3. `orava-store`：迁移、写线程、读连接池、insert / page / get / delete，连同测试
4. `orava-platform`：Windows 监听 → macOS → X11
5. app：捕获循环、面板窗口、热键、托盘、Command、`orava://blob`
6. 前端：tokens、面板布局、卡片条、键盘导航、各状态
7. 三平台实测内存和热键响应，结果写回 decisions.md
