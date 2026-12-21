# Windows 登录自启

2026-12-21 冻结，基线 c8ac3c2（0.1.4），方案 A。

## 行为与边界

- Windows 正式版按当前用户登录后静默常驻。首进程保持隐藏，已有进程收到 `--autostart` 也不弹面板。非 Windows 查询不支持，写入报错。仅给现有 windows 开启 Win32_System_Registry。版本、数据库、AppSettings、同步协议和依赖集合均不变。
- 以 HKCU\Software\Microsoft\Windows\CurrentVersion 下的 `Run` 和 `Explorer\StartupApproved\Run` 为准，只操作名为 Orava 的值。前者为 REG_SZ `"<exe_path>" --autostart`。没有 Run 值时关闭且未阻止。有 Run 时，仅后者为非空 REG_BINARY 且首字节为奇数时视为系统阻止，此时关闭。偶数、缺失、空或非二进制均不阻止。
- 用户开启先写 Run，再移除禁用标记。关闭依次删除两值，缺失即成功。正式版启动只检查一次，已有命令可解析且文件名等于 Orava.exe、路径不同才重写（忽略大小写），保留系统禁用状态，失败只警告。
- NSIS 真卸载完成时删除这两个值。升级保留两值，包括 /UPDATE（$UpdateMode = 1）、/S 覆盖和新版向导以 `_?=$PreviousInstallDir` 原地调用旧卸载器。/S 本身不是升级标记，单独静默卸载也要清理。开发包不得清理正式版。

## 接口与验收

- 设置窗调用 `autostart_status()` 和 `autostart_set_enabled(enabled: bool)`，沿用宿主结构化错误。成功均返回实时布尔字段 supported、enabled、blockedBySystem、devBuild。写入路径只取 current_exe。is_dev_build() 时前三项为 false，devBuild 为 true，拒绝写入且不访问正式键。
- 通用页挂载和 focus 时刷新，切换防重，失败回滚并提示。中英文说明本机范围、系统阻止与重新开启、开发版和不支持状态。亮暗主题检查开关与提示布局，控制台无错误。
- Rust 覆盖路径解析、奇偶规则、DTO、开发隔离及真实读写。只用 HKCU\Software\OravaTest\<随机 UUID>，Drop 清理。验证重复开启、系统阻止与恢复、路径修正、非目标保护、重复关闭。前端脚本覆盖上述交互。
- 通过工作区 fmt、clippy（全目标禁警告）、test，IPC 复生成无漂移，前端格式、lint、类型、构建和全部脚本测试，Kettu 浏览器双主题与 NSIS 实包、生成脚本检查后仅本地提交。
