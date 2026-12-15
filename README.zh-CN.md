# Orava

[English](./README.md) | 简体中文

> **随处复制，处处可用。**

**Orava**（芬兰语"松鼠"）是一款跨平台剪贴板管理器，支持 Windows、macOS 和 Linux。目标是占用低、呼出快、好看好用，能预览富文本，并在你的多台设备之间端到端加密同步。

> [!WARNING]
> Orava 处于早期开发阶段，还没有可用的版本。

## 计划中的功能

- 记录文本、富文本（HTML / RTF）、图片和文件的剪贴历史
- 全局热键即时呼出，在历史记录中快速搜索
- 富文本预览，保留原始格式
- 敏感内容（例如密码管理器复制的密码）不会被记录
- 本地优先：历史记录只保存在你的设备上；可选的点对点同步，端到端加密，无需注册账号
- 不做任何遥测

## 设计文档

- [整体架构](./docs/architecture.md)
- [同步设计](./docs/sync-design.md)
- [关键决策](./docs/decisions.md)

## 安装包命名

后续交付的应用统一显示为 **Orava**，开发或测试属性写在发布说明中，不加到产品名。Windows 安装包命名为 Orava-版本号.exe，例如 Orava-0.0.4.exe。升级只更改版本号，不因展示名称调整而切换已有安装标识、历史目录或配对凭据。

## Windows x64 旧版开发预览构建（历史流程）

在私有仓库打开 **Actions → Windows x64 Dev Preview → Run workflow**，选择 `main`。默认版本为 `0.0.1`。构建成功后从该次运行下载 artifact，内含未签名的 NSIS 安装包、`SHA256SUMS.txt` 和构建信息。此工作流不会创建 GitHub Release 或标签。

该安装包使用独立的 **Orava Dev Preview** 应用名、数据目录和系统凭据标识，不会替换普通版或本地开发实例。

## 许可证

[AGPL-3.0](./LICENSE)
