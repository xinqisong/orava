# 双机同步一致性与并发设置（第 2 批）

基线 `130202f`。保持 v0.1.3 线上编码、数据库结构、依赖和版本。历史清理、平台捕获扩展与窗口生命周期不在范围内。

## 时钟与写入

- 本机捕获、截图、置顶、删除、P2P 与信箱持有同一 `Arc<Mutex<HlcClock>>`。只在 tick / observe 时持锁。接收可信事件后再生成的本地时间严格递增，同毫秒用逻辑计数。远端超前超过 60 秒不推进时钟，启动恢复也要过滤异常值。保留原始远端 LWW 版本和本机排序上限。
- 单写线程在一次 SQLite 事务内决定新增或去重，写 clips、格式、引用和元数据。touched、pinned、deleted 共用严格按 (hlc, device) 比较的 LWW，旧写不覆盖、不广播。同步启用且提供引擎时，按本设备复合主键定位 MAX(seq) + 1，回调按实际结果编码 ClipAdded 或 MetaSet，同事务插入 oplog。编码、SQL、提交失败均回滚，不消耗序号。Blob 文件仍按内容哈希原子落盘，数据库事务覆盖其引用。
- 仅在提交成功后广播该信封并唤醒信箱。截图在退出编辑前等待入库。关闭同步、无引擎、备份恢复及其后续去重或元数据操作均不追加。成员事件也用同一序号分配器。

## settings_patch(patch) → AppSettings

替换内部全量写 IPC。所有字段可省略，省略保留锁内最新值。使用既有异步 writer 锁串行合并、校验、保存、发布快照与运行时通知。保留快捷键、捕获、同步、更新、托盘、悬浮条等原有行为。托盘和 Dock 原生命令在同一锁内只修改目标字段，保持窗口权限。信箱配置仅经专用入口写入。

| 字段（camelCase） | 输入与清空 |
| --- | --- |
| maxItems, maxAgeDays | 非负整数，null 或 0 均表示不限，读回及持久化沿用 0 |
| screenshotShortcut, customRelayUrl | 字符串，null 清空，custom 模式仍要求 URL |
| syncPort, edgeDockFloatX, edgeDockFloatY | 整数，null 清空，坐标须成对有效或同时为空 |
| paused, autoCheckUpdates, liquidGlassEffect, showSensitivePreviews, edgeDockEnabled, edgeDockHideFullscreen, syncEnabled, allowRelay, lanDiscovery, universalClipboard | 布尔 |
| edgeDockEdge, edgeDockStyle, theme, glassMaterial, density, panelLayout, relayMode | 原设置枚举 |
| edgeDockSize, edgeDockHoverDelayMs, edgeDockVerticalPct, universalClipboardWindowSecs, autoFetchImageMaxMb | 原范围整数 |
| shortcut, language, ignoredApps | 字符串，ignoredApps 为字符串数组 |

## 验收

1. B 快 5 秒，B 置顶后 A 同毫秒反复切换并取消置顶，双端状态、元数据值和版本相同。异常时间不污染时钟。
2. 真实引擎驱动捕获、重复复制、置顶、删除和截图，信封序号等于数据库连续序号。最后一批差量与对端 Ack 之间提交的事件在进入 Live 后仍能送达。关闭同步和恢复数据无新增日志。
3. 注入日志写失败，新增、去重、元数据与序号均回滚，重试连续。
4. Rust 与前端脚本验证交错修改、缺省保留、显式清空和信箱隔离。执行工作区 fmt、Clippy、测试，IPC 重生成无漂移，前端格式、lint、类型、构建、全部脚本和 Settings、Panel、Dock 双主题浏览器实测。
