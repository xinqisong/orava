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

## Windows x64 installer

Open **Actions → Release Windows x64 → Run workflow** on `main`. Leave `version` blank to use the source version. A supplied version must match `Cargo.toml`, `app/package.json` and `app/src-tauri/tauri.conf.json`. Manual runs only upload an Actions artifact for 14 days.

Pushing a matching `vX.Y.Z` tag also creates a GitHub Release or updates its assets. Both paths produce the unsigned per-user installer `Orava_<version>_x64-setup.exe`, `SHA256SUMS.txt` and `build-info.txt`.

Both installers use the stable **Orava** identity and can replace an existing installation, sharing its history and credentials. Local `pnpm tauri dev` still uses **Orava Dev**.

## License

[AGPL-3.0](./LICENSE)
