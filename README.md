# Orava

English | [简体中文](./README.zh-CN.md)

> **Copy anywhere. Use everywhere.**

**Orava** is a lightweight, high-performance clipboard manager written in pure Rust with a native GPU-rendered UI (`GPUI` + `gpui-component`). It aims to stay ultra-light on memory, open instantly, and sync end-to-end encrypted history between your devices.

> [!NOTE]
> Orava is in early release (`v0.1.x`). A pure Rust + GPUI Windows x64 NSIS installer is available today; macOS and Linux GPUI packaging are planned.

## Implemented features

- Pure Rust native desktop UI powered by **GPUI** (no WebView2 / Chromium / Node runtime)
- Turn on **Settings → General → Start at sign-in** to run Orava silently in the background when you sign in to Windows. This preference stays on this device.
- Windows desktop edge dock (squirrel / minimal). Click to open drawer, drag to float or snap to an outer edge, click to paste or Shift-click for plain text. Adjust the icon size (40–96 px), appearance and position in Settings → General or restore it from the tray.
- Clipboard history for text, rich text (HTML / RTF stored for fidelity, plain-text summary in UI), links, code, colors, images and files
- Instant panel via global hotkey (`Alt+V` by default) with bottom cards / compact `640px` centered list layouts, strict latest-first ordering with automatic bump-to-top on reuse, timeline scrubber, fast search and category filters
- Image & single local image file (`.png`/`.jpg`/`.jpeg`/`.webp`/`.bmp`/`.gif`) thumbnails with resolution & real file size display, unified full-bleed click-through HD preview popups across all three layouts (beside centered list up to `640×480` on hover or `↑/↓` selection, above bottom cards and beside edge drawer up to `560×380`, with live multi-frame GIF playback that respects system Reduce Motion), sensitive-item protection and encrypted local backups (`.oravabackup`, PBKDF2-HMAC-SHA256 + AES-256-GCM)
- Sensitive content (such as passwords from password managers) is excluded from history and sync
- Local-first P2P cross-device sync (powered by `iroh`, end-to-end encrypted, no account required) with LAN discovery, configurable relay modes (Auto / Custom Relay / Direct Only), on-demand/auto image sync and optional Universal Clipboard
- Optional offline encrypted mailbox sync (Cloudflare R2 preset & custom public HTTPS S3-compatible storage) with OS keyring credentials, P2P-first fallback for uploaded images, least-privilege token guidance and `orava-cfg/1` peer config sync
- Built-in Windows screenshot capture, annotation editor (including numbered step badges ①②③ and double-click selection to copy), always-on-top pin windows, screen color picker (toolbar eyedropper switch, 11×11 pixel magnifier with HEX / RGB / HSL cycling), pure-GIF region screen recording (press `R` or click **Record** on any selection, then use `Enter` to start or stop and `Esc` to cancel while the controls have focus. WGC/D3D11 hardware capture + built-in pure Rust `gifski` streaming encoder, direct-to-clipboard GIF file with a 4.5-second Save As / Reveal notification and configurable local output folder) and scrolling long screenshot capture (press `S` or click **Scroll** with room outside the selection for the controls. Scroll manually up or down inside the click-through frame—the first scroll auto-locks direction with rollback deduplication and undo-to-first-screen unlock. With controls focused, press `A` to toggle bidirectional auto-scroll, `Z` to undo, or `Enter` to finish. Normal mode supports Copy, Pin and Save PNG up to 15,000 px / 36M px; exceeding that automatically enters Super-Long mode up to 50,000 px / 100M px / 400 segments with Save PNG only)
- Offline Windows OCR (from screenshot editor, pinned images, image preview and image cards, opening a standalone selection window without overwriting your clipboard, with merge-lines toggle and partial copy), QuickLook-style `Space` image & animated GIF preview (with playback toggle `P` unless Reduce Motion is enabled, frame counter, 25%–400% zoom and original `.gif` copy without downgrading), kind-aware smart card actions (browser open, color HEX/RGB/HSL cycling, JSON formatting & full-text editor) and a **Custom** tab with synced notes and custom groups
- No telemetry

## Roadmap

- macOS and Linux GPUI builds and installers (including Wayland refinements and auto-updater)
- WebDAV backend for the offline encrypted mailbox
- SPAKE2 6-digit pairing code
- CLI, MCP integration and mobile clients

## Design documents

- [Architecture](./docs/architecture.md)
- [Code architecture](./docs/code-architecture.md)
- [Sync design](./docs/sync-design.md)
- [UI design](./docs/ui-design.md)
- [Windows screenshot design](./docs/screenshot-design.md)
- [Key decisions](./docs/decisions.md)

## Windows x64 installer

Use **Settings → About → Check for updates** to check public GitHub Releases (via `/releases/latest` redirect, avoiding API rate limits). Startup checks are off by default. If enabled, Orava checks once per launch and waits for you to confirm download. On Windows x64, **Download and install** verifies the installer against the same release’s `SHA256SUMS.txt`, exits Orava cleanly, installs silently and restarts it. A checksum detects corruption but cannot authenticate the publisher.

Open **Actions → Release Windows x64 → Run workflow** on `main`. Leave `version` blank to use the workspace version in `Cargo.toml`. Manual runs upload an Actions artifact for 14 days.

Pushing a matching `vX.Y.Z` tag also creates a GitHub Release or updates its assets. Both paths produce the unsigned per-user NSIS installer `Orava_<version>_x64-setup.exe`, `SHA256SUMS.txt` and `build-info.txt`.

The installer uses the stable **Orava** identity (`%APPDATA%\Orava`, keyring `io.github.xinqisong.orava`, `$LOCALAPPDATA\Orava`) and seamlessly upgrades existing `v0.1.5` installations without losing history, settings, autostart preferences, or paired devices. Local `cargo run -p orava-gpui` (debug builds) uses the isolated **Orava Dev** identity.

## License

[AGPL-3.0](./LICENSE)
