<div align="center">

<img src="docs/assets/app-icon.png" alt="Quark Drive Lite Icon" width="96" height="96" />

# Quark Drive Lite · 夸克网盘极简版

[**简体中文**](README.md) · **English**

**A lightweight, ad-free, fully open-source (AGPL-3.0-only) cross-platform Quark Cloud Drive client**  
Built with **Tauri 2 + Rust + Jetpack Compose** for **Windows, macOS (Borderless), Linux `x64`/`ARM64` (DEB · RPM · AppImage · AUR · Flatpak · Nix), Docker / NAS / Static Web, and Native Android 8.0–16 (3-ABI)**

[![Beta](https://img.shields.io/badge/beta-v1.6.0--beta.6-7c3aed?style=flat-square)](https://github.com/xiaodianshiuwu/QuarkDriveLite/releases/tag/v1.6.0-beta.6)
[![Release](https://img.shields.io/badge/stable-v1.5.1-2F66F6?style=flat-square)](https://github.com/xiaodianshiuwu/QuarkDriveLite/releases/latest)
[![CI](https://github.com/xiaodianshiuwu/QuarkDriveLite/actions/workflows/p0-compatibility.yml/badge.svg)](https://github.com/xiaodianshiuwu/QuarkDriveLite/actions/workflows/p0-compatibility.yml)
[![Stars](https://img.shields.io/github/stars/xiaodianshiuwu/QuarkDriveLite?style=flat-square&color=eab308)](https://github.com/xiaodianshiuwu/QuarkDriveLite/stargazers)
[![Downloads](https://img.shields.io/github/downloads/xiaodianshiuwu/QuarkDriveLite/total?style=flat-square&color=0ea5e9)](https://github.com/xiaodianshiuwu/QuarkDriveLite/releases)
[![Stack](https://img.shields.io/badge/stack-Tauri%202%20%2B%20Rust%20%2B%20Android-f97316?style=flat-square)](#architecture--security)
[![Privacy](https://img.shields.io/badge/stable%20default-zero%20telemetry-10b981?style=flat-square)](#architecture--security)
[![License](https://img.shields.io/badge/license-AGPL--3.0--only-2563eb?style=flat-square)](LICENSE)

[**Try v1.6.0-beta.6**](https://github.com/xiaodianshiuwu/QuarkDriveLite/releases/tag/v1.6.0-beta.6) · [**Stable v1.5.1**](https://github.com/xiaodianshiuwu/QuarkDriveLite/releases/latest) · [**Features**](#core-features) · [**Screenshots**](#screenshots) · [**Quick Start**](#quick-start) · [**Linux Guide**](docs/LINUX_GUIDE.md) · [**Docker / NAS**](docs/DOCKER_AND_NAS.md) · [**Android**](docs/ANDROID.md) · [**Changelog**](CHANGELOG.md)

</div>

> [!IMPORTANT]
> **Mandatory Telemetry Notice for Official Beta Builds (Cannot Be Disabled)**: Official pre-release Beta builds **enforce anonymous runtime, error, and transfer-performance diagnostics that cannot be turned off in-app** (never collecting file contents, filenames, local paths, file IDs, direct URLs, cookies, tokens, share passcodes, account IDs, or client IP addresses). If you prefer strict zero-telemetry or opt-in control, use an **official Stable release** or build directly from this public source repository.

---

## Why Quark Drive Lite?

Official cloud-drive desktop clients often ship heavy Electron runtimes, splash ads, background daemons, and limited Linux support. Quark Drive Lite replaces that with a focused **Tauri 2 + Rust** workspace designed around three principles:

- **Small native footprint, zero Electron**: Uses the OS native WebView and a compiled Rust core. Official `v1.5.0` native installers range from **3.39 MB** (Windows Setup) to **6.06 MB** (macOS DMG), with headless Linux Web tarballs under **3 MB**.
- **Minimal by default, modular on demand**: Starts clean with core file management and transfers. **29 modular feature switches** in **Feature Manager** (Minimal / Standard / Advanced / Custom presets + extension search) let you opt into only what you need.
- **Desktop + headless server parity**: Runs identically on Windows, macOS, Linux desktops, and headless Linux servers / NAS / Raspberry Pi via `quark-web` over SSH port forwarding — without X11, Wayland, GTK, WebKitGTK, or Node.js.

### Who It's Built For

- **Daily Quark Cloud Drive users** on Windows, macOS, and Linux who want a fast, ad-free, low-memory file workspace.
- **Linux desktop, NAS, and homelab users** who need native `.deb` / `.rpm` / `.AppImage` packages or a self-hosted loopback Web UI (`quark-web`) on x64 and ARM64 servers.
- **Developers and automation builders** who want an auditable Rust client, strict local credential encryption, and an opt-in, read-only-by-default **AI Lab & local MCP gateway**.

---

## Core Features

| Area | Capabilities |
|---|---|
| **Modular Feature Manager & Previews** | 29 opt-in switches. Double-click on-demand previews for video, audio, images, UTF-8 text, PDF, and Office files; video playback supports immersive fullscreen, keyboard seek, progress resume, sequential folder playback, speed control, SRT/VTT subtitles, adaptive quality, and automatic direct-link renewal. |
| **Unified QR Login & Optional Fast Transfer** | Offline vector SVG QR login authorizes both standard cloud drive access and Fast Transfer in one scan (with web/SMS login and manual cookie fallback). Standard high-speed download is the default; users can opt into **Fast Transfer Priority** in Feature Manager (`<= 2 MiB` files stay on standard channel automatically, with seamless fallback if unavailable). |
| **Share Link Import & Direct Download** | Top-bar share importer (`Ctrl+Shift+V` / `⌘⇧V`) with strictly local clipboard detection (never uploads clipboard text). Browse shared subfolders, save to your drive, or download directly without saving first; `41020/41060` direct-download restrictions offer a one-click "Save to Drive" action persisted across restarts. |
| **Open-Source High-Speed Transfers & Folder Uploads** | Fully open-source `AGPL-3.0-only` transfer engine featuring **4-regime adaptive download concurrency**, **multi-IPv4 round-robin + per-IP EWMA slow-IP deprioritization**, **hard `< 384 MiB` chunking**, **tail-only speculative hedging**, and **pipelined pre-auth uploads**. Also includes recursive streaming folder upload, dedicated `< 2 MiB` small-file lane, local zero-byte publishing, true single-stream/chunked resume (`Range` + `If-Range`), checksum validation (`CONTENT_MISMATCH` protection without overwriting existing files), and virtualized queues for thousands of tasks. |
| **Cloud Utilities** | Accurate `88VIP` / `SVIP` membership detection, folder size calculation, cloud archive extraction (password support + background status notifications), storage breakdown, version history recovery, dedicated recycle bin, and opt-in **AI Lab** (local MCP gateway + built-in chat, disabled by default). |
| **Cross-Platform, Android & Headless Web** | Native builds for Windows 10/11 x64, macOS Apple Silicon & Intel, Linux x64 (`.deb`, `.rpm`, `.AppImage`), headless Linux `quark-web` (`x64` & `ARM64`, with `--help` / `--port` / `--profile` CLI tutorials), and a **native Android client** (`Kotlin + Jetpack Compose + shared Rust JNI core`, 16KB page-aligned, Desktop-UA WebView login, Media3 ExoPlayer & ForegroundService — see [`docs/ANDROID.md`](docs/ANDROID.md)). |

---

## Screenshots

### Feature Manager & On-Demand Previews

| Opt-in switches in Feature Manager | On-demand preview prompt on double-click |
|---|---|
| ![Feature Manager Fast Transfer Switch](docs/assets/modules-fast.png) | ![Double-click Preview Prompt](docs/assets/modules-preview.png) |

### Light / Dark Workspaces · Folder Stats · Details Drawer

<table>
  <tr>
    <td width="50%">
      <img src="docs/assets/workspace-light.png" alt="Light theme workspace and details drawer" />
      <div align="center"><sub>Light workspace · Share import button, 88VIP profile card, folder size stats, and details drawer</sub></div>
    </td>
    <td width="50%">
      <img src="docs/assets/workspace-dark.png" alt="Dark theme workspace" />
      <div align="center"><sub>Dark workspace · High-contrast icons, live transfer pill, and floating batch action bar</sub></div>
    </td>
  </tr>
</table>

### Transfer Channels · Share Direct Download · Offline SVG QR · Channel Settings

<table>
  <tr>
    <td width="50%">
      <img src="docs/assets/fast-transfer.png" alt="Transfer queue with channel badges" />
      <div align="center"><sub>Transfer queue · Per-task channel badges (Fast / Fallback / Standard) with one-click switching</sub></div>
    </td>
    <td width="50%">
      <img src="docs/assets/share-import.png" alt="Share link import and direct download" />
      <div align="center"><sub>Share importer · Parses share links and passcodes for saving to drive or direct folder download</sub></div>
    </td>
  </tr>
  <tr>
    <td width="50%">
      <img src="docs/assets/qr-login.png" alt="Offline vector SVG QR code login" />
      <div align="center"><sub>Offline native SVG QR login · Single scan activates both drive access and Fast Transfer</sub></div>
    </td>
    <td width="50%">
      <img src="docs/assets/settings-channel.png" alt="Transfer channel and concurrency settings" />
      <div align="center"><sub>Transfer settings · Configurable download channel, concurrency, and refresh behavior</sub></div>
    </td>
  </tr>
</table>

### Cloud Archive Extraction & Storage Breakdown

<table>
  <tr>
    <td width="50%">
      <img src="docs/assets/cloud-archive.png" alt="Cloud archive browser and extractor" />
      <div align="center"><sub>Cloud archive extraction · Nested directory browsing, password unlock, and background notifications</sub></div>
    </td>
    <td width="50%">
      <img src="docs/assets/storage-breakdown.png" alt="Cloud storage breakdown by category" />
      <div align="center"><sub>Storage breakdown · Category usage breakdown and quick cleanup entry points</sub></div>
    </td>
  </tr>
</table>

<sub>Note: Screenshots use sanitized demo data; UI copy is currently in Simplified Chinese while documentation and community workflows are bilingual.</sub>

---

## Quick Start

### 1. Download Official Prebuilt Releases (`v1.5.1`)

Grab the package for your platform from [**GitHub Releases (`v1.5.1`)**](https://github.com/xiaodianshiuwu/QuarkDriveLite/releases/latest):

| Platform | Package | Install / Run Notes |
|---|---|---|
| **Windows 10 / 11 (x64)** | `QuarkDriveLite-<ver>-Windows-x64-Setup.exe` | Per-user NSIS installer, no admin privileges required, in-app signed updates; [**Winget**](packaging/winget/) manifests included |
| **Windows 10 / 11 (x64)** | `QuarkDriveLite-<ver>-Windows-x64-Portable.zip` | Portable archive with rollback-safe in-place updates; [**Scoop**](packaging/scoop/) manifest included |
| **macOS Apple Silicon (arm64)** | `QuarkDriveLite-<ver>-macOS-arm64.dmg` / `.zip` | Borderless Overlay titlebar, drag into `Applications`, in-place updates & [**Homebrew Cask**](packaging/homebrew/) |
| **macOS Intel (x64)** | `QuarkDriveLite-<ver>-macOS-x64.dmg` / `.zip` | Borderless Overlay titlebar, DMG or ZIP archive, in-place updates & [**Homebrew Cask**](packaging/homebrew/) |
| **Linux x64 / ARM64 (Debian / Ubuntu)** | `QuarkDriveLite-<ver>-Linux-{x64,arm64}.deb` | Native x86_64 & ARM64 (Raspberry Pi 5 / Asahi Linux); requires GTK 3 & WebKitGTK 4.1 (`glibc >= 2.34`) |
| **Linux x64 / ARM64 (Fedora / RHEL)** | `QuarkDriveLite-<ver>-Linux-{x64,arm64}.rpm` | Native x86_64 & ARM64 RPM (`gtk3` & `webkit2gtk4.1`); on Rocky/Alma 8–9 use the Universal AppImage or static Web build |
| **Linux x64 / ARM64 (Universal AppImage)** | `QuarkDriveLite-<ver>-Linux-{x64,arm64}.AppImage` | Dual-mode loader (`glibc >= 2.28`): native GPU acceleration on modern distros, bundled isolated runtime on legacy systems |
| **Arch Linux / Flatpak / NixOS** | [`packaging/aur/`](packaging/aur/) · [`packaging/flatpak/`](packaging/flatpak/) · [`flake.nix`](flake.nix) | Official AUR packages (`quark-drive-lite-bin`, `quark-drive-lite`, `quark-drive-lite-web-bin`), Flatpak + AppStream, Nix Flake & NixOS module |
| **Docker / NAS / Reverse Proxy (`amd64` / `arm64`)** | `ghcr.io/xiaodianshiuwu/quarkdrivelite:beta` | Multi-arch Alpine image (`:latest` published with `v1.6.0` stable), with [`docker-compose.yml`](docker-compose.yml), Unraid template, Podman & Nginx/Caddy/Traefik templates; see [`docs/DOCKER_AND_NAS.md`](docs/DOCKER_AND_NAS.md) |
| **Linux x64 / ARM64 (Static musl Web & Systemd)** | `QuarkDriveLite-<ver>-Linux-{x64,arm64}-Web.tar.gz` | Fully static `musl` binary, zero glibc/GTK dependencies; includes [`install-quark-web.sh`](packaging/systemd/install-quark-web.sh) hardened systemd installer |
| **Android 8.0–16 (Universal 3-ABI APK)** | `QuarkDriveLite-<ver>-Android-universal.apk` | Native Jetpack Compose + shared Rust core (`arm64-v8a` + `armeabi-v7a` + `x86_64`, 16KB aligned, supports phones, WSA, ChromeOS & Waydroid) + [**Obtainium**](packaging/android/) config |

<details>
<summary>Package Managers, Docker / NAS & Systemd Quick Start</summary>

```bash
# Smart Linux desktop installer (auto-detects distro, arch, glibc, FUSE2 & creates app menu shortcut)
bash packaging/linux/install-linux-desktop.sh --doctor

# Docker Compose (linux/amd64 & linux/arm64; full NAS & reverse-proxy guide in docs/DOCKER_AND_NAS.md)
docker compose up -d && docker compose logs -f quark-drive-lite

# Bare-metal Linux hardened systemd installer (auto-detects x86_64 / aarch64 & verifies SHA256SUMS.txt)
sudo bash packaging/systemd/install-quark-web.sh --bind 0.0.0.0 --port 8787

# macOS Homebrew Cask / Windows Winget & Scoop / Arch AUR / Nix Flake
brew install --cask --no-quarantine ./packaging/homebrew/Casks/quark-drive-lite.rb
winget install -m packaging/winget/manifests/x/xiaodianshiuwu/QuarkDriveLite/<ver>
scoop install packaging/scoop/quark-drive-lite.json
(cd packaging/aur/quark-drive-lite-bin && makepkg -si)
nix run .#quark-web
```

</details>

> **Verification & Platform Notes**:
> - **Checksums & signed updates**: Every release includes `SHA256SUMS.txt` and `BUILD_INPUTS.sha256`. In-app updates verify **Ed25519 manifest signatures + SHA-256 checksums** before installing.
> - **macOS** builds are not notarized by Apple. Check the download source and SHA-256 digest, then follow the system prompts.
> - **Kylin V10 SP1 and UOS 20** still need hardware testing. Container checks cover comparable glibc versions.
> - **Headless Linux remote access**: Forward port `8787` over SSH (`ssh -N -L 8787:127.0.0.1:8787 user@linux-host`), open `http://127.0.0.1:8787/`, and authenticate with the generated `web-access.key` in your profile directory.
> - Detailed Linux distro guides (Ubuntu/Debian/Fedora/Arch/Kylin/UOS/SteamOS/NixOS, NVIDIA/Wayland/IME/FUSE2 troubleshooting) are in [`docs/LINUX_GUIDE.md`](docs/LINUX_GUIDE.md); Docker/NAS deployment is in [`docs/DOCKER_AND_NAS.md`](docs/DOCKER_AND_NAS.md); platform test evidence is in [`docs/PLATFORM_SUPPORT.md`](docs/PLATFORM_SUPPORT.md).

<details>
<summary>Keyboard Shortcuts (10 built-in bindings)</summary>

| Shortcut | Action |
|---|---|
| `Ctrl + Shift + V` (`⌘ + ⇧ + V`) | Open Share Link Importer |
| `Ctrl + F` (`⌘ + F`) | Focus global drive search |
| `Ctrl + Shift + N` (`⌘ + ⇧ + N`) | Create new folder in current directory |
| `Ctrl + I` (`⌘ + I`) | Toggle file details drawer |
| `Alt + ↑` / `Backspace` | Navigate to parent folder (or exit search) |
| `Alt + ←` / `Alt + →` / Mouse side buttons | Navigate folder history back / forward |
| `F2` / `Enter` | Rename selection / Open folder, preview, or download |
| `Ctrl + A` (`⌘ + A`) | Select all items in current folder (auto-loads remaining pages) |
| `Delete` (`⌘ + Backspace`) | Move selected items to recycle bin |
| `F5` / `Ctrl + R` (`⌘ + R`) | Refresh current directory, profile, and quota |

</details>

---

## Architecture & Security

Quark Drive Lite is organized as a single Rust workspace where all client crates — including the complete high-speed transfer engine — are open-source under `AGPL-3.0-only`, cleanly separated from the optional private official Hub overlay:

```text
QuarkDriveLite/
├── src/renderer/          # Embedded desktop & Web frontend, virtualized lists, feature modules (AGPL-3.0-only)
├── src-tauri/             # Tauri 2 native shell, restricted IPC bridge, single-instance lock, updater (AGPL-3.0-only)
├── crates/
│   ├── quark-core/        # Quark API client, QCK2 AES-256-GCM encrypted storage, cloud tools, offline hub stub
│   ├── quark-transfer/    # Persistent transfer queue, protocol sanitizers & full open-source high-speed transfer engine (`src/engine/`)
│   ├── quark-agent/       # Opt-in AI Lab: 20 drive/transfer tools, directory allowlist, local MCP gateway (Unix socket / Named Pipe)
│   ├── quark-app/         # Shared application & feature lifecycle layer used by Desktop, Web, and Android
│   ├── quark-web/         # Standalone headless HTTP/RPC server embedding the same UI & Rust core
│   └── quark-android/     # 16KB page-aligned Android JNI bridge & loopback media proxy sharing the Rust core
├── android/               # Native Android client (Kotlin 2.1 + Jetpack Compose Material 3 + Media3 + Coil + SAF/MediaStore)
├── test/                  # Contract, UI, headless Chrome DOM, and quark-web integration suites
└── docs/                  # Architecture, IPC contract, platform evidence, and EULA/licensing docs
```

### Security & Privacy Guarantees

- **Strict zero telemetry by default in stable builds (mandatory in Beta)**: Official **Stable** releases disable author-server connections by default; when explicitly enabled, it is used solely for signed update checks, announcements, two-way feedback, and PII-stripped diagnostics. Official **Beta** pre-releases enforce anonymous diagnostic telemetry that **cannot be disabled in-app** (both strictly exclude filenames, paths, file contents, IDs, direct URLs, cookies, tokens, share passcodes, account IDs, and IP addresses). Public source builds compile an offline `hub.rs` stub with zero remote server endpoints.
- **Local encrypted credentials**: Cookies, sessions, and temporary share credentials are stored locally in an isolated profile directory encrypted with **QCK2 AES-256-GCM**, never exposed to the renderer DOM; temporary direct-download share tokens are wiped upon completion.
- **Strictly local clipboard detection**: Share-link detection runs in-memory on the first 4 KiB of clipboard text, never transmits clipboard contents, and can be disabled anytime.
- **Process & origin isolation**: Remote login windows have zero local system IPC privileges; `quark-web` enforces loopback binding, `Host`/`Origin` validation, and access-key sessions.
- **Opt-in AI Lab / MCP**: Disabled and unloaded by default; when enabled, enforces read-only defaults and explicit directory allowlists.

See [`docs/TAURI_ARCHITECTURE.md`](docs/TAURI_ARCHITECTURE.md) and [`SECURITY.md`](SECURITY.md) for full details.

---

## Building from Public Source

**Prerequisites**: **Rust stable**, **Node.js ≥ 24.18.0**, and OS-specific [Tauri 2 prerequisites](https://v2.tauri.app/start/prerequisites/).

```sh
git clone https://github.com/xiaodianshiuwu/QuarkDriveLite.git
cd QuarkDriveLite
npm ci --ignore-scripts
npm start
```

> **Full Public Source Builds**: Building directly from this public repository requires **no proprietary source code or private servers** and compiles the **complete client with the full open-source `AGPL-3.0-only` high-speed & Fast Transfer engine** (`crates/quark-transfer/src/engine/`, `engineKind = "open-source"`), along with the full UI, authentication, file management, share browsing/direct download, previews, cloud utilities, AI Lab/MCP, queue persistence, and automated tests. Only the author's optional private online Hub service overlay is excluded (replaced by the offline `hub.rs` stub). Ready-to-run installers with optional signed update checks are available on [GitHub Releases](https://github.com/xiaodianshiuwu/QuarkDriveLite/releases/latest).

### Verification & Test Commands

```sh
npm run check                  # JS syntax, JSON configs, third-party license lock check & cargo check
npm run test:rust              # Rust workspace unit tests (cargo test --workspace --locked)
npm test                       # Frontend contract, AI gating & headless Chrome DOM regression tests
node test/web-headless.test.js # Headless quark-web HTTP/Auth/RPC & origin isolation tests
npm run verify:native          # Native OS WebView end-to-end smoke test
npm run verify:all             # Run full public verification suite
npm run build                  # Build public-source bundle for the current platform
node scripts/build-android.mjs --abi arm64-v8a --release --test  # Build Android ARM64 APK & run JVM unit tests
```

---

## Project Status, Community & Roadmap

Quark Drive Lite has been actively maintained since **October 2026**, with latest stable release **`v1.5.1`** (live star and download counts are shown in the badges above). Every public user issue filed so far has been resolved and closed, and community contributions have shipped directly into stable releases — including native Fedora/RHEL RPM packaging (PR `#8` by `@JingYu520626`) and local development launch fixes (PR `#6` by `@HuskeyDev`).

### Long-Term Maintenance Direction

- **Broader Linux backward compatibility**: `v1.5.1` introduces fully static `musl` Web builds and a dual-mode Universal AppImage (`glibc >= 2.28`) with automated multi-distro container verification, with ongoing testing across additional desktops and domestic distributions.
- **Internationalization & contributor onboarding**: Keeping bilingual English/Chinese documentation, standardized community templates, and expanding UI localization over time.
- **Transfer & preview resilience**: Continuing rigorous audits across resumable transfers, on-demand media/document previews, accessibility, and sandboxed local MCP tooling.

---

## Contributing, Security & Licensing

- **Contributing**: Read [`CONTRIBUTING.md`](CONTRIBUTING.md) for workspace layout, setup instructions, test requirements, and [`CLA.md`](CLA.md) details.
- **Security**: Report vulnerabilities privately following [`SECURITY.md`](SECURITY.md).
- **Code of Conduct**: Participation is governed by [`CODE_OF_CONDUCT.md`](CODE_OF_CONDUCT.md).
- **Community & Feedback**: Open a [GitHub Issue](https://github.com/xiaodianshiuwu/QuarkDriveLite/issues), use in-app `Settings -> Feedback`, or join QQ Group **`1054152586`** (optional).
- **License**: All client source code (Desktop, Headless Web, Native Android, and the full high-speed transfer engine) is open-source under **[GNU AGPL-3.0-only](LICENSE)**. Third-party notices are listed in [`THIRD_PARTY_LICENSES.md`](THIRD_PARTY_LICENSES.md).

If you find Quark Drive Lite useful, consider starring the repository or contributing a PR! Thanks to `@JingYu520626`, `@HuskeyDev`, and everyone who filed bug reports and suggestions.
