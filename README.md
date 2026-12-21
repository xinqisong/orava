# Orava

English | [简体中文](./README.zh-CN.md)

> **Copy anywhere. Use everywhere.**

**Orava** is a cross-platform clipboard manager for Windows, macOS and Linux. It aims to be light on memory, fast to open, and pleasant to use, with rich-text previews and end-to-end encrypted sync between your devices.

> [!NOTE]
> Orava is in early release (`v0.1.x`). A Windows x64 installer is available today; macOS and Linux installers are planned.

## Implemented features

- Turn on **Settings → General → Start at sign-in** to run Orava in the background when you sign in to Windows. This preference stays on this device.
- Windows desktop edge dock. Click to open, drag the header to float or snap to an outer edge, click to paste or Shift-click for plain text. Adjust the icon size (40–96 px), appearance and position in Settings → General or restore it from the tray.
- Clipboard history for text, rich text (HTML / RTF), links, code, colors, images and files
- Instant panel via global hotkey with fast FTS5 + fuzzy (`nucleo`) search and category filters
- Sandboxed rich-text previews, image thumbnails and encrypted local backups
- Sensitive content (such as passwords from password managers) is excluded from history and sync
- Local-first P2P cross-device sync (powered by `iroh`, end-to-end encrypted, no account required) with LAN discovery, configurable relay modes (Auto / Custom Relay / Direct Only), on-demand/auto image sync and optional Universal Clipboard
- Optional offline encrypted mailbox sync (Cloudflare R2 preset & custom public HTTPS S3-compatible storage) with OS keyring credentials, P2P-first fallback for uploaded images, least-privilege token guidance and `orava-cfg/1` peer config sync compatible with `v0.1.2` P2P nodes
- Built-in Windows screenshot capture, annotation editor and always-on-top pin windows
- Lightweight pure CSS styling by default, with an optional Liquid Glass WebGL2 toggle in Labs
- No telemetry

## Roadmap

- macOS and Linux release packages (including Wayland refinements and auto-updater)
- WebDAV backend for the offline encrypted mailbox
- SPAKE2 6-digit pairing code
- CLI, MCP integration and mobile clients

## Design documents

- [Architecture](./docs/architecture.md)
- [Sync design](./docs/sync-design.md)
- [UI design](./docs/ui-design.md)
- [Windows screenshot design](./docs/screenshot-design.md)
- [Key decisions](./docs/decisions.md)

## Windows x64 installer

Use **Settings → About → Check for updates** or the tray menu to check public GitHub Releases. Startup checks are off by default. If enabled, Orava checks once per launch and waits for you to choose a download. On Windows x64, **Download and upgrade** verifies the installer against the same release’s `SHA256SUMS.txt`, exits Orava, installs silently and restarts it. Other platforms open the release page. A checksum detects corruption but cannot authenticate the publisher.

Open **Actions → Release Windows x64 → Run workflow** on `main`. Leave `version` blank to use the source version. A supplied version must match `Cargo.toml`, `app/package.json` and `app/src-tauri/tauri.conf.json`. Manual runs only upload an Actions artifact for 14 days.

Pushing a matching `vX.Y.Z` tag also creates a GitHub Release or updates its assets. Both paths produce the unsigned per-user installer `Orava_<version>_x64-setup.exe`, `SHA256SUMS.txt` and `build-info.txt`.

Both installers use the stable **Orava** identity and can replace an existing installation, sharing its history and credentials. Local `pnpm tauri dev` still uses **Orava Dev**.

## License

[AGPL-3.0](./LICENSE)
