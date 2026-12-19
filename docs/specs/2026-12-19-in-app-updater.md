# 客户端更新

用户无需手动比对版本、校验下载和退出常驻进程。沿用现有发布产物，不增加后台轮询、遥测、令牌或新依赖。

## 约束与协议

- 默认只在「关于」或托盘点击检查。仅本机设置 autoCheckUpdates 为 true 时启动约 5 秒后复查开关，静默检查一次，发现更新只缓存并提示。请求只含常规 HTTP 信息和 Orava 版本，不含历史、设备 ID、诊断或偏好。
- GET https://api.github.com/repos/xinqisong/orava/releases/latest，User-Agent 为 Orava/当前版本，Accept 为 application/vnd.github+json。ring TLS、系统代理、直连 DNS 拒绝私网及回环并兼容 TUN Fake-IP。连接、元数据、下载超时分别 10、20、180 秒。
- 仅稳定版 vX.Y.Z 或 X.Y.Z，按数字严格递增。草稿和预发布不升级。Windows x64 仅接受同一标签的 `Orava_<version>_x64-setup.exe` 和 `SHA256SUMS.txt`。初始地址匹配本仓库标签下载路径，最多跟随五次跳转。下载与每次跳转限 HTTPS github.com、objects.githubusercontent.com、release-assets.githubusercontent.com、github-releases.githubusercontent.com。
- 清单精确匹配文件名及唯一 64 位十六进制摘要，兼容双空格、空格加星号与 CRLF。流式写入随机临时文件，最多 128 MiB，边写边哈希、落盘后再读校验。失败清理并中止。同源摘要能检测文件损坏，无法防御发布账号同时替换清单与安装包。
- Windows 隐藏独立 PowerShell 命令启动后宿主 exit(0)。等待原 PID 最多 15 秒，锁定文件再验 SHA-256，执行 /S 并等待，成功重启安装位置的 Orava.exe，清理临时文件。命令内联，无脚本残留。其他平台只打开项目发布页。宿主退出后的错误无法在原窗口报告。

## IPC 和验收

设置窗监听 update_changed 后调用 update_snapshot 读取 available、progress、error 缓存并消费一次 requested 托盘请求，不产生网络访问。重建窗口时若正在下载，恢复进度且不重复检查。update_progress 的 phase 依次为 downloading、verifying、installing，同时携带 downloadedBytes 与 totalBytes。

仅设置窗调用。检查和安装共享非阻塞互斥。update_check 返回 status（up_to_date / available / error）、currentVersion、latestVersion、releaseUrl、releaseNotes、assetName、assetSizeBytes、publishedAt、canAutoInstall、errorCode。update_download_and_install(expectedVersion) 只接收已检查的新版本，update_progress 每约 100 ms 报告阶段及字节数。update_open_release_page(url) 限本仓库发布页。前端只显示纯文本。

错误统一以 update_ 开头。404 对应 not_found_or_private，403/429 对应 rate_limited，超时 timeout，其他网络错误 network_error，非法数据或 URL 为 invalid_metadata，资产缺失 asset_missing，摘要不符 checksum_mismatch，并发 busy，文件或启动失败 install_failed。

Rust 离线验证版本、元数据、跳转、摘要、篡改、上限、单飞、错误与配置兼容。浏览器模拟 IPC 覆盖双语、亮暗、重试和进度，不执行真实升级。运行工作区全量测试、格式、静态检查、IPC 生成和前端构建。
