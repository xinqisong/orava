# S3 兼容离线加密信箱（Offline Encrypted Mailbox）规格说明

## Problem Statement

Orava 已具备基于 `iroh` 的局域网直连与中继 P2P 跨设备同步能力，但 P2P 架构存在固有约束：**两台设备必须同时在线才能完成交换**。在高频办公场景下（例如公司电脑下班关机、回家再打开笔记本，或外出前合盖休眠），两台电脑错峰开关机时剪贴板历史会出现同步断层。

与此同时，离线中转方案如果设计不当，极易带来四类工程风险：

1. **隐私泄露**：剪贴板含敏感文字、链接、截图与代码片段，绝不能以明文或可推断内容哈希的形式落入第三方对象存储；
2. **协议分裂与重复入库**：若离线信箱与 P2P 各自维护独立同步状态，设备重新直连时会产生重复记录或序号空洞；
3. **弱网与大文件阻塞**：连续复制或大截图超时时，若缺少单飞互斥、分批原子投递、大图解耦与退避熔断，会导致上传风暴、文字被大图卡死，或凭据失效后无限重试刷爆账单与日志；
4. **凭据配置繁琐与泄漏风险**：两台设备重复手填 S3/R2 凭据体验差，但若草率把云端凭据写进 `oplog`，既会破坏与既有 `v0.1.2` 设备的协议兼容，又会增加凭据持久暴露面。

## Solution

基于 [sync-design.md](../sync-design.md) §7 的 P3 规划，实现端到端加密的 **S3 兼容离线同步信箱**（核心 crate `crates/orava-mailbox` + 宿主运行时与设置页接入）：

- **标准 S3 兼容 + 极简 R2 预设**：首版提供 `Cloudflare R2` 极简预设（仅填 Account ID、Bucket 与最小权限 API Token）与 `自定义 S3`（兼容阿里云 OSS、腾讯云 COS、AWS S3、公网 MinIO）；底层通过 `MailboxObjectStore` trait 抽象，为后续扩展 WebDAV 预留清晰接缝。
- **零信任端到端加密**：复用已配对设备共享的 256-bit `GroupKey`，经 HKDF-SHA256 派生用途隔离的子密钥，所有云端对象统一采用 `AES-256-GCM`（12 字节随机 nonce + 固定版本头 + 逻辑路径/用途 AAD）加密，Blob 文件名使用 keyed-BLAKE3 隐藏真实 `content_hash`，云端只见密文与体积。
- **严格 3 步原子投放 + 大图解耦 + 共享版本向量**：每台设备仅投放本机原创 `oplog`，按 `上传缺失小图 → 上传加密 ops 批次 → 更新加密 head` 顺序执行并持久化游标 `mailbox_pushed_seq`；大图片超限或超时绝不阻塞纯文字投递；拉取方直接走 `Store::apply_remote_op_capped`，与 P2P 共享 `(origin, seq)` 版本向量与 `content_hash` 去重，零重复入库。
- **5 层弱网容错与熔断**：覆盖分层超时、单飞互斥、指数退避、硬错误熔断与本机云端过期批次自动清理。
- **带 4 条硬保护的 P2P 加密配置同步（路线 A）**：通过独立 ALPN `orava-cfg/1` 在已配对可信设备间同步经 `cfg_key` 加密的信箱配置，不改动 `orava-sync/1` 与 `oplog`，100% 兼容 `v0.1.2` 设备。

## User Stories

1. 作为在公司电脑与家里笔记本间错峰办公的用户，我希望在公司复制内容后即使直接关机，回家打开笔记本也能自动从我的私有 Cloudflare R2 / S3 兼容存储拉回离线期间的剪贴历史（含文字、富文本与图片）。
2. 作为注重隐私的用户，我希望所有写入对象存储的剪贴板记录、元数据和图片都在本机经设备组密钥加密后再上传，云服务商无法读取原文，也无法通过对象名推测我是否复制过某份已知文件。
3. 作为使用 Cloudflare R2 免费额度的用户，我希望只需填写 `Account ID`、`Bucket` 和最小权限 API Token 即可完成配置，而无需手动拼接 S3 Endpoint 与 Region。
4. 作为使用阿里云 OSS、腾讯云 COS、AWS S3 或公网自建 MinIO 的用户，我希望选择「自定义 S3」后输入公网 HTTPS Endpoint、Region、Bucket 与凭据即可使用，并可按需切换路径风格（Path-Style）。
5. 作为关心安全的用户，我希望配置界面在保存并启用信箱前强制执行一次完整的连接探针测试（写入 → 读回校验 → 删除），并拒绝 `http://`、`localhost` 或内网 IP，防止误配明文地址或将仅限局域网可达的端点同步到异地设备。
6. 作为同时拥有两台已配对设备的用户，我希望在一台电脑测试通过并保存 R2 配置后，另一台设备在下次 P2P 连上时自动加密接收该配置，免去重复复制长密钥的麻烦；同时我也可以关闭「将信箱配置同步到已配对设备」以保持单机独立。
7. 作为移除一台旧设备或丢失设备的用户，如果我曾启用过配置同步，我希望界面明确提醒我前往 R2 / S3 后台吊销并轮换旧 API Token，避免离群设备继续访问云端 Bucket。
8. 作为在弱网或公司代理环境下办公的用户，我希望信箱能自动走系统/环境代理、单张大图超时不会卡住纯文字同步、网络抖动时按退避节奏温和重试，而点击「立即同步」或电脑休眠唤醒时能立刻重试。
9. 作为配错密钥、Token 过期或误删 Bucket 的用户，我希望信箱在收到 `401 / 403 / 404` 或组密钥不匹配时立即熔断停止后台重试，并在设置页清晰展示原因与待上传条数，直到我修复配置并再次测试通过。
10. 作为担心云端空间持续膨胀的用户，我希望可以设置云端信箱保留时长（默认 `30` 天，可选 `7 / 30 / 90` 天），客户端自动清理本设备在云端超过保留天数的旧批次，且绝不误删其他设备的云端文件或本机数据库历史。
11. 作为既有 P2P 同步用户，我希望离线信箱与 P2P 协同工作：在线时继续走低延迟 P2P，离线时由信箱兜底；重新在线直连后绝不出现重复卡片，且预览/粘贴尚未落盘的大图片时优先走 P2P、不可达时自动回退从信箱补拉。

## Implementation Decisions

### 1. 架构定位与模块职责

```mermaid
flowchart LR
  subgraph Core["独立核心 crate（第 1 棒）"]
    M["crates/orava-mailbox"]
    S["crates/orava-store<br/>(oplog / blobs / settings)"]
    Y["crates/orava-sync<br/>(OpEnvelope / GroupKey)"]
    M --> S
    M --> Y
  end
  subgraph Host["宿主与前端（第 2 棒）"]
    A["app/src-tauri<br/>(MailboxRuntime / Keyring / IPC)"]
    N["crates/orava-net<br/>(ALPN orava-cfg/1)"]
    U["app/src<br/>(设置页 / 状态观测)"]
    A --> M
    A --> N
    U <--> A
  end
  M <-->|"MailboxObjectStore (S3/R2)"| R2[("Cloudflare R2 / S3")]
```

- **`crates/orava-mailbox`**（独立核心 crate，第 1 棒完整实现）：
  - 依赖方向：`orava-core`、`orava-store`、`orava-sync`，不含任何平台条件编译与 `unsafe` 代码；
  - 定义 `MailboxObjectStore` 异步对象存储端口 trait（`put_object` / `get_object` / `head_object` / `delete_object` / `list_prefix`），首版内置纯 Rust AWS SigV4 + `reqwest` 的 `S3ObjectStore` 实现；未来扩展 WebDAV 只需新增 `WebDavObjectStore` 实现该 trait，不改动加密、分批与状态机逻辑；
  - 提供 `MailboxCrypto`（HKDF-SHA256 派生 + AES-256-GCM 封装 + `MailboxConfigEnvelope` 加密信封）、`MailboxEngine`（探针测试、3 步原子投放、拉取收敛、按需补拉 Blob、本机过期清理）、`BackoffState`（指数退避与熔断状态机）。
- **`crates/orava-store`**：
  - 保持既有 `oplog`、`blobs`、`devices`、`settings` 表结构不变（零 schema 破坏），仅补充两个走 `(origin_device, seq)` 主键索引的轻量只读查询：`ops_since_origin` 与 `count_ops_since_origin`。
- **`app/src-tauri` + `crates/orava-net` + `app/src`**（第 2 棒接入）：
  - `app/src-tauri` 托管 `MailboxRuntime` 后台轮询与事件驱动触发、系统钥匙串凭据读写、4 个类型安全 IPC Command、按需拉取图片时的「P2P 优先 + 信箱回退」桥接，以及 `orava-cfg/1` 配置同步收发；
  - `app/src` 在「设置 → 同步」中提供 Cloudflare R2 / 自定义 S3 配置面板、安全提示、状态观测与手动同步入口。

### 2. 安全边界与公网 HTTPS 约束

- **严格公网 HTTPS 校验**（在 `MailboxConfig::validate()` 与 `S3ObjectStore` 构造时双重强制）：
  - 仅接受 `https://` 协议，明确拒绝 `http://` 及其他任意 scheme；
  - 拒绝 URL 携带 `username`/`password`（`@`）、查询串或片段；
  - 拒绝 `localhost`、`*.localhost`、`*.local`、单段无点主机名（如 `minio`），以及所有非公网 IP 字面量：
    - IPv4：回环 `127.0.0.0/8`、RFC1918 私网（`10.0.0.0/8`、`172.16.0.0/12`、`192.168.0.0/16`）、链路本地 `169.254.0.0/16`、CGNAT `100.64.0.0/10`、未指定 `0.0.0.0/8`、广播/多播/文档/基准测试（`198.18.0.0/15` 等）与保留段；
    - IPv6：回环 `::1`、未指定 `::`、ULA `fc00::/7`、链路本地 `fe80::/10`、多播 `ff00::/8`、文档 `2001:db8::/32`，以及映射为上述 IPv4 的 `::ffff:0:0/96`；
  - `Cloudflare R2` 预设的 `account_id` 仅允许 16..=64 位 ASCII 字母数字（及连字符），自动拼装 `https://<account_id>.r2.cloudflarestorage.com`，默认 region 为 `auto`，默认开启 path-style；
  - `bucket` 仅允许符合 S3 命名规则的字符（3..=63 位小写字母、数字、点、连字符，首尾为字母或数字，不含 `..`）；`prefix` 禁止 `..`、控制字符、反斜杠与前导 `/`，非空时自动规范为以 `/` 结尾。
- **凭据与隐私保护**：
  - `MailboxCredentials` 中的 `access_key_id` 与 `secret_access_key` 使用 `zeroize::Zeroizing<String>` 持有，自定义 `Debug` 输出 `<redacted>`，drop 时擦除内存；
  - 凭据仅存系统钥匙串，绝不写入 `settings.json`、`orava.db` 或 `oplog`；
  - 日志与错误消息绝不打印剪贴板原文、Bucket 内对象明文、Authorization 头或任何密钥片段。

### 3. 端到端加密与云端对象布局

#### 3.1 HKDF-SHA256 子密钥派生

复用已配对设备组共享的 256-bit `GroupKey`，以固定域名盐值 `SALT = b"orava:mailbox:hkdf:v1"` 执行 HKDF-SHA256，派生 4 把相互独立的 32 字节输出：

| 派生项 | HKDF Info | 长度 / 编码 | 用途 |
| --- | --- | --- | --- |
| `group_id` | `b"orava:mailbox:group-id:v1"` | 32 字节 → 64 位小写 hex | 云端对象根命名空间目录名，隐藏设备组拓扑 |
| `ops_key` | `b"orava:mailbox:ops-key:v1"` | 32 字节 AES-256 密钥 | 加密 `heads/*.json.enc` 与 `ops/*/*.bin` |
| `blobs_key` | `b"orava:mailbox:blobs-key:v1"` | 32 字节 AES-256 + BLAKE3 keyed hash 密钥 | 加密 `blobs/*.bin` 及派生 `blob_key` |
| `cfg_key` | `b"orava:mailbox:cfg-key:v1"` | 32 字节 AES-256 密钥 | 加密 `orava-cfg/1` 的 `MailboxConfigEnvelope` |

`blob_key = hex(blake3::keyed_hash(blobs_key, content_hash.as_bytes()))`（64 位小写 hex），避免向对象存储暴露已知内容的明文 `content_hash`。

#### 3.2 密文封装格式（`AES-256-GCM`）

所有云端密文与配置信封采用统一二进制帧格式：

```text
+------------------+------------------+-----------------------------+
| Magic + Version  | Nonce            | AES-256-GCM Ciphertext+Tag  |
| 5 bytes: ORMB\x01| 12 bytes random  | N + 16 bytes                |
+------------------+------------------+-----------------------------+
```

- 每次加密从操作系统 CSPRNG（`ring::rand::SystemRandom`）生成全新 12 字节随机 nonce；
- AAD（附加认证数据）严格绑定对象的逻辑路径或用途标识，防止云端被篡改替换对象位置或重放跨设备对象：
  - Head 对象：`orava:v1:head:{group_id}/{device_id}`
  - Ops 批次：`orava:v1:ops:{group_id}/{device_id}/{seq_from:012}-{seq_to:012}`
  - Blob 对象：`orava:v1:blob:{group_id}/{blob_key}`
  - 探针对象：`orava:v1:probe:{group_id}/{probe_id}`
  - 配置信封：`orava:v1:cfg:{group_id}:{config_hlc}`
- 解密认证失败（含 `GroupKey` 不一致或密文/路径篡改）统一映射为 `MailboxError::CryptoMismatch`。

#### 3.3 云端对象路径布局

设规范化后的前缀为 `{prefix}`（空串或以 `/` 结尾，如 `orava/`）：

- `{prefix}{group_id}/heads/{device_id}.json.enc`：单台设备的加密头索引（JSON 明文再 AES-256-GCM 加密），结构：
  ```json
  {
    "version": 1,
    "deviceId": "<64-hex>",
    "latestSeq": 128,
    "minRetainedSeq": 1,
    "updatedAtMs": 1766123456789,
    "batches": [
      { "seqFrom": 1, "seqTo": 64, "createdAtMs": 1766100000000, "sizeBytes": 12480 },
      { "seqFrom": 65, "seqTo": 128, "createdAtMs": 1766123456789, "sizeBytes": 9320 }
    ]
  }
  ```
- `{prefix}{group_id}/ops/{device_id}/{seq_from:012}-{seq_to:012}.bin`：加密的 `OpsBatchPayload`（`postcard` 编码的 `Vec<OpEnvelope>`，按 `seq` 严格升序连续，每批 `<= 64` 条、`<= 128 KiB`）。
- `{prefix}{group_id}/blobs/{blob_key}.bin`：加密的原始 Blob 字节流。
- `{prefix}{group_id}/probes/{random_hex}.bin`：连接测试探针临时对象，验证通过后立即删除。

### 4. 严格 3 步原子投放、大图解耦与拉取收敛

#### 4.1 持久化推送游标

- 在 SQLite `settings` 表持久化两个键：
  - `mailbox_pushed_seq_v1`：当前目标信箱下本机已完整投递的最大 `seq`（十进制无符号整数）；
  - `mailbox_target_fp_v1`：当前信箱目标指纹 `blake3(endpoint | bucket | prefix | group_id | local_device_id)`（不含任何密钥）。
- 若用户更换 Bucket、Prefix 或轮换 `GroupKey`，目标指纹变化时自动将 `mailbox_pushed_seq` 归零重推，绝不会把旧 Bucket 的进度套用到新 Bucket。

#### 4.2 推送流程（`push_pending`）

1. 仅读取本机原创（`origin == local_id`）且 `seq > mailbox_pushed_seq` 的 `oplog`，按 `MAX_OPS_BATCH_COUNT = 64`、`MAX_OPS_BATCH_BYTES = 128 KiB` 分批；
2. 拉取或初始化本机云端 `heads/{local_id}.json.enc`（首轮若不存在视为空 head；若解密失败返回 `CryptoMismatch` 熔断）；
3. 对每一批 `ops` 严格按 **3 步顺序** 执行：
   - **① 上传缺失小图 Blobs**：扫描该批 `Op::ClipAdded` 中引用的 `FormatManifest::Blob`，跳过体积超过 `auto_fetch_blob_max_bytes`（为 `0` 时跳过所有大对象）或本地已淘汰缺失的 Blob；先 `head_object` 去重，不存在则加密并 `put_object`（超时 `60s`）。**大图解耦**：若某张图片超时、超限或读取失败，仅记 `tracing::warn!` 与统计 `deferred_blobs`，**绝不中断**本批 `ops` 投递；
   - **② 上传加密 Ops 批次**：序列化并加密写入 `ops/{local_id}/{seq_from:012}-{seq_to:012}.bin`（超时 `30s`）；若失败直接返回错误，不更新 head、不推进游标，下次从同一 `seq` 重试；
   - **③ 更新加密 Head**：合并该批元信息进 `batches` 并更新 `latest_seq = seq_to`，加密覆盖 `heads/{local_id}.json.enc`（超时 `30s`）；若失败直接返回错误，不推进游标，下次重试幂等覆盖 ops 与 head；
4. 仅当以上 3 步全部成功后，持久化推进本地 `mailbox_pushed_seq = seq_to`。

#### 4.3 拉取与收敛流程（`pull_remote`）

1. `list_prefix("{prefix}{group_id}/heads/")` 发现所有设备的 head 文件（自动处理 `ContinuationToken` 分页）；
2. 过滤设备：
   - 跳过本机 `local_id`；
   - 查询本地 `devices` 表，仅拉取 `trusted == true && sync_mode.allows_recv()` 的设备（未信任或设为仅发送/关闭的设备直接跳过）；
3. 下载并解密目标设备的 `heads/{peer_id}.json.enc`；
4. 读取本地 `version_vector()` 中该 `peer_id` 已应用的 `local_seq`：
   - 若 `head.latest_seq <= local_seq` 则跳过；
   - 找出所有 `batch.seq_to > local_seq` 的批次并按 `(seq_from, seq_to)` 升序排序（若 `head.batches` 未覆盖到 `latest_seq`，回退 `list_prefix("ops/{peer_id}/")` 补齐批次清单）；
5. 逐批下载、解密、解码 `OpEnvelope`：
   - 校验每条 `env.origin == peer_id` 且 `env.seq` 处于 `[seq_from, seq_to]` 范围内；
   - 校验信任与成员 Op 签名（与 `orava-sync` 一致）；
   - 调用现有 `Store::apply_remote_op_capped` 幂等落库，将 `sort_hlc` 封顶在当前本机时钟避免快钟插队，并推进本地 `HlcClock`；
   - 批次中断网时，已成功落库的批次已推进本地 `version_vector()`，下次从断点继续，零重复、零丢失；
6. **自动补拉缺失小图**：拉取完 `ops` 后，若 `auto_fetch_blob_max_bytes > 0`，查询 `Store::missing_blobs`，跳过超限图片，对其余缺失图片尝试从云端 `blobs/{blob_key}.bin` 下载、解密并 `Store::put_blob` 校验哈希落盘（单张 404 或超时记告警并跳过，不阻断其他记录）；
7. **按需回退拉取（`fetch_blob_by_hash`）**：用户查看或粘贴 `present = 0` 的大图片时，第 2 棒宿主先尝试 P2P `orava-blob/1`，对端离线或失败时调用 `MailboxEngine::fetch_blob_by_hash(hash)` 从 R2 补拉落盘并刷新预览。

### 5. 5 层弱网容错、退避、熔断与过期清理

| 层级 | 机制 | 规格参数 / 行为 |
| --- | --- | --- |
| 第 1 层：分层超时 | `reqwest` 建连与单请求超时 | 建连 `10s`；小对象（head / ops / list / probe / delete）`30s`；大对象（blob put/get）`60s`；保留环境/系统代理支持 |
| 第 2 层：单飞互斥 | `tokio::sync::Mutex` single-flight | 连续复制或轮询重叠时合并/跳过并发同步，杜绝上传风暴 |
| 第 3 层：指数退避 | `BackoffState` 有界阶梯 | 临时网络错误 / 超时 / `5xx` / `429` 按 **`15s → 45s → 2m (120s) → 5m (300s) → 15m (900s)`** 退避；手动「立即同步」、系统唤醒或网络恢复立即清零退避 |
| 第 4 层：硬错误熔断 | `error.is_fatal_circuit_breaker()` | `401 / 403`（`AuthFailed`）、`404`（`BucketNotFound`）、`CryptoMismatch`（组密钥不匹配）立刻置 `circuit_broken = true` 并停止自动重试，直到用户修改配置或再次通过连接测试 |
| 第 5 层：过期清理 | `prune_expired(now_ms)` | 保留时长默认 `30` 天（可选 `7 / 30 / 90` 天）；定期扫描本机 `heads/{local_id}.json.enc` 中 `created_at_ms + retention_days < now_ms` 的旧 `ops` 批次（至少保留最新批次不清空 `latest_seq`），先删除旧 `ops` 对象再更新 `min_retained_seq` 与 `batches` 写回本机 head；**绝不删除其他设备目录与本机 SQLite 历史** |

### 6. 带 4 条硬保护的 P2P 加密配置同步（路线 A，第 2 棒接入）

为兼顾「免重复手填」与「安全可控」，采用独立 ALPN **`orava-cfg/1`** 在已配对可信设备间点对点同步信箱配置，**不改动 `orava-sync/1` 与 `oplog`**，100% 兼容 `v0.1.2` 设备，且凭据绝不进入 `oplog`：

- 载荷封装：`MailboxConfigEnvelope`（由 `orava-mailbox` 提供 `seal_config_envelope` / `open_config_envelope`），内含非敏感 `MailboxConfig` + `MailboxCredentials` + `config_hlc: Hlc` + `sender: DeviceId` + `enabled: bool`，整体以 `cfg_key` 做 AES-256-GCM 加密，AAD 绑定 `group_id` 与 `config_hlc`；
- 冲突裁决：按 `config_hlc` 做 LWW 比较（同 HLC 比较 `sender` 字节序），仅接受来自已信任设备且 `config_hlc` 严格更新的有效载荷，接收后先做公网 HTTPS 校验再原子写入本机钥匙串与设置。

**4 条硬保护（不可妥协）：**

1. **先测通再同步**：仅满足公网 HTTPS 约束、且通过「测试连接（`PUT → GET → 校验 → DELETE` 探针）」的配置，才允许递增 `mailbox_config_hlc` 并经 `orava-cfg/1` 推送给已配对可信设备；
2. **最小权限引导**：设置页在填写 R2 / S3 凭据区域显著提示「请在 Cloudflare R2 后台创建**仅限单个专用 Bucket 读写（Object Read & Write）权限**的最小权限 API Token，切勿使用全局 Account Admin Token」；
3. **单机退出开关**：提供「将信箱配置同步到已配对设备」（`mailboxSyncConfig`，默认开启）；关闭后本机既不向外推送也不接收远端配置覆盖，可独立运行或独立关闭信箱；
4. **移除设备轮换提醒**：当用户移除一台已配对设备时，若 `mailboxEverSyncedConfig == true`（本机曾启用过配置同步），界面必须明确弹出提醒，提示用户立即前往 R2 / S3 控制台吊销并轮换旧 API Token。

### 7. 配置项、钥匙串、IPC 命令与错误码契约（第 2 棒接口真源）

#### 7.1 `AppSettings` 新增字段（均带 `#[serde(default)]` 兼容旧 JSON）

| 字段名（camelCase） | 类型 | 允许值 / 约束 | 默认值 | 说明 |
| --- | --- | --- | --- | --- |
| `mailboxEnabled` | `bool` | `true` / `false` | `false` | 是否启用离线加密信箱 |
| `mailboxProvider` | `string` 枚举 | `'r2'` \| `'custom_s3'` | `'r2'` | 后端预设类型 |
| `mailboxAccountId` | `Option<string>` | R2 模式下 16..=64 位字母数字/连字符 | `null` | Cloudflare R2 Account ID |
| `mailboxEndpoint` | `Option<string>` | 公网 `https://` URL，≤ 256 字符 | `null` | 自定义 S3 端点（R2 自动派生） |
| `mailboxRegion` | `string` | 非空 ASCII，≤ 64 字符 | `'auto'` | S3 签名区域（R2 默认 `'auto'`） |
| `mailboxBucket` | `Option<string>` | 3..=63 位合法 Bucket 名 | `null` | 目标 Bucket 名称 |
| `mailboxPrefix` | `string` | 合法相对前缀，≤ 128 字符，禁止 `..` | `'orava/'` | 对象路径前缀 |
| `mailboxPathStyle` | `bool` | `true` / `false` | `true` | 是否使用 Path-Style URL |
| `mailboxRetentionDays` | `u16` | `7` \| `30` \| `90` | `30` | 云端本机 `ops` 批次保留天数 |
| `mailboxPollIntervalSecs` | `u32` | `30` \| `60` \| `180` \| `300` | `60` | 后台轮询拉取间隔（秒） |
| `mailboxSyncConfig` | `bool` | `true` / `false` | `true` | 是否经 `orava-cfg/1` 与已配对设备同步配置 |
| `mailboxConfigHlc` | `Option<i64>` | 合法 HLC 整数 | `null` | 最近一次通过测通并生效的配置版本 HLC |
| `mailboxEverSyncedConfig` | `bool` | `true` / `false` | `false` | 是否曾同步过信箱配置（控制移除设备时的轮换提醒） |

#### 7.2 系统钥匙串条目名

沿用 `app/src-tauri/src/secrets.rs` 既有服务名隔离（正式版 `io.github.xinqisong.orava` / 开发版 `io.github.xinqisong.orava.dev`）：

| Keyring Account 名称 | 存储内容 | 说明 |
| --- | --- | --- |
| `mailbox_s3_credentials_v1` | JSON `{"accessKeyId":"...","secretAccessKey":"..."}` | 单条原子读写，避免 AK 与 SK 半更新不一致；读取后立即装入 `Zeroizing<String>`，清除配置时删除条目 |

#### 7.3 IPC Commands（第 2 棒新增）

| Command 名 | 入参 | 返回 DTO | 核心行为 |
| --- | --- | --- | --- |
| `mailbox_test_connection` | `MailboxConfigInput`（含可选新凭据，未改时复用钥匙串已有凭据） | `MailboxTestResultDto { ok, latencyMs, errorCode }` | 校验公网 HTTPS 与字段合法性，执行 `PUT → GET → 校验 → DELETE` 探针并返回耗时；不持久化配置 |
| `mailbox_save_config` | `MailboxSaveInput`（配置 + 可选新凭据 + 是否启用） | `MailboxStatusDto` | 启用且配置/凭据变更时强制先通过探针测试；通过后原子更新钥匙串与 `AppSettings`，重置熔断/退避，递增 `mailboxConfigHlc`，若 `mailboxSyncConfig` 开启则标记 `mailboxEverSyncedConfig = true` 并广播 `orava-cfg/1` |
| `mailbox_sync_now` | 无 | `MailboxSyncSummaryDto { pushedOps, pulledOps, uploadedBlobs, downloadedBlobs, deferredBlobs, prunedBatches }` | 重置退避并立即执行一次单飞 `push_pending + pull_remote`（若当前处于熔断态则先返回对应错误码提示修复配置） |
| `mailbox_status` | 无 | `MailboxStatusDto { enabled, configured, state, pendingOpsCount, lastSyncMs, lastPushMs, lastPullMs, lastErrorCode, nextRetryMs, circuitBroken }` | 返回实时信箱状态机视图（`disabled` / `idle` / `syncing` / `backoff` / `circuit_broken`）与待上传条数 |

#### 7.4 错误码映射表

| `MailboxError` 变体 | IPC 稳定 `errorCode` | 触发熔断 | 前端提示语义 |
| --- | --- | --- | --- |
| `InvalidConfig(_)` | `mailbox_invalid_config` | 否（保存前拦） | 配置不合法（非公网 HTTPS / Bucket 或前缀格式错误） |
| `AuthFailed` | `mailbox_auth_failed` | **是** | 凭据无效或 Bucket 权限不足（HTTP 401 / 403），请检查 API Token |
| `BucketNotFound` | `mailbox_bucket_not_found` | **是** | Bucket 不存在或 Endpoint/Region 不匹配（HTTP 404） |
| `CryptoMismatch` | `mailbox_group_key_mismatch` | **是** | 设备组密钥不匹配或云端密文损坏，请确认两台设备已正确配对 |
| `RateLimited` | `mailbox_rate_limited` | 否（指数退避） | 请求过于频繁（HTTP 429），已自动退避等待重试 |
| `ServerError` | `mailbox_server_error` | 否（指数退避） | 对象存储服务端临时异常（HTTP 5xx），已自动退避重试 |
| `Timeout` | `mailbox_timeout` | 否（指数退避） | 连接或传输超时，请检查网络或代理设置 |
| `NetworkTransient` | `mailbox_network_error` | 否（指数退避） | 网络暂时不可达，恢复后自动重试 |
| `Storage(_)` | `mailbox_storage_error` | 否 | 本地数据库或 Blob 读写失败 |
| `Codec(_)` / `Xml(_)` | `mailbox_protocol_error` | 否 | 远端响应或数据格式解析失败 |

## Testing Decisions

本规格坚持「只测核心契约与故障边界，不依赖真实公网 S3 服务」：

- **密码学与信封边界（`crates/orava-mailbox` 单元测试）**：
  - `GroupKey` 派生 4 把子密钥确定性且域隔离，不同 `GroupKey` 产出不同 `group_id` 与子密钥；
  - `AES-256-GCM` 加密解密往返一致；篡改密文任意字节、篡改 AAD（如换对象路径）或使用错误 `GroupKey` 均返回 `CryptoMismatch`；
  - `blob_key` 与明文 `content_hash` 不同且不含其十六进制子串；
  - `MailboxConfigEnvelope` 加密解密往返一致，错误 `GroupKey` 或篡改 `config_hlc` 拒绝。
- **S3 SigV4 与安全校验（`crates/orava-mailbox` 单元测试）**：
  - AWS 官方 SigV4 测试向量校验（CanonicalRequest / StringToSign / Signature 逐字节一致）；
  - `ListObjectsV2` XML 解析与 `IsTruncated` + `NextContinuationToken` 多页分页合并；
  - 公网 HTTPS 校验：覆盖合法 R2 / 自定义 S3 URL 放行，以及 `http://`、`localhost`、`127.0.0.1`、`10.x`、`172.16.x`、`192.168.x`、`169.254.x`、`[::1]`、`[fc00::1]`、`[fe80::1]`、`[::ffff:127.0.0.1]`、`user:pass@host` 全部拒绝。
- **双设备离线互通与故障注入集成测试（基于内存 `FakeObjectStore`）**：
  - **离线端到端互通**：设备 A 离线推送多条文字与图片 → 设备 B 拉取还原完整文本、元数据与图片 → 随后模拟与 P2P 共享同一 `Store` 验证版本向量与 `content_hash` 零重复；
  - **严格 3 步原子性**：注入「Blob 上传成功但 Ops 失败」「Ops 成功但 Head 更新失败」，断言本地 `mailbox_pushed_seq` 绝不推进，恢复后重试完整收敛；
  - **大图解耦**：注入 Blob 超时或超 `auto_fetch_blob_max_bytes`，断言纯文字与元数据仍正常送达并推进游标，读取方保留 `present = 0`，后续调用 `fetch_blob_by_hash` 成功补拉；
  - **断点续拉**：拉取多批中途断网，已落库批次不重复应用，恢复后无缝拉完剩余批次；
  - **熔断与退避**：`401/403`、`404`、`CryptoMismatch` 立即熔断停止自动重试；`500/429/Timeout` 严格按 `15s → 45s → 2m → 5m → 15m` 推进退避且手动重置归零；
  - **过期清理安全边界**：超过 `retention_days` 的本机旧 `ops` 批次被清理并更新 `min_retained_seq`，其他设备云端目录、本机最新批次以及本机 SQLite 历史均完好无损。

## Out of Scope

- **WebDAV 后端实现**：本阶段仅通过 `MailboxObjectStore` trait 预留抽象接缝，不实现 WebDAV HTTP/PROPFIND 客户端。
- **官方托管云信箱与账号体系**：不引入账号登录、订阅计费或官方托管对象存储服务。
- **云端 Blob 跨设备全局垃圾回收**：多设备同时在线/离线时间差复杂，首版仅按保留天数清理本设备云端旧 `ops` 批次，避免误删仍在被他机引用的加密 Blob（用户可在 R2 Bucket Lifecycle Rule 中按需配置对象生命周期兜底）。
- **组密钥自动轮换后重新加密历史云端数据**：移除设备时已通过旋转本机 `GroupKey` 隔离新 `group_id` 并提示轮换 R2 Token；历史 Bucket 数据清理交由生命周期或用户手动清理。

## Further Notes

- 第 1 棒交付本规格文档、核心 crate `crates/orava-mailbox`、`crates/orava-store` 轻量单源游标查询，以及完整单元与故障注入测试；
- 第 2 棒将严格依据本规格第 6、7 节接入 `app/src-tauri`、`crates/orava-net`（`orava-cfg/1`）与 `app/src` 设置界面；
- 第 3 棒将依据本规格作为唯一真源执行 `/code-review` 双轴评审，并在合并前同步更新 `docs/sync-design.md`、`docs/code-architecture.md`、`docs/architecture.md` 与双语 README。
