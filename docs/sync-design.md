# Orava · 跨设备同步详细设计

> 原则：本地优先、P2P、端到端加密、无账号 ｜ v0.1 · 2026-12-10 ｜ 整体架构见 [architecture.md](./architecture.md)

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
| `orava-mailbox` | `Transport` 的 WebDAV/S3 实现（第三阶段） | sync（trait） |
| `orava-platform` | 各平台的剪贴板监听、写回、回贴 | core |
| `app`（Tauri） | 组装各模块，向前端暴露命令和事件 | 全部 |

同步引擎不认识 iroh，只认识 `Transport`。这样测试时可以换成内存传输，离线信箱也能当作一个"慢速对端"接进来。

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

### 2.2 表结构

```sql
-- 设备与信任
CREATE TABLE devices (
  device_id   BLOB PRIMARY KEY,        -- Ed25519 公钥（= iroh NodeId）
  name        TEXT, platform TEXT,
  trusted     INTEGER NOT NULL,        -- 1=已配对
  sync_mode   TEXT DEFAULT 'both',     -- both | send | recv | off
  added_by    BLOB, added_hlc INTEGER, -- 添加者及最近一次成员变更时间（含删除，同时间删除优先）
  last_seen   INTEGER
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
  sort_hlc      INTEGER NOT NULL       -- 本地派生列，不同步：= max(created_hlc, touched 的 hlc)，列表按它倒序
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

### 3.1 扫码配对（主流程）

1. 设备 A 生成一次性配对邀请，展示为二维码：`{node_id, relay_url, secret(128bit), expires(5min)}`。
2. 设备 B 扫码，用 ALPN `orava-pair/1` 连接 A。QUIC 层已经用 A 的公钥认证了 A。
3. 双方用 `secret` 做 HMAC 挑战应答，证明 B 确实看到了二维码。
4. 交换设备信息。A 把**设备组密钥**（256bit，第一台设备生成）在加密通道内发给 B。
5. A 写一条签名的 `DeviceAdded(B)` Op。它会随同步传到组内其他设备，所以 B 只需配对一次，就会被所有设备信任。

### 3.2 数字码配对（无摄像头时）

6 位数字码的熵太低，不能直接拿来当密钥，要用 **SPAKE2**（Rust 的 `spake2` crate）。它把低熵口令变成高熵会话密钥，攻击者只有一次在线猜测的机会。

### 3.3 移除设备

写一条 `DeviceRemoved` Op，同时**轮换设备组密钥**，把新密钥只发给剩下的设备，保证被移除的设备读不到之后的信箱数据。

## 4. 同步协议

### 4.1 消息（ALPN `orava-sync/1`，postcard 编码，长度前缀分帧）

| 消息 | 字段 | 说明 |
| --- | --- | --- |
| `Hello` | device_id, proto_ver, vv, caps | 双方连上后各发一次 |
| `Ops` | Vec\<Op\>（每批 ≤256 条或 ≤1MB） | 补发缺失的 Op |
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
| 文本 / HTML / RTF < 64KB | 内联在 `ClipAdded` 里，随 Op 立即到达 |
| 缩略图（来源设备生成，≤ 32KB WebP） | 内联，保证卡片能立刻显示 |
| 原图 / 文件 < 5MB 且非计费网络 | 收到 Op 后后台自动拉取 |
| 更大的内容或计费网络 | 只同步清单，用户点开或粘贴时按需拉取，显示进度 |

用 iroh-blobs 按 blake3 哈希传输：可以**从任何拥有该哈希的设备拉取**，支持断点续传，传完后校验哈希。

## 6. 写回系统剪贴板与防回环

- **默认只进历史**：远端内容出现在列表里，但不覆盖本机剪贴板。
- **可选"通用剪贴板"模式**：远端内容在 N 秒内（默认 30 秒）到达时，自动写入本机剪贴板，体验类似 Apple 的通用剪贴板。
- **防回环**：写回前把 `content_hash` 放进一个"远端来源 LRU"（TTL 10 秒）。监听器捕获到变化时，先算哈希，命中就跳过，不产生新 Op。
- 入库时按 `content_hash` 去重作为第二道保险。两台设备几乎同时复制同一段内容，也只会留下一条。

## 7. 离线信箱（第三阶段，可选）

解决 P2P 的固有短板：两台设备必须同时在线。信箱只是另一个 `Transport` 实现，复用同一套 Op 格式。

```text
/{group_id}/ops/{device_id}/{seq_from}-{seq_to}.bin   -- 一批 Op，XChaCha20-Poly1305 加密
/{group_id}/blobs/{blob_id}.bin                       -- blob 加密后存储（文件名不用内容哈希，避免泄露）
/{group_id}/heads/{device_id}.json.enc                -- 各设备最新 seq，方便快速判断有没有新数据
```

- 加密密钥来自设备组密钥，用 HKDF 按用途派生出 ops / blobs 两把子密钥；每个文件使用随机 nonce。
- 服务端（WebDAV / S3 / 官方托管）只能看到密文和文件大小。
- 读取方列出 `ops/` 下各设备超出自己版本向量的文件，拉回来解密后照常 `apply`。

## 8. 连接状态机（每个对端一个）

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
  Backoff --> Connecting: 1s → 2s → … → 5min，或发现对端 / 有新 Op
```

- 局域网发现到对端、或者本地产生新 Op 时，立即从 Backoff 跳回 Connecting。
- 握手和追差量共用 30 秒超时。
- Live 状态保持长连接，每 30 秒发送 Ping，10 秒未收到 Pong 则重连。
- UI 上每台设备显示：在线（直连 / 中继）、同步中、离线（上次在线时间）。

## 9. 安全与隐私

| 威胁 | 对策 |
| --- | --- |
| 中继或网络窃听 | QUIC/TLS 1.3 端到端加密，中继只转发密文 |
| 陌生设备接入 | 只接受可信列表里的公钥；配对需要扫码秘钥或 SPAKE2 |
| 恶意 HTML（XSS、追踪像素） | 入库时用 `ammonia` 清洗；预览放在沙箱 iframe 里，CSP 禁止脚本和远程资源 |
| 敏感内容外泄 | 识别密码管理器的标记（macOS ConcealedType、Windows 的排除监控格式）→ 不入库、不同步；支持按来源应用设置黑名单 |
| 设备丢失 | 在其他设备上移除它 → 轮换组密钥；本地数据库可选用 SQLCipher 加密 |
| 伪造成员变更 | `DeviceAdded/Removed` 必须由已信任设备签名 |

## 10. 测试策略

- **收敛性属性测试**：用 `proptest` 随机生成 N 台设备、随机操作序列、随机网络分区，断言所有设备最终数据库一致。
- **内存传输模拟**：用 `Transport` 的内存实现模拟延迟、丢包、乱序、断线重连。
- **防回环测试**：两台设备都开"通用剪贴板"模式，复制一次后，断言不会产生额外的 Op。
- **真机矩阵**：同局域网、跨 NAT（4G 热点）、只能走中继、休眠唤醒。

## 附：分阶段交付

| 阶段 | 内容 |
| --- | --- |
| P1 | 操作日志 + 版本向量、扫码配对、局域网同步文本 / HTML / 图片、防回环、设备管理界面 |
| P2 | 跨网络（打洞 + 中继；中继方案待定，见 [decisions.md 第 8 条](./decisions.md)）、blob 按需拉取、数字码配对、墓碑回收 |
| P3 | 离线加密信箱（WebDAV / S3 / 官方托管）、移动端 |

待确认：iroh 当前版本的接口稳定性，开工前需要核实；postcard 也可以换成 CBOR，取舍是体积与跨语言调试的便利性。
