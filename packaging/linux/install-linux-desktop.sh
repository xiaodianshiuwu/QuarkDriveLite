#!/usr/bin/env bash
# Quark Drive Lite — Universal Linux Desktop Smart Installer, Updater & Doctor
# License: AGPL-3.0-only
#
# Automatically detects architecture (x86_64/aarch64), distro family, glibc
# baseline, webkit2gtk-4.1, FUSE 2, NVIDIA/Wayland, and xdg-desktop-portal;
# selects the optimal official package (.deb, .rpm, or dual-mode .AppImage);
# verifies SHA-256 strictly against SHA256SUMS.txt; and installs desktop shortcuts.

set -euo pipefail

REPO="${QDL_GITHUB_REPO:-xiaodianshiuwu/QuarkDriveLite}"
METHOD="auto"
VERSION=""
PRERELEASE=0
SOFTWARE_RENDERING=0
FORCE_X11=0
INSTALL_DIR="${HOME:-/tmp}/.local/bin"
DOCTOR_ONLY=0
UNINSTALL=0
DRY_RUN=0
ASSUME_YES=0

usage() {
  cat <<'EOF'
夸克网盘极简版 (Quark Drive Lite) · Linux 桌面全系列智能安装与体检脚本

用法:
  bash packaging/linux/install-linux-desktop.sh [选项]

常用选项:
  --doctor                     只读环境体检：输出发行版、架构、glibc、显卡/Wayland、FUSE2、门户与推荐包
  --dry-run                    预览完整安装计划（不下载、不修改系统）
  --method <auto|deb|rpm|appimage>
                               指定安装方式（默认 auto 自动选最优包）
  --version <ver>              安装指定版本（例如 1.6.0-beta.1 或 1.5.1；默认取最新正式版）
  --prerelease                 自动选择 GitHub 最新 Beta 预发布版
  --software-rendering         为生成的快捷方式持久化 --linux-software-rendering（排查 NVIDIA/白屏）
  --x11                        为生成的快捷方式持久化 --linux-x11（排查 Wayland/输入法）
  --install-dir <dir>          AppImage 安装目录（默认 ~/.local/bin）
  -y, --yes                    非交互模式自动确认
  --uninstall                  卸载用户目录 AppImage / 快捷方式（系统包输出对应包管理器卸载命令）
  -h, --help                   显示本帮助

示例:
  bash packaging/linux/install-linux-desktop.sh --doctor
  bash packaging/linux/install-linux-desktop.sh --prerelease --dry-run
  bash packaging/linux/install-linux-desktop.sh --method appimage --software-rendering
  bash packaging/linux/install-linux-desktop.sh --uninstall
EOF
}

log() { printf '[qdl-linux] %s\n' "$*"; }
warn() { printf '[qdl-linux] WARN: %s\n' "$*" >&2; }
die() { printf '[qdl-linux] ERROR: %s\n' "$*" >&2; exit 1; }

while [[ $# -gt 0 ]]; do
  case "$1" in
    --doctor) DOCTOR_ONLY=1; shift ;;
    --dry-run) DRY_RUN=1; shift ;;
    --prerelease) PRERELEASE=1; shift ;;
    --software-rendering) SOFTWARE_RENDERING=1; shift ;;
    --x11) FORCE_X11=1; shift ;;
    -y|--yes) ASSUME_YES=1; shift ;;
    --uninstall) UNINSTALL=1; shift ;;
    --method)
      [[ $# -ge 2 ]] || die "--method requires auto|deb|rpm|appimage"
      METHOD="$2"; shift 2 ;;
    --method=*) METHOD="${1#*=}"; shift ;;
    --version)
      [[ $# -ge 2 ]] || die "--version requires a version string (e.g. 1.6.0-beta.1)"
      VERSION="${2#v}"; shift 2 ;;
    --version=*) VERSION="${1#*=}"; VERSION="${VERSION#v}"; shift ;;
    --install-dir)
      [[ $# -ge 2 ]] || die "--install-dir requires a directory path"
      INSTALL_DIR="$2"; shift 2 ;;
    --install-dir=*) INSTALL_DIR="${1#*=}"; shift ;;
    -h|--help) usage; exit 0 ;;
    *) die "未知参数: $1（运行 --help 查看用法）" ;;
  esac
done

case "$METHOD" in
  auto|deb|rpm|appimage) ;;
  *) die "无效的 --method: $METHOD（允许值：auto, deb, rpm, appimage）" ;;
esac

version_ge() {
  local a="$1" b="$2"
  local a1 a2 b1 b2
  a1=$(printf '%s' "$a" | cut -d. -f1 | tr -cd '0-9')
  a2=$(printf '%s' "$a" | cut -d. -f2 | tr -cd '0-9')
  b1=$(printf '%s' "$b" | cut -d. -f1 | tr -cd '0-9')
  b2=$(printf '%s' "$b" | cut -d. -f2 | tr -cd '0-9')
  a1=${a1:-0}; a2=${a2:-0}; b1=${b1:-0}; b2=${b2:-0}
  (( a1 > b1 || (a1 == b1 && a2 >= b2) ))
}

detect_arch() {
  local raw="${QDL_TEST_ARCH:-$(uname -m)}"
  case "$raw" in
    x86_64|amd64) printf 'x64' ;;
    aarch64|arm64) printf 'arm64' ;;
    *) die "暂不支持的 CPU 架构: $raw（仅支持 x86_64 与 aarch64）" ;;
  esac
}

detect_glibc() {
  if [[ -n "${QDL_TEST_GLIBC:-}" ]]; then
    printf '%s' "$QDL_TEST_GLIBC"
    return
  fi
  local ver=""
  if command -v getconf >/dev/null 2>&1; then
    ver=$(getconf GNU_LIBC_VERSION 2>/dev/null | awk '{print $2}' || true)
  fi
  if [[ -z "$ver" ]] && command -v ldd >/dev/null 2>&1; then
    ver=$(ldd --version 2>&1 | head -n 1 | grep -oE '[0-9]+\.[0-9]+' | head -n 1 || true)
  fi
  printf '%s' "${ver:-0.0}"
}

OS_ID=""
OS_ID_LIKE=""
OS_VERSION_ID=""
OS_PRETTY="Unknown Linux"

read_os_release() {
  local src="/etc/os-release"
  [[ -r "$src" ]] || src="/usr/lib/os-release"
  if [[ -r "$src" ]]; then
    while IFS='=' read -r k v; do
      v="${v%\"}"; v="${v#\"}"
      v="${v%\'}"; v="${v#\'}"
      case "$k" in
        ID) OS_ID="${v,,}" ;;
        ID_LIKE) OS_ID_LIKE="${v,,}" ;;
        VERSION_ID) OS_VERSION_ID="$v" ;;
        PRETTY_NAME) OS_PRETTY="$v" ;;
      esac
    done < "$src"
  else
    OS_ID="$(uname -s | tr '[:upper:]' '[:lower:]')"
    OS_PRETTY="$(uname -s) $(uname -r)"
  fi
}

detect_has_fuse2() {
  for d in /lib/x86_64-linux-gnu /usr/lib/x86_64-linux-gnu /lib/aarch64-linux-gnu /usr/lib/aarch64-linux-gnu /lib64 /usr/lib64 /usr/lib /lib; do
    [[ -e "$d/libfuse.so.2" ]] && return 0
  done
  return 1
}

detect_has_nvidia() {
  [[ -e /dev/nvidiactl || -e /proc/driver/nvidia/version ]]
}

detect_has_portal() {
  [[ -n "${FLATPAK_ID:-}" ]] && return 0
  for p in /usr/libexec/xdg-desktop-portal /usr/lib/xdg-desktop-portal /usr/lib/xdg-desktop-portal/xdg-desktop-portal; do
    [[ -x "$p" ]] && return 0
  done
  return 1
}

detect_has_webkit41_deb() {
  command -v apt-cache >/dev/null 2>&1 && apt-cache show libwebkit2gtk-4.1-0 >/dev/null 2>&1
}

detect_has_webkit41_rpm() {
  if command -v rpm >/dev/null 2>&1 && rpm -q webkit2gtk4.1 >/dev/null 2>&1; then
    return 0
  fi
  if command -v dnf >/dev/null 2>&1 && dnf info webkit2gtk4.1 >/dev/null 2>&1; then
    return 0
  fi
  return 1
}

# Pure decision function (also unit-testable via env overrides).
# Args: <id> <id_like> <pretty> <glibc> <has_deb_webkit:0|1> <has_rpm_webkit:0|1>
decide_method() {
  local id="${1,,}" like="${2,,}" pretty="${3,,}" glibc="$4" has_deb_wk="$5" has_rpm_wk="$6"
  local tokens=" ${id} ${like} "

  # Domestic / immutable / SteamOS / NixOS -> universal AppImage
  if [[ "$id" =~ ^(kylin|openkylin|uos|steamos|bazzite|nixos|alpine)$ ]] || [[ "$pretty" == *kylin* || "$pretty" == *麒麟* || "$pretty" == *uos* || "$pretty" == *统信* || "$pretty" == *silverblue* || "$pretty" == *kinoite* ]]; then
    printf 'appimage'
    return
  fi
  if [[ "$id" =~ ^(arch|manjaro|endeavouros|cachyos|garuda)$ ]] || [[ "$tokens" == *" arch "* ]]; then
    printf 'aur'
    return
  fi
  if version_ge "$glibc" "2.34"; then
    if [[ "$id" =~ ^(ubuntu|debian|linuxmint|pop|zorin|elementary|deepin)$ || "$tokens" == *" debian "* || "$tokens" == *" ubuntu "* ]]; then
      if [[ "$has_deb_wk" == "1" ]]; then
        printf 'deb'
        return
      fi
    fi
    if [[ "$id" =~ ^(fedora|nobara)$ || "$tokens" == *" fedora "* ]]; then
      if [[ "$has_rpm_wk" == "1" ]]; then
        printf 'rpm'
        return
      fi
    fi
  fi
  printf 'appimage'
}

verify_asset_sha256() {
  local file="$1" asset_name="$2" sums_file="$3"
  local expected actual
  expected=$(awk -v target="$asset_name" '
    {
      name = $2
      sub(/^\*/, "", name)
      if (name == target && $1 ~ /^[A-Fa-f0-9]{64}$/) { print tolower($1); exit }
    }
  ' "$sums_file")
  [[ -n "$expected" ]] || die "SHA256SUMS.txt 中未找到 ${asset_name} 的校验记录"
  if command -v sha256sum >/dev/null 2>&1; then
    actual=$(sha256sum "$file" | awk '{print tolower($1)}')
  elif command -v shasum >/dev/null 2>&1; then
    actual=$(shasum -a 256 "$file" | awk '{print tolower($1)}')
  else
    die "缺少 sha256sum / shasum，无法校验安装包完整性"
  fi
  [[ "$actual" == "$expected" ]] || die "SHA-256 校验失败！预期=${expected}，实际=${actual}"
}

resolve_release_tag() {
  if [[ -n "$VERSION" ]]; then
    printf 'v%s' "$VERSION"
    return
  fi
  local api_url
  if [[ "$PRERELEASE" -eq 1 ]]; then
    api_url="https://api.github.com/repos/${REPO}/releases?per_page=10"
  else
    api_url="https://api.github.com/repos/${REPO}/releases/latest"
  fi
  local json
  json=$(curl -fsSL -H "Accept: application/vnd.github+json" -H "User-Agent: QuarkDriveLite-Installer" "$api_url") \
    || die "无法访问 GitHub Releases API，请检查网络或手动传入 --version <版本号>"
  local tag=""
  if command -v python3 >/dev/null 2>&1; then
    tag=$(python3 -c '
import json, sys
data = json.load(sys.stdin)
if isinstance(data, list):
    for rel in data:
        if not rel.get("draft") and any("Linux-" in a.get("name", "") for a in rel.get("assets", [])):
            print(rel["tag_name"]); break
elif isinstance(data, dict) and data.get("tag_name"):
    print(data["tag_name"])
' <<< "$json")
  else
    tag=$(printf '%s\n' "$json" | grep -oE '"tag_name"\s*:\s*"v[0-9][^"]+"' | head -n 1 | sed -E 's/.*"([^"]+)"/\1/')
  fi
  [[ -n "$tag" ]] || die "未能解析目标发布版本号，请使用 --version 指定"
  printf '%s' "$tag"
}

run_uninstall() {
  local app_bin="$INSTALL_DIR/QuarkDriveLite.AppImage"
  local sym_bin="$INSTALL_DIR/quark-drive-lite"
  local desktop_file="${XDG_DATA_HOME:-${HOME:-/tmp}/.local/share}/applications/quark-drive-lite.desktop"
  local icon_file="${XDG_DATA_HOME:-${HOME:-/tmp}/.local/share}/icons/hicolor/128x128/apps/quark-drive-lite-tauri.png"

  if [[ "$DRY_RUN" -eq 1 ]]; then
    log "[dry-run] 卸载计划（保留用户资料目录与下载文件）："
    printf '  移除用户 AppImage : %s\n' "$app_bin"
    printf '  移除命令软链      : %s\n' "$sym_bin"
    printf '  移除桌面菜单项    : %s\n' "$desktop_file"
    printf '  移除用户图标      : %s\n' "$icon_file"
    printf '  如通过系统包安装，请执行：\n'
    printf '    Debian/Ubuntu : sudo apt remove quark-drive-lite\n'
    printf '    Fedora/RPM    : sudo dnf remove quark-drive-lite\n'
    printf '    Arch/AUR      : sudo pacman -Rns quark-drive-lite-bin\n'
    return 0
  fi

  local removed=0
  for f in "$app_bin" "$sym_bin" "$desktop_file" "$icon_file"; do
    if [[ -e "$f" || -L "$f" ]]; then
      rm -f "$f"
      log "已移除: $f"
      removed=1
    fi
  done
  if command -v update-desktop-database >/dev/null 2>&1; then
    update-desktop-database "$(dirname "$desktop_file")" 2>/dev/null || true
  fi
  if [[ "$removed" -eq 0 ]]; then
    log "未在用户目录发现 AppImage 安装；如通过系统包管理器安装，请运行："
    printf '  Debian/Ubuntu : sudo apt remove quark-drive-lite\n'
    printf '  Fedora/RPM    : sudo dnf remove quark-drive-lite\n'
    printf '  Arch/AUR      : sudo pacman -Rns quark-drive-lite-bin\n'
  else
    log "卸载完成。你的加密账号会话与下载文件已完整保留，未被删除。"
  fi
}

install_appimage_desktop_entry() {
  local appimage_path="$1" has_fuse2="$2"
  local data_home="${XDG_DATA_HOME:-$HOME/.local/share}"
  local apps_dir="$data_home/applications"
  local icons_dir="$data_home/icons/hicolor/128x128/apps"
  mkdir -p "$apps_dir" "$icons_dir"

  local icon_val="quark-drive-lite-tauri"
  local tmp_icon
  tmp_icon=$(mktemp -d)
  if (cd "$tmp_icon" && "$appimage_path" --appimage-extract "usr/share/icons/hicolor/128x128/apps/quark-drive-lite-tauri.png" >/dev/null 2>&1); then
    if [[ -f "$tmp_icon/squashfs-root/usr/share/icons/hicolor/128x128/apps/quark-drive-lite-tauri.png" ]]; then
      cp -f "$tmp_icon/squashfs-root/usr/share/icons/hicolor/128x128/apps/quark-drive-lite-tauri.png" \
        "$icons_dir/quark-drive-lite-tauri.png"
      icon_val="$icons_dir/quark-drive-lite-tauri.png"
    fi
  fi
  rm -rf "$tmp_icon"

  local extra_flags=""
  [[ "$has_fuse2" -eq 0 ]] && extra_flags+=" --appimage-extract-and-run"
  [[ "$FORCE_X11" -eq 1 ]] && extra_flags+=" --linux-x11"
  [[ "$SOFTWARE_RENDERING" -eq 1 ]] && extra_flags+=" --linux-software-rendering"

  cat > "$apps_dir/quark-drive-lite.desktop" <<EOF
[Desktop Entry]
Name=Quark Drive Lite
Name[zh_CN]=夸克网盘极简版
Comment=Lightweight native Quark Cloud Drive client
Comment[zh_CN]=夸克网盘极简客户端
Exec="${appimage_path}"${extra_flags} %U
Icon=${icon_val}
Terminal=false
Type=Application
Categories=Utility;Network;FileTransfer;
StartupWMClass=quark-drive-lite-tauri
EOF
  chmod 0644 "$apps_dir/quark-drive-lite.desktop"
  command -v update-desktop-database >/dev/null 2>&1 && update-desktop-database "$apps_dir" 2>/dev/null || true
  command -v gtk-update-icon-cache >/dev/null 2>&1 && gtk-update-icon-cache -q -t "$data_home/icons/hicolor" 2>/dev/null || true
  log "已创建开始菜单快捷方式: $apps_dir/quark-drive-lite.desktop"
}

main() {
  if [[ "$UNINSTALL" -eq 1 ]]; then
    run_uninstall
    return 0
  fi

  local host_os
  host_os=$(uname -s)
  if [[ "$host_os" != "Linux" && "$DOCTOR_ONLY" -eq 0 && "$DRY_RUN" -eq 0 ]]; then
    die "此脚本仅适用于 Linux 桌面系统（当前为 ${host_os}；可使用 --doctor 或 --dry-run 预览）"
  fi

  read_os_release
  local arch glibc has_fuse2=0 has_nvidia=0 has_portal=0 has_deb_wk=0 has_rpm_wk=0
  arch=$(detect_arch)
  glibc=$(detect_glibc)
  detect_has_fuse2 && has_fuse2=1 || true
  detect_has_nvidia && has_nvidia=1 || true
  detect_has_portal && has_portal=1 || true
  detect_has_webkit41_deb && has_deb_wk=1 || true
  detect_has_webkit41_rpm && has_rpm_wk=1 || true

  local recommended
  recommended=$(decide_method "$OS_ID" "$OS_ID_LIKE" "$OS_PRETTY" "$glibc" "$has_deb_wk" "$has_rpm_wk")
  local chosen="$METHOD"
  if [[ "$chosen" == "auto" ]]; then
    if [[ "$recommended" == "aur" ]]; then
      chosen="appimage"
    else
      chosen="$recommended"
    fi
  fi

  local display_desc="无图形会话（无桌面服务器请改用 packaging/systemd/install-quark-web.sh）"
  if [[ -n "${WAYLAND_DISPLAY:-}" && -n "${DISPLAY:-}" ]]; then
    display_desc="Wayland (${WAYLAND_DISPLAY}) + XWayland (${DISPLAY})"
  elif [[ -n "${WAYLAND_DISPLAY:-}" ]]; then
    display_desc="Wayland (${WAYLAND_DISPLAY})"
  elif [[ -n "${DISPLAY:-}" ]]; then
    display_desc="X11 (${DISPLAY})"
  fi

  if [[ "$DOCTOR_ONLY" -eq 1 ]]; then
    printf '══════════════════════════════════════════════════════════════════════\n'
    printf '  Quark Drive Lite · Linux 桌面环境体检与选包建议\n'
    printf '══════════════════════════════════════════════════════════════════════\n'
    printf '  宿主机系统   : %s (%s)\n' "$OS_PRETTY" "$host_os"
    printf '  CPU 架构     : %s -> Linux-%s\n' "$(uname -m)" "$arch"
    printf '  glibc 版本   : %s\n' "$glibc"
    printf '  显示会话     : %s\n' "$display_desc"
    printf '  桌面环境     : %s\n' "${XDG_CURRENT_DESKTOP:-${DESKTOP_SESSION:-(未设置)}}"
    printf '  NVIDIA 驱动  : %s\n' "$([[ "$has_nvidia" -eq 1 ]] && echo '已检测到' || echo '未检测到')"
    printf '  FUSE 2 支持  : %s\n' "$([[ "$has_fuse2" -eq 1 ]] && echo '已安装 libfuse.so.2' || echo '未安装（AppImage 将自动用 --appimage-extract-and-run）')"
    printf '  桌面门户     : %s\n' "$([[ "$has_portal" -eq 1 ]] && echo '已安装 xdg-desktop-portal' || echo '未检测到（建议安装以获得原生文件选择框）')"
    printf '  推荐安装方式 : %s\n' "$recommended"
    printf '──────────────────────────────────────────────────────────────────────\n'
    if [[ "$recommended" == "aur" ]]; then
      printf '  [Arch / AUR 推荐] cd packaging/aur/quark-drive-lite-bin && makepkg -si\n'
      printf '                    或使用 --method appimage 免编译安装到 ~/.local/bin\n'
    elif [[ "$recommended" == "deb" ]]; then
      printf '  [Ubuntu / Debian 推荐] bash packaging/linux/install-linux-desktop.sh --method deb\n'
    elif [[ "$recommended" == "rpm" ]]; then
      printf '  [Fedora / RPM 推荐]    bash packaging/linux/install-linux-desktop.sh --method rpm\n'
    else
      printf '  [通用双模式 AppImage]  bash packaging/linux/install-linux-desktop.sh --method appimage\n'
    fi
    if [[ "$has_nvidia" -eq 1 && -n "${WAYLAND_DISPLAY:-}" ]]; then
      printf '  [显卡提示] 检测到 NVIDIA + Wayland，如遇白屏可追加 --software-rendering\n'
    fi
    if [[ -z "${WAYLAND_DISPLAY:-}" && -z "${DISPLAY:-}" ]]; then
      printf '  [服务器提示] 无桌面环境推荐使用静态 Web 一键安装：\n'
      printf '               sudo bash packaging/systemd/install-quark-web.sh\n'
    fi
    printf '══════════════════════════════════════════════════════════════════════\n'
    return 0
  fi

  local tag ver asset_name
  if [[ "$DRY_RUN" -eq 1 && -z "$VERSION" ]]; then
    if [[ "$PRERELEASE" -eq 1 ]]; then
      tag="v<latest-prerelease>"
      ver="<latest-prerelease>"
    else
      tag="v<latest>"
      ver="<latest>"
    fi
  else
    tag=$(resolve_release_tag)
    ver="${tag#v}"
  fi

  case "$chosen" in
    deb) asset_name="QuarkDriveLite-${ver}-Linux-${arch}.deb" ;;
    rpm) asset_name="QuarkDriveLite-${ver}-Linux-${arch}.rpm" ;;
    appimage) asset_name="QuarkDriveLite-${ver}-Linux-${arch}.AppImage" ;;
  esac

  local dl_url="https://github.com/${REPO}/releases/download/${tag}/${asset_name}"
  local sums_url="https://github.com/${REPO}/releases/download/${tag}/SHA256SUMS.txt"

  if [[ "$DRY_RUN" -eq 1 ]]; then
    log "[dry-run] Linux 桌面安装计划（不会下载或修改系统）："
    printf '  发行版 / 架构 : %s (Linux-%s, glibc=%s)\n' "$OS_PRETTY" "$arch" "$glibc"
    printf '  推荐 / 选择   : recommended=%s, method=%s\n' "$recommended" "$chosen"
    printf '  目标版本      : %s\n' "$tag"
    printf '  安装包地址    : %s\n' "$dl_url"
    printf '  校验清单      : %s（安装前严格校验 SHA-256）\n' "$sums_url"
    if [[ "$chosen" == "appimage" ]]; then
      printf '  安装位置      : %s/QuarkDriveLite.AppImage\n' "$INSTALL_DIR"
      printf '  持久化参数    : fuse2=%s, x11=%s, software_rendering=%s\n' "$has_fuse2" "$FORCE_X11" "$SOFTWARE_RENDERING"
    fi
    return 0
  fi

  if [[ "$recommended" == "aur" && "$METHOD" == "auto" && "$ASSUME_YES" -eq 0 ]]; then
    log "检测到 Arch 系列发行版（${OS_PRETTY}）。"
    log "更推荐使用官方 AUR 打包安装：cd packaging/aur/quark-drive-lite-bin && makepkg -si"
    log "将为你继续安装通用 AppImage 到 ${INSTALL_DIR}（免 root、支持自动菜单图标）。"
  fi

  command -v curl >/dev/null 2>&1 || die "需要 curl 工具才能下载官方安装包"

  local work
  work=$(mktemp -d)
  trap 'rm -rf "${work:-}"' EXIT

  log "正在下载校验清单 SHA256SUMS.txt (${tag})..."
  curl -fsSL "$sums_url" -o "$work/SHA256SUMS.txt" || die "下载 SHA256SUMS.txt 失败"
  log "正在下载 ${asset_name}..."
  curl -fL --progress-bar "$dl_url" -o "$work/$asset_name" || die "下载 ${asset_name} 失败"
  log "正在严格校验 SHA-256..."
  verify_asset_sha256 "$work/$asset_name" "$asset_name" "$work/SHA256SUMS.txt"
  log "SHA-256 校验通过！"

  case "$chosen" in
    deb)
      sudo apt-get install -y "$work/$asset_name"
      log "DEB 安装完成！运行 quark-drive-lite-tauri 或从应用菜单启动「夸克网盘极简版」。"
      ;;
    rpm)
      if command -v dnf >/dev/null 2>&1; then
        sudo dnf install -y "$work/$asset_name"
      elif command -v zypper >/dev/null 2>&1; then
        sudo zypper --non-interactive install --allow-unsigned-rpm "$work/$asset_name"
      else
        sudo rpm -Uvh "$work/$asset_name"
      fi
      log "RPM 安装完成！运行 quark-drive-lite-tauri 或从应用菜单启动「夸克网盘极简版」。"
      ;;
    appimage)
      mkdir -p "$INSTALL_DIR"
      local dest="$INSTALL_DIR/QuarkDriveLite.AppImage"
      install -m 0755 "$work/$asset_name" "$dest"
      ln -sf "$dest" "$INSTALL_DIR/quark-drive-lite"
      install_appimage_desktop_entry "$dest" "$has_fuse2"
      log "AppImage 安装完成：$dest"
      if [[ ":$PATH:" != *":$INSTALL_DIR:"* ]]; then
        warn "$INSTALL_DIR 尚未加入 PATH，可从系统应用菜单直接启动，或执行：$dest"
      fi
      ;;
  esac
}

# Allow unit testing helper functions without running main when sourced,
# while still executing main when piped via `curl ... | bash -s -- ...`.
if [[ -z "${BASH_SOURCE[0]:-}" || "${BASH_SOURCE[0]}" == "$0" ]]; then
  main "$@"
fi
