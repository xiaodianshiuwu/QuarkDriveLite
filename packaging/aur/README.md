# Official Arch Linux / AUR Packaging

本目录维护夸克网盘极简版（Quark Drive Lite）的两套官方 Arch Linux 打包配置：

| 包名 | 目录 | 构建方式 | 架构 | 说明 |
| :--- | :--- | :--- | :--- | :--- |
| **`quark-drive-lite-bin`** | `packaging/aur/quark-drive-lite-bin/` | 直接解包官方 GitHub Release `.deb` 二进制 | `x86_64` | 推荐大多数用户，免编译、秒级安装，依赖系统原生 `gtk3` + `webkit2gtk-4.1` |
| **`quark-drive-lite`** | `packaging/aur/quark-drive-lite/` | 从官方 AGPL-3.0 源码 Tag 本地 Cargo 编译 | `x86_64` / `aarch64` | 适合希望从源码编译或使用 ARM64 Arch 桌面的用户 |

## 本地直接构建安装（Arch / Manjaro / EndeavourOS / CachyOS）

```bash
# 二进制包（推荐，免编译）
cd packaging/aur/quark-drive-lite-bin
makepkg -si

# 或从源码编译安装
cd packaging/aur/quark-drive-lite
makepkg -si
```

## 维护者同步更新脚本

每次发布新版本时，可运行仓库脚本自动更新 `PKGBUILD` 与 `.SRCINFO` 并通过 `bash -n` 语法校验：

```bash
node scripts/update-aur-pkgbuild.mjs \
  --version 1.6.0-beta.1 \
  --tag v1.6.0-beta.1 \
  --deb-sha256 <Linux-x64.deb SHA-256> \
  --src-sha256 <source tar.gz SHA-256>

# 校验 PKGBUILD 与 .SRCINFO 是否完全一致
node scripts/update-aur-pkgbuild.mjs --check
```

## CI 自动推送到 AUR（可选）

在 GitHub Actions 仓库 Secrets 中配置以下变量后，`.github/workflows/release.yml` 会在正式发布 GitHub Release 后自动同步推送 `quark-drive-lite-bin`（及可选 `quark-drive-lite`）到 AUR：

- `AUR_SSH_PRIVATE_KEY`：已注册至 AUR 账号的 Ed25519 SSH 私钥
- `AUR_GIT_NAME` / `AUR_GIT_EMAIL`（可选）：AUR 提交作者信息
