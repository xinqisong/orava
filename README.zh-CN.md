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

## Windows x64 安装包

打开 **Actions → Release Windows x64 → Run workflow**，选择 `main`。留空 `version` 会读取源码版本。填写时须与 `Cargo.toml`、`app/package.json` 和 `app/src-tauri/tauri.conf.json` 完全一致。手动构建只上传 Actions 构件，保留 14 天。

推送与源码版本一致的 `vX.Y.Z` 标签还会创建 GitHub Release 或更新已有附件。两种方式都生成当前用户安装的未签名安装包 `Orava_<version>_x64-setup.exe`、`SHA256SUMS.txt` 和 `build-info.txt`。

两种安装包都使用正式版 **Orava** 身份，可能覆盖现有安装，并沿用其历史目录和凭据。本地 `pnpm tauri dev` 仍使用独立的 **Orava Dev** 身份。

## 许可证

[AGPL-3.0](./LICENSE)
