#!/bin/sh
set -eu

PROFILE_DIR="${QK_PROFILE_DIR:-/data}"
DOWNLOAD_DIR="${QDL_WEB_DOWNLOAD_DIR:-/downloads}"
export QDL_WEB_BIND="${QDL_WEB_BIND:-0.0.0.0}"
export QDL_WEB_PORT="${QDL_WEB_PORT:-8787}"
export QDL_WEB_CONTAINER="${QDL_WEB_CONTAINER:-1}"
export QK_PROFILE_DIR="$PROFILE_DIR"
export QDL_WEB_DOWNLOAD_DIR="$DOWNLOAD_DIR"

# Print auto-generated access key once in container logs if neither custom key nor
# explicit QDL_WEB_PRINT_KEY was configured, so NAS / Docker users can sign in easily.
if [ -z "${QDL_WEB_ACCESS_KEY:-}" ] && [ -z "${QDL_WEB_PRINT_KEY:-}" ] && [ ! -f "$PROFILE_DIR/web-access.key" ]; then
  export QDL_WEB_PRINT_KEY=1
fi

mkdir -p "$PROFILE_DIR" "$DOWNLOAD_DIR"

if [ "$(id -u)" = "0" ]; then
  PUID="${PUID:-1000}"
  PGID="${PGID:-1000}"
  case "$PUID" in
    ''|*[!0-9]*) echo "[quark-web] Invalid PUID: $PUID" >&2; exit 1 ;;
  esac
  case "$PGID" in
    ''|*[!0-9]*) echo "[quark-web] Invalid PGID: $PGID" >&2; exit 1 ;;
  esac
  if [ "$PUID" = "0" ] && [ "$PGID" = "0" ]; then
    chmod 0700 "$PROFILE_DIR" 2>/dev/null || echo "[quark-web] 警告: 无法对 $PROFILE_DIR 设置 0700 权限，建议使用本地 ext4/btrfs/zfs 卷挂载 /data" >&2
    exec /usr/local/bin/quark-web "$@"
  fi
  if [ "$(stat -c '%u:%g' "$PROFILE_DIR" 2>/dev/null || echo '')" != "${PUID}:${PGID}" ]; then
    chown -R "${PUID}:${PGID}" "$PROFILE_DIR" 2>/dev/null || {
      echo "[quark-web] 警告: 无法调整 $PROFILE_DIR 属主为 ${PUID}:${PGID}（如使用 SMB/NFS 挂载 /data，建议改用本地卷并保持 PUID/PGID 与宿主机一致）" >&2
    }
  fi
  chmod 0700 "$PROFILE_DIR" 2>/dev/null || true
  # Only chown the top-level download mount point if it is not yet owned by PUID:PGID
  # so large existing NAS media directories are not recursively traversed on every boot.
  if [ "$(stat -c '%u:%g' "$DOWNLOAD_DIR" 2>/dev/null || echo '')" != "${PUID}:${PGID}" ]; then
    chown "${PUID}:${PGID}" "$DOWNLOAD_DIR" 2>/dev/null || true
  fi
  exec su-exec "${PUID}:${PGID}" /usr/local/bin/quark-web "$@"
else
  chmod 0700 "$PROFILE_DIR" 2>/dev/null || true
  exec /usr/local/bin/quark-web "$@"
fi
