# Linux 全发行版安装、配置与排障完全指南

欢迎使用 **夸克网盘极简版（Quark Drive Lite）** Linux 客户端！  
无论你是刚接触 Linux 桌面的新手（Ubuntu、Linux Mint、Deepin、银河麒麟、统信 UOS、Steam Deck），还是习惯折腾 Arch、Fedora、NixOS、树莓派或无桌面服务器的老玩家，这份指南都能帮你 **在 1 分钟内选对安装包、装好即用，并一站式解决几乎所有常见环境问题**。

> 💡 **快速导航**
> 1. [30 秒傻瓜选包决策表](#1-30-秒傻瓜选包决策表)
> 2. [最省心方式：一条命令自动体检并安装](#2-最省心方式一条命令自动体检并安装)
> 3. [分发行版手把手安装与配置教程](#3-分发行版手把手安装与配置教程)
>    - [3.1 Ubuntu / Debian / Linux Mint / Pop!_OS / Zorin OS](#31-ubuntu--debian--linux-mint--pop_os--zorin-os)
>    - [3.2 Fedora / Nobara / openSUSE / Rocky Linux / AlmaLinux / RHEL](#32-fedora--nobara--opensuse--rocky-linux--almalinux--rhel)
>    - [3.3 Arch Linux / Manjaro / EndeavourOS / CachyOS（官方 AUR）](#33-arch-linux--manjaro--endeavouros--cachyos官方-aur)
>    - [3.4 国产桌面系统（银河麒麟 V10 SP1 / 统信 UOS 20 / Deepin 20·23 / openKylin）](#34-国产桌面系统银河麒麟-v10-sp1--统信-uos-20--deepin-2023--openkylin)
>    - [3.5 Steam Deck (SteamOS) / Fedora Silverblue / 不可变系统 / Flatpak](#35-steam-deck-steamos--fedora-silverblue--不可变系统--flatpak)
>    - [3.6 NixOS / Home Manager（官方 Flake）](#36-nixos--home-manager官方-flake)
>    - [3.7 树莓派 4/5 / ARM64 单板机 / 无桌面服务器 / VPS / NAS](#37-树莓派-45--arm64-单板机--无桌面服务器--vps--nas)
> 4. [Linux 桌面高频问题一站式排障（8 大真痛点）](#4-linux-桌面高频问题一站式排障8-大真痛点)
> 5. [常用命令行参数与数据目录速查](#5-常用命令行参数与数据目录速查)

> 📦 **官方下载地址**：所有正式版与测试版均发布在 [GitHub Releases](https://github.com/xiaodianshiuwu/QuarkDriveLite/releases)。  
> 详细 ABI 基线与测试矩阵见 [PLATFORM_SUPPORT.md](PLATFORM_SUPPORT.md)；Docker / NAS / 反向代理专篇见 [DOCKER_AND_NAS.md](DOCKER_AND_NAS.md)。

---

## 1. 30 秒傻瓜选包决策表

不用纠结什么是 `glibc`、`WebKitGTK` 或 `musl`——直接按你的**系统和使用场景**对号入座即可。

> **先确认你的 CPU 架构**（普通台式机/笔记本几乎都是 `x64`，树莓派/飞腾/鲲鹏/Apple Silicon 虚拟机通常是 `arm64`）：  
> 在终端运行 `uname -m`：`x86_64` 对应 **`x64`**，`aarch64` 对应 **`arm64`**。

| 你的系统 / 使用场景 | 唯一推荐方案 | 对应安装包 / 方式 | 为什么选它？ |
| :--- | :--- | :--- | :--- |
| **拿不准该下哪个（任意带桌面的 Linux）** | **智能一键安装脚本** | [`install-linux-desktop.sh`](../packaging/linux/install-linux-desktop.sh) | 自动检测系统、版本、架构与缺失依赖，自动挑出最稳的安装方式 |
| **Ubuntu 22.04 / 24.04+、Debian 12/13、Linux Mint 21/22、Pop!_OS 22.04+、Zorin OS 17+** | **原生 `.deb` 安装包** | `QuarkDriveLite-<版本>-Linux-<x64\|arm64>.deb` | 融入系统应用菜单与 APT 管理，启动最快、占用最小 |
| **Ubuntu 20.04、Debian 10/11、Linux Mint 20 等较老系统** | **通用智能 AppImage** | `QuarkDriveLite-<版本>-Linux-<x64\|arm64>.AppImage` | 老系统缺少 `libwebkit2gtk-4.1-0`，AppImage 会自动启用内置兼容运行时 |
| **Fedora 36–41+、Nobara** | **原生 `.rpm` 安装包** | `QuarkDriveLite-<版本>-Linux-<x64\|arm64>.rpm` | 融入 DNF 管理与系统菜单，原生硬件加速 |
| **Rocky Linux 8/9、AlmaLinux 8/9、RHEL 8/9、openSUSE** | **通用智能 AppImage** | `QuarkDriveLite-<版本>-Linux-<x64\|arm64>.AppImage` | Rocky/Alma 8–9 官方与 EPEL 均不提供 `webkit2gtk4.1`，AppImage 开箱即用 |
| **Arch Linux、Manjaro、EndeavourOS、CachyOS** | **官方 AUR 包** | `quark-drive-lite-bin`（桌面）或 `quark-drive-lite-web-bin`（无桌面） | 跟着 pacman 生态统一管理与卸载，免编译秒装 |
| **银河麒麟 V10 SP1、统信 UOS 20、Deepin 20** | **通用智能 AppImage** | `QuarkDriveLite-<版本>-Linux-<x64\|arm64>.AppImage` | 内置双模式兼容运行时，无需折腾系统库；若无 FUSE 2 加 `--appimage-extract-and-run` |
| **Deepin 23、openKylin** | **先用 `--doctor` 检测（或直接用 AppImage）** | [`install-linux-desktop.sh`](../packaging/linux/install-linux-desktop.sh) / `.AppImage` | 有 `libwebkit2gtk-4.1-0` 时可选 `.deb`，否则直接跑通用 AppImage 零风险 |
| **Steam Deck (SteamOS)、Fedora Silverblue / Kinoite 等不可变系统** | **通用智能 AppImage**（或本地构建 Flatpak） | `QuarkDriveLite-<版本>-Linux-x64.AppImage` | 不改动只读系统分区、不重启即用，且自带应用内原位自更新 |
| **NixOS / Home Manager** | **官方 Nix Flake** | [`flake.nix`](../flake.nix)（桌面或 `nixosModules.quark-web`） | 声明式配置，桌面端与 Web 端开箱即用 |
| **树莓派 4/5、ARM64 单板机、无桌面 VPS、SSH 服务器** | **全静态 Web 版（Systemd）** | [`install-quark-web.sh`](../packaging/systemd/install-quark-web.sh) / `*-Web.tar.gz` | 零桌面/零 glibc 依赖，在任意电脑/手机浏览器里操作网盘 |
| **群晖、威联通、飞牛 fnOS、Unraid、绿联等 NAS** | **Docker Compose** | `ghcr.io/xiaodianshiuwu/quarkdrivelite:beta` | 一键容器化运行（`v1.6.0` 正式版发布后提供 `:latest`），详见 [DOCKER_AND_NAS.md](DOCKER_AND_NAS.md) |

---

## 2. 最省心方式：一条命令自动体检并安装

如果你不想手动翻找版本号、分辨架构或查系统缺了什么库，直接用官方维护的两条自动化脚本即可。

### 2.1 有图形桌面的 Linux：桌面端智能安装器

脚本位置：[`packaging/linux/install-linux-desktop.sh`](../packaging/linux/install-linux-desktop.sh)。  
它会先检查你的发行版、架构、显示环境（Wayland / X11）、显卡与系统库，再自动决定安装 `.deb`、`.rpm` 还是通用 `.AppImage`，并帮你配好桌面菜单图标。

```bash
# 第一步（强烈推荐）：只做只读体检，不改动任何系统文件，告诉你当前环境最适合哪种装法
curl -fsSL https://raw.githubusercontent.com/xiaodianshiuwu/QuarkDriveLite/main/packaging/linux/install-linux-desktop.sh \
  | bash -s -- --doctor

# 第二步：先预览将要执行的安装计划（空跑，不实际安装）
curl -fsSL https://raw.githubusercontent.com/xiaodianshiuwu/QuarkDriveLite/main/packaging/linux/install-linux-desktop.sh \
  | bash -s -- --dry-run

# 第三步：一键自动安装最新正式版（按体检结果自动选择 deb / rpm / appimage）
curl -fsSL https://raw.githubusercontent.com/xiaodianshiuwu/QuarkDriveLite/main/packaging/linux/install-linux-desktop.sh \
  | bash
```

**安装器常用进阶选项**（可按需拼接在 `bash -s --` 后面）：

| 参数 | 作用 | 示例 |
| :--- | :--- | :--- |
| `--doctor` | 仅输出本机 Linux 运行环境体检报告与安装建议，不做任何修改 | `... \| bash -s -- --doctor` |
| `--dry-run` | 仅打印将下载与安装的步骤，不真正写入磁盘 | `... \| bash -s -- --dry-run` |
| `--method auto\|deb\|rpm\|appimage` | 手动指定安装形态（默认 `auto` 自动择优） | `... \| bash -s -- --method appimage` |
| `--version <ver>` | 安装指定版本（如 `1.5.1`） | `... \| bash -s -- --version 1.5.1` |
| `--prerelease` | 安装最新预发布测试版（Beta / RC） | `... \| bash -s -- --prerelease` |
| `--software-rendering` | 在生成的启动项中默认启用软件渲染（NVIDIA / 虚拟机防白屏） | `... \| bash -s -- --software-rendering` |
| `--x11` | 在生成的启动项中默认强制 X11 后端（解决 Wayland 输入法或窗口异常） | `... \| bash -s -- --x11` |
| `--uninstall` | 卸载由安装器部署的客户端（默认保留你的登录资料与下载文件） | `... \| bash -s -- --uninstall` |

> 💡 **已经装好客户端了？** 打开客户端进入 **「设置 → 诊断与帮助」**，内置了可视化 **Linux 运行环境与配置助手** 卡片和交互式 **Linux 环境配置向导** 弹窗，可以直接查看本机诊断结果并一键复制排障命令！

### 2.2 无桌面服务器 / 树莓派 / VPS / NAS：无头 Web 服务一键部署

没有屏幕或只通过 SSH 连接的 Linux 机器，请安装全静态 `musl` 编制的 `quark-web` 服务（不需要桌面、GTK、X11、Wayland 或 Node.js），安装后在自己的电脑/手机浏览器中即可操作夸克网盘：

```bash
# 裸机 Systemd 一键安装（先预览可执行 bash -s -- --dry-run）
curl -fsSL https://raw.githubusercontent.com/xiaodianshiuwu/QuarkDriveLite/main/packaging/systemd/install-quark-web.sh \
  | sudo bash
```

如果机器上已经装好 Docker（例如群晖、威联通、飞牛 fnOS、Unraid 或普通云服务器），直接拉取多架构官方镜像 `ghcr.io/xiaodianshiuwu/quarkdrivelite:beta`（`v1.6.0` 正式版发布后提供 `:latest`）会更省心，完整步骤见 [Docker / NAS 部署指南](DOCKER_AND_NAS.md)。

---

## 3. 分发行版手把手安装与配置教程

下面按发行版家族拆解手动安装、启动、创建应用图标、升级、卸载与推荐配套依赖。命令中的 `<版本>` 请替换为 [GitHub Releases](https://github.com/xiaodianshiuwu/QuarkDriveLite/releases) 的实际版本号（例如 `1.5.1`），`<架构>` 按 `uname -m` 结果替换为 `x64` 或 `arm64`。

---

### 3.1 Ubuntu / Debian / Linux Mint / Pop!_OS / Zorin OS

先分清系统代际——判断标准很简单，系统里有没有 `libwebkit2gtk-4.1-0`：

- **现代版本（推荐 `.deb`）**：Ubuntu 22.04 / 24.04+、Debian 12 (Bookworm) / 13 (Trixie)、Linux Mint 21/22、Pop!_OS 22.04+、Zorin OS 17+（`glibc ≥ 2.34` 且官方源内置 `libwebkit2gtk-4.1-0`）。
- **较老版本（请用通用 `.AppImage`）**：Ubuntu 20.04、Debian 10/11、Linux Mint 20（官方源缺少 `libwebkit2gtk-4.1-0`，不要强装 `.deb`，直接使用通用 AppImage 会自动切入隔离兼容运行时）。

#### 方式 A：现代系统安装 `.deb`（推荐）

```bash
# 1. 更新软件源索引并安装下载好的 .deb 包（apt 会自动补齐系统依赖）
sudo apt update
sudo apt install ./QuarkDriveLite-<版本>-Linux-x64.deb
# ARM64 设备（如树莓派 5 运行 64 位系统）把 x64 换成 arm64 即可
```

- **启动与应用菜单图标**：安装后会自动注册应用菜单图标，在桌面启动器里搜索 **「Quark Drive Lite」** 或 **「夸克网盘极简版」** 即可打开；也可在终端执行：
  ```bash
  quark-drive-lite-tauri
  ```
- **升级**：支持在应用内通过系统更新入口（PackageKit）一键更新；也可下载新版 `.deb` 后执行同一条 `sudo apt install ./QuarkDriveLite-<新版本>-Linux-x64.deb` 覆盖升级（如需强制重装同版本可追加 `--reinstall`）。
- **卸载**：
  ```bash
  sudo apt remove quark-drive-lite
  ```
  > 卸载程序不会删除 `~/.local/share/cn.quarkdrive.lite.tauri` 中的账号配置与已下载文件；如需彻底清理，手动删除该目录即可。
- **推荐配套依赖**（修复部分精简桌面下无法播放视频或文件选择框异常）：
  ```bash
  # 在线视频/音频预览解码器（GStreamer）
  sudo apt install gstreamer1.0-plugins-good gstreamer1.0-plugins-bad gstreamer1.0-plugins-ugly gstreamer1.0-libav

  # 原生文件选择框门户（.deb 已默认 Recommends，如精简安装时被跳过可手动补装）
  sudo apt install xdg-desktop-portal xdg-desktop-portal-gtk
  ```

#### 方式 B：Ubuntu 20.04 / Debian 10–11 等老系统使用通用 `.AppImage`

```bash
# 1. 赋予可执行权限并移动到固定目录（避免误删下载文件夹里的文件）
mkdir -p ~/Applications
mv ./QuarkDriveLite-<版本>-Linux-x64.AppImage ~/Applications/
chmod +x ~/Applications/QuarkDriveLite-<版本>-Linux-x64.AppImage

# 2. 创建桌面应用菜单图标（会自动写入 ~/.local/share/applications/quark-drive-lite.desktop）
~/Applications/QuarkDriveLite-<版本>-Linux-x64.AppImage --linux-install-desktop

# 3. 直接启动
~/Applications/QuarkDriveLite-<版本>-Linux-x64.AppImage
```

> **提示**：如果运行报错 `dlopen(): error loading libfuse.so.2`（Ubuntu 22.04/24.04 默认不再预装 FUSE 2），有两个办法：
> 1. **免安装任何库（推荐）**：直接加上 `--appimage-extract-and-run` 参数运行；
> 2. **或者安装 FUSE 2**：Ubuntu 24.04+ 运行 `sudo apt install libfuse2t64`，Ubuntu 22.04 / Debian 12 运行 `sudo apt install libfuse2`。
>
> **升级与卸载**：AppImage 支持在客户端内直接原位自动更新（带 Ed25519 签名与 SHA-256 校验，新版启动失败会自动回滚）；卸载只需删除 `~/Applications/` 下的 `.AppImage` 文件以及 `~/.local/share/applications/quark-drive-lite.desktop`。

---

### 3.2 Fedora / Nobara / openSUSE / Rocky Linux / AlmaLinux / RHEL

先看兼容性边界（非常重要，省得走弯路）：

- **Fedora 36–41+ / Nobara**：官方源自带 `webkit2gtk4.1` 与 `gtk3`，直接装 **`.rpm`** 最省心。
- **Rocky Linux 8/9、AlmaLinux 8/9、RHEL 8/9**：官方仓库及 CRB + EPEL **均未提供 `webkit2gtk4.1`**（只有旧版 `webkit2gtk3` / 4.0），`.rpm` 会提示依赖缺失。**请直接选用通用 `.AppImage`（桌面）或全静态 `musl` Web 版（服务器）**，已在 Rocky 8/9 与 AlmaLinux 9 容器中实测通过。
- **openSUSE Tumbleweed / Leap**：Tumbleweed 如有 `libwebkit2gtk-4_1-0` 也可尝试，但包名命名体系与 Fedora 不同；为了避免依赖名差异报错，**优先推荐通用 `.AppImage` 或桌面一键安装器**。

#### Fedora / Nobara 安装 `.rpm`

```bash
# 1. 安装（dnf 会自动拉取 webkit2gtk4.1、gtk3 等依赖）
sudo dnf install ./QuarkDriveLite-<版本>-Linux-x64.rpm
```

- **启动与图标**：安装后自动出现在系统应用菜单中；终端启动命令为 `quark-drive-lite-tauri`。
- **升级**：支持应用内通过 PackageKit 更新，或下载新版后运行 `sudo dnf upgrade ./QuarkDriveLite-<新版本>-Linux-x64.rpm`。
- **卸载**：
  ```bash
  sudo dnf remove quark-drive-lite
  ```
- **推荐配套依赖**（视频预览与文件门户）：
  ```bash
  # 文件选择门户（GNOME / GTK 桌面；KDE Plasma 请把 gtk 换成 xdg-desktop-portal-kde）
  sudo dnf install xdg-desktop-portal xdg-desktop-portal-gtk

  # 在线视频预览（基础开源解码器；播放 H.264/MP4 需先启用 RPM Fusion Free 仓库再装 gstreamer1-libav）
  sudo dnf install gstreamer1-plugins-good gstreamer1-plugins-bad-free gstreamer1-libav
  ```

#### Rocky Linux / AlmaLinux / RHEL / openSUSE 使用通用 `.AppImage`

```bash
mkdir -p ~/Applications
mv ./QuarkDriveLite-<版本>-Linux-x64.AppImage ~/Applications/
chmod +x ~/Applications/QuarkDriveLite-<版本>-Linux-x64.AppImage

# 创建桌面菜单快捷方式
~/Applications/QuarkDriveLite-<版本>-Linux-x64.AppImage --linux-install-desktop

# 启动（如提示缺少 libfuse.so.2，可追加 --appimage-extract-and-run，
# 或安装 fuse-libs / libfuse2）
~/Applications/QuarkDriveLite-<版本>-Linux-x64.AppImage
```

---

### 3.3 Arch Linux / Manjaro / EndeavourOS / CachyOS（官方 AUR）

仓库在 [`packaging/aur/`](../packaging/aur/README.md) 维护了 **3 套官方 Arch 打包配置**（随版本自动同步校验）：

| 包名 | 构建方式 | 支持架构 | 适用人群 |
| :--- | :--- | :--- | :--- |
| **`quark-drive-lite-bin`** | 解包官方 `.deb` 二进制，**免编译秒装** | `x86_64`（可选 `aarch64`） | **推荐大多数桌面用户** |
| **`quark-drive-lite`** | 从 AGPL-3.0 官方源码 Tag 本地 Cargo 编译 | `x86_64`、`aarch64` | 喜欢源码编译、ARM64 Arch 桌面，或希望自动安装 AppStream 元数据的用户 |
| **`quark-drive-lite-web-bin`** | 安装全静态 `musl` 无头 Web 服务 + 硬化 systemd 服务 | `x86_64`、`aarch64` | 无桌面 Arch 服务器、树莓派、NAS |

#### 安装方式一：从本仓库本地构建安装（随时可用，不依赖 AUR 同步延迟）

```bash
git clone https://github.com/xiaodianshiuwu/QuarkDriveLite.git
cd QuarkDriveLite

# 桌面免编译版（推荐）
cd packaging/aur/quark-drive-lite-bin && makepkg -si

# 或者：桌面源码编译版（支持 x86_64 / aarch64）
# cd packaging/aur/quark-drive-lite && makepkg -si

# 或者：无桌面 Web 服务版
# cd packaging/aur/quark-drive-lite-web-bin && makepkg -si
```

#### 安装方式二：使用 AUR 助手（如 `paru` / `yay`）

当新版已同步至 AUR 后，可直接安装与随系统升级：

```bash
yay -S quark-drive-lite-bin
# 或 paru -S quark-drive-lite-bin
```

- **启动与图标**：自动安装 `.desktop` 菜单项与图标；终端可执行 `quark-drive-lite` 或 `quark-drive-lite-tauri`。
- **升级**：使用 AUR 助手运行 `yay -Syu` / `paru -Syu`，或拉取最新仓库代码后重新 `makepkg -si`。
- **卸载**：
  ```bash
  sudo pacman -Rns quark-drive-lite-bin
  # 源码包为 quark-drive-lite，Web 包为 quark-drive-lite-web-bin
  ```
- **强烈建议安装的桌面可选依赖**（已在 `PKGBUILD` 的 `optdepends` 标出）：
  ```bash
  # 在线音视频预览解码（H.264 / MP4 / 音频）
  sudo pacman -S --needed gst-plugins-good gst-libav

  # 原生文件选择框与「打开所在文件夹」门户（按桌面二选一或组合安装）：
  # GNOME / XFCE / 通用 GTK：
  sudo pacman -S --needed xdg-desktop-portal xdg-desktop-portal-gtk
  # KDE Plasma：
  # sudo pacman -S --needed xdg-desktop-portal xdg-desktop-portal-kde
  # Hyprland：
  # sudo pacman -S --needed xdg-desktop-portal xdg-desktop-portal-hyprland xdg-desktop-portal-gtk
  ```

#### 无桌面 Arch 配置 `quark-drive-lite-web-bin`

安装后 pacman 会自动创建低权限系统用户 `quark-web`、配置文件 `/etc/quark-drive-lite-web/env` 与加密数据目录 `/var/lib/quark-drive-lite-web`：

```bash
# 按需修改监听地址/端口/白名单（默认 127.0.0.1:8787）
sudo nano /etc/quark-drive-lite-web/env

# 启动并设置开机自启
sudo systemctl enable --now quark-web.service

# 查看自动生成的 Web 访问密钥
sudo cat /var/lib/quark-drive-lite-web/web-access.key
```

---

### 3.4 国产桌面系统（银河麒麟 V10 SP1 / 统信 UOS 20 / Deepin 20·23 / openKylin）

国产桌面系统往往面向长期稳定办公，底层 `glibc` 和 `WebKitGTK` 版本偏保守（例如麒麟 V10 SP1 为 `glibc 2.31`、统信 UOS 20 为 `glibc 2.28`），直接装 `.deb` 经常因为缺少 `libwebkit2gtk-4.1-0` 而失败。

为此，夸克网盘极简版专门打造了 **双模式智能 AppImage**（同时提供 **x64** 与 **ARM64** 两个架构版本，覆盖海光/兆芯 x86 整机以及 **飞腾 / 鲲鹏等 ARM64 整机**）：

- 在新系统（如较新的 Deepin 23 / openKylin 2.0）上自动走原生 GPU 加速；
- 在老系统（银河麒麟 V10 SP1 / 统信 UOS 20 / Deepin 20）上，启动器会**自动检测宿主机 `glibc` / `libstdc++`，无感切换为内置隔离兼容运行时**（自带私有 `libc`/`libstdc++` 与 Mesa 软件渲染，且完全不改动、不污染系统原有库）。

> ⚠️ **诚实验证说明**：按照 [PLATFORM_SUPPORT.md](PLATFORM_SUPPORT.md) 的验证标准，目前 **银河麒麟 V10 SP1** 与 **统信 UOS 20** 已基于同基线 `glibc` 容器（`ubuntu:20.04` / `debian:11` 与 `debian:10` / `rockylinux:8`）完成 ABI 模拟与启动验证，**真实物理机表现仍待更多社区用户反馈**。如果你在真实麒麟/UOS/飞腾/鲲鹏机器上使用，遇到任何现象都欢迎附带诊断信息反馈！

#### 手把手安装与启动步骤

```bash
# 1. 确认 CPU 架构（x86_64 下载 Linux-x64.AppImage；aarch64 飞腾/鲲鹏 下载 Linux-arm64.AppImage）
uname -m

# 2. 放到用户目录并赋予执行权限（也可以在文件管理器里右键文件 → 属性 → 权限 → 勾选「允许作为程序执行」）
mkdir -p ~/Applications
mv ./QuarkDriveLite-<版本>-Linux-<x64或arm64>.AppImage ~/Applications/
chmod +x ~/Applications/QuarkDriveLite-<版本>-Linux-<x64或arm64>.AppImage

# 3. 如果系统没有安装 FUSE 2 或报 libfuse.so.2 错误，加 --appimage-extract-and-run 即可免挂载直接运行
~/Applications/QuarkDriveLite-<版本>-Linux-<x64或arm64>.AppImage --appimage-extract-and-run

# 4. 顺手生成开始菜单/启动器图标（以后直接从桌面菜单点开）
~/Applications/QuarkDriveLite-<版本>-Linux-<x64或arm64>.AppImage --appimage-extract-and-run --linux-install-desktop
```

- **确认是否已进入兼容模式**：
  ```bash
  ~/Applications/QuarkDriveLite-<版本>-Linux-<x64或arm64>.AppImage --appimage-extract-and-run --qdl-compat-info
  ```
- **遇到图形环境特殊限制时的零依赖保底方案**：如果单位内网环境禁用了某些桌面沙箱或图形库，可以直接运行同架构的 **全静态 `musl` Web 版**（`QuarkDriveLite-<版本>-Linux-<x64或arm64>-Web.tar.gz`），解压后执行 `./quark-web`，然后用系统自带的奇安信/360/统信浏览器打开 `http://127.0.0.1:8787/`，100% 绕开所有桌面库差异！
- **Deepin 23 / openKylin 补充**：可以先运行一键安装器的体检模式（`install-linux-desktop.sh --doctor`），若检测到系统已有满足条件的 `libwebkit2gtk-4.1-0`，按提示使用 `.deb`；否则直接用通用 AppImage 最稳妥。
- **升级与卸载**：AppImage 支持在应用内一键原位更新（如无外网可手动替换新文件）；卸载直接删除 `.AppImage` 文件和 `~/.local/share/applications/quark-drive-lite.desktop`。

---

### 3.5 Steam Deck (SteamOS) / Fedora Silverblue / 不可变系统 / Flatpak

Steam Deck（SteamOS 桌面模式）、Fedora Silverblue / Kinoite、Bazzite、NixOS 等不可变（Immutable）系统的根目录默认只读，或者系统更新时会重置叠加包。

#### 方案 A：通用 AppImage（当前最推荐，零编译、不改系统分区、支持自更新）

在 Steam Deck 上先切换到 **桌面模式（Desktop Mode）**，或在 Silverblue / Kinoite 终端中执行：

```bash
mkdir -p ~/Applications
mv ~/Downloads/QuarkDriveLite-<版本>-Linux-x64.AppImage ~/Applications/
chmod +x ~/Applications/QuarkDriveLite-<版本>-Linux-x64.AppImage

# 创建应用菜单图标（KDE / GNOME 启动器即可搜到）
~/Applications/QuarkDriveLite-<版本>-Linux-x64.AppImage --linux-install-desktop
```

- **Steam Deck 小技巧**：如需在游戏模式下快速打开，在桌面模式打开 Steam → **添加非 Steam 游戏** → 选择 `~/Applications/QuarkDriveLite-<版本>-Linux-x64.AppImage`。
- **升级与卸载**：应用内直接原位自更新；卸载只需删掉 `.AppImage` 与 `~/.local/share/applications/quark-drive-lite.desktop`。

#### 方案 B：Flatpak 本地构建（严格沙箱隔离）

仓库已内置基于 `org.gnome.Platform//47` 的官方 Flatpak 清单 [`packaging/flatpak/cn.quarkdrive.lite.tauri.yml`](../packaging/flatpak/cn.quarkdrive.lite.tauri.yml)（应用 ID：`cn.quarkdrive.lite.tauri`）。

> ℹ️ **说明**：Flatpak 清单目前用于本地评估与沙箱隔离构建，**暂未上架 Flathub 也未纳入 CI 正式产物**（详见 [PLATFORM_SUPPORT.md](PLATFORM_SUPPORT.md)）。如你希望以 Flatpak 沙箱形式运行，可按下面步骤在本地构建安装：

```bash
# 1. 安装 Flatpak 构建工具与 GNOME 47 运行时 + Rust 扩展
flatpak install --user flathub \
  org.gnome.Platform//47 \
  org.gnome.Sdk//47 \
  org.freedesktop.Sdk.Extension.rust-stable//24.08

# 2. 克隆源码并离线预拉取 Cargo 依赖（flatpak-builder 沙箱内默认断网）
git clone https://github.com/xiaodianshiuwu/QuarkDriveLite.git
cd QuarkDriveLite
mkdir -p .cargo
cargo vendor --locked vendor > .cargo/config.toml

# 3. 构建并安装到当前用户
flatpak-builder --user --install --force-clean build-flatpak \
  packaging/flatpak/cn.quarkdrive.lite.tauri.yml

# 4. 启动
flatpak run cn.quarkdrive.lite.tauri
```

- **Flatpak 目录授权**：清单默认授权访问你的 **下载目录（`xdg-download`）** 和 **文档目录（`xdg-documents`）**。如果你想把文件下载到外接硬盘、SD 卡（如 Steam Deck 的 `/run/media/mmcblk0p1`）或其他目录，可额外放行（也可用图形工具 Flatseal 设置）：
  ```bash
  flatpak override --user --filesystem=/run/media/mmcblk0p1 cn.quarkdrive.lite.tauri
  ```
- **卸载**：`flatpak uninstall --user cn.quarkdrive.lite.tauri`

---

### 3.6 NixOS / Home Manager（官方 Flake）

仓库根目录内置了完整 [`flake.nix`](../flake.nix)（支持 `x86_64-linux` 与 `aarch64-linux`），提供以下输出：

- `packages.<system>.default`（Linux 下等同于 `quark-drive-lite` 桌面端，已自动封装 `gtk3`、`webkitgtk_4_1`、`gst-plugins-base`/`good`、`gst-libav` 及 `.desktop` 图标）
- `packages.<system>.quark-web`（无头 Web 服务）
- `nixosModules.quark-web`（声明式 NixOS Systemd 服务模块，含目录权限、防火墙开关与沙箱加固）

#### 快速试用（不写入系统配置）

```bash
# 直接运行桌面客户端
nix run github:xiaodianshiuwu/QuarkDriveLite

# 或直接运行无头 Web 服务
nix run github:xiaodianshiuwu/QuarkDriveLite#quark-web -- --help
```

#### 加入 NixOS 系统配置（桌面端 + 可选无头 Web 服务）

在你的 `/etc/nixos/flake.nix` 中添加 `inputs`：

```nix
{
  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";
    quark-drive-lite.url = "github:xiaodianshiuwu/QuarkDriveLite";
  };

  outputs = { self, nixpkgs, quark-drive-lite, ... }: {
    nixosConfigurations.my-host = nixpkgs.lib.nixosSystem {
      system = "x86_64-linux"; # ARM64 改为 "aarch64-linux"
      modules = [
        ./configuration.nix
        quark-drive-lite.nixosModules.quark-web
        ({ pkgs, ... }: {
          # 1. 安装桌面客户端（系统级）
          environment.systemPackages = [
            quark-drive-lite.packages.${pkgs.stdenv.hostPlatform.system}.quark-drive-lite
          ];

          # 2. （可选）启用无头 Web 服务（不需要可整段删掉）
          services.quark-drive-lite-web = {
            enable = true;
            bind = "127.0.0.1";        # 局域网访问改为 "0.0.0.0"
            port = 8787;
            allowedHosts = [ ];        # 反代/局域网访问时填写如 [ "nas.local" "quark.example.com" ]
            dataDir = "/var/lib/quark-drive-lite-web";
            downloadDir = "/var/lib/quark-drive-lite-web/downloads";
            # environmentFile = "/run/secrets/quark-web.env"; # 可选：放置 QDL_WEB_ACCESS_KEY 等密钥
            openFirewall = false;
          };
        })
      ];
    };
  };
}
```

> **Home Manager 用户级安装桌面端**：在 Home Manager 模块的 `home.packages` 中加入 `quark-drive-lite.packages.${pkgs.stdenv.hostPlatform.system}.quark-drive-lite` 即可。

- **升级**：`nix flake update quark-drive-lite && sudo nixos-rebuild switch`
- **查看 NixOS Web 服务状态与密钥**（注意 NixOS 模块服务名为 `quark-drive-lite-web.service`）：
  ```bash
  systemctl status quark-drive-lite-web.service
  sudo cat /var/lib/quark-drive-lite-web/web-access.key
  ```
- **卸载**：从配置中移除包或把 `services.quark-drive-lite-web.enable = false;`，再执行 `sudo nixos-rebuild switch`。

---

### 3.7 树莓派 4/5 / ARM64 单板机 / 无桌面服务器 / VPS / NAS

夸克网盘极简版的无桌面服务 **`quark-web`** 采用 **Rust + `musl` 全静态链接**，同时发布 **x64**（`x86_64`）与 **ARM64**（`aarch64`）两个包：
- **零 glibc / libstdc++ / GTK / X11 / Wayland / Node.js 依赖**，只要 Linux 内核 ≥ 3.15 就能跑（包括 Alpine、Debian、Ubuntu、Raspberry Pi OS、Armbian、Rocky/AlmaLinux、OpenWrt 容器等）；
- 内嵌与桌面客户端完全一致的现代 Web 界面和完整开源高速传输引擎；
- **默认仅监听 `127.0.0.1:8787`** 并强制校验访问密钥，默认安全不裸奔。

> 💡 **带显示器的树莓派 5（64 位 Raspberry Pi OS Bookworm / Ubuntu 24.04）** 也可以直接安装原生 ARM64 桌面端（`QuarkDriveLite-<版本>-Linux-arm64.deb` 或 `Linux-arm64.AppImage`），详见 [3.1 节](#31-ubuntu--debian--linux-mint--pop_os--zorin-os)。下面的步骤面向 **无桌面 / 24 小时挂机下载** 场景。

#### 方式 A：裸机 Systemd 一键安装（推荐，支持自动校验 SHA-256 与开机自启）

脚本位置：[`packaging/systemd/install-quark-web.sh`](../packaging/systemd/install-quark-web.sh)。

```bash
# 1. 先预览执行计划（无需 root）
curl -fsSL https://raw.githubusercontent.com/xiaodianshiuwu/QuarkDriveLite/main/packaging/systemd/install-quark-web.sh \
  | bash -s -- --dry-run

# 2. 一键安装并配置安全加固的 systemd 服务（升级也运行同一条命令，保留现有配置）
curl -fsSL https://raw.githubusercontent.com/xiaodianshiuwu/QuarkDriveLite/main/packaging/systemd/install-quark-web.sh \
  | sudo bash

# 3. 查看首次自动生成的 Web 访问密钥
sudo cat /var/lib/quark-drive-lite-web/web-access.key
```

常用运维命令：
```bash
sudo systemctl status quark-web.service             # 查看运行状态
sudo journalctl -u quark-web.service -f             # 实时查看日志
sudo nano /etc/quark-drive-lite-web/env             # 修改监听地址、下载目录或 Host 白名单
sudo systemctl restart quark-web.service            # 修改配置后重启生效
# 卸载（保留数据与配置）：
# sudo bash packaging/systemd/install-quark-web.sh --uninstall
# 彻底卸载并清除数据/系统用户：
# sudo bash packaging/systemd/install-quark-web.sh --uninstall --purge
```

> 非 systemd 系统（如 Alpine / OpenRC、WSL 或极简容器）可在安装时追加 `--no-systemd`。

#### 方式 B：手动解压运行（免 root，适合临时使用或个人账号挂机）

```bash
# 1. 下载对应架构的 *-Web.tar.gz 并解压（树莓派 / ARM64 把 x64 换成 arm64）
tar -xzf QuarkDriveLite-<版本>-Linux-x64-Web.tar.gz

# 2. 查看全部参数说明
./quark-web --help

# 3. 启动服务（默认监听 127.0.0.1:8787，资料保存在 ~/.local/share/quark-drive-lite-web）
./quark-web

# 如需后台常驻并指定资料目录：
# nohup ./quark-web --port 8787 --profile "$HOME/quark-web-data" > /tmp/quark-web.log 2>&1 &
```

#### 安全远程访问（推荐 SSH 隧道，不用开放公网端口！）

服务器保持默认 `127.0.0.1:8787` 不动，在**你自己的电脑终端**运行：

```bash
ssh -N -L 8787:127.0.0.1:8787 <用户名>@<服务器或树莓派IP>
```

保持该终端窗口开启，在你自己电脑浏览器打开 **`http://127.0.0.1:8787/`**，粘贴服务器上 `web-access.key` 文件里的密钥，扫码登录夸克即可开始远程下载或上传！

#### 方式 C：Docker / Podman / 主流 NAS / 反向代理

如果你希望用 Docker Compose、Podman、群晖 DSM、威联通 QNAP、飞牛 fnOS、Unraid、绿联 UGOS Pro，或配置 Nginx / Caddy / Traefik HTTPS 反向代理，请直接查看专篇文档：  
👉 **[Docker、NAS、反向代理与裸机 Linux 部署指南（DOCKER_AND_NAS.md）](DOCKER_AND_NAS.md)**

---

## 4. Linux 桌面高频问题一站式排障（8 大真痛点）

> 💡 **懒人捷径**：只要客户端还能打开界面，直接进入 **「设置 → 诊断与帮助」**，打开 **「Linux 环境配置向导」**，向导会根据你当前系统自动生成可直接复制的修复命令！如果目前打不开窗口或白屏，直接对照下面 8 个场景操作。

---

### 问题 1：打开白屏、黑屏、花屏或闪烁（常见于 NVIDIA 专有驱动 + Wayland / 虚拟机）

**原因**：WebKitGTK 在部分 NVIDIA 闭源驱动 + Wayland 组合、老旧核显或虚拟机 3D 加速环境下，DMA-BUF / 硬件合成可能出现渲染异常。

**第一步：在终端验证哪组参数能彻底恢复正常**

```bash
# 尝试 1：关闭 WebKit 硬件合成（解决 90% 的白屏/花屏）
quark-drive-lite-tauri --linux-software-rendering

# 尝试 2：NVIDIA + Wayland 下同时禁用 DMA-BUF 并切到 X11（最稳组合）
WEBKIT_DISABLE_DMABUF_RENDERER=1 quark-drive-lite-tauri --linux-x11 --linux-software-rendering

# 如果你用的是 AppImage，还可以尝试强制走内置隔离兼容运行时（含私载 Mesa 软件渲染）：
QDL_FORCE_COMPAT_LOADER=1 ~/Applications/QuarkDriveLite-*.AppImage
```

*(如果使用的是 AppImage，把命令里的 `quark-drive-lite-tauri` 换成你的 `.AppImage` 完整路径即可。)*

**第二步：永久写入桌面快捷方式（以后双击图标自动生效）**

- **方式 1：用客户端内置参数一键写入（最快捷，适用于 `.deb` / `.rpm` / AUR / AppImage）**：
  ```bash
  # 自动在 ~/.local/share/applications/quark-drive-lite.desktop 写入永久启动项
  quark-drive-lite-tauri --linux-install-desktop --linux-x11 --linux-software-rendering
  # AppImage 用户同理（如只需软件渲染可去掉 --linux-x11）：
  # ~/Applications/QuarkDriveLite-*.AppImage --linux-install-desktop --linux-software-rendering
  ```
- **方式 2：使用桌面一键安装器重配**：
  ```bash
  curl -fsSL https://raw.githubusercontent.com/xiaodianshiuwu/QuarkDriveLite/main/packaging/linux/install-linux-desktop.sh \
    | bash -s -- --software-rendering --x11
  ```
- **方式 3：手动微调 `.desktop`（如需附加 `WEBKIT_DISABLE_DMABUF_RENDERER=1` 等环境变量，升级不被覆盖）**：
  ```bash
  mkdir -p ~/.local/share/applications
  # 如果是 .deb/.rpm/AUR 安装的，先复制一份系统快捷方式到当前用户目录覆盖：
  cp /usr/share/applications/*quark*.desktop ~/.local/share/applications/quark-drive-lite.desktop 2>/dev/null || true

  # 编辑 ~/.local/share/applications/quark-drive-lite.desktop，把 Exec= 这一行改成例如：
  # Exec=env WEBKIT_DISABLE_DMABUF_RENDERER=1 /usr/bin/quark-drive-lite-tauri --linux-x11 --linux-software-rendering %U
  # （AppImage 用户则把路径换成你的 AppImage 绝对路径，并在后面追加 --linux-x11 --linux-software-rendering）
  nano ~/.local/share/applications/quark-drive-lite.desktop
  ```

---

### 问题 2：无法打中文（Fcitx5 / IBus 在 Wayland、X11、Hyprland、Sway 下失效）

**原因**：GTK3 / WebKitGTK 需要对应的输入法前端模块；在部分 Wayland 合成器（如 Hyprland、Sway 或某些未配置 GTK IM 变量的桌面）下，切到 XWayland（`--linux-x11`）或显式传入 `GTK_IM_MODULE` 能立刻恢复中文候选框。

**第一步：先确认安装了 GTK3 输入法前端模块**

```bash
# Ubuntu / Debian / Mint（Fcitx5 用户）：
sudo apt install fcitx5-frontend-gtk3
# Ubuntu / Debian / Mint（IBus 用户）：
sudo apt install ibus-gtk3

# Fedora（Fcitx5 / IBus）：
sudo dnf install fcitx5-gtk          # 或 ibus-gtk3

# Arch / Manjaro / EndeavourOS（Fcitx5 / IBus）：
sudo pacman -S --needed fcitx5-gtk   # 或 ibus
```

**第二步：按输入法与桌面测试启动**

```bash
# Fcitx5（通用 / Hyprland / Sway / Wayland 下无候选框时，走 XWayland 最稳）：
GTK_IM_MODULE=fcitx XMODIFIERS=@im=fcitx quark-drive-lite-tauri --linux-x11

# 如果你使用的是 Wayland 原生 text-input 协议（如新版 KDE Plasma 6 + Fcitx5 Wayland）：
GTK_IM_MODULE=wayland quark-drive-lite-tauri

# IBus（GNOME / Ubuntu 默认输入法）：
GTK_IM_MODULE=ibus XMODIFIERS=@im=ibus quark-drive-lite-tauri --linux-x11
```

测试能正常打字后，把上面生效的环境变量和 `--linux-x11` 按 **问题 1** 的方法写进 `~/.local/share/applications/quark-drive-lite.desktop` 的 `Exec=env ...` 中即可永久生效。

---

### 问题 3：AppImage 双击没反应 / 报错缺少 `libfuse2` / 菜单里找不到图标

按顺序排查这 3 件事，100% 解决：

1. **没有勾选可执行权限**：
   ```bash
   chmod +x ~/Applications/QuarkDriveLite-*.AppImage
   ```
2. **报错 `dlopen(): error loading libfuse.so.2` 或 `AppImages require FUSE to run`**：
   - **免装任何系统库（所有发行版通用，包括只读/离线系统）**：
     ```bash
     ~/Applications/QuarkDriveLite-*.AppImage --appimage-extract-and-run
     ```
   - **或者直接补装 FUSE 2**（装完后就能直接双击运行）：
     ```bash
     # Ubuntu 24.04+：
     sudo apt install libfuse2t64
     # Ubuntu 22.04 / Debian 12：
     sudo apt install libfuse2
     # Fedora / Rocky / AlmaLinux：
     sudo dnf install fuse-libs
     # Arch / Manjaro：
     sudo pacman -S --needed fuse2
     ```
3. **应用菜单里没有快捷方式图标**：  
   客户端内置了桌面快捷方式注册参数，执行一次即可自动生成 `~/.local/share/applications/quark-drive-lite.desktop`：
   ```bash
   ~/Applications/QuarkDriveLite-*.AppImage --linux-install-desktop
   # 如系统缺 FUSE 2，请改为：
   ~/Applications/QuarkDriveLite-*.AppImage --appimage-extract-and-run --linux-install-desktop
   ```
   *(如果桌面菜单没有立刻刷新，可运行 `update-desktop-database ~/.local/share/applications` 或注销重登。)*

---

### 问题 4：点击上传/下载选目录没弹出文件选择框，或「打开所在文件夹」无反应

**原因**：客户端使用 GTK 原生文件选择器（通过 `xdg-desktop-portal` 调起各桌面原生对话框），「打开所在文件夹」则通过 D-Bus `org.freedesktop.FileManager1` 通知文件管理器并选中文件。在极简安装或平铺窗口管理器（Hyprland / Sway / i3）中，通常只是少装了对应桌面的 portal 后端。

**按你的桌面环境安装对应 Portal 后端**：

| 桌面环境 / 窗口管理器 | Ubuntu / Debian | Fedora | Arch / Manjaro |
| :--- | :--- | :--- | :--- |
| **GNOME / Ubuntu / Cinnamon / MATE** | `sudo apt install xdg-desktop-portal xdg-desktop-portal-gtk xdg-desktop-portal-gnome` | `sudo dnf install xdg-desktop-portal xdg-desktop-portal-gtk xdg-desktop-portal-gnome` | `sudo pacman -S --needed xdg-desktop-portal xdg-desktop-portal-gtk xdg-desktop-portal-gnome` |
| **KDE Plasma** | `sudo apt install xdg-desktop-portal xdg-desktop-portal-kde` | `sudo dnf install xdg-desktop-portal xdg-desktop-portal-kde` | `sudo pacman -S --needed xdg-desktop-portal xdg-desktop-portal-kde` |
| **Hyprland** | `sudo apt install xdg-desktop-portal xdg-desktop-portal-gtk` | `sudo dnf install xdg-desktop-portal-hyprland xdg-desktop-portal-gtk` | `sudo pacman -S --needed xdg-desktop-portal-hyprland xdg-desktop-portal-gtk` |
| **Sway / wlroots** | `sudo apt install xdg-desktop-portal-wlr xdg-desktop-portal-gtk` | `sudo dnf install xdg-desktop-portal-wlr xdg-desktop-portal-gtk` | `sudo pacman -S --needed xdg-desktop-portal-wlr xdg-desktop-portal-gtk` |
| **XFCE / LXQt / i3 / Openbox** | `sudo apt install xdg-desktop-portal xdg-desktop-portal-gtk` | `sudo dnf install xdg-desktop-portal xdg-desktop-portal-gtk` | `sudo pacman -S --needed xdg-desktop-portal xdg-desktop-portal-gtk` |

装完后重启一次用户级门户服务（或重新登录桌面）：

```bash
systemctl --user restart xdg-desktop-portal
```

---

### 问题 5：在线视频预览无法播放、一直转圈、黑屏或没有声音

**原因**：Linux 端内嵌的 WebKitGTK 依赖系统的 **GStreamer** 插件完成 MP4 / H.264 / AAC 等音视频解码。很多发行版默认未预装 H.264 / FFmpeg 解码插件（`gst-libav`）。

**按发行版安装 GStreamer 解码插件**：

```bash
# Ubuntu / Debian / Linux Mint / Pop!_OS：
sudo apt install gstreamer1.0-plugins-good gstreamer1.0-plugins-bad gstreamer1.0-plugins-ugly gstreamer1.0-libav

# Arch Linux / Manjaro / EndeavourOS / CachyOS：
sudo pacman -S --needed gst-plugins-good gst-libav

# Fedora / Nobara（先确保已启用 RPM Fusion Free 仓库再安装 gstreamer1-libav）：
sudo dnf install gstreamer1-plugins-good gstreamer1-plugins-bad-free gstreamer1-libav

# openSUSE Tumbleweed / Leap：
sudo zypper install gstreamer-plugins-good gstreamer-plugins-libav
```

装完后**完全退出并重启**夸克网盘极简版即可生效。  
如果画面能播但无声，请检查系统音频服务是否正常（如 `pactl info` 检查 PipeWire / PulseAudio），并确认系统音量混音器里没有把本应用静音。

---

### 问题 6：2K / 4K 高分屏（HiDPI）界面太小或文字发虚

- **Wayland 桌面下文字发虚**：通常是因为应用运行在 XWayland 兼容层中。如果不是因为显卡/输入法必须加 `--linux-x11`，请去掉 `--linux-x11` 让应用走原生 Wayland（GTK 自动识别缩放），文字会立刻锐利。
- **X11 桌面下界面过小或需要微调缩放比例**：使用标准 GTK 缩放环境变量即可：

```bash
# 2 倍整数放大（适合 4K 屏）
GDK_SCALE=2 quark-drive-lite-tauri

# 1.5 倍等效效果（常见于 2K 笔记本：先 2 倍缩放再将字体/DPI 调至 0.75）
GDK_SCALE=2 GDK_DPI_SCALE=0.75 quark-drive-lite-tauri

# 仅微调文字与控件比例（例如放大到 1.25 倍）
GDK_DPI_SCALE=1.25 quark-drive-lite-tauri
```

调出最舒服的比例后，同样可以写进 `~/.local/share/applications/quark-drive-lite.desktop` 的 `Exec=env GDK_SCALE=2 GDK_DPI_SCALE=0.75 ...` 行里长期生效。

---

### 问题 7：同时登录多个夸克账号（多实例隔离）或迁移资料目录

客户端通过 `QK_PROFILE_DIR` 环境变量控制加密会话、设置与任务数据的存放路径，同时支持不同目录运行多个互不干扰的独立实例：

- **默认资料目录**：
  - 桌面端：`$XDG_DATA_HOME/cn.quarkdrive.lite.tauri`（通常为 `~/.local/share/cn.quarkdrive.lite.tauri`）
  - Web 端：`$XDG_DATA_HOME/quark-drive-lite-web`（通常为 `~/.local/share/quark-drive-lite-web`）

```bash
# 桌面端：启动第二个完全隔离的「工作账号」实例
QK_PROFILE_DIR="$HOME/.local/share/quark-work" quark-drive-lite-tauri

# 无头 Web 端：为第二个账号另开端口和目录
./quark-web --port 8788 --profile "$HOME/quark-work-web"
```

- **单账号直接搬家**：在客户端内打开 **「设置 → 应用资料目录」**，可直接查看当前位置、选择空目录并安排自动迁移。
- **重要提醒**：资料目录必须位于本地 POSIX 文件系统（如 `ext4`、`btrfs`、`xfs`、`zfs`），**不要放在 SMB / NFS 网络共享挂载点**，否则加密锁文件与 `0700` 权限校验可能失败。

---

### 问题 8：一键自检与精准反馈（定位问题只需 10 秒）

遇到任何上述列表未覆盖的问题，请先收集以下任意一种诊断输出（**完全不包含你的账号 Cookie、密码或密钥**）：

1. **应用内图形化向导（最方便）**：  
   打开客户端 → **「设置 → 诊断与帮助」** → 查看 **「Linux 运行环境与配置助手」** 卡片，点击打开交互式 **「Linux 环境配置向导」**，即可直接复制诊断摘要与针对性命令。
2. **命令行一键诊断**（适用于无法打开窗口的情况）：
   ```bash
   # 查看发行版、CPU 架构、Wayland/X11 状态、软件渲染与加载模式
   quark-drive-lite-tauri --linux-diagnostics

   # AppImage 用户额外查看双模式加载器检测详情
   ~/Applications/QuarkDriveLite-*.AppImage --qdl-compat-info

   # 运行桌面安装器的全面环境体检（只读，不改动系统）
   curl -fsSL https://raw.githubusercontent.com/xiaodianshiuwu/QuarkDriveLite/main/packaging/linux/install-linux-desktop.sh \
     | bash -s -- --doctor
   ```

反馈渠道：
- **GitHub Issues**：[github.com/xiaodianshiuwu/QuarkDriveLite/issues](https://github.com/xiaodianshiuwu/QuarkDriveLite/issues)
- **QQ 交流群**：`1054152586`

> 🔒 **隐私安全提醒**：发帖或进群求助时，请只粘贴上述诊断命令的输出和终端报错文字，**切勿发送** `session.bin` 或 `web-access.key` 文件内容！

---

## 5. 常用命令行参数与数据目录速查

### 桌面客户端（`quark-drive-lite-tauri` / `.AppImage`）

| 参数 / 环境变量 | 说明 |
| :--- | :--- |
| `-h`, `--help` | 查看完整帮助说明与内置 Linux 排障提示 |
| `-V`, `--version` | 查看客户端版本、CPU 架构与当前加载模式 |
| `--linux-diagnostics` | 输出发行版、显示后端、AppImage 兼容模式与排障建议后退出 |
| `--linux-x11` | 强制使用 X11 后端（`GDK_BACKEND=x11`），排查 Wayland 窗口或输入法问题 |
| `--linux-software-rendering` | 强制关闭 WebKit 硬件合成（`WEBKIT_DISABLE_COMPOSITING_MODE=1`），排查白屏/花屏 |
| `--linux-install-desktop` | 为 AppImage 或桌面二进制生成 `~/.local/share/applications/quark-drive-lite.desktop` 快捷方式（可与 `--linux-x11` / `--linux-software-rendering` 联用以持久化参数） |
| `--appimage-extract-and-run` | *(仅 AppImage)* 缺少 FUSE 2（`libfuse.so.2`）时免挂载直接解压运行 |
| `--qdl-compat-info` | *(仅 AppImage)* 打印宿主机 `glibc` 版本、双模式加载状态与挂载路径 |
| `QDL_FORCE_COMPAT_LOADER=1` | *(仅 AppImage)* 强制启用内置隔离兼容运行时（私载 `glibc` / `libstdc++` / Mesa） |
| `QK_PROFILE_DIR=/path/to/dir` | 指定独立的加密资料与会话目录（支持多实例隔离） |

### 无头 Web 服务（`quark-web`）

| 参数 / 环境变量 | 说明 |
| :--- | :--- |
| `--help` | 查看完整 Web 参数与 SSH 隧道 / 后台部署教程 |
| `-b`, `--bind <IP>` / `QDL_WEB_BIND` | 监听地址（裸机默认 `127.0.0.1`，容器默认 `0.0.0.0`） |
| `-p`, `--port <PORT>` / `QDL_WEB_PORT` | 监听端口（默认 `8787`，`0` 表示自动分配空闲端口） |
| `--profile <DIR>` / `QK_PROFILE_DIR` | 指定独立资料目录绝对路径（强制 `0700` 权限） |
| `QDL_WEB_DOWNLOAD_DIR` | 指定默认下载目录绝对路径 |
| `QDL_WEB_ALLOWED_HOSTS` | 反代或局域网访问时的 `Host` 白名单（逗号分隔，不含端口） |
| `QDL_WEB_ACCESS_KEY` | 自定义 Web 访问密钥（16–128 位可见非空白 ASCII）；留空则自动生成 `web-access.key` |
| `--print-key` / `QDL_WEB_PRINT_KEY=1` | 启动时在终端/日志显式打印访问密钥（默认隐藏） |
| `-q`, `--quiet` | 精简输出模式（仅输出访问地址与密钥路径） |

---

## 相关文档

- [返回项目主页（README.md）](../README.md)
- [平台支持与兼容性测试矩阵（PLATFORM_SUPPORT.md）](PLATFORM_SUPPORT.md)
- [Docker、NAS、反向代理与裸机部署指南（DOCKER_AND_NAS.md）](DOCKER_AND_NAS.md)
- [官方 Arch Linux / AUR 打包说明（packaging/aur/README.md）](../packaging/aur/README.md)
