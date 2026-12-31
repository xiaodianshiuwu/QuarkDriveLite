#!/usr/bin/env bash
# Universal bare-metal Linux installer / upgrader / uninstaller for Quark Drive Lite Web (quark-web).
# Installs the static musl `quark-web` binary (zero glibc/GTK dependency), verifies SHA-256 strictly
# against the official release SHA256SUMS.txt, and configures a hardened systemd service by default.

set -euo pipefail
umask 0022

readonly REPO="${QDL_GITHUB_REPO:-xiaodianshiuwu/QuarkDriveLite}"
readonly GITHUB_API_BASE="${QDL_GITHUB_API_BASE:-https://api.github.com/repos/${REPO}}"
readonly GITHUB_RELEASE_BASE="${QDL_GITHUB_RELEASE_BASE:-https://github.com/${REPO}/releases/download}"

readonly BIN_PATH="/usr/local/bin/quark-web"
readonly SERVICE_NAME="quark-web.service"
readonly SERVICE_PATH="/etc/systemd/system/${SERVICE_NAME}"
readonly DROPIN_DIR="/etc/systemd/system/${SERVICE_NAME}.d"
readonly DROPIN_PATHS_FILE="${DROPIN_DIR}/10-paths.conf"
readonly ENV_DIR="/etc/quark-drive-lite-web"
readonly ENV_PATH="${ENV_DIR}/env"
readonly SERVICE_USER="quark-web"
readonly SERVICE_GROUP="quark-web"

readonly DEFAULT_BIND="127.0.0.1"
readonly DEFAULT_PORT="8787"
readonly DEFAULT_DATA_DIR="/var/lib/quark-drive-lite-web"

ACTION="install"
TARGET_VERSION=""
INCLUDE_PRERELEASE=0
USE_SYSTEMD=1
PURGE=0
DRY_RUN=0

BIND_IP="${DEFAULT_BIND}"
PORT="${DEFAULT_PORT}"
DATA_DIR="${DEFAULT_DATA_DIR}"
DOWNLOAD_DIR=""
ALLOWED_HOSTS=""

BIND_EXPLICIT=0
PORT_EXPLICIT=0
DATA_DIR_EXPLICIT=0
DOWNLOAD_DIR_EXPLICIT=0
ALLOWED_HOSTS_EXPLICIT=0

TMP_DIR=""

log() {
  printf '[install-quark-web] %s\n' "$*"
}

warn() {
  printf '[install-quark-web] WARN: %s\n' "$*" >&2
}

die() {
  printf '[install-quark-web] ERROR: %s\n' "$*" >&2
  exit 1
}

cleanup() {
  if [[ -n "${TMP_DIR}" && -d "${TMP_DIR}" ]]; then
    rm -rf "${TMP_DIR}"
  fi
}
trap cleanup EXIT

usage() {
  cat <<'EOF'
Quark Drive Lite Headless Web Server (quark-web) — Bare-Metal Linux Installer

Usage:
  sudo bash install-quark-web.sh [OPTIONS]

Install / Upgrade Options:
  --version <ver>         Install a specific release version (e.g. 1.5.1 or v1.6.0-beta.1)
  --prerelease            Install the latest release including prereleases (beta/rc)
  --no-systemd            Install binary, directories, and env file only (for Alpine/OpenRC,
                          containers, WSL, or manual process supervision)
  --bind <ip>             Listen IP address for initial env config (default: 127.0.0.1)
  --port <port>           Listen TCP port for initial env config (default: 8787)
  --data-dir <dir>        Absolute path to QK_PROFILE_DIR (default: /var/lib/quark-drive-lite-web)
  --download-dir <dir>    Absolute path to QDL_WEB_DOWNLOAD_DIR (default: <data-dir>/downloads)
  --allowed-hosts <list>  Optional comma-separated QDL_WEB_ALLOWED_HOSTS allowlist

Uninstall Options:
  --uninstall             Stop/disable service and remove binary & systemd unit
                          (preserves /var/lib/quark-drive-lite-web & /etc/quark-drive-lite-web)
  --purge                 With --uninstall: also remove data dir, env dir, and quark-web user
                          (custom download directories outside data-dir are never deleted)

General Options:
  --dry-run               Show planned actions without modifying the system or requiring root
  -h, --help              Show this help message and exit

Examples:
  # Install or upgrade latest stable release with hardened systemd service
  sudo bash install-quark-web.sh

  # Install latest prerelease (beta) on custom port & download directory
  sudo bash install-quark-web.sh --prerelease --port 9000 --download-dir /srv/downloads/quark

  # Install on Alpine / OpenRC without systemd
  sudo bash install-quark-web.sh --no-systemd

  # Preview plan safely without root or filesystem changes
  bash install-quark-web.sh --dry-run --version 1.5.1

  # Uninstall while preserving encrypted profile, keys, and downloads
  sudo bash install-quark-web.sh --uninstall
EOF
}

require_arg_value() {
  local flag="$1"
  local value="${2:-}"
  if [[ -z "${value}" ]]; then
    die "Option ${flag} requires a value. Run with --help for usage."
  fi
}

validate_abs_path() {
  local flag="$1"
  local path="$2"
  case "${path}" in
    /*) ;;
    *) die "Option ${flag} must be an absolute path: ${path}" ;;
  esac
  if [[ "${path}" == *" "* || "${path}" == *$'\t'* || "${path}" == *$'\n'* ]]; then
    die "Option ${flag} must not contain whitespace: ${path}"
  fi
  if [[ "${path}" == "/" ]]; then
    die "Option ${flag} cannot be '/'"
  fi
}

validate_port() {
  local p="$1"
  if [[ ! "${p}" =~ ^[0-9]+$ ]] || (( p < 0 || p > 65535 )); then
    die "Invalid --port value: ${p} (expected integer 0-65535)"
  fi
}

validate_bind_ip() {
  local ip="$1"
  if [[ -z "${ip}" || "${ip}" =~ [[:space:]] ]]; then
    die "Invalid --bind IP address: ${ip}"
  fi
  if [[ ! "${ip}" =~ ^[0-9a-fA-F.:]+$ ]]; then
    die "Invalid --bind IP address (expected IPv4 or IPv6 literal): ${ip}"
  fi
}

validate_version_string() {
  local ver="$1"
  ver="${ver#v}"
  if [[ -z "${ver}" || ! "${ver}" =~ ^[0-9]+\.[0-9]+\.[0-9]+([.-][0-9A-Za-z.-]+)?$ ]]; then
    die "Invalid --version format: ${1} (expected semver like 1.5.1 or v1.6.0-beta.1)"
  fi
  printf '%s' "${ver}"
}

parse_args() {
  while [[ $# -gt 0 ]]; do
    case "$1" in
      --version)
        require_arg_value "$1" "${2:-}"
        TARGET_VERSION="$(validate_version_string "$2")"
        shift 2
        ;;
      --version=*)
        TARGET_VERSION="$(validate_version_string "${1#*=}")"
        shift
        ;;
      --prerelease)
        INCLUDE_PRERELEASE=1
        shift
        ;;
      --uninstall)
        ACTION="uninstall"
        shift
        ;;
      --purge)
        PURGE=1
        shift
        ;;
      --no-systemd)
        USE_SYSTEMD=0
        shift
        ;;
      --bind)
        require_arg_value "$1" "${2:-}"
        validate_bind_ip "$2"
        BIND_IP="$2"
        BIND_EXPLICIT=1
        shift 2
        ;;
      --bind=*)
        validate_bind_ip "${1#*=}"
        BIND_IP="${1#*=}"
        BIND_EXPLICIT=1
        shift
        ;;
      --port)
        require_arg_value "$1" "${2:-}"
        validate_port "$2"
        PORT="$2"
        PORT_EXPLICIT=1
        shift 2
        ;;
      --port=*)
        validate_port "${1#*=}"
        PORT="${1#*=}"
        PORT_EXPLICIT=1
        shift
        ;;
      --data-dir)
        require_arg_value "$1" "${2:-}"
        validate_abs_path "$1" "$2"
        DATA_DIR="${2%/}"
        DATA_DIR_EXPLICIT=1
        shift 2
        ;;
      --data-dir=*)
        validate_abs_path "--data-dir" "${1#*=}"
        DATA_DIR="${1#*=}"
        DATA_DIR="${DATA_DIR%/}"
        DATA_DIR_EXPLICIT=1
        shift
        ;;
      --download-dir)
        require_arg_value "$1" "${2:-}"
        validate_abs_path "$1" "$2"
        DOWNLOAD_DIR="${2%/}"
        DOWNLOAD_DIR_EXPLICIT=1
        shift 2
        ;;
      --download-dir=*)
        validate_abs_path "--download-dir" "${1#*=}"
        DOWNLOAD_DIR="${1#*=}"
        DOWNLOAD_DIR="${DOWNLOAD_DIR%/}"
        DOWNLOAD_DIR_EXPLICIT=1
        shift
        ;;
      --allowed-hosts)
        require_arg_value "$1" "${2:-}"
        ALLOWED_HOSTS="$2"
        ALLOWED_HOSTS_EXPLICIT=1
        shift 2
        ;;
      --allowed-hosts=*)
        ALLOWED_HOSTS="${1#*=}"
        ALLOWED_HOSTS_EXPLICIT=1
        shift
        ;;
      --dry-run)
        DRY_RUN=1
        shift
        ;;
      -h|--help)
        usage
        exit 0
        ;;
      *)
        die "Unknown option: $1 (run with --help for usage)"
        ;;
    esac
  done

  if [[ -z "${DOWNLOAD_DIR}" ]]; then
    DOWNLOAD_DIR="${DATA_DIR}/downloads"
  fi
  if [[ "${PURGE}" -eq 1 && "${ACTION}" != "uninstall" ]]; then
    die "--purge can only be used together with --uninstall"
  fi
}

detect_os_and_arch() {
  OS_NAME="$(uname -s)"
  RAW_ARCH="$(uname -m)"

  if [[ "${OS_NAME}" != "Linux" ]]; then
    if [[ "${DRY_RUN}" -eq 1 ]]; then
      warn "Non-Linux host detected (${OS_NAME}); previewing Linux installation plan in --dry-run mode."
    else
      die "This installer only supports Linux (detected: ${OS_NAME})."
    fi
  fi

  case "${RAW_ARCH}" in
    x86_64|amd64)
      ARCH_ASSET="x64"
      ;;
    aarch64|arm64)
      ARCH_ASSET="arm64"
      ;;
    *)
      die "Unsupported CPU architecture: ${RAW_ARCH}. Supported Linux architectures: x86_64/amd64 (x64) and aarch64/arm64 (arm64)."
      ;;
  esac

  DISTRO_LABEL="unknown"
  if [[ "${OS_NAME}" != "Linux" ]]; then
    DISTRO_LABEL="non-Linux preview"
  elif [[ -r /etc/os-release ]]; then
    # shellcheck disable=SC1091
    DISTRO_LABEL="$(awk -F= '/^PRETTY_NAME=/{gsub(/^"|"$/,"",$2); print $2; exit}' /etc/os-release || true)"
    [[ -n "${DISTRO_LABEL}" ]] || DISTRO_LABEL="unknown"
  fi
}

has_systemd() {
  [[ -d /run/systemd/system ]] && command -v systemctl >/dev/null 2>&1
}

require_root() {
  if [[ "${DRY_RUN}" -eq 1 ]]; then
    return 0
  fi
  if [[ "$(id -u)" -ne 0 ]]; then
    die "Root privileges are required. Re-run with sudo (or pass --dry-run to preview)."
  fi
}

detect_http_client() {
  if command -v curl >/dev/null 2>&1; then
    HTTP_CLIENT="curl"
  elif command -v wget >/dev/null 2>&1; then
    HTTP_CLIENT="wget"
  else
    die "Neither curl nor wget is installed. Please install curl or wget first."
  fi
}

http_get_text() {
  local url="$1"
  if [[ "${HTTP_CLIENT}" == "curl" ]]; then
    curl -fsSL \
      --connect-timeout 15 \
      --max-time 60 \
      -H "Accept: application/vnd.github+json" \
      -H "User-Agent: quark-web-installer" \
      "${url}"
  else
    wget -qO- \
      --timeout=30 \
      --header="Accept: application/vnd.github+json" \
      --header="User-Agent: quark-web-installer" \
      "${url}"
  fi
}

http_download_file() {
  local url="$1"
  local dest="$2"
  if [[ "${HTTP_CLIENT}" == "curl" ]]; then
    curl -fsSL \
      --connect-timeout 15 \
      --retry 3 \
      --retry-delay 2 \
      -H "User-Agent: quark-web-installer" \
      -o "${dest}" \
      "${url}"
  else
    wget -q \
      --timeout=30 \
      --tries=3 \
      --header="User-Agent: quark-web-installer" \
      -O "${dest}" \
      "${url}"
  fi
}

compute_sha256() {
  local file="$1"
  if command -v sha256sum >/dev/null 2>&1; then
    sha256sum "${file}" | awk '{print tolower($1)}'
  elif command -v shasum >/dev/null 2>&1; then
    shasum -a 256 "${file}" | awk '{print tolower($1)}'
  else
    die "Neither sha256sum nor shasum is installed; cannot verify SHA-256 checksum."
  fi
}

extract_tag_from_latest_json() {
  if command -v jq >/dev/null 2>&1; then
    jq -r 'select(.draft != true) | .tag_name // empty'
  elif command -v python3 >/dev/null 2>&1; then
    python3 -c '
import json, sys
data = json.load(sys.stdin)
if isinstance(data, dict) and not data.get("draft"):
    print(data.get("tag_name") or "")
'
  else
    # POSIX awk fallback (works with GNU awk, mawk, and BusyBox awk)
    awk '
      /"tag_name"[[:space:]]*:[[:space:]]*"/ {
        line = $0
        sub(/.*"tag_name"[[:space:]]*:[[:space:]]*"/, "", line)
        sub(/".*/, "", line)
        if (line != "") {
          print line
          exit
        }
      }
    '
  fi
}

extract_tag_from_releases_json() {
  if command -v jq >/dev/null 2>&1; then
    jq -r '[.[] | select(.draft != true)][0].tag_name // empty'
  elif command -v python3 >/dev/null 2>&1; then
    python3 -c '
import json, sys
items = json.load(sys.stdin)
if isinstance(items, list):
    for item in items:
        if isinstance(item, dict) and not item.get("draft") and item.get("tag_name"):
            print(item["tag_name"])
            break
'
  else
    # POSIX awk fallback: handles both pretty-printed and compact GitHub Releases JSON.
    # GitHub API emits "tag_name" before "draft" in each release object; emit the first non-draft tag.
    tr '\r\n' '  ' | awk '
      {
        s = $0
        while (match(s, /"tag_name"[[:space:]]*:[[:space:]]*"[^"]+"/)) {
          chunk = substr(s, RSTART, RLENGTH)
          tag = chunk
          sub(/.*"tag_name"[[:space:]]*:[[:space:]]*"/, "", tag)
          sub(/"$/, "", tag)
          rest = substr(s, RSTART + RLENGTH)
          next_pos = match(rest, /"tag_name"[[:space:]]*:[[:space:]]*"[^"]+"/)
          window = (next_pos > 0) ? substr(rest, 1, next_pos - 1) : rest
          if (window !~ /"draft"[[:space:]]*:[[:space:]]*true/) {
            print tag
            exit
          }
          if (next_pos == 0) break
          s = substr(rest, next_pos)
        }
      }
    '
  fi
}

resolve_release_tag() {
  if [[ -n "${TARGET_VERSION}" ]]; then
    RESOLVED_VERSION="${TARGET_VERSION#v}"
    RESOLVED_TAG="v${RESOLVED_VERSION}"
    return 0
  fi

  local api_url
  if [[ "${INCLUDE_PRERELEASE}" -eq 1 ]]; then
    api_url="${GITHUB_API_BASE}/releases?per_page=20"
  else
    api_url="${GITHUB_API_BASE}/releases/latest"
  fi

  if [[ "${DRY_RUN}" -eq 1 ]]; then
    if [[ "${INCLUDE_PRERELEASE}" -eq 1 ]]; then
      RESOLVED_VERSION="<latest-prerelease>"
    else
      RESOLVED_VERSION="<latest-stable>"
    fi
    RESOLVED_TAG="v${RESOLVED_VERSION}"
    RESOLVED_API_URL="${api_url}"
    return 0
  fi

  log "Querying GitHub Releases (${api_url})..."
  local payload tag
  payload="$(http_get_text "${api_url}")" || die "Failed to query GitHub Releases API (${api_url}). Check network connectivity or specify --version <ver>."

  if [[ "${INCLUDE_PRERELEASE}" -eq 1 ]]; then
    tag="$(printf '%s' "${payload}" | extract_tag_from_releases_json)"
  else
    tag="$(printf '%s' "${payload}" | extract_tag_from_latest_json)"
  fi

  if [[ -z "${tag}" ]]; then
    die "Could not resolve a release tag from GitHub Releases API. Try passing --version <ver> explicitly."
  fi

  RESOLVED_TAG="${tag}"
  RESOLVED_VERSION="${tag#v}"
}

verify_asset_sha256() {
  local asset_file="$1"
  local asset_name="$2"
  local sums_file="$3"

  local expected actual
  expected="$(awk -v target="${asset_name}" '
    {
      fname = $2
      sub(/^\*/, "", fname)
      sub(/^\.\//, "", fname)
      if (fname == target) {
        print tolower($1)
        found = 1
        exit
      }
    }
    END { if (!found) exit 1 }
  ' "${sums_file}")" || die "Asset ${asset_name} was not found in SHA256SUMS.txt — refusing to install unverified archive."

  if [[ ! "${expected}" =~ ^[0-9a-f]{64}$ ]]; then
    die "Invalid SHA-256 digest format in SHA256SUMS.txt for ${asset_name}: ${expected}"
  fi

  actual="$(compute_sha256 "${asset_file}")"
  if [[ "${actual}" != "${expected}" ]]; then
    die "SHA-256 verification FAILED for ${asset_name}!
  Expected: ${expected}
  Actual  : ${actual}
Refusing to install potentially corrupted or tampered archive."
  fi
  log "SHA-256 verified (${asset_name}): ${actual}"
}

ensure_service_user() {
  if id -u "${SERVICE_USER}" >/dev/null 2>&1; then
    return 0
  fi

  local nologin_shell="/bin/false"
  if [[ -x /usr/sbin/nologin ]]; then
    nologin_shell="/usr/sbin/nologin"
  elif [[ -x /sbin/nologin ]]; then
    nologin_shell="/sbin/nologin"
  fi

  log "Creating unprivileged system user/group: ${SERVICE_USER}"
  if command -v useradd >/dev/null 2>&1; then
    if ! getent group "${SERVICE_GROUP}" >/dev/null 2>&1; then
      if command -v groupadd >/dev/null 2>&1; then
        groupadd --system "${SERVICE_GROUP}"
      fi
    fi
    useradd \
      --system \
      --gid "${SERVICE_GROUP}" \
      --home-dir "${DATA_DIR}" \
      --no-create-home \
      --shell "${nologin_shell}" \
      --comment "Quark Drive Lite Web Service" \
      "${SERVICE_USER}"
  elif command -v adduser >/dev/null 2>&1; then
    # Detect BusyBox adduser (Alpine) vs Debian/Ubuntu adduser
    if adduser --help 2>&1 | grep -qi "BusyBox"; then
      if ! getent group "${SERVICE_GROUP}" >/dev/null 2>&1; then
        addgroup -S "${SERVICE_GROUP}"
      fi
      adduser -S -D -H -h "${DATA_DIR}" -s "${nologin_shell}" -G "${SERVICE_GROUP}" "${SERVICE_USER}"
    else
      adduser --system --group --no-create-home --home "${DATA_DIR}" --shell "${nologin_shell}" "${SERVICE_USER}"
    fi
  else
    die "Neither useradd nor adduser is available to create system user ${SERVICE_USER}."
  fi
}

upsert_env_var() {
  local file="$1"
  local key="$2"
  local val="$3"
  local tmp="${file}.tmp.$$"
  if grep -qE "^#?[[:space:]]*${key}=" "${file}"; then
    awk -v k="${key}" -v v="${val}" '
      BEGIN { done = 0 }
      $0 ~ ("^#?[[:space:]]*" k "=") && !done {
        print k "=" v
        done = 1
        next
      }
      { print }
    ' "${file}" > "${tmp}"
  else
    cat "${file}" > "${tmp}"
    printf '%s=%s\n' "${key}" "${val}" >> "${tmp}"
  fi
  mv -f "${tmp}" "${file}"
}

write_initial_env_file() {
  mkdir -p "${ENV_DIR}"
  chmod 0750 "${ENV_DIR}"
  chown root:"${SERVICE_GROUP}" "${ENV_DIR}" 2>/dev/null || true

  if [[ -f "${ENV_PATH}" ]]; then
    log "Preserving existing configuration: ${ENV_PATH}"
    [[ "${BIND_EXPLICIT}" -eq 1 ]] && upsert_env_var "${ENV_PATH}" "QDL_WEB_BIND" "${BIND_IP}"
    [[ "${PORT_EXPLICIT}" -eq 1 ]] && upsert_env_var "${ENV_PATH}" "QDL_WEB_PORT" "${PORT}"
    [[ "${DATA_DIR_EXPLICIT}" -eq 1 ]] && upsert_env_var "${ENV_PATH}" "QK_PROFILE_DIR" "${DATA_DIR}"
    [[ "${DOWNLOAD_DIR_EXPLICIT}" -eq 1 ]] && upsert_env_var "${ENV_PATH}" "QDL_WEB_DOWNLOAD_DIR" "${DOWNLOAD_DIR}"
    [[ "${ALLOWED_HOSTS_EXPLICIT}" -eq 1 ]] && upsert_env_var "${ENV_PATH}" "QDL_WEB_ALLOWED_HOSTS" "${ALLOWED_HOSTS}"
  else
    log "Writing initial environment file: ${ENV_PATH}"
    cat > "${ENV_PATH}" <<EOF
# Quark Drive Lite Headless Web Server (quark-web) — Runtime Environment
# Managed by install-quark-web.sh; user edits are preserved across upgrades.

QDL_WEB_BIND=${BIND_IP}
QDL_WEB_PORT=${PORT}
QK_PROFILE_DIR=${DATA_DIR}
QDL_WEB_DOWNLOAD_DIR=${DOWNLOAD_DIR}
QDL_WEB_PRINT_KEY=0
EOF
    if [[ -n "${ALLOWED_HOSTS}" ]]; then
      printf 'QDL_WEB_ALLOWED_HOSTS=%s\n' "${ALLOWED_HOSTS}" >> "${ENV_PATH}"
    else
      printf '# QDL_WEB_ALLOWED_HOSTS=quark.example.com,nas.local,192.168.1.100\n' >> "${ENV_PATH}"
    fi
    cat >> "${ENV_PATH}" <<'EOF'
# QDL_WEB_ACCESS_KEY=ReplaceWithYourStrongAccessKey2026
# HTTP_PROXY=http://127.0.0.1:7890
# HTTPS_PROXY=http://127.0.0.1:7890
# NO_PROXY=localhost,127.0.0.1,::1
EOF
  fi

  chmod 0640 "${ENV_PATH}"
  chown root:"${SERVICE_GROUP}" "${ENV_PATH}" 2>/dev/null || true
}

prepare_directories() {
  log "Preparing profile directory (${DATA_DIR}) and download directory (${DOWNLOAD_DIR})"
  mkdir -p "${DATA_DIR}"
  chown "${SERVICE_USER}:${SERVICE_GROUP}" "${DATA_DIR}"
  chmod 0700 "${DATA_DIR}"

  local dl_existed=0
  [[ -d "${DOWNLOAD_DIR}" ]] && dl_existed=1
  mkdir -p "${DOWNLOAD_DIR}"
  if [[ "${dl_existed}" -eq 0 ]]; then
    chown "${SERVICE_USER}:${SERVICE_GROUP}" "${DOWNLOAD_DIR}"
    chmod 0750 "${DOWNLOAD_DIR}"
  else
    # Avoid recursively changing ownership on existing shared storage mounts.
    if [[ "$(stat -c '%u:%g' "${DOWNLOAD_DIR}" 2>/dev/null || true)" == "0:0" ]]; then
      chown "${SERVICE_USER}:${SERVICE_GROUP}" "${DOWNLOAD_DIR}" 2>/dev/null || true
    fi
  fi
}

install_systemd_unit() {
  local script_dir=""
  if [[ -n "${BASH_SOURCE[0]:-}" && -f "${BASH_SOURCE[0]}" ]]; then
    script_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
  fi

  if [[ -n "${script_dir}" && -f "${script_dir}/${SERVICE_NAME}" ]]; then
    log "Installing systemd unit from ${script_dir}/${SERVICE_NAME} -> ${SERVICE_PATH}"
    install -m 0644 "${script_dir}/${SERVICE_NAME}" "${SERVICE_PATH}"
  else
    log "Installing embedded systemd unit -> ${SERVICE_PATH}"
    cat > "${SERVICE_PATH}" <<'EOF'
[Unit]
Description=Quark Drive Lite Headless Web Server (quark-web)
Documentation=https://github.com/xiaodianshiuwu/QuarkDriveLite/blob/main/docs/DOCKER_AND_NAS.md
After=network-online.target
Wants=network-online.target

[Service]
Type=simple
User=quark-web
Group=quark-web
WorkingDirectory=/var/lib/quark-drive-lite-web
EnvironmentFile=-/etc/quark-drive-lite-web/env
ExecStart=/usr/local/bin/quark-web
Restart=on-failure
RestartSec=5
KillSignal=SIGTERM
TimeoutStopSec=25
LimitNOFILE=65536

NoNewPrivileges=true
PrivateTmp=true
ProtectSystem=strict
ProtectHome=true
ProtectKernelTunables=true
ProtectKernelModules=true
ProtectKernelLogs=true
ProtectControlGroups=true
RestrictSUIDSGID=true
LockPersonality=true
ReadWritePaths=-/var/lib/quark-drive-lite-web -/var/lib/quark-drive-lite-web/downloads
UMask=0077

[Install]
WantedBy=multi-user.target
EOF
    chmod 0644 "${SERVICE_PATH}"
  fi

  # Sync effective paths from ENV_PATH when upgrading an existing custom-path setup.
  local eff_data="${DATA_DIR}"
  local eff_dl="${DOWNLOAD_DIR}"
  if [[ -f "${ENV_PATH}" ]]; then
    local env_data env_dl
    env_data="$(awk -F= '/^QK_PROFILE_DIR=/{print $2; exit}' "${ENV_PATH}" || true)"
    env_dl="$(awk -F= '/^QDL_WEB_DOWNLOAD_DIR=/{print $2; exit}' "${ENV_PATH}" || true)"
    [[ -n "${env_data}" ]] && eff_data="${env_data}"
    [[ -n "${env_dl}" ]] && eff_dl="${env_dl}"
  fi

  if [[ "${eff_data}" != "${DEFAULT_DATA_DIR}" || "${eff_dl}" != "${DEFAULT_DATA_DIR}/downloads" ]]; then
    log "Writing systemd ReadWritePaths drop-in for custom directories -> ${DROPIN_PATHS_FILE}"
    mkdir -p "${DROPIN_DIR}"
    local protect_home_line=""
    case "${eff_data}" in
      /home|/home/*|/root|/root/*) protect_home_line="ProtectHome=false" ;;
    esac
    case "${eff_dl}" in
      /home|/home/*|/root|/root/*) protect_home_line="ProtectHome=false" ;;
    esac
    {
      echo "[Service]"
      echo "WorkingDirectory=${eff_data}"
      echo "ReadWritePaths="
      echo "ReadWritePaths=${eff_data} ${eff_dl}"
      if [[ -n "${protect_home_line}" ]]; then
        echo "${protect_home_line}"
      fi
    } > "${DROPIN_PATHS_FILE}"
    chmod 0644 "${DROPIN_PATHS_FILE}"
  elif [[ -f "${DROPIN_PATHS_FILE}" ]]; then
    rm -f "${DROPIN_PATHS_FILE}"
  fi

  systemctl daemon-reload
  systemctl enable "${SERVICE_NAME}" >/dev/null
  systemctl restart "${SERVICE_NAME}"
}

wait_for_healthz() {
  local eff_bind="${BIND_IP}"
  local eff_port="${PORT}"
  if [[ -f "${ENV_PATH}" ]]; then
    local env_bind env_port
    env_bind="$(awk -F= '/^QDL_WEB_BIND=/{print $2; exit}' "${ENV_PATH}" || true)"
    env_port="$(awk -F= '/^QDL_WEB_PORT=/{print $2; exit}' "${ENV_PATH}" || true)"
    [[ -n "${env_bind}" ]] && eff_bind="${env_bind}"
    [[ -n "${env_port}" ]] && eff_port="${env_port}"
  fi

  if [[ "${eff_port}" == "0" ]]; then
    return 0
  fi

  local probe_host="${eff_bind}"
  case "${probe_host}" in
    0.0.0.0|"") probe_host="127.0.0.1" ;;
    ::) probe_host="[::1]" ;;
    *:*) probe_host="[${probe_host}]" ;;
  esac
  local url="http://${probe_host}:${eff_port}/healthz"

  local i
  for i in 1 2 3 4 5 6 7 8 9 10; do
    if [[ "${HTTP_CLIENT}" == "curl" ]]; then
      if curl -fsS --max-time 2 "${url}" >/dev/null 2>&1; then
        log "Healthcheck passed: ${url}"
        return 0
      fi
    elif wget -qO- --timeout=2 "${url}" >/dev/null 2>&1; then
      log "Healthcheck passed: ${url}"
      return 0
    fi
    sleep 1
  done
  warn "Service started, but ${url} did not respond within 10s. Inspect logs with: sudo journalctl -u ${SERVICE_NAME} -n 50 --no-pager"
}

run_install() {
  detect_os_and_arch
  require_root
  resolve_release_tag

  local asset_name="QuarkDriveLite-${RESOLVED_VERSION}-Linux-${ARCH_ASSET}-Web.tar.gz"
  local asset_url="${GITHUB_RELEASE_BASE}/${RESOLVED_TAG}/${asset_name}"
  local sums_url="${GITHUB_RELEASE_BASE}/${RESOLVED_TAG}/SHA256SUMS.txt"

  local systemd_mode="disabled (--no-systemd)"
  if [[ "${USE_SYSTEMD}" -eq 1 ]]; then
    if has_systemd; then
      systemd_mode="enabled (systemd detected)"
    elif [[ "${DRY_RUN}" -eq 1 ]]; then
      systemd_mode="auto (systemd unit if /run/systemd/system exists, otherwise binary/env only)"
    else
      warn "systemd is not active on this host (/run/systemd/system missing); proceeding in --no-systemd mode."
      USE_SYSTEMD=0
      systemd_mode="disabled (no active systemd detected)"
    fi
  fi

  if [[ "${DRY_RUN}" -eq 1 ]]; then
    cat <<EOF
[dry-run] Quark Drive Lite Web (quark-web) Installation Plan
  Host OS / Distro : ${OS_NAME} (${DISTRO_LABEL})
  Architecture     : ${RAW_ARCH} -> Linux-${ARCH_ASSET}
  Repository       : ${REPO}
  Release Channel  : $([[ "${INCLUDE_PRERELEASE}" -eq 1 ]] && echo "prerelease" || echo "stable")
  Target Tag       : ${RESOLVED_TAG}$([[ -n "${RESOLVED_API_URL:-}" ]] && printf ' (would resolve via %s)' "${RESOLVED_API_URL}" || true)
  Archive URL      : ${asset_url}
  Checksums URL    : ${sums_url}
  SHA-256 Policy   : STRICT — verify ${asset_name} against SHA256SUMS.txt before extracting
  Binary Target    : ${BIN_PATH}
  System User/Grp  : ${SERVICE_USER}:${SERVICE_GROUP}
  Env Config File  : ${ENV_PATH} (bind=${BIND_IP}, port=${PORT})
  Profile Dir      : ${DATA_DIR} (mode 0700)
  Download Dir     : ${DOWNLOAD_DIR}
  Systemd Mode     : ${systemd_mode}
EOF
    if [[ "${USE_SYSTEMD}" -eq 1 ]]; then
      printf '  Systemd Unit     : %s (TimeoutStopSec=25)\n' "${SERVICE_PATH}"
      if [[ "${DATA_DIR}" != "${DEFAULT_DATA_DIR}" || "${DOWNLOAD_DIR}" != "${DEFAULT_DATA_DIR}/downloads" ]]; then
        printf '  Systemd Drop-in  : %s (custom ReadWritePaths)\n' "${DROPIN_PATHS_FILE}"
      fi
    fi
    log "Dry-run complete. No changes were made."
    return 0
  fi

  detect_http_client
  command -v tar >/dev/null 2>&1 || die "tar is required to extract ${asset_name}."

  TMP_DIR="$(mktemp -d)"
  chmod 0700 "${TMP_DIR}"

  log "Downloading ${asset_name} (${RESOLVED_TAG})..."
  http_download_file "${asset_url}" "${TMP_DIR}/${asset_name}" \
    || die "Failed to download ${asset_url}"

  log "Downloading SHA256SUMS.txt..."
  http_download_file "${sums_url}" "${TMP_DIR}/SHA256SUMS.txt" \
    || die "Failed to download ${sums_url}"

  verify_asset_sha256 "${TMP_DIR}/${asset_name}" "${asset_name}" "${TMP_DIR}/SHA256SUMS.txt"

  log "Extracting verified quark-web binary..."
  tar -xzf "${TMP_DIR}/${asset_name}" -C "${TMP_DIR}" quark-web
  [[ -f "${TMP_DIR}/quark-web" && -s "${TMP_DIR}/quark-web" ]] \
    || die "Extracted quark-web binary is missing or empty."
  chmod 0755 "${TMP_DIR}/quark-web"

  local bin_ver
  bin_ver="$("${TMP_DIR}/quark-web" --version 2>&1)" || die "Smoke check failed: extracted quark-web --version returned non-zero."
  log "Verified binary self-check: ${bin_ver}"

  mkdir -p "$(dirname "${BIN_PATH}")"
  local staged_bin="${BIN_PATH}.new.$$"
  install -m 0755 "${TMP_DIR}/quark-web" "${staged_bin}"
  mv -f "${staged_bin}" "${BIN_PATH}"
  log "Installed ${BIN_PATH}"

  ensure_service_user
  prepare_directories
  write_initial_env_file

  if [[ "${USE_SYSTEMD}" -eq 1 ]]; then
    install_systemd_unit
    wait_for_healthz
    cat <<EOF

============================================================
 quark-web installed and running via systemd
============================================================
 Service status : sudo systemctl status ${SERVICE_NAME}
 View logs      : sudo journalctl -u ${SERVICE_NAME} -f
 Config file    : ${ENV_PATH}
 Profile dir    : ${DATA_DIR} (0700)
 Download dir   : ${DOWNLOAD_DIR}
 Access key     : sudo cat ${DATA_DIR}/web-access.key

 Remote access via SSH tunnel (run on your local machine):
   ssh -N -L ${PORT}:127.0.0.1:${PORT} <user>@<server-ip>
   Then open http://127.0.0.1:${PORT}/ in your browser.
============================================================
EOF
  else
    cat <<EOF

============================================================
 quark-web installed (--no-systemd mode)
============================================================
 Binary         : ${BIN_PATH}
 Config file    : ${ENV_PATH}
 Profile dir    : ${DATA_DIR} (0700)
 Download dir   : ${DOWNLOAD_DIR}

 Manual / OpenRC foreground launch example:
   set -a && . ${ENV_PATH} && set +a
   su -s /bin/sh ${SERVICE_USER} -c '${BIN_PATH}'

 Send SIGTERM (or Ctrl+C) for graceful shutdown & checkpoint save.
============================================================
EOF
  fi
}

run_uninstall() {
  require_root

  if [[ "${DRY_RUN}" -eq 1 ]]; then
    cat <<EOF
[dry-run] Quark Drive Lite Web (quark-web) Uninstall Plan
  Stop/Disable     : ${SERVICE_NAME} (if systemd is active)
  Remove Binary    : ${BIN_PATH}
  Remove Unit      : ${SERVICE_PATH} and ${DROPIN_DIR}
  Profile Data     : $([[ "${PURGE}" -eq 1 ]] && printf 'REMOVE %s and %s (--purge)' "${DATA_DIR}" "${ENV_DIR}" || printf 'PRESERVE %s and %s (pass --purge to delete)' "${DATA_DIR}" "${ENV_DIR}")
  System User      : $([[ "${PURGE}" -eq 1 ]] && printf 'REMOVE user/group %s' "${SERVICE_USER}" || printf 'PRESERVE user/group %s' "${SERVICE_USER}")
EOF
    log "Dry-run complete. No changes were made."
    return 0
  fi

  if has_systemd; then
    if systemctl list-unit-files "${SERVICE_NAME}" >/dev/null 2>&1; then
      log "Stopping and disabling ${SERVICE_NAME}..."
      systemctl stop "${SERVICE_NAME}" 2>/dev/null || true
      systemctl disable "${SERVICE_NAME}" 2>/dev/null || true
    fi
  fi

  if [[ -f "${SERVICE_PATH}" || -d "${DROPIN_DIR}" ]]; then
    log "Removing systemd unit files..."
    rm -f "${SERVICE_PATH}"
    rm -rf "${DROPIN_DIR}"
    if has_systemd; then
      systemctl daemon-reload 2>/dev/null || true
      systemctl reset-failed "${SERVICE_NAME}" 2>/dev/null || true
    fi
  fi

  if [[ -f "${BIN_PATH}" ]]; then
    log "Removing ${BIN_PATH}..."
    rm -f "${BIN_PATH}"
  fi

  if [[ "${PURGE}" -eq 1 ]]; then
    log "Purging configuration (${ENV_DIR}) and profile data (${DATA_DIR})..."
    rm -rf "${ENV_DIR}"
    rm -rf "${DATA_DIR}"
    if id -u "${SERVICE_USER}" >/dev/null 2>&1; then
      if command -v userdel >/dev/null 2>&1; then
        userdel "${SERVICE_USER}" 2>/dev/null || true
      elif command -v deluser >/dev/null 2>&1; then
        deluser "${SERVICE_USER}" 2>/dev/null || true
      fi
    fi
    if getent group "${SERVICE_GROUP}" >/dev/null 2>&1; then
      if command -v groupdel >/dev/null 2>&1; then
        groupdel "${SERVICE_GROUP}" 2>/dev/null || true
      elif command -v delgroup >/dev/null 2>&1; then
        delgroup "${SERVICE_GROUP}" 2>/dev/null || true
      fi
    fi
    if [[ "${DOWNLOAD_DIR}" != "${DATA_DIR}/downloads" && -d "${DOWNLOAD_DIR}" ]]; then
      warn "Custom download directory ${DOWNLOAD_DIR} was intentionally NOT deleted. Remove manually if unwanted."
    fi
    log "Purge complete."
  else
    log "Uninstall complete. Preserved user data at ${DATA_DIR} and config at ${ENV_DIR} (pass --purge to remove)."
  fi
}

main() {
  parse_args "$@"
  if [[ "${ACTION}" == "uninstall" ]]; then
    run_uninstall
  else
    run_install
  fi
}

main "$@"
