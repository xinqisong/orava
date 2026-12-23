# Orava GPUI Milestone 3 验收与功能对齐报告

## 2026-12-22 评审修订

以下为 M3 原始交付记录。原表中“100% 对齐”属于当时的实现声明，锁屏离屏测试不足以证明桌面交互完全一致。请结合 [M2 修订](2026-12-21-gpui-milestone2.md) 与下方解锁清单验收。

- 仅主面板关闭时退出。钉图闭窗统一按窗口 ID 归还配额。3 窗 / 64 MiB 计算 PNG 和解码像素，不含 GPU 资源与瞬时工作缓冲。解码与另存均在后台执行。
- 采集等待超过 5 秒、采集失败、打开覆盖窗失败或关闭编辑器时恢复原先可见的面板和设置窗，临时菜单不重开。导出失败保留编辑器，可重试或 Esc 退出。截图与钉图使用常驻窗口写带排除标记的剪贴板，失败时不降级为普通复制。
- 零面积及完全越界的裁剪会报错。实色遮盖在预览和 PNG 中均位于已提交文字上方。捕获、截图、置顶和删除共用从隔离库恢复的 HLC。测试用临时 SQLite、内存身份与 127.0.0.1 随机 UDP 端口验证本机操作日志。
- 解锁后追加检查 Alt+F4 关闭编辑器、四种方式关钉图后重新钉满 3 张、两窗同时可见时取消截图、全屏切换与快捷键冲突回退。跨设备、真实信箱、外网更新和性能数据需要分别实测。

## 原始验收记录

- **基线 Commit**：`34a6b9ca5dbd59022c5f45a9061235a5fd56e43d`（Milestone 2：`kettu/gpui-milestone-2-2a-3a-1-1-5-gemini-4`）
- **当前分支**：`kettu/gpui-milestone-3-1-1-gemini-4-neon-high`
- **隔离原则**：延续选项 3A 绝对隔离（`%LOCALAPPDATA%\Orava GPUI Experiment`、`io.github.xinqisong.orava.gpui-exp`、UDP `41843`、热键 `Ctrl+Alt+Shift+V`、自启只读保护），零改动 `app/` 与既有 6 个 workspace crate，未引入任何新的外部 crate 依赖。
- **发布产物**：`target/release/orava-gpui.exe`（本地 release 构建产物，不随公开仓库提交）
  - 体积：**47.69 MB**（`50,010,624` bytes）
  - SHA-256：`15101F2B0F5D54051BEE574BA62571C858775616A7F4BA727CEB74702D0A2570`

> **锁屏环境说明（重要）**：本次交付施工与验证期间目标主机处于 Windows 锁屏状态（`LockWorkStation`），安全桌面导致 `BitBlt` 抓取真实桌面画面受限，因此**锁屏期间未执行真机桌面目视截屏**。所有几何、窗口候选命中、3px 实线边框参数、矢量/马赛克/中文文字离屏 PNG 合成、防回环入库、钉图上限/内存预算与居中列表/极简耳片逻辑均已通过高覆盖率 Rust 单元与离屏合成测试验透；文末附明早解锁后的真机目视核验清单。

---

## 一、新增与改造模块总览

| 模块 | 职责 |
| --- | --- |
| `crates/orava-gpui/src/screenshot/mod.rs` | 截图会话编排：记录原前台窗口提示、采集前自动隐藏并移出主面板与开启中的设置窗、调用 `orava_platform::screenshot::capture_cursor_monitor` 冻结画面、枚举可见窗口候选矩形、零 PNG 重编码构造 GPUI `RenderImage`、打开全屏置顶无边框覆盖窗、关闭后自动恢复窗口并释放帧内存 |
| `crates/orava-gpui/src/screenshot/geometry.rs` | 选区几何与布局算法（对齐 `captureGeometry.ts` 与 `tokens.css`）：`CAPTURE_FRAME_STROKE = 3.0`（3px 实线 `#f1824c`）、自由拖框/Shift 正方形、8 向控制柄缩放与最小边长保护、选区平移与 Shift 轴锁、方向键 1px 微调、窗口候选 Z 序命中与跨屏裁剪、工具条 `place_dock` 自动翻转（下/上/侧/内底）、尺寸角标避让与放大镜定位 |
| `crates/orava-gpui/src/screenshot/model.rs` | 编辑器数据模型：10 种工具（移动/矩形/椭圆/箭头/画笔/实线/虚线/马赛克/实色遮盖/文字）、6 色预设（`tokens.css`）、线宽/马赛克块/字号滑条边界、96 条标注上限与 2048 点画笔抽稀、撤销/重做历史栈、中英双语字典 |
| `crates/orava-gpui/src/screenshot/render.rs` | 纯 Rust + 离屏 GDI 合成引擎：32bpp BGRA BMP 解码、抗锯齿 SDF 线段/矩形/椭圆/箭头/实线/虚线/画笔栅格化、原图坐标网格锚定马赛克、离屏 GDI（`Microsoft YaHei UI`）中英文抗锯齿文字合成、最终遍不透明实色遮盖、合法 PNG 编码与 `11×11` 放大镜像素采样 |
| `crates/orava-gpui/src/screenshot/editor.rs` | 全屏置顶 GPUI 编辑覆盖窗：悬停实时切换 3px 实线窗口候选框、单击确认/拖框重选、8 向控制柄、`W × H px` 角标、实时像素放大镜与坐标/Hex 色值、毛玻璃浮动工具条（含中文 IME 内联文字输入）、钉图/另存为 PNG/取消/完成并复制 |
| `crates/orava-gpui/src/screenshot_pin.rs` | 独立桌面钉图窗口：`PinRegistry` 强制上限 **3 窗 / 64 MiB 总载荷预算**、`PinWorkArea` 锚点缩放（`25% – 400%`）与工作区夹紧、左键拖动、滚轮缩放与短暂百分比角标、`Alt + 滚轮` 与右键菜单调透明度（`20% – 100%`）、悬停操作栏、右键菜单（复制/另存为 PNG/重置 100%/透明度/关闭）、双击或 `Esc` 立即销毁并释放位图 |
| `crates/orava-gpui/src/panel.rs` | 贯通全部截图入口（顶栏按钮、`F8`、全局热键、设置窗、托盘/松鼠右键菜单）；完整实现 `CenteredList` 居中列表模式（含 `KindSelect` 下拉筛选、纵向虚拟化列表与右侧竖向时间轴）；补齐面板/抽屉/菜单/空态/相对时间的中英双语切换与快捷键补全（`↑/↓`、`Home/End`、`Shift+Enter`、`Ctrl+C`、`Ctrl+P`、`Ctrl+Backspace`） |
| `crates/orava-gpui/src/native.rs` & `native/bitmap.rs` | 新增可见窗口 Z 序枚举、离屏 GDI 文字栅格化、原生 PNG 保存对话框、钉图置顶与分层透明度控制、`CenteredList` 居中窗口定位与尺寸适配；`EdgeDockStyle::Minimal` 改为真实绘制贴边竖向微光小耳片并随左/右停靠边自动翻转 |
| `crates/orava-gpui/src/runtime.rs` | 新增 `publish_edited_screenshot`（先登记 `EchoGuard` 防回采哈希，再写 Windows 剪贴板及排除标记，按暂停/忽略规则原子写入隔离 `orava-store` 并联动 `orava-sync` / `orava-mailbox`）、`CopyRawPng`、`CopyPlainText`、`StartScreenshot` |
| `crates/orava-gpui/src/theme.rs` & `timeline.rs` | `Metrics::for_density` 与 `height_for` 真实区分紧凑/默认/宽松 3 档卡片与列表行高（`52 / 60 / 68 px`）；时间轴新增竖向标签抽稀预算与完整中英双语格式化 |

---

## 二、与原版 Orava `v0.1.5` 逐项功能对齐矩阵

| 功能域 | 原版 Orava `v0.1.5` (Tauri + React) | GPUI Milestone 3 (`orava-gpui`) | 对齐状态 |
| --- | --- | --- | --- |
| **截图入口** | 面板按钮、`F8`、设置页「开始截图」、全局截图热键、系统托盘菜单 | 面板右上角 `CropIcon`、`F8`、设置页「开始截图」、全局截图热键、系统托盘右键「截图」、悬浮松鼠右键「截图」 | **100% 对齐（且补齐悬浮松鼠右键入口）** |
| **捕获前隐身与窗口识别** | 隐藏并移出面板、等待 DWM 刷新、前台窗口 3px 实线高亮框 | 隐藏并移出主面板与开启中的设置窗（完成后恢复）、等待 DWM 刷新、复用 `window_selection::FocusHistory` + Z 序可见窗口枚举，悬停实时切换 **3px 实线 `#f1824c`** 窗口候选框 | **100% 对齐（增强悬停多窗口识别）** |
| **选区编辑与视觉辅助** | 单击确认建议/拖框重选、8 向控制柄、拖动平移、Shift 方形/轴锁、方向键 1px 微调、`W × H px` 角标 | 全部支持，并补齐实时 `11×11` 像素放大镜 + 光标坐标 + `#RRGGBB` 色值读取 | **100% 对齐** |
| **标注工具栏** | 移动/重选/矩形/箭头/画笔/实线/虚线/马赛克/实色遮盖/撤销/重做、6 色预设、线宽与马赛克块滑条、空间不足自动翻转 | 全部支持，并新增**椭圆**与**中文 IME 文字标注**及**另存为 PNG**按钮；工具条自动翻转（下→上→侧→内底） | **100% 对齐（覆盖全部 M3 扩展标注）** |
| **PNG 合成与入库回贴** | Canvas 导出 PNG、实色遮盖最后绘制、防回采 `EchoGuard`、写 Windows 排除标记、入库与同步 | 纯 Rust + 离屏 GDI 高保真合成（原图网格锚定马赛克 + 中文抗锯齿文字 + 末遍实色遮盖）、先登记 `EchoGuard`、调用 `copy_locally` 写排除标记、原子写入隔离 `orava-store` 并联动 `orava-sync` / `orava-mailbox` | **100% 对齐** |
| **桌面钉图（Screenshot Pin）** | 最多 3 窗 / 64 MiB 载荷上限、置顶无边框、拖动、滚轮缩放、悬停工具栏、`Esc` 关闭释放 | 最多 **3 窗 / 64 MiB**（超限提示）、置顶无边框、拖动、滚轮 `25%–400%` 缩放 + 短暂 `%` 角标、`Alt+滚轮` & 右键菜单调透明度（`20%–100%`）、右键菜单与悬停栏（复制/另存为 PNG/重置 100%/透明度/关闭）、双击或 `Esc` 销毁释放 | **100% 对齐（补齐透明度/复制/另存为/双击关闭）** |
| **主面板布局切换** | 底部卡片（横排 + 底部时间轴）/ 居中列表（竖排 + `KindSelect` + 右侧竖向时间轴） | `BottomCards` 与 `CenteredList` 完整实现，设置页切换即时重算窗口位置与布局，`↑/↓` 与 `←/→` 自动切换 | **100% 对齐** |
| **界面密度（紧凑/默认/宽松）** | 调整卡片宽度/高度/间距与列表行高 | 3 档独立指标（卡片 `166×160` / `210×180` / `232×198`，列表行高 `52 / 60 / 68 px`），切换即时生效 | **100% 对齐** |
| **界面语言（简中 / English）** | 全应用 i18n 双语切换 | 主面板、抽屉、右键菜单、时间轴、设置 5 页、截图编辑条与钉图窗全部真实双语切换 | **100% 对齐** |
| **悬浮红松鼠样式（红松鼠 / 极简）** | 红松鼠图标 / 极简贴边细耳片 | 原生分层窗按 `EdgeDockStyle` 与 `EdgeDockEdge` 实时绘制红松鼠或贴边竖向微光耳片（拖拽吸附至左/右边缘时自动翻转方向） | **100% 对齐** |
| **独立 5 页设置与后台服务** | 通用/快捷键/隐私与存储/P2P 同步+离线信箱/关于与更新 | 继承 Milestone 2 全部 5 页与真实后端接通，零空开关 | **100% 对齐** |

---

## 三、门禁测试与编译结果

| 门禁项 | 命令 | 结果 |
| --- | --- | --- |
| 代码格式检查 | `cargo fmt --all -- --check` | **通过** |
| Clippy 静态检查 | `cargo clippy -p orava-gpui --all-targets -- -D warnings` | **通过（0 warnings）** |
| GPUI 专项单测与离屏合成测试 | `cargo test -p orava-gpui` | **34 passed, 0 failed** |
| 全工作区回归测试（8 crates） | `cargo test --workspace` | **384 passed, 0 failed, 1 ignored**（既有 `orava_lib` 忽略项） |
| Release 产物编译 | `cargo build --release -p orava-gpui` | **通过**（`target/release/orava-gpui.exe`，47.69 MB） |

### Milestone 3 新增核心测试覆盖明细（+20 个新增测试，共 34 个）

- **选区几何与工具栏翻转（`screenshot::geometry::tests`）**：自由框选与 Shift 正方形边界夹紧、8 向控制柄缩放与 `MIN_EDGE=3` 保护、平移夹紧与方向键 1px 微调/外扩/内缩、`place_dock` 自动翻转（底/顶/侧/全屏内底）、窗口候选 Z 序命中与跨负坐标屏裁剪及 `3px` 边框常量校验、8 控制柄命中/尺寸角标避让/放大镜防越界。
- **标注模型与离屏 PNG 合成（`screenshot::model::tests`、`screenshot::render::tests`、`native::offscreen_gdi_text_rasterizes_cjk_and_latin`）**：画笔 2048 点抽稀与撤销/重做栈、文字/图形有效性校验、32bpp BGRA BMP 解码与非法 BMP 拒绝、矩形/椭圆/箭头/画笔/马赛克/实色遮盖/中英文文字离屏合成 PNG 并通过 `orava_platform::screenshot::validate_png` 严格验证、实色遮盖覆盖后续标注不变量、`11×11` 放大镜边界夹紧采样、GDI 离屏抗锯齿中英文文字栅格化。
- **防回环与隔离入库（`runtime::tests::publish_screenshot_sets_echo_guard_respects_privacy_and_inserts_into_store`）**：校验写剪贴板前先登记 `EchoGuard` 防回采哈希、写期间不持有 `CaptureContext` 锁、正常写入 `source_app = "Orava Screenshot"` 到隔离 SQLite、暂停状态下跳过入库。
- **桌面钉图生命周期与资源预算（`screenshot_pin::tests`）**：`PinRegistry` 3 窗上限与 64 MiB 载荷预算保护及销毁后释放、`25% – 400%` 缩放夹紧与 `20% – 100%` 透明度夹紧及工作区不越界、PNG 解码与双语超限文案校验。
- **全功能对齐验证（`panel::tests`、`theme::slots_include_shell_and_gaps`、`native::bitmap::tests`）**：居中列表虚拟化可见区间与 3 档密度行高步长、中英双语相对时间与标签切换、极简贴边小耳片左/右边缘像素分布与预乘 Alpha 不变量。

---

## 四、锁屏期间未执行真机目视验证清单（待解锁后核验）

由于本轮验收期间系统处于 `LockWorkStation` 锁屏状态，以下真机桌面目视交互项留待解锁后直接运行 `target\release\orava-gpui.exe` 核验：

1. **真实桌面截屏与 3px 实线窗口识别**：
   - 从主面板 `CropIcon` / `F8` / 设置页「开始截图」/ 托盘与悬浮松鼠右键「截图」触发；
   - 核验触发前主面板与设置窗自动隐藏（画面中不含 Orava 自身），悬停不同外部应用窗口时 3px 实线橙框平滑切换、单击确认与拖框重选无闪烁。
2. **截图编辑标注与中文 IME 实测**：
   - 依次测试矩形、椭圆、箭头、画笔、实线、虚线、马赛克、实色遮盖及微软拼音中文输入法文字标注；
   - 核验工具条在贴底/全屏选区时自动翻至上方或内底、像素放大镜随光标无撕裂、「完成并复制」后在外部编辑器 `Ctrl+V` 粘贴清晰且主面板与抽屉立即出现截图卡片（无重复入库）、「另存为 PNG」文件保存正常。
3. **桌面钉图交互与内存释放**：
   - 连续钉住 3 张截图验证第 4 张触发上限提示；
   - 实测左键拖动、滚轮 `25%–400%` 缩放与 `%` 角标、`Alt+滚轮` 与右键菜单透明度调节、右键复制/另存为/重置 100%、双击或 `Esc` 关闭后窗口彻底消失。
4. **设置项即时联动目视确认**：
   - 切换「底部卡片 ↔ 居中列表」（验证居中窗口、下拉分类筛选与右侧竖向时间轴）、切换「紧凑 / 默认 / 宽松」密度、切换「简体中文 ↔ English」语言、切换悬浮红松鼠「红松鼠 ↔ 极简」贴边小耳片并测试左/右停靠边缘翻转。
