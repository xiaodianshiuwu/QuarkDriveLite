# Official Linux Desktop Packaging & Smart Installer

本目录包含面向全部 Linux 桌面发行版的智能安装脚本与 Freedesktop AppStream 元数据：

- [`install-linux-desktop.sh`](install-linux-desktop.sh)：跨发行版一键智能体检、安装、建菜单图标与卸载脚本（自动识别 `x86_64` / `aarch64`、发行版、`glibc`、`webkit2gtk-4.1`、`FUSE 2`、`NVIDIA` 与桌面门户，严格校验 `SHA256SUMS.txt`）。
- [`cn.quarkdrive.lite.tauri.metainfo.xml`](cn.quarkdrive.lite.tauri.metainfo.xml)：Freedesktop AppStream 2.0 元数据文件，供 Flatpak、NixOS 与软件中心展示应用信息。

## 快速用法

```bash
# 1. 只读环境体检（不改动系统，给出最适合当前机器的包与排障建议）
bash packaging/linux/install-linux-desktop.sh --doctor

# 2. 预览安装计划（不下载）
bash packaging/linux/install-linux-desktop.sh --dry-run

# 3. 自动选择最优包并一键安装（最新正式版；加 --prerelease 安装最新 Beta）
bash packaging/linux/install-linux-desktop.sh

# 4. 针对 NVIDIA + Wayland 或旧系统一键安装 AppImage 并写入菜单图标
bash packaging/linux/install-linux-desktop.sh --method appimage --software-rendering

# 5. 卸载用户目录 AppImage 与菜单图标（保留用户数据与下载文件）
bash packaging/linux/install-linux-desktop.sh --uninstall
```

完整分发行版教程（Ubuntu / Debian / Fedora / Rocky / Arch / 麒麟 / 统信 / SteamOS / NixOS / 树莓派）与 8 大高频排障请查阅 [`docs/LINUX_GUIDE.md`](../../docs/LINUX_GUIDE.md)。
