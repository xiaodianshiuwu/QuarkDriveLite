# Official Arch Linux / AUR Packaging

本目录维护夸克网盘极简版（Quark Drive Lite）的三套官方 Arch Linux 打包配置：

| 包名 | 目录 | 构建方式 | 架构 | 说明 |
| :--- | :--- | :--- | :--- | :--- |
| **`quark-drive-lite-bin`** | `packaging/aur/quark-drive-lite-bin/` | 直接解包官方 GitHub Release `.deb` 二进制 | `x86_64`（可选 `aarch64`） | 推荐大多数桌面用户，免编译、秒级安装，依赖系统原生 `gtk3` + `webkit2gtk-4.1` |
| **`quark-drive-lite`** | `packaging/aur/quark-drive-lite/` | 从官方 AGPL-3.0 源码 Tag 本地 Cargo 编译 | `x86_64` / `aarch64` | 适合从源码编译、使用 ARM64 Arch 桌面或自动安装 AppStream 元数据的用户 |
| **`quark-drive-lite-web-bin`** | `packaging/aur/quark-drive-lite-web-bin/` | 直接安装官方静态 `musl` 无头 Web 服务二进制 | `x86_64` / `aarch64` | 适用于无桌面 Arch Linux 服务器、树莓派与 NAS，内置硬化 systemd 服务、`sysusers`/`tmpfiles` 与配置模板 |

## 本地直接构建安装（Arch / Manjaro / EndeavourOS / CachyOS）

```bash
# 桌面二进制包（推荐，免编译）
cd packaging/aur/quark-drive-lite-bin
makepkg -si

# 桌面源码包（本地 Cargo 编译，同时支持 ARM64）
cd packaging/aur/quark-drive-lite
makepkg -si

# 无桌面 Web 服务器版（静态 musl，支持 x86_64 与 aarch64）
cd packaging/aur/quark-drive-lite-web-bin
makepkg -si
```

## 无头 Web 服务配置与启动（`quark-drive-lite-web-bin`）

安装完成后，pacman 会通过内置钩子自动创建专用系统用户 `quark-web` 及数据目录：

- 服务单元：`/usr/lib/systemd/system/quark-web.service`（已启用 `ProtectSystem=strict`、`ProtectHome=yes`、`MemoryDenyWriteExecute=yes`、`SystemCallFilter=@system-service` 等硬化项）
- 环境配置（已加入 `backup`，升级保留）：`/etc/quark-drive-lite-web/env`（权限 `0640`）
- 加密资料与访问密钥目录：`/var/lib/quark-drive-lite-web`（权限 `0700`）
- 默认下载目录：`/var/lib/quark-drive-lite-web/downloads`（权限 `0750`）

```bash
# 如需局域网/反代访问或自定义下载目录，先编辑环境配置文件
sudo nano /etc/quark-drive-lite-web/env

# 启动并设置开机自启
sudo systemctl enable --now quark-web.service

# 查看自动生成的 Web 访问密钥（未在 env 中设置 QDL_WEB_ACCESS_KEY 时）
sudo cat /var/lib/quark-drive-lite-web/web-access.key

# 如将 QDL_WEB_DOWNLOAD_DIR 改到 /var/lib/quark-drive-lite-web 之外，追加 systemd drop-in 放行写权限：
# sudo systemctl edit quark-web.service
# [Service]
# ReadWritePaths=/srv/downloads
```

## 维护者同步更新脚本

每次发布新版本时，可单独运行 AUR 同步脚本，或使用统一的 `scripts/sync-packaging-manifests.mjs` 一次性同步 AUR / Homebrew / Winget / Scoop 清单：

```bash
# 仅同步三套 AUR 打包清单（可选传 --arm64-deb-sha256 自动启用 quark-drive-lite-bin 的 aarch64 支持）
node scripts/update-aur-pkgbuild.mjs \
  --version 1.6.0-beta.1 \
  --tag v1.6.0-beta.1 \
  --deb-sha256 <Linux-x64.deb SHA-256> \
  --src-sha256 <source tar.gz SHA-256> \
  --web-x64-sha256 <Linux-x64-Web.tar.gz SHA-256> \
  --web-arm64-sha256 <Linux-arm64-Web.tar.gz SHA-256>

# 校验三套 PKGBUILD / .SRCINFO 与配套 systemd 文件是否完全一致并通过 bash -n
node scripts/update-aur-pkgbuild.mjs --check
```

## CI 自动推送到 AUR（可选）

在 GitHub Actions 仓库 Secrets 中配置以下变量后，`.github/workflows/release.yml` 会在正式发布 GitHub Release 后自动同步推送 `quark-drive-lite-bin`（及可选其余 AUR 包）到 AUR：

- `AUR_SSH_PRIVATE_KEY`：已注册至 AUR 账号的 Ed25519 SSH 私钥
- `AUR_GIT_NAME` / `AUR_GIT_EMAIL`（可选）：AUR 提交作者信息
