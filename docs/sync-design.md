# Orava · 跨设备同步详细设计

> 原则：本地优先、P2P、端到端加密、无账号 ｜ v0.2 · 2026-12-17 ｜ 整体架构见 [architecture.md](./architecture.md)

```mermaid
flowchart LR
  subgraph A["设备 A"]
    MA["剪贴板监听"] --> SA["SQLite 本地库"]
    SA <--> EA["同步引擎"]
  end
  subgraph B["设备 B"]
    EB["同步引擎"] <--> SB["SQLite 本地库"]
  end
  EA <-- "① 局域网直连 QUIC" --> EB
  EA <-. "② 跨网络：打洞，失败走中继（只转发密文）" .-> R["中继服务器（可自建）"]
  R <-.-> EB
  EA -. "③ 离线信箱（可选）" .-> W[("WebDAV / S3 存加密数据")]
  W -.-> EB
```

## 1. 模块划分

| crate | 职责 | 依赖 |
| --- | --- | --- |
| `orava-core` | 领域模型：Clip / Format / Device / Op、HLC 时钟、ID 生成；纯逻辑，无 IO | — |
| `orava-store` | SQLite schema、迁移、操作日志、版本向量查询、内容寻址的 Blob 目录、搜索（FTS5 + nucleo） | core |
| `orava-sync` | 同步引擎：握手、差量计算、批量发送、实时推送、应用远端 Op、防回环；**定义 `Transport` trait，网络只通过它访问** | core, store |
| `orava-net` | `Transport` 的 iroh 实现：Endpoint、局域网发现、中继、配对协议、blob 传输 | sync（trait） |
| `orava-mailbox` | 离线加密信箱引擎（已落地 Cloudflare R2 / 自定义 S3），定义 `MailboxObjectStore` 端口 trait（预留 WebDAV 扩展） | core, store, sync |
| `orava-platform` | 各平台的剪贴板监听、写回、回贴 | core |
| `app`（Tauri） | 组装各模块，向前端暴露命令和事件 | 全部 |

`orava-sync` 不认识 iroh，只认识 `Transport`，测试时可直接替换为内存传输；离线加密信箱则由独立 crate `orava-mailbox` 通过 `MailboxObjectStore` 对象存储端口实现，复用同一套 `OpEnvelope` 与 `Store` 的 `(origin, seq)` 版本向量及去重语义，避免把对象存储硬塞进面向长连接流的 `Transport`。

```rust
trait Transport: Send + Sync {
    async fn connect(&self, peer: DeviceId) -> Result<Box<dyn Session>>;
    async fn accept(&self) -> Result<(DeviceId, Box<dyn Session>)>;
    async fn fetch_blob(&self, peer: DeviceId, hash: Hash) -> Result<BlobReader>;
}
trait Session {
    async fn send(&mut self, m: Msg) -> Result<()>;
    async fn recv(&mut self) -> Result<Msg>;
}
```

## 2. 数据模型

### 2.1 核心思想：操作日志 + 版本向量

- 所有会同步的变化都写成一条 **Op**，追加进 `oplog`，主键是 `(origin_device, seq)`。`seq` 由产生它的设备单调递增。
- 本机拥有的进度 = 每个来源设备的最大 seq，也就是**版本向量**，例如 `{A:120, B:87, C:5}`。
- 两台设备交换版本向量，就能精确知道彼此缺哪些 Op。Op 会被**转发传递**：A 和 C 从没直连过，也能通过 B 最终收敛。
- 剪贴记录本体不可变，可变字段用 **LWW 寄存器**（HLC 时间戳大的胜出，相同时比较 device_id），不需要上完整的 CRDT。
- 再次复制已有内容时，不新增记录，而是写一条 `MetaSet{touched}`，让它在所有设备上都排到最前面（decisions.md 第 11 条）。

**本地提交与时钟**（兼容 v0.1.3）

- 捕获、截图、置顶、删除、P2P 和离线信箱共用一个 HLC。接收已验证的远端事件后 observe，再次 tick 严格更大。超前超过 60 秒的版本不推进本机时钟，启动时同样过滤。远端原始版本保留用于 LWW，本地排序限制在接收时刻。极端超前的元数据在时钟追上前仍可能胜出。
- SQLite 单写事务先决定新增或 touched，按相同的 `(hlc, device)` 严格比较更新元数据。同步开启时，在事务内按 `origin_device` 用复合主键查 `MAX(seq) + 1`，把实际序号写进信封与 oplog。追加无需构造全库版本向量。编码、写入或提交失败一起回滚，重试不跳号。提交后才广播并唤醒信箱，截图等待提交完成。长连接在握手查询差量前订阅本机广播，覆盖最后一批 Ops 与进入 Live 之间的提交。重叠事件按来源和序号幂等应用。
- 无同步上下文、关闭同步期间、备份恢复记录及其后续操作、LWW 未胜出的本地操作不追加。恢复同步后可接收对端积压事件，关闭期间的本机变更不会自动补发。

### 2.2 表结构

```sql
-- 设备与信任
CREATE TABLE devices (
  device_id           BLOB PRIMARY KEY,        -- Ed25519 公钥（= iroh NodeId）
  name                TEXT, platform TEXT,
  trusted             INTEGER NOT NULL,        -- 1=已配对
  sync_mode           TEXT DEFAULT 'both',     -- both | send | recv | off
  added_by            BLOB, added_hlc INTEGER, -- 添加者及最近一次成员变更时间（含删除，同时间删除优先）
  last_seen           INTEGER,
  -- 以下三列由迁移 0006 新增，仅本地使用，不写入 oplog，不跨设备同步
  last_direct_addrs   TEXT NOT NULL DEFAULT '[]', -- 最近连接成功时学到的直连地址 JSON 数组
  last_relay_url      TEXT,                       -- 最近连接成功时学到的中继地址
  manual_direct_addrs TEXT NOT NULL DEFAULT '[]'  -- 用户手动填写的固定直连地址 JSON 数组
);

-- 剪贴记录（不可变头部）
CREATE TABLE clips (
  id            BLOB PRIMARY KEY,      -- UUIDv7
  content_hash  BLOB NOT NULL,         -- blake3(规范化后的主格式)
  origin_device BLOB NOT NULL,
  created_hlc   INTEGER NOT NULL,
  kind          TEXT NOT NULL,         -- text | html | rtf | image | files | color | link
  preview_text  TEXT,                  -- 截断的纯文本，用于列表和搜索
  source_app    TEXT,
  total_size    INTEGER,
  sort_hlc      INTEGER NOT NULL       -- 本地派生列，不同步：远端入库/合并/touched 时按本机当前时钟封顶防未来时间插队，列表按它倒序
);
CREATE INDEX clips_hash ON clips(content_hash);
CREATE INDEX clips_sort ON clips(sort_hlc DESC);

-- 一条记录的多种格式（text/plain、text/html、image/png ...）
CREATE TABLE clip_formats (
  clip_id   BLOB, mime TEXT,
  inline    BLOB,                      -- 小于 64KB 时内联
  blob_hash BLOB,                      -- 否则引用 blobs
  size      INTEGER,
  PRIMARY KEY (clip_id, mime)
);

-- 内容寻址的大对象
CREATE TABLE blobs (
  hash BLOB PRIMARY KEY, size INTEGER,
  present INTEGER NOT NULL,            -- 0=只知道哈希，还没拉取
  refcount INTEGER NOT NULL
);

-- 可变元数据：LWW 寄存器
CREATE TABLE clip_meta (
  clip_id BLOB, field TEXT,            -- pinned | deleted | touched | tags | title | board
  value   BLOB, hlc INTEGER, device BLOB,
  PRIMARY KEY (clip_id, field)
);

-- 操作日志（自己产生的 + 收到的）
CREATE TABLE oplog (
  origin_device BLOB, seq INTEGER,
  hlc INTEGER, op BLOB,                -- postcard 编码的 Op
  PRIMARY KEY (origin_device, seq)
);

-- 全文检索（中文子串）
CREATE VIRTUAL TABLE clips_fts USING fts5(preview_text, content='clips', tokenize='trigram');
```

### 2.3 Op 定义

```rust
enum Op {
    ClipAdded     { header: ClipHeader, formats: Vec<FormatManifest> }, // 小内容内联，大内容只带哈希
    MetaSet       { clip_id: Uuid, field: MetaField, value: Bytes },  // 置顶 / 删除 / 最后使用时间 / 标签 ...
    DeviceAdded   { device: DeviceInfo, sig: Signature },             // 成员变更，由已信任设备签名
    DeviceRemoved { device_id: DeviceId, sig: Signature },
}
```

**两种"删除"要分开：**

- **用户删除** → 产生 `MetaSet{deleted=true}`（墓碑），会同步到所有设备。
- **本地淘汰**（超出"保留 1000 条 / 30 天"）→ 只删本地数据，**不产生 Op**，其他设备不受影响。
- 墓碑超过 30 天、且所有设备都已确认后，再做压缩回收。

## 3. 配对与信任

### 3.1 邀请码 / 扫码配对（已落地主流程）

1. 设备 A 生成一次性配对邀请（可复制文本或扫码）：`{node_id, name, platform, direct_addrs, relay_url, secret(128bit), expires(5min)}`。邀请会附带邀请方当前的候选直连地址与中继地址，方便局域网直连或跨网接入。
2. 设备 B 解析邀请，用 ALPN `orava-pair/1` 连接 A。QUIC 层已经用 A 的公钥认证了 A。
3. 双方用 `secret` 做 HMAC 挑战应答，证明 B 确实拿到了邀请。加入方遇到校验或连接错误时，会区分明确原因（邀请已过期、邀请已失效、验证失败、仅直连模式下直连不可达、连接超时等）；邀请方在连续 5 次校验失败后才会作废当前邀请，避免偶发误触或单次输错就失效。
4. 交换设备信息。A 把**设备组密钥**（256bit，第一台设备生成）在加密通道内发给 B。
5. A 写一条签名的 `DeviceAdded(B)` Op。它会随同步传到组内其他设备，所以 B 只需配对一次，就会被所有设备信任。

### 3.2 数字码配对（后续规划 / 待实现）

6 位数字码的熵太低，不能直接拿来当密钥，计划后续使用 **SPAKE2**（Rust 的 `spake2` crate）把低熵口令变成高熵会话密钥，攻击者只有一次在线猜测的机会。该方式目前尚未实现。

### 3.3 移除设备

1. 在发起移除的设备上，将目标设备标记为不受信任，并签名写入一条 `DeviceRemoved` Op。
2. 若目标设备当前在线，先尽最大努力将 `DeviceRemoved` 发送给对端（最多等待 250 ms），随后立即断开其同步会话，并立即关闭与该设备复用的 `orava-blob/1`（`BLOB_ALPN`）通道，同时禁止后续再对其发起 blob 拨号，直到重新配对恢复信任。
3. 成员变更按 HLC LWW 处理（同一时间戳下删除优先）。在追差量（catchup）重放阶段，若收到针对本机的历史 `DeviceRemoved`，会先延迟到本轮追差量全部处理完毕后再统一裁决，避免两台设备存在时钟偏差时，刚重新配对就被历史删除记录误杀。
4. 握手差量发送时自动排除已被撤销（`devices.trusted = 0`）设备名下的历史 Op（仅保留受信任设备签发的 `DeviceRemoved` 及受信任设备的新 Op），避免旧设备历史 Op 在每次重连时循环重发；若该设备日后重新配对恢复为 `trusted = 1`，会自动恢复同步。
5. **设备组密钥轮换**：移除设备时已在本机生成新的 256-bit `GroupKey` 并写入系统钥匙串，同步重建离线加密信箱密码学上下文（派生新 `group_id` 隔离旧目录）；若本机曾同步过离线信箱配置（`mailboxEverSyncedConfig = true`），界面会在移除确认步骤明确提醒前往 R2 / S3 控制台吊销并轮换旧 API Token。

## 4. 同步协议

### 4.1 消息（ALPN `orava-sync/1`，postcard 编码，长度前缀分帧）

| 消息 | 字段 | 说明 |
| --- | --- | --- |
| `Hello` | device_id, proto_ver, vv, caps | 双方连上后各发一次 |
| `Ops` | Vec\<Op\>（每批 ≤64 条或 ≤128 KiB） | 补发缺失的 Op（排除已撤销设备来源，走 `(origin_device, seq)` 主键索引） |
| `Ack` | vv | 告知对方我现在的进度，用于墓碑回收判断 |
| `Push` | Op | 实时模式下的新 Op |
| `Ping` / `Pong` | — | 保活，30 秒一次 |

### 4.2 一次会话

QUIC 连接（公钥认证）→ 检查是否在可信列表 → 交换 Hello(vv) → 各自计算对方缺的 Op → 分批发送 Ops → Ack → 进入实时 Push

### 4.3 应用远端 Op（幂等）

```text
fn apply(op, origin, seq):
    if oplog.contains(origin, seq): return            // 已有，幂等跳过
    if !trusted(origin) && !op.is_signed_member_op(): reject
    tx {
        oplog.insert(origin, seq, op)
        match op {
            ClipAdded  => if clips.by_hash(hash) 已存在: 合并为同一条（去重）
                          else: 插入 clips / formats；blob 标记 present=0
            MetaSet    => if op.hlc > meta.hlc (相同则比 device_id): 覆盖
            DeviceAdded/Removed => 校验签名者已受信任后更新 devices
        }
    }
    hlc.observe(op.hlc)                                 // 推进本地混合逻辑时钟
    emit_to_ui(ClipChanged)
```

要求 Op 按 `(origin, seq)` 顺序应用：收到的 seq 不连续就先缓存，等缺口补齐再应用，这样版本向量才不会出现空洞。

## 5. 大内容（图片 / 文件）

| 内容 | 策略 |
| --- | --- |
| 文本 / HTML / RTF < 64 KB | 内联在 `ClipAdded` 里，随 Op 立即到达 |
| 缩略图（来源设备生成，≤ 32 KB WebP） | 内联，保证卡片能立刻显示 |
| 图片 / 大对象 ≤ 自动拉取上限 | 收到 Op 后后台自动拉取；默认上限 **16 MB**，可在设置中选择 `仅手动(0) / 5 / 16 / 32 MB` 并热生效 |
| 超过上限或设为仅手动 | 只同步清单，用户在预览或复制时按需拉取 |

- **传输通道（`orava-blob/1`）**：当前不引入重型 `iroh-blobs`，而是使用自定义 ALPN `orava-blob/1`（`BLOB_ALPN`）。每个已信任设备复用一条 QUIC 连接，单连接入站最多允许 **4 路并发流**；若复用连接静默半断，自动摘除旧连接引用并重拨；单帧上限 **64 MiB**，收齐数据后校验 blake3 哈希无误再原子落盘。
- **拉取优先级与孤儿图过滤**：缺图队列自动排除已墓碑删除记录与已撤销设备（`trusted = 0`）的孤儿图，按关联活跃记录的 `MAX(sort_hlc) DESC, hash ASC` 从新到旧优先拉取，保证最新截图最先可用。
- **失败重试与界面刷新**：对端明确返回 `BlobNotFound`（如已被对端本地淘汰）时直接跳过，不计入失败重试；遇到网络错误或超时时，按 `5s → 15s → 45s → 120s` 的退避阶梯最多重试 **4 轮**。Blob 落盘后，引擎发出 `BlobArrived` 事件，经 `app` 转发为 `clip_blob_arrived` 自动刷新受影响的卡片预览。

## 6. 写回系统剪贴板与防回环

- **默认只进历史**：远端内容出现在列表里，但不覆盖本机剪贴板。
- **可选"通用剪贴板"模式**：远端内容在时间窗内到达时，自动写入本机剪贴板，体验类似 Apple 的通用剪贴板。时间窗可在设置中配置为 **`15 / 30 / 60` 秒**（默认 **30 秒**），判定采用本机当前时间与远端 `created_hlc` 的双向差值（`abs_diff`），避免快钟设备发来的超前记录绕过时间窗误写本机剪贴板。
- **大图片同样支持通用剪贴板**：大于 64 KB 的远端图片在 `orava-blob/1` 后台拉取落盘后，若仍在配置的时间窗内，同样会触发自动写回系统剪贴板（待写回队列上限 8 条，防内存无界增长）。
- **防回环**：写回前把 `content_hash`（以及实际写回格式的主哈希）放进"远端来源 LRU"（`EchoGuard`，TTL 10 秒）。监听器捕获到变化时先算哈希，命中就跳过，不产生新 Op。
- 入库时按 `content_hash` 去重作为第二道保险。两台设备几乎同时复制同一段内容，也只会留下一条。

## 7. 离线加密信箱（Cloudflare R2 / S3 兼容，已实现）

解决 P2P 的固有短板：两台设备必须同时在线。核心逻辑位于 `crates/orava-mailbox`，通过 `MailboxObjectStore` trait 抽象对象存储（首版实现纯 Rust AWS SigV4 `S3ObjectStore`，启用系统/环境代理支持并在 DNS 解析层拒绝非公网 IP 防 DNS rebinding；为后续 WebDAV 预留扩展接缝），复用同一套 `OpEnvelope` 与 `Store::apply_trusted_remote_op_capped`（在 SQLite 单写线程内二次复核来源信任与接收权限），与 P2P 共享 `(origin, seq)` 版本向量和 `content_hash` 去重。

```text
{prefix}{group_id}/heads/{device_id}.json.enc          -- 单设备加密头索引（AES-256-GCM）
{prefix}{group_id}/ops/{device_id}/{from}-{to}.bin     -- 加密 Op 批次（≤64 条 / ≤128 KiB）
{prefix}{group_id}/blobs/{blob_key}.bin                -- 加密 Blob（blob_key = keyed_blake3(blobs_key, content_hash)）
{prefix}{group_id}/probes/{random_hex}.bin             -- 连接探针临时对象（验证后立即删除）
```

- **密钥派生、端到端加密与云端可见边界**：以已配对设备共享的 256-bit `GroupKey` 经 HKDF-SHA256 派生 `group_id`、`ops_key`、`blobs_key`、`cfg_key` 4 把域隔离密钥；所有密文采用统一帧头 `ORMB\x01` + 12 字节随机 nonce + `AES-256-GCM`（AAD 绑定逻辑路径或用途）。云端无法读取剪贴板明文、来源应用、真实 `content_hash`（由 `keyed-BLAKE3` 隐藏）或设备组拓扑；但对象存储服务端仍可见密文与对象体积、对象数量、对象路径中的 `device_id` 与批次序号范围，以及各对象的上传时间戳与同步活跃频次。
- **严格 3 步原子投放与大图解耦**：本机有新剪贴变化时 3 秒防抖触发，按「① 上传缺失小图 → ② 上传加密 ops 批次 → ③ 更新加密 head → 持久化游标 `mailbox_pushed_seq_v1`」顺序执行（目标指纹与游标以单事务成对读写，更换 Bucket / Prefix 或轮换 `GroupKey` 时自动归零重推）。临时超时的小图不阻塞文字投递，并进入有界延迟补传队列在后续同步周期自动重试；超过 `autoFetchImageMaxMb`（或设为仅手动 `0`）的大图不会自动上传至云端信箱也不阻塞文字。预览或粘贴缺失图片时优先走 P2P `orava-blob/1`，无在线对端或失败时自动回退调用 `MailboxEngine::fetch_blob_by_hash` 从信箱补拉（适用于云端已存在该附件的场景）。
- **5 层弱网容错**：分层超时（建连 10s / 小对象 30s / 大对象 60s）、单飞互斥、临时错误指数退避（`15s → 45s → 2m → 5m → 15m`，网络恢复、系统唤醒或手动「立即同步」清退避但不解除硬错误熔断）、硬错误立即熔断（`401/403`、`404`、组密钥不匹配）以及本机过期批次定期清理（默认 30 天，可选 `7 / 30 / 90` 天，仅清理连续过期前缀并始终保留最新批次，绝不删他机目录与本机历史）。
- **带 4 条硬保护的 `orava-cfg/1` 配置同步与旧版兼容**：独立于 `orava-sync/1` 与 `oplog`，与 `v0.1.2` 旧版节点 100% 兼容（旧版节点对未知 ALPN `orava-cfg/1` 返回不支持并被静默忽略，仅不支持自动接收信箱配置，既有 P2P 同步完全不受影响）。凭据仅存系统钥匙串 `mailbox_s3_credentials_v1` 绝不写盘或进 `oplog`；配置版本 `mailboxConfigHlc` 在 JSON/IPC 中以十进制字符串传递（兼容数字与字符串反序列化）以避免 JS 53 位精度截断，通用 `settings_patch` 在共享写锁内只合并传入的白名单字段（省略保留、可空字段传 null 清空），拒绝信箱字段，不能绕过探针与 `expectedConfigHlc` 乐观锁覆写配置。4 条硬保护：① 强制公网 HTTPS 且先通过 `PUT → GET → 校验 → DELETE` 探针才允许保存与推送；② 界面显著提示创建单 Bucket 最小权限 API Token；③ 单机 `mailboxSyncConfig` 开关可随时独立退出同步；④ 移除设备时先落盘轮换新 `GroupKey` 并退役重建旧信箱引擎，若曾同步过配置则强制提醒吊销并轮换云端 API Token。详细规格见 [2026-12-19-s3-offline-mailbox.md](./specs/2026-12-19-s3-offline-mailbox.md)。

## 8. 连接与传输（每个对端一个状态机）

```mermaid
stateDiagram-v2
  [*] --> Idle
  Idle --> Connecting: 发现对端 / 有新 Op
  Connecting --> Handshaking
  Handshaking --> CatchingUp
  CatchingUp --> Live
  Connecting --> Backoff: 出错
  Handshaking --> Backoff: 出错或超时
  CatchingUp --> Backoff: 出错或超时
  Live --> Backoff: 出错
  Backoff --> Connecting: 1s → 2s → … → 300s，或发现对端 / 有新 Op
```

- **端口与连接策略**：
  - 默认固定绑定 UDP 端口 **`41842`**（端口被占用时自动退避到随机可用端口），也支持在设置里修改或改为自动分配；
  - 提供三档连接策略：**自动**（优先直连，失败走默认 n0 中继）、**自建中继**（优先直连，失败走用户填写的 `https://` `iroh-relay` 地址）、**仅直连**（禁用中继，只通过局域网发现或手填直连地址连接）；
  - 支持**局域网 UDP 组播发现**（可在设置中开关），并监听本机网络地址变化，连接成功后将学到的直连/中继地址写入本地 `devices` 表缓存；直连地址检查（`usable_direct`）自动过滤 `198.18.0.0/15`（RFC 2544 / Clash Meta FakeIP & TUN）与链路本地地址（`169.254.0.0/16`、`fe80::/10`），保留 Tailscale `100.64.0.0/10`、常规局域网私有地址、公网地址与 ULA IPv6。
- **独立拨号与退避**：每台已信任设备独立维护拨号任务与指数退避（`1s → 2s → 4s → 8s → 16s → 32s → 60s → 120s → 300s`）。局域网发现对端、网络变化、系统唤醒或本地产生新 Op 时，立即清零退避并跳回 Connecting。
- **双端同时建连裁决**：若两台设备同时向对方发起连接，按 `DeviceId` 字节序裁决——`local_id < peer_id` 的一侧优先保留出站会话，另一侧主动让位，避免重复长连接互相挤掉。
- **超时与心跳**：握手和追差量对每次收发单独套用 **30 秒**单步空闲超时，持续按批传输大量历史时不会误杀，而挂起对端仍在 30 秒内超时；Live 状态保持长连接且**无空闲自动断连**，每 **30 秒**发送一次 Ping，**10 秒**未收到 Pong 判定超时并重连。
- UI 上每台设备显示：在线（直连 / 中继）、同步中、离线（上次在线时间）。

## 9. 安全与隐私

| 威胁 | 对策 |
| --- | --- |
| 中继或网络窃听 | QUIC/TLS 1.3 端到端加密，中继只转发密文 |
| 陌生设备接入 | 只接受可信列表里的公钥；配对需要一次性邀请秘钥（SPAKE2 数字码为后续规划） |
| 恶意 HTML（XSS、追踪像素） | 入库时用 `ammonia` 清洗；预览放在沙箱 iframe 里，CSP 禁止脚本和远程资源 |
| 敏感内容外泄 | 识别密码管理器的标记（macOS ConcealedType、Windows 的排除监控格式）→ 不入库、不同步；支持按来源应用设置黑名单 |
| 设备丢失 | 在其他设备上移除它 → 先落盘轮换新 `GroupKey` 并退役重建信箱引擎，广播 `DeviceRemoved`、立即断连并封禁 blob 通道；若曾同步信箱配置则强制提示轮换云端 API Token（本地 SQLCipher 加密为后续规划） |
| 伪造成员变更 | `DeviceAdded/Removed` 必须由已信任设备签名 |

## 10. 测试策略

- **收敛性属性测试**：用 `proptest` 随机生成 N 台设备、随机操作序列、随机网络分区，断言所有设备最终数据库一致。
- **内存传输模拟**：用 `Transport` 的内存实现模拟延迟、丢包、乱序、断线重连。
- **防回环测试**：两台设备都开"通用剪贴板"模式，复制一次后，断言不会产生额外的 Op。
- **真机矩阵**：同局域网、跨 NAT（4G 热点）、只能走中继、休眠唤醒。

## 附：分阶段交付与后续规划

| 阶段 | 状态 | 内容 |
| --- | --- | --- |
| P1 | 已落地 | 操作日志 + 版本向量、邀请配对、局域网发现与同步文本 / HTML / 图片、防回环、设备管理界面 |
| P2 | 已落地 | 基于 `iroh` 1.7 的跨网打洞与可控中继（自动 / 自建中继 / 仅直连，见 [decisions.md 第 12 条](./decisions.md)）、自定义 `orava-blob/1` 复用通道与按需/自动拉取（见 [decisions.md 第 15 条](./decisions.md)） |
| P3（部分已落地） | 进行中 | 离线加密信箱（Cloudflare R2 / 自定义公网 HTTPS S3 兼容存储）、`orava-cfg/1` 加密配置同步与移除设备后的本机 `GroupKey` 轮换均已落地；后续规划包含 WebDAV 后端扩展、移动端、SPAKE2 6 位数字码配对、本地 SQLCipher 加密与墓碑压缩回收 |
