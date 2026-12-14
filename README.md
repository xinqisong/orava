# Orava

English | [简体中文](./README.zh-CN.md)

> **Copy anywhere. Use everywhere.**

**Orava** (Finnish for "squirrel") is a cross-platform clipboard manager for Windows, macOS and Linux. It aims to be light on memory, fast to open, and pleasant to use, with rich-text previews and end-to-end encrypted sync between your devices.

> [!WARNING]
> Orava is in early development. There is no usable release yet.

## Planned features

- Clipboard history for text, rich text (HTML / RTF), images and files
- Opens instantly with a global hotkey, with fast search across your history
- Rich-text previews that keep the original formatting
- Sensitive content (such as passwords from password managers) is never stored
- Local-first: your history stays on your device. Optional peer-to-peer sync with end-to-end encryption and no account required
- No telemetry

## Design documents

- [Architecture](./docs/architecture.md)
- [Sync design](./docs/sync-design.md)
- [Key decisions](./docs/decisions.md)

## Windows x64 Dev Preview installer

In the private repository, open **Actions → Windows x64 Dev Preview → Run workflow** and select `main`. The default version is `0.0.1`. When the run succeeds, download its Actions artifact; it contains the unsigned NSIS installer, `SHA256SUMS.txt`, and build provenance. This workflow neither creates a GitHub Release nor tags a commit.

The installer uses the separate **Orava Dev Preview** application name, data folder, and credential-store identity. It does not replace your regular Orava or local development instance.

## License

[AGPL-3.0](./LICENSE)
