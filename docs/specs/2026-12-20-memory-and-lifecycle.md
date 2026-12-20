# 常驻内存优化、捕获有界背压与优雅退出（第 3 批）

基线 `e94b4e7`（已含第 1/2 批优化）。保持 v0.1.3 版本号、数据库表结构、跨设备同步协议与外部依赖不变。非 Windows 敏感捕获扩展、oplog 历史压缩/清空与无关超大文件重构不在本批范围内。

## 1. WebView 窗口生命周期与懒加载

| 窗口 | 生命周期边界 | 重建与状态恢复 |
| --- | --- | --- |
| `panel` | **预创建且永不因隐藏而销毁**，保证热键呼出 `< 100 ms` | 隐藏态收到普通 `clips_changed` / `clips_updated` / `clips_removed` / `clips_restored` / `clip_blob_arrived` 时不触发 IPC 重拉与 DOM 重绘，仅置脏标记；下次 `panel_shown` 时拉取最新列表。**敏感内容事件（`clips_sensitive_changed`、`clips_cleared`、`showSensitivePreviews` 关闭）在隐藏期间仍零延迟立即擦除前端缓存预览并失效在途查询**，同时置脏等待下次显示刷新。 |
| `settings` | 按需创建，**关闭即销毁**释放 WebView Renderer 进程 | 存在在途 `settings_patch`（含前端顺序队列与 Rust 写锁计数）时：前端标题栏关闭先有界等待队列排空（≤ 1.5 s）；宿主 `CloseRequested` 若检测到在途 `settings_patch > 0`，先拦截关闭并立即 `hide()`，待在途请求排空（上限 2 s）后再调用 `destroy()`；若排空期间用户再次打开设置，则取消延迟销毁并重新显示聚焦。再次打开时按需重建并加载最新快照。 |
| `edge-dock` | `edgeDockEnabled` 变为 `false` 时**销毁窗口**释放 WebView 与原生 WinEvent 钩子；仅当 `edgeDockEnabled == true` 且处于临时隐藏或全屏自动隐藏时保持 `hide()` 以维持退出全屏监听 | 通过悬浮条菜单触发 `DockAction::Disable` 时，先标记找回提示活跃态，待 2 s 鼠标穿透找回提示结束（或全屏跳过）且仍为关闭态时销毁窗口；若在 2 s 内重新启用则取消销毁并恢复交互。重新设为 `true` 时按保存的 `edgeDockEdge`、`edgeDockVerticalPct`、`edgeDockFloatX/Y`、`edgeDockStyle`、`edgeDockSize` 重建并定位。 |

### Settings 标签页懒加载

- `Settings.tsx` 首屏（`general` 标签页）保持直接加载，且不再在挂载时无条件触发 `storage_stats` IPC。
- 非首屏重模块改为 `React.lazy` + 简洁 `Suspense` 占位（严格使用 `tokens.css` 变量）：
  - `sync`：`SyncSettings`（含离线信箱配置）
  - `privacy`：`PrivacySettings`（含保留策略、存储统计按需拉取与 `BackupSettings`）
  - `glassLab`：`GlassLabSettings`（含可选 WebGL2 调试）
  - `about`：`AboutSettings`（含 `AboutUpdates` 与 `AboutSupport`；托盘“检查更新”监听与自动切页仍由顶层 `useUpdates` 保持常驻）

## 2. 捕获队列有界背压与零大图克隆（P1-06）

### 有界队列规格

- 替换 `app/src-tauri/src/capture.rs` 中无界 Tokio 通道为有界 `CaptureQueue`：
  - 待处理条数上限：`32` 条（`DEFAULT_MAX_QUEUE_ITEMS`）
  - 累计原始载荷字节上限：`128 MiB`（`DEFAULT_MAX_QUEUE_BYTES`）
  - 小文本优先阈值：`<= 256 KiB` 且不含 `image/*` 格式（`SMALL_TEXT_PRIORITY_BYTES`）
- **非阻塞与过载策略**：
  1. 发送端入队（`try_push`）仅短持队列互斥锁，永不阻塞平台监听线程或桥接线程。
  2. 单条原始载荷超过总字节上限时直接拒绝，累计计数并记录脱敏 `tracing::warn!`（仅字节数与计数，绝不记录内容）。
  3. 队列达到条数或字节上限时：
     - 若新到达条目为小文本（`<= 256 KiB` 非图片），优先按最旧顺序淘汰队内大图片/大载荷条目为其腾出空间（若全为小文本则淘汰最旧条目），记录脱敏淘汰计数；
     - 若新到达条目为大载荷/大图片，直接拒绝入队并保留现有队列中的小文本，记录脱敏丢弃计数。
  4. 严禁静默吞错或静默丢弃。

### 锁外内容分析与消除大图克隆

- `crates/orava-core/src/capture.rs`：
  - `compute_primary_hash` 直接借用 `&[Format]` 跳过空格式执行 `analyze_formats`，彻底消除 `formats.clone()`；
  - 将 `prepare` 拆分为无锁纯计算阶段 `analyze_raw(raw, &policy)`（敏感/忽略应用/体积检查、规范化、类型识别与 `blake3` 哈希）和短锁提交阶段 `finalize_analyzed(analyzed, &mut ctx)`（`EchoGuard` 检查、共享 `HlcClock` 推进、组装 `PreparedClip`）；保留 `prepare` 既有签名向后兼容。
- `app/src-tauri/src/capture.rs`：仅短暂锁定 `capture_ctx` 克隆策略快照，锁外运行 `analyze_raw`（`>= 256 KiB` 卸载到 `spawn_blocking`），再短暂持锁运行 `finalize_analyzed`，随后直接移交 `PreparedClip` 所有权给 `commit_capture`。
- `app/src-tauri/src/screenshot.rs`：`publish_edited_png` 复用已计算的 PNG `ContentHash`，不重复执行整图 `blake3` 哈希，不克隆大图 `Vec<u8>`。
- `crates/orava-store/src/lib.rs`：`exec_insert` 借用 `clip.formats` 字节与 MIME，避免额外克隆。

## 3. 缩短跨慢 IO 的锁持有时间（P1-07A）

| 路径 | 锁拆分与解耦约束 | 保持不变的一致性不变量 |
| --- | --- | --- |
| `sync_remove_device`（`commands/sync.rs` + `orava-sync`） | `SyncEngine` 暴露 `begin_device_removal` / `finish_device_removal` 与 `is_removing(peer)`；步骤 1 仅持 `mailbox.cfg_apply_lock` 完成设备校验、登记 `removing` 租约、轮换组密钥与退役旧信箱引擎后即释放锁；步骤 2 在**不持有 `cfg_apply_lock` 与地址锁**的前提下执行含 250 ms 在线踢出等待的 `finish_device_removal`；步骤 3 仅锁定该目标设备地址槽清理并踢出连接；步骤 4 短暂持 `cfg_apply_lock` 按需重建信箱引擎。 | `removing` 租约期间，`accepts_peer`、`cfg_authorizer`、`paired_device` 与 `SyncEngine` 均拒绝该设备收发配置或重复操作；轮换失败自动释放租约不残留脏态；移除失败时重建信箱引擎恢复可用。 |
| 设备地址学习与手动地址（`sync_runtime.rs` + `commands/sync.rs`） | 将全局 `address_updates: Mutex<HashMap<..>>` 拆分为 `transport_publish: RwLock<()>` + 按 `DeviceId` 隔离的每设备异步槽锁；不同设备的地址学习、手动直连地址设置与重连互不阻塞。 | 单设备内部仍严格串行；传输端点启动时的 `list_devices` → 发布传输快照持有 `transport_publish.write()`，保证手动地址更新不会在快照与发布之间丢失；锁顺序维持 `cfg_apply_lock → address_updates`。 |
| 信箱配置提交（`mailbox_runtime/config.rs`） | `commit_config` 在 `cfg_apply_lock` 内执行钥匙串读取、`PENDING` 标记写入与钥匙串写入；**仅在合并 `AppSettings` 快照并执行 `set_settings_pair` + 更新内存快照的最小临界区持有全局 `hotkey::Runtime::writer` 锁**；`set_settings_pair` 失败时先释放 `writer` 再执行钥匙串补偿回滚；成功后先释放 `writer` 再执行 `rebuild_engine` 与事件通知。 | 锁顺序仍为 `cfg_apply_lock → hotkey::Runtime::writer`；并发 `settings_patch` 不再被钥匙串 IO 或 S3 客户端初始化阻塞，且获取 `writer` 后基于最新快照合并，不覆盖并发通用设置；`PENDING` 崩溃保护与失败回滚逻辑保持不变。 |

## 4. 后台任务统一管理与优雅退出（P1-07B）

新增 `app/src-tauri/src/lifecycle.rs`（`Lifecycle` 协调器），持有共享 `tokio::sync::watch` 取消信号、三态退出状态机（`Running → ShuttingDown → ReadyToExit`）、同步停止钩子与后台任务/线程句柄，覆盖：

- 剪贴板系统监听停止钩子（`WatchHandle`）与 `CaptureQueue` 关闭钩子
- 捕获桥接线程（`orava-capture-bridge`）与异步捕获消费任务（`capture_pipeline`）
- 同步运行时任务（`sync_activity`、`sync_events`、`sync_transport`）
- 信箱运行时任务（`mailbox_debounce`、`mailbox_poll`）
- `Store::flush()`（向单写线程投递 FIFO `WriteCmd::Flush` 并执行非阻塞 `PRAGMA wal_checkpoint(PASSIVE)`）

### 统一退出顺序与超时预算（总预算 2 s）

托盘“退出”、自动更新重启退出与 `RunEvent::ExitRequested` / `RunEvent::Exit` 统一收敛到 `lifecycle::request_exit` / `shutdown_and_exit`：

1. 停止接收新捕获与新后台触发（释放 `WatchHandle`、关闭 `CaptureQueue`、退役 `MailboxEngine`、取消同步活跃许可）；
2. 广播共享取消信号，唤醒并停止监听、轮询、防抖与网络任务；
3. 在 **2 秒总超时预算**内并行等待已注册的异步任务与桥接线程退出（确保已在途的本地 `commit_capture` 完整落库），随后在剩余预算内调用 `Store::flush()` 确认 SQLite 写线程落盘；
4. 若个别任务或写线程超时未结束，中止残留异步句柄，记录脱敏 `tracing::warn!(category, ...)` 后继续正常退出，绝不无限卡死。

## 5. 验收断言

1. **Rust 单测**：
   - 有界捕获队列：超总字节上限被拒并记警告；满队列时小文本可淘汰大图片入队、大载荷超预算被拒且不阻塞发送端；
   - `compute_primary_hash` 借用实现与 `prepare` 对空格式、多格式、图片、富文本、代码、文件列表完全等价；
   - `Lifecycle` 优雅退出：等待在途写入完成后正常退出；单个卡死任务在预算到期后输出类别告警并按时返回；
   - 并发锁拆分：设备移除 250 ms 等待期间，并发另一设备地址更新与信箱配置锁获取不阻塞、不死锁、不覆盖；被移除设备在租约期间无法收发配置或被再次修改。
2. **前端测试（`app/scripts/`）**：
   - Panel 隐藏期间普通事件仅标脏、不触发 IPC 与列表更新，显示后刷新；敏感标记/清空/关闭敏感预览在隐藏期间仍零延迟清除缓存预览；
   - Settings 懒加载标签页切页测试与关闭前排空保存队列测试。
3. **内存采样脚本与文档**：
   - 新增只读 `scripts/measure-memory.ps1` 汇总 Orava 主进程及进程树内全部 WebView2 子进程的 Working Set 与 Private Bytes；
   - 同步更新 `docs/code-architecture.md` 与 `docs/architecture.md`。
4. **全量门禁与浏览器实测**：
   - `cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace`；
   - `pnpm format:check`、`pnpm lint`、`pnpm typecheck`、`pnpm build`、全部 `app/scripts/*.test.mjs`；
   - Kettu 浏览器实测 Panel（隐藏/显示刷新）、Settings（亮暗双主题 + 懒加载切换全部标签页）与 Edge Dock，零控制台报错。
