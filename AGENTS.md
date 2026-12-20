# 开发规范（AGENTS.md）

本文件是项目开发规范的**唯一来源**，人和编码 Agent 都遵守它。`CLAUDE.md` 只引用本文件，修改请改这里。

> 部分原则参考了 [Kettu](https://github.com/KettuAI/Kettu) 的 AGENTS.md / CONTRIBUTING.md，并按本项目的技术栈（Tauri 2 + Rust + React）改写。只借鉴规范思路，没有复制其代码（Kettu 为 AGPL-3.0）。

## 项目

**Orava**（芬兰语"松鼠"，同时是项目吉祥物）：一款跨平台（Windows / macOS / Linux）、低占用、高性能、高颜值的剪贴板管理器，支持富文本的纯文本摘要和跨设备端到端加密同步。

- 架构总览：[docs/architecture.md](./docs/architecture.md)
- 同步设计：[docs/sync-design.md](./docs/sync-design.md)
- 代码架构与模块接口：[docs/code-architecture.md](./docs/code-architecture.md)
- 界面设计：[docs/ui-design.md](./docs/ui-design.md)
- 关键决策与理由：[docs/decisions.md](./docs/decisions.md)（含市场调研结论、技术选型取舍）

## 一、工程原则

### 1. 性能（第一优先级）

剪贴板是 7×24 常驻的工具，**占用和响应速度就是产品本身**。

- **性能预算**（超出预算的改动不能合并，除非说明理由并更新预算）：

  | 指标 | 预算 |
  | --- | --- |
  | 空闲内存（主进程 + WebView） | ≤ 60 MB |
  | 空闲 CPU | ≈ 0%（不允许无意义的定时器或轮询，macOS 剪贴板轮询除外） |
  | 热键 → 面板可见 | < 100 ms |
  | 1 万条记录中搜索 | < 16 ms |
  | 文本从捕获到入库 | < 50 ms |
  | 前端首屏 JS（gzip） | ≤ 300 KB |

- **不阻塞主线程**：Tauri 主线程只处理窗口和事件。文件、数据库、网络、哈希、图片处理一律放到异步任务、`spawn_blocking` 或 rayon 线程池里。Command 默认写成 `async`。
- **WebView 只负责显示**：监听、去重、摘要生成、搜索、同步都在 Rust 里做。不要把业务逻辑放进前端。
- **大数据不走 IPC**：图片预览走 `orava://` 自定义协议。兼容路径 `orava://blob/{hash}` 仅提供获准的图片，后台整块读取后返回。禁止将文件、图片或完整 HTML 转 base64 经 Command 传输。
- **前端保持流畅**：长列表必须虚拟化；zustand 一律用窄 selector 订阅，例如 `useClipStore((s) => s.activeId)`；重模块（代码高亮等）用动态 `import()` 按需加载。
- **只对 `transform` / `opacity` 做动画**，不对会触发布局的属性做动画（展开/折叠除外），保持显示器刷新率（60 / 120 Hz）。
- **先测量再优化**：性能相关的 PR 必须附上改动前后的数据（内存、耗时、帧率）。没有测量的优化只是猜测。

### 2. 界面

- **每个状态都要设计**：加载（`Skeleton`）、空（`Empty`）、错误，以及 hover / focus / active / disabled。
- **每个界面都要检查**：亮色和暗色两套主题、小窗口和大窗口、三个平台的 WebView（WebView2 / WKWebView / WebKitGTK）。
- **只用设计变量**：颜色、圆角、尺寸、时长全部来自 `app/src/styles/tokens.css`。其他文件**禁止出现颜色字面量**和魔法数字，由 lint 强制检查；亮暗两套主题的对比度也由 lint 检查。
- **动效克制且有目的**，始终遵守系统的"减少动态效果"设置。微交互用 CSS；弹簧、布局动画、退场、手势用 Motion。
- **遵守平台习惯**：macOS 用 `Cmd`，Windows / Linux 用 `Ctrl`；窗口材质分别用 Vibrancy / Mica / 半透明。
- **字体**：界面用 Inter，代码和等宽内容用 JetBrains Mono，均以可变字体随应用打包，不依赖系统字体。**唯一例外**：中日韩文字回退到系统字体（PingFang SC / Microsoft YaHei UI / Noto Sans CJK SC），因为完整的 CJK 字体有 10 MB 以上，打包会远超包体预算。

### 3. 安全与隐私（不可协商）

剪贴板里可能有密码、密钥、隐私内容，**按最高敏感级别对待**。

- **剪贴板 HTML 一律视为不可信**：存储层保留原格式供回写，界面只显示文本摘要，禁止提供 HTML 资源或使用 `dangerouslySetInnerHTML`。未来开放富文本预览前必须落实 `ammonia` 清洗、沙箱 iframe 和严格 CSP。
- **系统标记为敏感的内容应跳过捕获与同步**。目前仅 Windows 完整支持原生敏感标记识别与自动回贴。macOS / Linux 的 `fallback` 仅提供基本监听和读写，不能依赖它过滤密码管理器内容。
- **日志、崩溃报告、错误信息中禁止出现剪贴板内容**，只记录 ID、类型、大小。
- **Tauri capability 最小化**：只开放需要的命令和插件权限。新增权限要在 PR 中说明理由。
- **不放宽 CSP**，除非在 PR 中说明理由。
- **每个 IPC 参数都视为不可信输入**，在 Rust 端校验。
- **密钥**（设备私钥、设备组密钥）只存放在系统钥匙串（keyring），不落盘明文。
- **默认不做任何遥测**；崩溃上报默认关闭，需要用户主动开启。

### 4. 复用他人代码

- **先看许可证**：MIT / BSD / ISC / Apache-2.0 的代码可以改写使用，但要保留版权和许可声明，并加一行注释写明来源 URL。
- **本项目采用 AGPL-3.0**（见 [LICENSE](./LICENSE)）。GPL-3.0 / AGPL-3.0 的代码（例如 CopyQ、Ditto、CrossPaste、Kettu）可以复用，同样要保留版权和许可声明并注明来源 URL。只允许版本 2 的 GPL（GPL-2.0-only）与本项目不兼容，不能复用。
- LGPL / MPL 或没有许可证的代码，使用前先问维护者。
- 已有维护良好的包能解决问题时，优先依赖它，而不是复制代码（同时遵守下方的依赖规则）。

## 二、技术栈

Tauri 2、Rust（stable，edition 2024）、React 19、TypeScript（strict）、Vite、Tailwind CSS v4、pnpm。

### 每类需求只用一个库

| 需求 | 选型 |
| --- | --- |
| 组件与视觉风格 | shadcn/ui（`base-nova` 风格，底层 Base UI） |
| 图标 | Hugeicons 免费图标（`@hugeicons/react`），描边统一 1.9 |
| 动画 | Motion（`motion/react`）+ tw-animate-css |
| 状态管理 | zustand，每个领域一个 store |
| 列表虚拟化 | `@tanstack/react-virtual` |
| 代码高亮 | Shiki（动态加载） |
| 国际化 | i18next + react-i18next（简体中文、英文） |
| IPC 类型 | tauri-specta（从 Rust 生成 TS 类型） |
| 剪贴板读写 | `clipboard-rs`，平台缺口由 `orava-platform` 补齐 |
| 存储 | `rusqlite`（bundled，WAL），字节候选预过滤 + `LIKE` |
| 模糊匹配 | FTS5 trigram + `nucleo`（规划，尚未启用） |
| 哈希 | `blake3` |
| HTML 清洗 | `ammonia`（规划，尚未启用） |
| 图片缩放 | `fast_image_resize` |
| P2P 传输 | `iroh` |
| 错误处理 | 库 crate 用 `thiserror`，`app` crate 用 `anyhow` |
| 日志 | `tracing` + `tracing-appender` |

**不要引入与上表重叠的库。** 确实不合适时，先开 issue 讨论。

## 三、架构规则

```text
crates/
├── orava-core/      领域模型 + 纯逻辑规则 + 平台端口 trait；不做 IO，不依赖其他 workspace crate
├── orava-store/     SQLite + Blob 目录 + 搜索（字节预过滤 + LIKE）
├── orava-platform/  windows/ 与非 Windows 通用 fallback
├── orava-sync/      同步引擎，定义 P2P 的 Transport trait
├── orava-net/       iroh 实现的 Transport
└── orava-mailbox/   独立的 MailboxObjectStore（S3 / R2，WebDAV 规划中）
app/
├── src-tauri/       组装、Command、窗口、托盘、热键、orava:// 协议
└── src/             React 前端
    ├── windows/     panel/、settings/、screenshot/、screenshot-pin/（多入口，含截图编辑窗与钉图窗）
    ├── features/    clips/、preview/、search/、devices/ ……每个领域一个目录
    ├── stores/      zustand，每个领域一个 store
    ├── components/ui/  shadcn 组件（由 shadcn CLI 管理）
    ├── lib/         cn、ipc（生成的类型）、格式化工具
    └── styles/      globals.css、tokens.css
```

- **依赖方向**：`orava-core` 不依赖其他 workspace crate；`orava-store`、`orava-platform` 只依赖 `orava-core`；`orava-sync` 依赖 core 和 store；只有 `app` 知道全部具体实现，并负责组装。
- **只在真的会变的地方抽 trait**：一个接口有两个以上实现（含测试替身）才定义 trait，例如平台端口、P2P 的 `Transport` 和信箱的 `MailboxObjectStore`。只有一个实现时直接用具体类型，测试也直接测真实实现（例如临时目录里的 SQLite）。
- **平台边界**：系统 API 只放在 `crates/orava-platform`。`app/src-tauri` 仅允许少量直接依赖 Tauri 窗口句柄或窗口构造的 `target_os` 分支，禁止借此直接调用系统 API。
- **`unsafe` 只允许出现在 `orava-platform`**，每处都要写 `// SAFETY:` 注释说明为什么安全。
- **SQLite 只有一个写连接**（单写线程），读走连接池。表结构变更必须写迁移脚本，不允许修改已发布的迁移。

### 新增一个 IPC Command

1. 在 `app/src-tauri/src/commands/<domain>.rs` 中用 `#[tauri::command] #[specta::specta]` 定义。命令名用 `domain_action` 风格的 snake_case，例如 `clips_search`。
2. 在 Rust 端校验所有参数，错误返回带类型的错误枚举，不直接返回 `String`。
3. 注册到 builder，并加入对应的 capability 文件。
4. 运行 `pnpm gen:ipc` 重新生成 `app/src/lib/ipc.ts`，前端只通过它调用，**禁止手写 `invoke('...')`**。

## 四、测试

**只测核心，测就测到位：**

- **要测的**：领域逻辑（去重、敏感策略、保留策略、HLC）；存储与迁移；搜索；同步收敛（proptest 随机网络分区）与防回环；安全边界（HTML 资源隔离、IPC 参数校验、配对、加解密）；平台适配层中解析剪贴板格式的部分；前端核心纯逻辑（如状态归约、同步配置映射、截图首帧就绪编排）可用 `node --test` 覆盖。
- **不测的**：纯 UI 样式、布局、文案、窗口外观、简单的胶水代码。
- **修 bug 先写一个会失败的测试**，再修复。
- 同步引擎通过内存实现的 `Transport` 来测试，不依赖真实网络。

## 五、完成标准（Definition of Done）

- [ ] `cargo fmt --check`、`cargo clippy --workspace -- -D warnings`、`cargo test --workspace` 通过
- [ ] `pnpm format:check`、`pnpm lint`、`pnpm typecheck` 通过
- [ ] 改动了配置、Tauri 设置或 capability 时，`pnpm tauri build` 通过
- [ ] **UI 改动**：实际运行应用，在亮色和暗色主题下看过效果，至少在改动涉及的平台上验证过
- [ ] **性能敏感的改动**：PR 中附上前后测量数据，且没有超出性能预算
- [ ] **文档同步**：涉及架构、同步协议、表结构、交互/界面结构或关键技术决策的改动，已同步更新对应的 `docs/*.md`（以及双语 README）
- [ ] 新增权限、放宽 CSP、新增依赖的，PR 中写明理由

## 六、约定

- **格式**：Rust 用 rustfmt 默认配置；前端用 Prettier（单引号、无分号、100 列）+ ESLint。不要和工具对着干。
- **导入**：前端用 `@/*` 别名，不写很深的相对路径。
- **错误处理**：非测试代码禁止 `unwrap()` / `expect()`，确定成立的不变量除外（要写注释说明）；不要吞掉错误，至少记一条 `tracing::warn!`。
- **注释**：只写代码本身表达不了的东西，例如绕过某个问题的原因、边界情况。不留注释掉的代码。
- **依赖**：新增任何 npm 包或 crate 之前，先和维护者确认；同时说明包体和内存影响。
- **开发数据隔离**：开发构建使用独立的数据目录（`Orava Dev`），不碰已安装正式版的剪贴板历史，两者可以同时运行。
- **文档**：`README.md` 与 `README.zh-CN.md` 同步修改。README 写给用户看；环境搭建和命令写在 CONTRIBUTING.md。
- **Git**：Conventional Commits 1.0.0，英文，主题用祈使句、不超过 50 个字符，正文说明"为什么"。采用 `main` / `dev` 双主线流程：`main` 仅作为正式发版基线，`dev` 为日常开发集成主线。新功能或修复从 `dev` 拉取临时分支（`<type>/<issue>-<slug>`，例如 `fix/42-paste-focus`），完成验收并同步文档后合入 `dev`，合入后立即删除临时分支并清理对应的 git worktree。发版时将 `dev` 合并到 `main` 并打 `vX.Y.Z` 标签，随后对齐 `dev`；若 `main` 有紧急热修，则同时合回 `main` 与 `dev`。PR 标题遵循同样的提交规范。
- **语言**：代码、标识符、提交信息、PR 用英文；代码注释、文档和中文界面文案用中文。

## 七、常见坑

- **输入法组合输入**：搜索框里按回车选择或粘贴时，必须忽略输入法组合状态（`event.nativeEvent.isComposing` 或 `keyCode === 229`），否则中文、日文、韩文输入会把半成品文字提交出去。
- **三个平台的 WebView 不同**：Windows 是 Chromium（WebView2），macOS 是 WebKit，Linux 是 WebKitGTK。不要使用只有 Chromium 支持的 CSS 或 API；新特性先查 Safari 的兼容性。
- **窗口背景色**：Tauri 窗口的 `backgroundColor` 必须与 `tokens.css` 中的 `--bg-app` 一致，并跟随主题切换，否则显示时会闪一下。
- **shadcn 这里基于 Base UI 而不是 Radix**：组件用 `render` prop，而不是 `asChild`。
- **macOS 拖动区域**：无边框窗口用 `data-tauri-drag-region` 标记可拖动区域，里面的可交互元素不要放进拖动区域。
- **Linux 剪贴板所有权**：X11 / Wayland 下内容由写入它的进程提供，进程退出内容就没了。写剪贴板的逻辑必须由常驻的主进程负责。
- **Wayland 限制**：全局监听依赖 data-control 协议（GNOME 支持受限），自动回贴受限。这两点都要有兜底方案和界面提示，不能静默失败。
- **防回环**：任何写入系统剪贴板的代码路径，都必须先登记"自己写入"的内容哈希，否则监听器会再次捕获，同步时会出现死循环。
- **macOS 权限（规划）**：自动回贴需要辅助功能权限。没有授权时要引导用户开启，不能静默失败。
- **三个平台同等重要**：涉及路径、进程、快捷键的代码要处理每个平台的差异；Windows 上比较路径不区分大小写。

## Agent skills

本项目采用 Matt 精简 5 件套工程工作流：**`grilling`（需求拷打） → `to-spec`（落盘正式 Spec） → 施工（可选 `tdd`） → `diagnosing-bugs`（疑难排错） → `/code-review`（Standards + Spec 双轴并行评审）**。

### Issue tracker

本项目采用 Local Markdown 模式，所有中等/复杂需求的正式 Spec 统一存放在 `docs/specs/YYYY-MM-DD-<topic>.md`（随 Git 留档，不走 GitHub Issues / triage 标签流）。See `docs/agents/issue-tracker.md`.

### Domain docs

本项目为 single-context，核心领域、架构与关键决策文档直接复用既有 `docs/*.md`（不另建重复的 `docs/adr/`）。See `docs/agents/domain.md`.
