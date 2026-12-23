# Orava · 关键决策记录

记录项目立项阶段做出的关键决策和理由。新的重大决策追加在后面，已有的决策不要改写，被推翻时新增一条并注明"取代第 N 条"。

## 1. 产品定位：Windows / Linux 上的 Paste（2026-12-10）

市场调研结论：剪贴板赛道成熟，但没有一款产品同时做到跨平台、低占用、高性能、高颜值。

| 竞品 | 平台 / 技术 | 许可 | 强项 | 短板 |
| --- | --- | --- | --- | --- |
| Paste | macOS / iOS，Swift | 闭源，订阅 $29.99/年 | 颜值标杆，底部卡片式界面 | 只支持苹果设备 |
| Maccy | macOS，Swift | MIT（约 2.3 万星） | 极简、轻 | 只支持 Mac，功能少 |
| Ditto | Windows，C++ | GPL-3.0 | 极轻 | 只支持 Windows，界面老旧 |
| CopyQ | 三平台，C++/Qt | GPL-3.0（约 1.3 万星） | 功能最强、可脚本化 | 界面偏工程化 |
| EcoPaste | 三平台，Tauri | Apache-2.0（约 7.7k 星） | 最接近我们的定位 | WebView 占用、Linux 体验 |
| CrossPaste | 三平台 + 移动端，Kotlin/JVM | AGPL-3.0 | P2P 加密同步 | JVM 占用高 |

空位：Paste 级颜值 + 接近原生的低占用 + 三平台一致的体验 + 本地优先。

## 2. 技术栈：Tauri 2 + Rust 核心 + React 19（2026-12-10）

- 选型原则：只看项目需要，不考虑团队已有技能。
- 曾考虑 **GPUI + gpui-component**（原生 GPU 渲染，占用最低），**因为不能原样渲染 HTML 富文本而否决**。富文本预览是长期目标。当前只保存原格式并展示文本摘要，前端没有 HTML 资源入口。`ammonia` 清洗与沙箱预览仍在规划中。
- GPUI 内嵌 WebView 的方案还是实验性的：原生视图会盖住 GPUI 的弹层，纯 Wayland 下也有问题，所以不可行。
- Electron 和 JVM（Compose Multiplatform）与"低占用"目标冲突，排除。
- 前端选 React 19 + shadcn（Base UI）+ Tailwind v4 + motion + zustand。比较过 Svelte 和 Solid，它们更轻，但在这个规模的应用里只省几 MB；shadcn 生态和参考 Kettu 的设计体系对"高颜值"更重要。
- 预期空闲内存 40–60MB（估算值，M0 阶段要在三个平台上实测验证）。

## 3. 界面设计体系参考 Kettu（2026-12-10）

学习 [Kettu](https://github.com/KettuAI/Kettu) 的设计方法：单一 `tokens.css`、lint 禁止颜色字面量、每类需求只用一个库、每个状态都设计、可变字体随包。Kettu 是 AGPL-3.0，**只借鉴思路，不复制代码**。

## 4. 同步：本地优先 + P2P + 端到端加密（2026-12-10）

传输层用 iroh（QUIC、按公钥连接、打洞 + 中继）；数据模型用操作日志 + 版本向量 + LWW；可选离线信箱已支持 S3 / R2。详见 [sync-design.md](./sync-design.md)。

## 5. 项目命名：Kopio（2026-12-10）

Kopio 是芬兰语的"复制"，和 Kettu（芬兰语"狐狸"）是同一种命名思路。crates.io 上包名未被占用，GitHub 上没有同名的剪贴板项目。商标、域名、应用商店重名尚未核查。

## 6. 规范语言（2026-12-10）

代码、标识符、提交信息、PR 用英文；代码注释、文档、中文界面文案用中文。

## 7. 许可证：AGPL-3.0（2026-12-10）

- 选 AGPL-3.0 而不是 GPL-3.0：Kopio 以后会有自己写的服务端（离线信箱、官方托管同步、账号与计费），AGPL 的网络条款要求别人修改后以网络服务形式提供时必须公开源码，能保护这个收费点。
- 好处：可以合法复用 GPL-3.0 / AGPL-3.0 的代码（CopyQ、Ditto、CrossPaste、Kettu），以及 MIT / Apache-2.0 的代码（EcoPaste、Maccy 等），前提是保留版权声明并注明来源。
- 代价：部分公司禁止使用 AGPL 代码；Mac App Store 上架受限；以后想做闭源版或卖商业授权，需要拥有全部代码的版权。
- **待定**：外部贡献政策，二选一：签 CLA（贡献者许可协议），或者像 Kettu 那样只接受 issue、不接受外部代码。在接受第一个外部 PR 之前必须定下来。

## 8. 中继服务：待定（2026-12-10）

- Kettu 的中继是他们自己运营的服务，并且要用 Kettu 账号登录，**不能用**；Kettu 仓库里也只有客户端代码，没有中继服务端代码。
- 候选方案：用 iroh 官方开源的 `iroh-relay`（MIT / Apache-2.0）。开发阶段用 n0 的免费公共中继（只允许开发和测试，有限速，官方不建议用于生产）；正式发布时自建至少两个地区的节点，或者使用 n0 的付费托管中继。
- 现在不用定：P1 只做局域网同步，用不到中继。最晚在 P2 开工前决定。
- 因为中继直接用 `iroh-relay`、不是我们写的代码，所以 AGPL 管不到它，AGPL 保护的只是我们自己写的服务端。

## 9. M0 依赖审批（2026-12-10）

- M0 依赖清单整体批准，清单和理由见首次提交后的讨论（Rust：tauri 及热键、单实例插件、specta / tauri-specta、rusqlite bundled、blake3、uuid、clipboard-rs、windows / objc2 / x11rb、tracing 等；npm：React 19、Base UI、Hugeicons、motion、zustand、react-virtual、i18next、Inter 字体，以及 lint / 格式化等开发依赖）。
- `kopio-core` 的"不依赖其他 crate"指不依赖其他 workspace crate；允许少量纯逻辑的外部库：`thiserror`、`uuid`、`blake3`、`serde`。
- 接受 `tauri-specta` 的 RC 版本，正式版发布后升级。
- 读连接池、迁移（`PRAGMA user_version`）、HLC 自己实现，不引入额外的库。
- 图片缩略图推迟到 M1：M0 只把图片存成 blob，卡片上显示占位；WebP 编码库到时和 `fast_image_resize` 一起审批。
- 开工前先完成界面设计（高颜值是核心卖点），设计定稿后再写代码。

## 10. 项目改名：Orava（2026-12-11，取代第 5 条）

- 新名字 **Orava** 是芬兰语的"松鼠"，产品名和吉祥物同名。原名 Kopio（"复制"）太直白，和松鼠吉祥物也没有关联。
- 核查结果：crates.io、npm 上 `orava` 未被占用；GitHub 上没有同名的剪贴板项目，同名仓库都在 1 星以内。
- **已知风险，接受**：ORAVA 是斯洛伐克的一个消费电子和家电品牌，在中东欧经营，注册的商标类别包括第 9 类（含计算机软件）。以后在欧洲正式发行、上架应用商店或注册商标前，要先查 EUIPO / WIPO 商标库，必要时咨询律师。另外，搜索"Orava"时排在前面的是斯洛伐克的奥拉瓦地区和这个电器品牌，推广时用"Orava clipboard"这样的组合词。
- 改动范围：crate 前缀 `kopio-*` → `orava-*`，自定义协议 `kopio://` → `orava://`，开发版数据目录 `Kopio Dev` → `Orava Dev`，GitHub 仓库改为 `xinqisong/orava`。
- 第 1–9 条正文按规定保留原文，其中的 Kopio / `kopio-*` 一律对应现在的 Orava / `orava-*`。

## 11. 模块边界调整（2026-12-11）

详见 [code-architecture.md](./code-architecture.md)。

- **只在真的会变的地方抽 trait**：一个接口有两个以上实现（含测试替身）才定义 trait。P2P 的 `Transport` 由 iroh 与内存测试实现提供。离线信箱独立使用 `MailboxObjectStore`，由 S3 / R2 和内存测试替身实现。
- **存储和搜索不定义端口**：取消 architecture.md 初稿里的 `ClipRepo` / `BlobStore` / `SearchIndex`，`orava-store` 直接提供具体的 `Store` 类型；测试用临时目录里的真实 SQLite。
- **`orava-search` 并入 `orava-store`**：预览文本和来源应用先做字节候选预过滤，再用 SQLite `LIKE` 匹配，共用存储读连接池。FTS5 trigram + `nucleo` 尚未启用。
- **"最后使用时间"作为可同步的可变字段**：再次复制已有内容时写 `clip_meta` 的 `touched` 字段（LWW，产生 `MetaSet` Op），多台设备上的排序一致；`clips` 表加本地派生列 `sort_hlc` 供分页查询走索引，不同步。

## 12. 同步连接策略与默认固定端口（2026-12-17，取代第 8 条）

- **三档连接策略**：同步传输层基于 `iroh` 1.7 提供三档可选策略——**自动**（优先直连，打洞失败时走 n0 默认公共中继）、**自建中继**（优先直连，失败时走用户配置的 `https://` `iroh-relay` 地址，并提供内置连通性测试）、**仅直连**（禁用中继，仅通过局域网发现或手填固定直连地址连接）。这样普通用户开箱即用，对隐私或跨境延迟敏感的用户可自行部署 `iroh-relay` 或纯内网直连。
- **默认固定 UDP 端口 `41842`**：默认尝试绑定 UDP `41842`，方便家庭路由端口映射或企业内网防火墙放行；当端口被占用（例如正式版与开发版同时运行）时自动退避到系统分配的随机端口，不阻塞启动。用户也可在高级网络设置中修改端口或改为自动分配。

## 13. 液态玻璃动效改为实验室默认关闭的可选开关（2026-12-17）

- **优先低占用与流畅度**：WebGL2 离屏折射与高光会增加显存占用、首屏初始化开销及部分核显设备上的渲染波动。为了让 Orava 严格守住空闲内存与热键响应预算，正式版与开发版默认均关闭 `liquidGlassEffect`，启动时不加载 WebGL 引擎，界面直接走轻量纯 CSS 样式。
- **实验室实时开关**：用户可在「设置 → 实验室」随时开启或关闭液态玻璃动效，开关控件本身始终用纯 CSS 绘制，避免受渲染器状态影响。光学与颜色调参滑块仅在开发版（`Orava Dev`）显示，正式版隐藏。

## 14. 统一正式发版身份与 main/dev 双主线开发流程（2026-12-17）

- **统一正式发版身份**：Windows 手动构建与标签发版统一使用稳定的正式版身份（`Orava` / `io.github.xinqisong.orava`），取消临时 Preview / Sync Test 身份，确保覆盖升级时历史记录、设置与钥匙串凭据连贯保留。本地 `pnpm tauri dev` 仍使用独立的 `Orava Dev` 数据目录与身份隔离。
- **main / dev 双主线开发流程**：`main` 仅作为正式发版基线；`dev` 作为日常开发集成主线。新功能与修复从 `dev` 拉取临时分支开发，完成验收并同步更新文档后合入 `dev`，合入后立即删除临时分支并清理对应的 git worktree。发版时将 `dev` 合并到 `main` 并打 `vX.Y.Z` 标签，随后同步对齐 `dev`；若 `main` 有紧急热修，则同时合回 `main` 与 `dev`。

## 15. 大附件采用自定义 orava-blob/1 复用通道（2026-12-17）

- **不引入重型 `iroh-blobs`**：Orava 的大附件主要是剪贴板原图与单条大对象，不需要完整的 BLAKE3 校验树与外部 blob 存储服务。引入 `iroh-blobs` 会显著增加依赖体积、后台任务复杂度与内存占用。
- **自定义 `orava-blob/1` ALPN**：复用现有 `iroh` 端点新增 `orava-blob/1`（`BLOB_ALPN`），每台已信任设备复用一条 QUIC 连接，单连接入站限制最多 4 路并发流、单帧上限 64 MiB，并在静默半断时自动摘除旧连接重拨，接收完成后校验 blake3 哈希再原子落盘。设备被移除时立即关闭并封禁该设备的 blob 复用通道。

## 16. 全面切换为纯 Rust + GPUI 原生架构与独立 NSIS 打包（2026-12-23，取代第 2 条与第 13 条）

- **告别 WebView2 内存天花板**：Tauri 2 + WebView2 在 Windows 上存在多进程常驻开销（常驻易超 150–200 MB），即便销毁辅助窗口也难以逼近原生低占用目标。经过 GPUI M1–M3 实机验证，纯 Rust + `gpui` / `gpui-component` 原生 GPU 渲染可在完整覆盖主面板、悬浮红松鼠与抽屉、截图编辑与钉图、独立设置窗、加密备份、P2P 同步与 S3/R2 离线加密信箱的前提下显著降低空闲内存与呼出延迟。
- **彻底移除旧 Tauri/React `app/`（`v0.1.6`）**：全仓收敛为纯 Rust 7-crate workspace（`orava-core`、`orava-gpui`、`orava-store`、`orava-platform`、`orava-sync`、`orava-net`、`orava-mailbox`），移除 `app/` 与 Node/pnpm 依赖链，消除双前端维护成本与 WebGL 液态玻璃负担；富文本仍保存原格式供回写并在界面展示纯文本摘要。
- **纯 Rust + NSIS 无缝升级**：新增 `packaging/windows/orava.nsi` 直接打包 `Orava.exe` 为 `Orava_<version>_x64-setup.exe`，沿用 `%APPDATA%\Orava`、`io.github.xinqisong.orava`、`$LOCALAPPDATA\Orava` 与 `HKCU\...\Uninstall\Orava`，确保 `v0.1.5` 用户一键静默升级零丢数据、零重配对。

