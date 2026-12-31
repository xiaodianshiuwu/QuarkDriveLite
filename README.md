<div align="center">

<img src="docs/assets/app-icon.png" alt="夸克网盘极简版图标" width="96" height="96" />

# 夸克网盘极简版 · Quark Drive Lite

**简体中文** · [**English**](README.en.md)

**极致轻量、高速直连、干净克制的夸克网盘全平台开源客户端（AGPL-3.0-only）**  
**Tauri 2 + Rust + Jetpack Compose** 原生内核 · 覆盖 **Windows / macOS (无边框) / Linux x64·ARM64 (DEB · RPM · AppImage · AUR · Flatpak · Nix) / Docker·NAS·静态 Web / Android 8.0–16 (三架构)**

[![Beta](https://img.shields.io/badge/最新_Beta-v1.6.0--beta.6-7c3aed?style=flat-square)](https://github.com/xiaodianshiuwu/QuarkDriveLite/releases/tag/v1.6.0-beta.6)
[![Stable](https://img.shields.io/badge/正式版-v1.5.1-2F66F6?style=flat-square)](https://github.com/xiaodianshiuwu/QuarkDriveLite/releases/latest)
[![CI](https://github.com/xiaodianshiuwu/QuarkDriveLite/actions/workflows/p0-compatibility.yml/badge.svg)](https://github.com/xiaodianshiuwu/QuarkDriveLite/actions/workflows/p0-compatibility.yml)
[![Stars](https://img.shields.io/github/stars/xiaodianshiuwu/QuarkDriveLite?style=flat-square&color=eab308)](https://github.com/xiaodianshiuwu/QuarkDriveLite/stargazers)
[![Downloads](https://img.shields.io/github/downloads/xiaodianshiuwu/QuarkDriveLite/total?style=flat-square&color=0ea5e9)](https://github.com/xiaodianshiuwu/QuarkDriveLite/releases)
[![Stack](https://img.shields.io/badge/内核-Tauri%202%20%2B%20Rust%20%2B%20Android-f97316?style=flat-square)](#%EF%B8%8F-核心架构与隐私承诺)
[![Privacy](https://img.shields.io/badge/正式版默认-严格零外传-10b981?style=flat-square)](#%EF%B8%8F-核心架构与隐私承诺)
[![QQ Group](https://img.shields.io/badge/QQ交流群-1054152586-12B7F5?style=flat-square)](#-交流群与反馈)
[![License](https://img.shields.io/badge/License-AGPL--3.0--only-2563eb?style=flat-square)](LICENSE)

[**体验 v1.6.0-beta.6**](https://github.com/xiaodianshiuwu/QuarkDriveLite/releases/tag/v1.6.0-beta.6) · [**下载正式版 (v1.5.1)**](https://github.com/xiaodianshiuwu/QuarkDriveLite/releases/latest) · [**核心亮点**](#-核心能力一览) · [**界面预览**](#-界面预览) · [**快速上手**](#-30-秒快速上手) · [**Linux 教程**](docs/LINUX_GUIDE.md) · [**Docker / NAS**](docs/DOCKER_AND_NAS.md) · [**Android 客户端**](docs/ANDROID.md) · [**更新日志**](CHANGELOG.md)

</div>

> [!IMPORTANT]
> **官方 Beta 测试版强制遥测提醒（不可关闭）**：官方预发布 Beta 版为便于排查测试期问题，**强制启用脱敏运行、错误与传输性能诊断遥测，且应用内无法关闭**（绝不采集文件内容、文件名、本地路径、文件 ID、直链、Cookie、Token、提取码、账号标识或客户端 IP）。如需严格零外传或可自由开关遥测，请选择**正式版（Stable）**或从本开源仓库直接自行源码编译。

---

## ✨ 为什么选择 Quark Drive Lite

告别臃肿 Electron 客户端、开屏广告与后台驻留进程。基于 **Tauri 2 + Rust** 打造的极简高响应夸克网盘工作台：

- **🎨 全新 P1（桌面）/ A1（Android）现代界面，支持一键切回经典旧版**：清爽低噪侧栏、统一启动器、宽屏 9 列紧凑传输表、方向快筛与点击展开详情，并在「设置 → 外观与账号」永久保留一键无损切回经典旧版选项。
- **🪶 默认极简，29 项能力按需开启**：首次打开仅保留核心文件管理与传输；侧栏「功能管理」提供 **极简 / 标准 / 高级 / 自定义** 预设，包含在线预览、私密空间、离线下载、深度回收站、系列合集与设备备份，需要什么开什么。
- **⚡ 一步扫码登录 & L1 零污染快传加速**：离线矢量二维码一次手机扫码即可同时打通网盘与快传授权；v1.6 升级 **L1 零污染直签快传（不刷屏「发给自己」）**，免费用户一键开启即可显著提速，不可用时无缝回退普通下载。
- **🚀 AGPL-3.0 全量开源的新一代高速引擎**：内置 **5 工况自适应下载 + 全局防限速熔断（`AntiThrottleGuard`）**、**双栈 Happy Eyeballs（IPv6/IPv4）+ EWMA 慢 IP 降权**、**HTTP/2 双客户端**、**`pds_version="std"` 3-RPC 小文件直传与大文件批量签名上传**、**硬件加速双线程 SHA-1/MD5**、**零重扫水位线流式校验（`WatermarkHasher`）+ CRC64** 与可选 **强校验 HTTP/80 加速**。
- **🖥️ macOS 沉浸式无边框 & 全生态覆盖**：macOS 采用原生 `Overlay` 无边框透明标题栏；覆盖 Linux x64/ARM64（DEB/RPM/AppImage/AUR/Flatpak/Nix + 一键安装脚本与向导）、Docker/NAS/反代、Homebrew/Winget/Scoop。
- **📱 Android 8.0–16 原生客户端（Jetpack Compose + 共享 Rust 内核）**：支持 16KB 页对齐与 `arm64-v8a`/`armeabi-v7a`/`x86_64` 三架构通用包（兼容真机/WSA/ChromeOS/Waydroid）；内置 **通知栏实时上传/下载进度条（速度、ETA、展开多任务明细、一键暂停/续传）** 与 **12 大国产/原生 ROM（小米/华为/荣耀/OPPO/一加/真我/vivo/三星/魅族等）一键跳转电池无限制、自启动与锁定后台指引**。
- **🛡️ 正式版默认严格零外传**：默认完全关闭作者服务器连接，本地凭据采用 **QCK2 AES-256-GCM** 加密存储，全部网盘请求由 Rust 内核直连官方 HTTPS 接口。

---

## 🌟 核心能力一览

| 模块 | 能力与实际体验 |
|---|---|
| **功能管理与在线预览** | 29 个模块化开关；支持视频 / 音频 / 图片 / UTF-8 文本 / PDF / Office（含隐私空间内音视频）按需在线预览、全屏沉浸播放与外挂字幕。 |
| **开源高速下载与可选快传** | 默认走普通高速通道（4 工况自适应并发、多 IPv4 轮询 + EWMA 慢 IP 降权、`< 384 MiB` 硬分片上限、尾部投机对冲）；可在「功能管理」开启「快传优先」（新下载发给自己提速，`≤ 2 MiB` 小文件直走普通通道）；单流/分片真断点续传、校验失败保护与批量暂停/恢复/重试。 |
| **外链导入与免转存直下** | 顶栏一键导入与本地剪贴板探测（绝不上传原文）；支持面包屑钻取子目录、保存到网盘或免转存直下整目录，失败任务跨重启保留一键转存入口。 |
| **整文件夹直传与流水线上传** | 流水线预授权上传与整文件夹递归直传（同层并发建树、逐层流式开传）；`<2 MiB` 小文件独立并发快车道、`0 字节` 本地直出与千级队列流畅虚拟滚动。 |
| **云端实用工具** | `88VIP / SVIP` 账号卡、文件夹真实大小统计、压缩包云解压（支持密码解锁与后台进度通知）、空间分类明细、历史版本恢复、独立回收站与可选 AI 实验室（MCP / 对话，默认关闭）。 |
| **全平台覆盖与移动端 / 无头 Web** | Windows（安装版 / 便携版）、macOS（Apple Silicon / Intel）、Linux（Debian/Ubuntu `.deb`、**Fedora/RHEL `.rpm`**、`.AppImage`）、Linux x64/ARM64 无桌面 `quark-web` 服务（含 `--help` / `--port` / `--profile` 详细引导），以及 **Android 原生客户端**（Kotlin + Jetpack Compose + 共享 Rust 内核，支持 16KB 页对齐、桌面 UA 单机网页登录、Media3/ExoPlayer 在线播放与前台服务保活，详见 [`docs/ANDROID.md`](docs/ANDROID.md)）。 |

---

## 📸 界面预览

### 功能管理与按需预览

| 在「功能管理」中按需开启能力 | 双击文件按需启用在线预览 |
|---|---|
| ![快传优先开关](docs/assets/modules-fast.png) | ![双击预览提示](docs/assets/modules-preview.png) |

### 浅色 / 深色双工作台 · 文件夹大小统计 · 详情侧栏

<table>
  <tr>
    <td width="50%">
      <img src="docs/assets/workspace-light.png" alt="浅色模式文件工作台与详情侧栏" />
      <div align="center"><sub>浅色工作台 · 顶栏「导入外链」、88VIP 资料卡、文件夹统计与详情抽屉</sub></div>
    </td>
    <td width="50%">
      <img src="docs/assets/workspace-dark.png" alt="深色模式文件工作台" />
      <div align="center"><sub>深色工作台 · 高对比度图标、实时传输胶囊与浮动批量操作条</sub></div>
    </td>
  </tr>
</table>

### 传输通道 · 外链免转存直下 · 离线 SVG 扫码 · 通道设置

<table>
  <tr>
    <td width="50%">
      <img src="docs/assets/fast-transfer.png" alt="传输队列与通道徽章" />
      <div align="center"><sub>传输队列 · 逐任务展示「快传 / 已回退普通 / 普通」徽章，随时一键切换</sub></div>
    </td>
    <td width="50%">
      <img src="docs/assets/share-import.png" alt="顶栏外链导入与免转存直连下载" />
      <div align="center"><sub>外链导入 · 自动解析分享链接与提取码，支持保存到网盘或免转存直下</sub></div>
    </td>
  </tr>
  <tr>
    <td width="50%">
      <img src="docs/assets/qr-login.png" alt="本地离线 SVG 扫码登录" />
      <div align="center"><sub>离线原生 SVG 扫码登录 · 纯本地矢量二维码，一次扫码打通网盘与快传</sub></div>
    </td>
    <td width="50%">
      <img src="docs/assets/settings-channel.png" alt="下载通道与并发设置" />
      <div align="center"><sub>传输设置 · 快传优先 / 普通通道自由切换，并发与刷新策略灵活可调</sub></div>
    </td>
  </tr>
</table>

### 云解压与空间占用明细

<table>
  <tr>
    <td width="50%">
      <img src="docs/assets/cloud-archive.png" alt="压缩包云解压与目录浏览" />
      <div align="center"><sub>压缩包云解压 · 在线多层目录浏览、密码解锁与后台进度通知</sub></div>
    </td>
    <td width="50%">
      <img src="docs/assets/storage-breakdown.png" alt="云盘空间占用分类明细" />
      <div align="center"><sub>空间占用明细 · 点击左下角空间卡片即时查看分类容量与清理入口</sub></div>
    </td>
  </tr>
</table>

<sub>注：截图使用演示数据，实际入口以当前最新正式版为准。</sub>

---

## 🚀 30 秒快速上手

### 1. 下载官方预编译完整版

前往 [**GitHub Releases 最新正式版 (`v1.5.1`)**](https://github.com/xiaodianshiuwu/QuarkDriveLite/releases/latest) 选择对应系统安装包：

| 平台 | 文件名 | 安装与运行方式 |
|---|---|---|
| **Windows 10 / 11 (x64)** | `QuarkDriveLite-<ver>-Windows-x64-Setup.exe` | **安装版**（NSIS 轻量中文向导、免管理员、支持应用内一键升级）；另提供 [**Winget**](packaging/winget/) 官方清单 |
| **Windows 10 / 11 (x64)** | `QuarkDriveLite-<ver>-Windows-x64-Portable.zip` | **便携版**（解压即运行，配置独立）；另提供 [**Scoop**](packaging/scoop/) 官方清单 |
| **macOS Apple Silicon (arm64)** | `QuarkDriveLite-<ver>-macOS-arm64.dmg` / `.zip` | 沉浸式无边框透明标题栏设计，拖入「应用程序」使用，支持应用内原位升级与 [**Homebrew Cask**](packaging/homebrew/) |
| **macOS Intel (x64)** | `QuarkDriveLite-<ver>-macOS-x64.dmg` / `.zip` | Intel Mac 沉浸式无边框版，支持 DMG 拖入或 ZIP 解压，支持 [**Homebrew Cask**](packaging/homebrew/) |
| **Linux x64 / ARM64（Debian / Ubuntu）** | `QuarkDriveLite-<ver>-Linux-{x64,arm64}.deb` | 覆盖 x86_64 及树莓派 5 / 飞腾 / 鲲鹏等 ARM64 桌面（需 `libwebkit2gtk-4.1-0`、`libgtk-3-0`，`glibc ≥ 2.34`） |
| **Linux x64 / ARM64（Fedora / RHEL 等）** | `QuarkDriveLite-<ver>-Linux-{x64,arm64}.rpm` | 覆盖 x86_64 与 ARM64 桌面（需 `webkit2gtk4.1`、`gtk3`）；Rocky/Alma 8–9 请改用通用 AppImage 或静态 Web 版 |
| **Linux x64 / ARM64（通用智能 AppImage）** | `QuarkDriveLite-<ver>-Linux-{x64,arm64}.AppImage` | 双模式加载器（`glibc ≥ 2.28`）：现代系统原生 GPU 加速，Ubuntu 20.04 / Debian 10–11 等旧系统自动切换内置隔离运行时 |
| **Arch Linux / Flatpak / NixOS** | [`packaging/aur/`](packaging/aur/) · [`packaging/flatpak/`](packaging/flatpak/) · [`flake.nix`](flake.nix) | 官方 AUR 3 包（`quark-drive-lite-bin` / `quark-drive-lite` / `quark-drive-lite-web-bin`）、Flatpak + AppStream 元数据、Nix Flake & NixOS 模块 |
| **Docker / NAS / 反向代理 (`amd64` / `arm64`)** | `ghcr.io/xiaodianshiuwu/quarkdrivelite:beta` | 多架构轻量 Alpine 镜像（`v1.6.0` 正式版发布后提供 `:latest`），含 [`docker-compose.yml`](docker-compose.yml)、Unraid 模板、Podman、Nginx/Caddy/Traefik 零缓冲反代；详见 [**Docker 与 NAS 部署手册**](docs/DOCKER_AND_NAS.md) |
| **Linux x64 / ARM64（静态 Web & Systemd）** | `QuarkDriveLite-<ver>-Linux-{x64,arm64}-Web.tar.gz` | `musl` 全静态链接，零 glibc/GTK 依赖，支持 [`install-quark-web.sh`](packaging/systemd/install-quark-web.sh) 跨发行版一键安装 Systemd 加固服务 |
| **Android 8.0–16（三架构通用版）** | `QuarkDriveLite-<ver>-Android-universal.apk` | 原生 Jetpack Compose + Rust 内核（`arm64-v8a` + `armeabi-v7a` + `x86_64`，兼容真机 / WSA / ChromeOS / Waydroid，16KB 页对齐），另提供 [**Obtainium**](packaging/android/) 一键追踪配置 |

<details>
<summary>🐳 展开查看全生态包管理器与 Docker / NAS / Systemd 快速部署命令</summary>

#### 1. Docker Compose / NAS / 反向代理（支持 `linux/amd64` 与 `linux/arm64`）
```bash
# 直接使用仓库内置 docker-compose.yml（正式版 :latest，预览版 :beta）
docker compose up -d
# 查看首次启动自动生成的 Web 访问密钥（或通过 QDL_WEB_ACCESS_KEY 自行指定 16–128 位密钥）
docker compose logs -f quark-drive-lite
```
> 群晖 Synology / 威联通 QNAP / 飞牛 fnOS / Unraid（`packaging/docker/unraid/quark-drive-lite.xml`）/ Podman（`packaging/docker/podman-compose.yml`）以及 Nginx / Caddy / Traefik 大文件零缓冲反代模板，请直接查阅 [**Docker 与 NAS 全平台部署手册**](docs/DOCKER_AND_NAS.md)。

#### 2. 裸机 Linux 桌面与服务器（一条命令智能安装）
```bash
# Linux 桌面端（自动识别 Ubuntu/Debian/Fedora/Rocky/Arch/麒麟/统信/SteamOS 与 x64/ARM64，校验 SHA-256 并自动创建开始菜单图标）
bash packaging/linux/install-linux-desktop.sh --doctor   # 先只读体检推荐最佳包
bash packaging/linux/install-linux-desktop.sh            # 一键自动安装

# 无桌面 Linux 服务器 / VPS / 树莓派（无 Docker 一键安装加固 Systemd 服务）
sudo bash packaging/systemd/install-quark-web.sh --bind 0.0.0.0 --port 8787
```
> 完整全系列发行版手把手教程（含 NVIDIA/Wayland 白屏、Fcitx5/IBus 中文输入法、FUSE2、桌面门户、HiDPI 排障）见 [**Linux 全系列上手配置与排障手册**](docs/LINUX_GUIDE.md)，应用内「设置 → 诊断与帮助」亦内置交互式 **Linux 配置向导**。

#### 3. 桌面包管理器（macOS / Windows / Arch Linux / NixOS / Flatpak / Android）
```bash
# macOS Homebrew Cask（Apple Silicon & Intel）
brew install --cask --no-quarantine ./packaging/homebrew/Casks/quark-drive-lite.rb

# Windows Winget（安装版） / Scoop（便携版）
winget install -m packaging/winget/manifests/x/xiaodianshiuwu/QuarkDriveLite/<ver>
scoop install packaging/scoop/quark-drive-lite.json

# Arch Linux / Manjaro / EndeavourOS（AUR 官方 3 包）
cd packaging/aur/quark-drive-lite-bin && makepkg -si      # 桌面免编译二进制版
cd packaging/aur/quark-drive-lite && makepkg -si          # 桌面源码编译版（x86_64 / aarch64）
cd packaging/aur/quark-drive-lite-web-bin && makepkg -si  # 无头 Web 服务端 + systemd

# NixOS / Nix Flake
nix run .#quark-web        # 或 nix build .#quark-drive-lite（Linux 桌面）
```
> Android 开源用户可将 [`packaging/android/obtainium.json`](packaging/android/obtainium.json) 导入 **Obtainium** 自动追踪 GitHub Releases 更新。

</details>

> 💡 **安装与校验提示**：
> - **完整性校验**：全部发行包随附 `SHA256SUMS.txt`；应用内在线更新内置 **Ed25519 数字签名 + SHA-256** 双重校验（支持 Windows / macOS / Linux `.deb`、`.rpm` 与 `.AppImage`）。
> - **macOS 首次启动**　安装包未经 Apple 公证。请核对下载来源和 SHA-256，按系统提示操作。
> - **旧版 Linux / 国产桌面选包提示**：银河麒麟 V10 SP1（`glibc 2.31`）、统信 UOS 20（`glibc 2.28`）、Ubuntu 20.04、Debian 10–11 及 Rocky/Alma 8–9 请优先下载 **通用智能便携版 `AppImage`**（`glibc ≥ 2.28`，自动切换内置隔离运行时）或 **静态 `musl` Web 版**（零运行库依赖）；麒麟与 UOS 目前仅做过同代 glibc 的容器测试，仍待真机验证。完整矩阵与排障说明详见 [平台支持文档](docs/PLATFORM_SUPPORT.md)。

### 2. 日常高效使用

1. **一次扫码登录**：点击右上角「登录」，手机扫码确认即可同时打通网盘与快传（保留「网页 / 短信登录」与手动 Cookie 兜底）。
2. **按需开启功能**：打开侧栏「功能管理」，按需开启「在线预览」「分享外链导入」「快传优先」「云解压」或「AI 实验室」。
3. **快速切换下载通道**：免费用户可在「功能管理」开启「快传优先」尝试提速，VIP 用户或无需留存自发记录时可在传输页顶部一键切回普通通道。

<details>
<summary>⌨️ 展开查看常用快捷键（10 项）</summary>

| 快捷键 | 功能 |
|---|---|
| `Ctrl + Shift + V`（macOS: `⌘ + ⇧ + V`） | 打开「导入外链」窗口 |
| `Ctrl + F`（macOS: `⌘ + F`） | 聚焦全盘文件搜索 |
| `Ctrl + Shift + N`（macOS: `⌘ + ⇧ + N`） | 在当前目录新建文件夹 |
| `Ctrl + I`（macOS: `⌘ + I`） | 开关右侧文件详情侧栏 |
| `Alt + ↑` / `Backspace` | 返回上一级目录（或退出搜索返回原目录） |
| `Alt + ←` / `Alt + →` / 鼠标侧键 | 目录浏览历史后退 / 前进 |
| `F2` / `Enter` | 重命名选中项 / 打开文件夹或预览、下载文件 |
| `Ctrl + A`（macOS: `⌘ + A`） | 全选当前目录（自动加载全部分页） |
| `Delete`（macOS: `⌘ + Backspace`） | 删除选中项目至回收站 |
| `F5` / `Ctrl + R`（`⌘ + R`） | 刷新当前目录、账号资料与空间状态 |

</details>

---

## 🛡️ 核心架构与隐私承诺

- **本地加密、直连夸克官方接口**：Cookie、会话与外链临时凭据采用 **QCK2 AES-256-GCM** 加密保存于本机独立资料目录（不暴露给前端页面），全部网盘操作均由 Rust 内核直连官方 HTTPS 接口；外链直下完成后立即擦除临时分享凭据。
- **剪贴板严格本地只读**：剪贴板分享链接探测完全在本机内存完成（截断至 4 KiB），绝不上报剪贴板原文，可随时关闭。
- **作者服务器与零 PII 遥测（正式版默认关闭 / Beta 强制启用不可关闭）**：官方**正式版**默认完全关闭作者服务器连接，仅在用户手动开启后用于验签更新、公告、双向反馈与严格脱敏诊断；官方 **Beta 测试版**固定强制启用脱敏诊断遥测且应用内不可关闭（两者均严格排除文件名、路径、内容、文件 ID、直链、Cookie、Token、提取码、账号标识与客户端 IP）。
- **公开源码零远端耦合**：从本公开仓库直接源码编译完全不含私有服务器地址或连服逻辑，默认纯本地运行。
- **AI 实验室（Beta · 默认关闭）**：内置对话与 MCP / Agent 本地网关默认隐藏且不启动，开启后默认只读并严格受授权目录白名单约束。

---

## 🧭 适用人群、真实进展与维护方向

- **解决什么问题**：官方云盘客户端普遍体积臃肿、常驻后台、缺少原生 Linux 桌面及无头服务器支持；本项目用原生 **Tauri 2 + Rust** 重构全端工作台，将 Windows/macOS/Linux 原生安装包控制在 **3–6 MB**，并提供零桌面依赖的 `quark-web` 服务端模式。
- **适用人群**：
  - 追求轻量、无广告、跨平台一致体验的 Windows / macOS / Linux 日常夸克网盘用户；
  - 需要在 NAS、Linux 服务器或树莓派上通过 SSH 隧道远程管理网盘的开发者与运维用户；
  - 希望以只读可控方式将网盘接入本地 MCP / AI 工作流的开发者（AI 实验室默认关闭，按需启用）。
- **持续维护与社区进展**：项目自 2026 年 10 月起持续迭代，最新稳定版 **`v1.5.1`**（累计发布 28 个 Releases、下载量见顶部徽章），公开仓库问题反馈均已闭环修复，并合入了社区贡献的 Fedora/RHEL 原生 RPM 支持（PR `#8`）与本地开发启动修复（PR `#6`）。
- **长期演进方向**：
  - **更广泛的 Linux 向后兼容**：`v1.5.1` 已落地静态 `musl` Web 版与双模式通用 AppImage（`glibc ≥ 2.28`），后续持续覆盖更多桌面与国产发行版实测验证；
  - **国际化与社区协作**：完善英文文档、多语言界面支持与标准贡献模板，降低全球开发者参与门槛；
  - **可靠性与生态工具**：围绕断点续传稳健性、按需预览体验、可访问性与受控 MCP/Agent 工具集持续打磨。

---

## 💬 交流群与反馈

- **QQ 交流群**：**`1054152586`**（自愿加入，欢迎反馈体验、排查通道问题或技术交流）
- **应用内反馈**：`设置 → 反馈`（支持提交并接收作者回复）
- **GitHub Issues**：[提交 Bug 或功能建议](https://github.com/xiaodianshiuwu/QuarkDriveLite/issues)
- **安全漏洞上报**：请参阅 [安全策略 (SECURITY.md)](SECURITY.md)，切勿在公开 Issue 中披露未修复漏洞或账号凭据

---

## 🛠️ 从公开源码构建与开发验证

环境要求：**Rust stable**、**Node.js ≥ 24** 及对应平台的 [Tauri 2 构建依赖](https://v2.tauri.app/start/prerequisites/)：

```sh
git clone https://github.com/xiaodianshiuwu/QuarkDriveLite.git
cd QuarkDriveLite
npm ci --ignore-scripts
npm start
```

> ✅ **公开源码完整可用**：从本公开仓库直接编译**无需作者服务器或任何闭源源码**，即可获得**完整的开源高速下载/上传与快传引擎（`crates/quark-transfer/src/engine/`，`engineKind = "open-source"`）**，以及登录、外链浏览与免转存直下、目录管理、在线预览、云工具、AI 实验室 / MCP、队列持久化与全部自动化测试；仅不包含作者私有的可选在线 Hub 服务覆盖层（内置离线 `hub.rs` 空桩，不向作者服务器发请求）。如需开箱即用或可选官方在线更新通道，可直接下载 [**GitHub Releases 官方预编译版**](https://github.com/xiaodianshiuwu/QuarkDriveLite/releases/latest)。

<details>
<summary>展开查看常用开发与验证命令</summary>

```sh
npm run check                  # JS 语法 / JSON 配置 + Rust workspace 静态检查
npm run test:rust              # Rust 公开工作区单元测试
npm test                       # 前端契约、UI 与无头 Chrome 全量 DOM 回归
node test/web-headless.test.js # Linux / 无桌面 quark-web 服务与访问隔离实测
npm run verify:native          # 原生 WebView 端到端冒烟验证
npm run verify:all             # 一键执行公开仓库标准全链路验证
npm run build                  # 构建当前平台公开源码版应用包
node scripts/build-android.mjs --abi arm64-v8a --release --test  # 构建 Android 原生 ARM64 APK 并运行单测
```

</details>

---

## 📚 文档与许可

- **文档导航**：[English README](README.en.md) · [**Linux 全系列配置教程**](docs/LINUX_GUIDE.md) · [**Docker 与 NAS 部署手册**](docs/DOCKER_AND_NAS.md) · [Android 原生客户端指南](docs/ANDROID.md) · [产品说明](docs/PRODUCT.md) · [更新日志](CHANGELOG.md) · [平台支持与 Web 部署](docs/PLATFORM_SUPPORT.md) · [Tauri + Rust 架构](docs/TAURI_ARCHITECTURE.md) · [开发说明](docs/DEVELOPMENT.md) · [IPC 桥接契约](docs/IPC_CONTRACT.md) · [接口实测笔记](docs/API_NOTES.md) · [参与贡献](CONTRIBUTING.md) · [安全策略](SECURITY.md) · [行为准则](CODE_OF_CONDUCT.md) · [第三方组件清单](THIRD_PARTY_LICENSES.md)
- **开源许可**：本项目全部客户端源码（含桌面端、无桌面 Web 端、Android 原生端与完整高速传输引擎）统一采用 **[GNU AGPL-3.0-only](LICENSE)** 开源发布。

如果觉得顺手轻量，欢迎点一个 **Star ⭐** 支持！感谢 `@JingYu520626`、`@HuskeyDev` 等社区贡献者的提交与建议。
