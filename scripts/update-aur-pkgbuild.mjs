#!/usr/bin/env node
'use strict';

import crypto from 'node:crypto';
import fs from 'node:fs';
import path from 'node:path';
import { spawnSync } from 'node:child_process';
import { fileURLToPath } from 'node:url';

const __filename = fileURLToPath(import.meta.url);
const __dirname = path.dirname(__filename);
const REPO_ROOT = path.resolve(__dirname, '..');
const DEFAULT_OUT = path.join(REPO_ROOT, 'packaging', 'aur');
const UPSTREAM_REPO = 'xiaodianshiuwu/QuarkDriveLite';
const UPSTREAM_URL = `https://github.com/${UPSTREAM_REPO}`;
const MAINTAINER = 'xiaodianshiuwu <97322541+xiaodianshiuwu@users.noreply.github.com>';

const DESKTOP_DEPENDS = [
  'gtk3',
  'webkit2gtk-4.1',
  'glib2',
  'glib-networking',
  'glibc',
  'cairo',
  'gdk-pixbuf2',
  'pango',
  'libsoup3',
  'hicolor-icon-theme',
];

const DESKTOP_OPTDEPENDS = [
  'xdg-desktop-portal: native file picker and desktop integration',
  'gst-plugins-good: in-app WebKitGTK audio and video playback',
  'gst-libav: H.264/MP4 decoding for in-app video preview',
];

const WEB_DEPENDS = ['ca-certificates'];
const WEB_OPTDEPENDS = ['systemd: run quark-web as a hardened system service'];

/**
 * Convert SemVer (e.g. `1.6.0-beta.1` or `1.6.0`) to an Arch Linux `pkgver`
 * that orders properly under `vercmp`: `1.5.1 < 1.6.0beta1 < 1.6.0beta2 < 1.6.0`.
 */
export function toArchPkgver(semver) {
  const clean = String(semver).trim().replace(/^v/, '');
  if (!/^\d+\.\d+\.\d+(?:-[0-9A-Za-z.-]+)?$/.test(clean)) {
    throw new Error(`Invalid SemVer version: ${semver}`);
  }
  const pre = clean.match(/^(\d+\.\d+\.\d+)-([A-Za-z]+)\.?(\d+)$/);
  if (pre) {
    return `${pre[1]}${pre[2].toLowerCase()}${pre[3]}`;
  }
  return clean.replace(/-/g, '.');
}

/**
 * Validate a 64-character hexadecimal SHA-256 digest (or `'SKIP'`).
 */
export function validateSha256(value, label) {
  if (value === 'SKIP') return value;
  const clean = String(value || '').trim().toLowerCase();
  if (!/^[a-f0-9]{64}$/.test(clean)) {
    throw new Error(`Invalid SHA-256 for ${label}: ${value}`);
  }
  return clean;
}

function sha256Text(content) {
  return crypto.createHash('sha256').update(content, 'utf8').digest('hex');
}

function formatBashArray(items) {
  return items.map((item) => `'${item.replace(/'/g, "'\\''")}'`).join(' ');
}

/**
 * Render static companion files shipped with `quark-drive-lite-web-bin`.
 */
export function renderWebCompanionFiles() {
  return {
    'quark-web.service': `[Unit]
Description=Quark Drive Lite Headless Web Server
Documentation=${UPSTREAM_URL}
After=network-online.target
Wants=network-online.target

[Service]
Type=simple
User=quark-web
Group=quark-web
WorkingDirectory=/var/lib/quark-drive-lite-web
StateDirectory=quark-drive-lite-web
StateDirectoryMode=0700
Environment=QK_PROFILE_DIR=/var/lib/quark-drive-lite-web
Environment=QDL_WEB_DOWNLOAD_DIR=/var/lib/quark-drive-lite-web/downloads
Environment=QDL_WEB_BIND=127.0.0.1
Environment=QDL_WEB_PORT=8787
EnvironmentFile=-/etc/quark-drive-lite-web/env
ExecStart=/usr/bin/quark-web
Restart=on-failure
RestartSec=5s
UMask=0027

# Hardening
NoNewPrivileges=yes
PrivateTmp=yes
PrivateDevices=yes
ProtectSystem=strict
ProtectHome=yes
ReadWritePaths=/var/lib/quark-drive-lite-web
ProtectKernelTunables=yes
ProtectKernelModules=yes
ProtectKernelLogs=yes
ProtectControlGroups=yes
ProtectClock=yes
ProtectHostname=yes
RestrictNamespaces=yes
RestrictRealtime=yes
RestrictSUIDSGID=yes
RestrictAddressFamilies=AF_INET AF_INET6 AF_UNIX
LockPersonality=yes
MemoryDenyWriteExecute=yes
SystemCallArchitectures=native
SystemCallFilter=@system-service
SystemCallFilter=~@privileged @resources
CapabilityBoundingSet=
AmbientCapabilities=

[Install]
WantedBy=multi-user.target
`,
    'quark-web.sysusers': `u quark-web - "Quark Drive Lite Web Server" /var/lib/quark-drive-lite-web\n`,
    'quark-web.tmpfiles': `d /var/lib/quark-drive-lite-web 0700 quark-web quark-web -
d /var/lib/quark-drive-lite-web/downloads 0750 quark-web quark-web -
`,
    'quark-web.env': `# Quark Drive Lite Web Server environment configuration
# Installed at /etc/quark-drive-lite-web/env (mode 0640, root:root).
# Apply changes with: sudo systemctl restart quark-web.service

# Bind address (default: 127.0.0.1 for local or reverse-proxy access; set 0.0.0.0 for LAN)
QDL_WEB_BIND=127.0.0.1

# Listen port (default: 8787)
QDL_WEB_PORT=8787

# Profile directory storing encrypted sessions, settings, and web-access.key (0700)
QK_PROFILE_DIR=/var/lib/quark-drive-lite-web

# Default download directory (if changed outside /var/lib/quark-drive-lite-web,
# also add ReadWritePaths=/your/path via: sudo systemctl edit quark-web.service)
QDL_WEB_DOWNLOAD_DIR=/var/lib/quark-drive-lite-web/downloads

# Optional custom Web access key (16-128 visible ASCII chars).
# Leave unset to auto-generate a 0600 key at /var/lib/quark-drive-lite-web/web-access.key.
# QDL_WEB_ACCESS_KEY=ReplaceWithYourStrongAccessKey2026

# Optional comma-separated Host allowlist for reverse proxy / LAN access (or *).
# QDL_WEB_ALLOWED_HOSTS=nas.local,192.168.1.100,quark.example.com

# Set to 1 to print the access key once in journald startup logs (default: 0).
QDL_WEB_PRINT_KEY=0
`,
  };
}

function renderBinPkgbuild({ pkgver, pkgrel, ver, tag, debSha256, arm64DebSha256 = '' }) {
  const arches = ['x86_64'];
  const x64Deb = `QuarkDriveLite-\${_ver}-Linux-x64.deb`;
  const x64Url = `${UPSTREAM_URL}/releases/download/\${_tag}/${x64Deb}`;
  const sourceLines = [`source_x86_64=("${x64Deb}::${x64Url}")`];
  const sumLines = [`sha256sums_x86_64=('${debSha256}')`];

  if (arm64DebSha256) {
    arches.push('aarch64');
    const arm64Deb = `QuarkDriveLite-\${_ver}-Linux-arm64.deb`;
    const arm64Url = `${UPSTREAM_URL}/releases/download/\${_tag}/${arm64Deb}`;
    sourceLines.push(`source_aarch64=("${arm64Deb}::${arm64Url}")`);
    sumLines.push(`sha256sums_aarch64=('${arm64DebSha256}')`);
  }

  return `# Maintainer: ${MAINTAINER}
pkgname=quark-drive-lite-bin
_ver=${ver}
_tag=${tag}
pkgver=${pkgver}
pkgrel=${pkgrel}
pkgdesc='Lightweight native Quark Cloud Drive desktop client built with Tauri 2 + Rust (prebuilt binary)'
arch=(${formatBashArray(arches)})
url='${UPSTREAM_URL}'
license=('AGPL-3.0-only')
depends=(${formatBashArray(DESKTOP_DEPENDS)})
optdepends=(${formatBashArray(DESKTOP_OPTDEPENDS)})
provides=('quark-drive-lite')
conflicts=('quark-drive-lite' 'quark-drive-lite-git')
options=('!strip' '!debug')
${sourceLines.join('\n')}
${sumLines.join('\n')}

package() {
    local data_tar
    data_tar=$(find "$srcdir" -maxdepth 1 -type f -name 'data.tar.*' | head -n 1)
    if [[ -z "$data_tar" ]]; then
        echo "ERROR: data.tar.* not found inside QuarkDriveLite-\${_ver} release .deb package" >&2
        return 1
    fi
    tar --no-same-owner -xf "$data_tar" -C "$pkgdir"
    chmod -R u=rwX,go=rX "$pkgdir/usr"
    if [[ -f "$pkgdir/usr/bin/quark-drive-lite-tauri" ]]; then
        chmod 0755 "$pkgdir/usr/bin/quark-drive-lite-tauri"
    fi
    if [[ -x "$pkgdir/usr/bin/quark-drive-lite-tauri" && ! -e "$pkgdir/usr/bin/quark-drive-lite" ]]; then
        ln -s quark-drive-lite-tauri "$pkgdir/usr/bin/quark-drive-lite"
    fi
}
`;
}

function renderBinSrcinfo({ pkgver, pkgrel, ver, tag, debSha256, arm64DebSha256 = '' }) {
  const x64Deb = `QuarkDriveLite-${ver}-Linux-x64.deb`;
  const x64Url = `${UPSTREAM_URL}/releases/download/${tag}/${x64Deb}`;
  const lines = [
    'pkgbase = quark-drive-lite-bin',
    '\tpkgdesc = Lightweight native Quark Cloud Drive desktop client built with Tauri 2 + Rust (prebuilt binary)',
    `\tpkgver = ${pkgver}`,
    `\tpkgrel = ${pkgrel}`,
    `\turl = ${UPSTREAM_URL}`,
    '\tarch = x86_64',
    ...(arm64DebSha256 ? ['\tarch = aarch64'] : []),
    '\tlicense = AGPL-3.0-only',
    ...DESKTOP_DEPENDS.map((d) => `\tdepends = ${d}`),
    ...DESKTOP_OPTDEPENDS.map((d) => `\toptdepends = ${d}`),
    '\tprovides = quark-drive-lite',
    '\tconflicts = quark-drive-lite',
    '\tconflicts = quark-drive-lite-git',
    '\toptions = !strip',
    '\toptions = !debug',
    `\tsource_x86_64 = ${x64Deb}::${x64Url}`,
    `\tsha256sums_x86_64 = ${debSha256}`,
  ];
  if (arm64DebSha256) {
    const arm64Deb = `QuarkDriveLite-${ver}-Linux-arm64.deb`;
    const arm64Url = `${UPSTREAM_URL}/releases/download/${tag}/${arm64Deb}`;
    lines.push(
      `\tsource_aarch64 = ${arm64Deb}::${arm64Url}`,
      `\tsha256sums_aarch64 = ${arm64DebSha256}`
    );
  }
  lines.push('', 'pkgname = quark-drive-lite-bin', '');
  return lines.join('\n');
}

function renderSrcPkgbuild({ pkgver, pkgrel, ver, tag, srcSha256 }) {
  const archiveName = `QuarkDriveLite-\${_ver}.tar.gz`;
  const archiveUrl = `${UPSTREAM_URL}/archive/refs/tags/\${_tag}.tar.gz`;
  return `# Maintainer: ${MAINTAINER}
pkgname=quark-drive-lite
_ver=${ver}
_tag=${tag}
pkgver=${pkgver}
pkgrel=${pkgrel}
pkgdesc='Lightweight native Quark Cloud Drive desktop client built with Tauri 2 + Rust'
arch=('x86_64' 'aarch64')
url='${UPSTREAM_URL}'
license=('AGPL-3.0-only')
depends=(${formatBashArray(DESKTOP_DEPENDS)})
makedepends=('cargo' 'rust' 'pkgconf')
optdepends=(${formatBashArray(DESKTOP_OPTDEPENDS)})
provides=('quark-drive-lite')
conflicts=('quark-drive-lite-bin' 'quark-drive-lite-git')
options=('!lto')
source=("${archiveName}::${archiveUrl}")
sha256sums=('${srcSha256}')

prepare() {
    cd "$srcdir/QuarkDriveLite-\${_ver}"
    export RUSTUP_TOOLCHAIN=stable
    cargo fetch --locked --manifest-path src-tauri/Cargo.toml
}

build() {
    cd "$srcdir/QuarkDriveLite-\${_ver}"
    export RUSTUP_TOOLCHAIN=stable
    export CARGO_TARGET_DIR=target
    cargo build --release --frozen --manifest-path src-tauri/Cargo.toml
}

package() {
    cd "$srcdir/QuarkDriveLite-\${_ver}"
    install -Dm755 target/release/quark-drive-lite-tauri "$pkgdir/usr/bin/quark-drive-lite-tauri"
    ln -s quark-drive-lite-tauri "$pkgdir/usr/bin/quark-drive-lite"
    install -Dm644 LICENSE "$pkgdir/usr/share/licenses/$pkgname/LICENSE"
    install -Dm644 src-tauri/icons/32x32.png "$pkgdir/usr/share/icons/hicolor/32x32/apps/quark-drive-lite-tauri.png"
    install -Dm644 src-tauri/icons/128x128.png "$pkgdir/usr/share/icons/hicolor/128x128/apps/quark-drive-lite-tauri.png"
    install -Dm644 src-tauri/icons/128x128@2x.png "$pkgdir/usr/share/icons/hicolor/256x256@2/apps/quark-drive-lite-tauri.png"
    if [[ -f packaging/linux/cn.quarkdrive.lite.tauri.metainfo.xml ]]; then
        install -Dm644 packaging/linux/cn.quarkdrive.lite.tauri.metainfo.xml "$pkgdir/usr/share/metainfo/cn.quarkdrive.lite.tauri.metainfo.xml"
    fi
    install -Dm644 /dev/stdin "$pkgdir/usr/share/applications/quark-drive-lite.desktop" <<'DESKTOP'
[Desktop Entry]
Name=Quark Drive Lite
Name[zh_CN]=夸克网盘极简版
Comment=Lightweight native Quark Cloud Drive client
Comment[zh_CN]=夸克网盘极简客户端
Exec=quark-drive-lite-tauri %U
Icon=quark-drive-lite-tauri
Terminal=false
Type=Application
Categories=Utility;Network;FileTransfer;
StartupWMClass=quark-drive-lite-tauri
DESKTOP
}
`;
}

function renderSrcSrcinfo({ pkgver, pkgrel, ver, tag, srcSha256 }) {
  const archiveName = `QuarkDriveLite-${ver}.tar.gz`;
  const archiveUrl = `${UPSTREAM_URL}/archive/refs/tags/${tag}.tar.gz`;
  const lines = [
    'pkgbase = quark-drive-lite',
    '\tpkgdesc = Lightweight native Quark Cloud Drive desktop client built with Tauri 2 + Rust',
    `\tpkgver = ${pkgver}`,
    `\tpkgrel = ${pkgrel}`,
    `\turl = ${UPSTREAM_URL}`,
    '\tarch = x86_64',
    '\tarch = aarch64',
    '\tlicense = AGPL-3.0-only',
    '\tmakedepends = cargo',
    '\tmakedepends = rust',
    '\tmakedepends = pkgconf',
    ...DESKTOP_DEPENDS.map((d) => `\tdepends = ${d}`),
    ...DESKTOP_OPTDEPENDS.map((d) => `\toptdepends = ${d}`),
    '\tprovides = quark-drive-lite',
    '\tconflicts = quark-drive-lite-bin',
    '\tconflicts = quark-drive-lite-git',
    '\toptions = !lto',
    `\tsource = ${archiveName}::${archiveUrl}`,
    `\tsha256sums = ${srcSha256}`,
    '',
    'pkgname = quark-drive-lite',
    '',
  ];
  return lines.join('\n');
}

function renderWebBinPkgbuild({ pkgver, pkgrel, ver, tag, webX64Sha256 = '', webArm64Sha256 = '', companionFiles }) {
  const arches = [];
  const archSourceLines = [];
  const archSumLines = [];

  if (webX64Sha256) {
    arches.push('x86_64');
    const name = `QuarkDriveLite-\${_ver}-Linux-x64-Web.tar.gz`;
    const url = `${UPSTREAM_URL}/releases/download/\${_tag}/${name}`;
    archSourceLines.push(`source_x86_64=("${name}::${url}")`);
    archSumLines.push(`sha256sums_x86_64=('${webX64Sha256}')`);
  }
  if (webArm64Sha256) {
    arches.push('aarch64');
    const name = `QuarkDriveLite-\${_ver}-Linux-arm64-Web.tar.gz`;
    const url = `${UPSTREAM_URL}/releases/download/\${_tag}/${name}`;
    archSourceLines.push(`source_aarch64=("${name}::${url}")`);
    archSumLines.push(`sha256sums_aarch64=('${webArm64Sha256}')`);
  }
  if (arches.length === 0) {
    throw new Error('quark-drive-lite-web-bin requires at least one of --web-x64-sha256 or --web-arm64-sha256');
  }

  const companionNames = Object.keys(companionFiles);
  const companionSums = companionNames.map((name) => sha256Text(companionFiles[name]));

  return `# Maintainer: ${MAINTAINER}
pkgname=quark-drive-lite-web-bin
_ver=${ver}
_tag=${tag}
pkgver=${pkgver}
pkgrel=${pkgrel}
pkgdesc='Lightweight native Quark Cloud Drive headless Web server (static musl binary)'
arch=(${formatBashArray(arches)})
url='${UPSTREAM_URL}'
license=('AGPL-3.0-only')
depends=(${formatBashArray(WEB_DEPENDS)})
optdepends=(${formatBashArray(WEB_OPTDEPENDS)})
provides=('quark-drive-lite-web')
conflicts=('quark-drive-lite-web' 'quark-drive-lite-web-git')
backup=('etc/quark-drive-lite-web/env')
options=('!strip' '!debug')
source=(${formatBashArray(companionNames)})
sha256sums=(${formatBashArray(companionSums)})
${archSourceLines.join('\n')}
${archSumLines.join('\n')}

package() {
    install -Dm755 "$srcdir/quark-web" "$pkgdir/usr/bin/quark-web"
    if [[ -f "$srcdir/README.txt" ]]; then
        install -Dm644 "$srcdir/README.txt" "$pkgdir/usr/share/doc/$pkgname/README.txt"
    fi
    install -Dm644 "$srcdir/quark-web.service" "$pkgdir/usr/lib/systemd/system/quark-web.service"
    install -Dm644 "$srcdir/quark-web.sysusers" "$pkgdir/usr/lib/sysusers.d/quark-web.conf"
    install -Dm644 "$srcdir/quark-web.tmpfiles" "$pkgdir/usr/lib/tmpfiles.d/quark-web.conf"
    install -Dm640 "$srcdir/quark-web.env" "$pkgdir/etc/quark-drive-lite-web/env"
}
`;
}

function renderWebBinSrcinfo({ pkgver, pkgrel, ver, tag, webX64Sha256 = '', webArm64Sha256 = '', companionFiles }) {
  const companionNames = Object.keys(companionFiles);
  const companionSums = companionNames.map((name) => sha256Text(companionFiles[name]));
  const lines = [
    'pkgbase = quark-drive-lite-web-bin',
    '\tpkgdesc = Lightweight native Quark Cloud Drive headless Web server (static musl binary)',
    `\tpkgver = ${pkgver}`,
    `\tpkgrel = ${pkgrel}`,
    `\turl = ${UPSTREAM_URL}`,
    ...(webX64Sha256 ? ['\tarch = x86_64'] : []),
    ...(webArm64Sha256 ? ['\tarch = aarch64'] : []),
    '\tlicense = AGPL-3.0-only',
    ...WEB_DEPENDS.map((d) => `\tdepends = ${d}`),
    ...WEB_OPTDEPENDS.map((d) => `\toptdepends = ${d}`),
    '\tprovides = quark-drive-lite-web',
    '\tconflicts = quark-drive-lite-web',
    '\tconflicts = quark-drive-lite-web-git',
    '\toptions = !strip',
    '\toptions = !debug',
    '\tbackup = etc/quark-drive-lite-web/env',
    ...companionNames.map((name) => `\tsource = ${name}`),
    ...companionSums.map((sum) => `\tsha256sums = ${sum}`),
  ];
  if (webX64Sha256) {
    const name = `QuarkDriveLite-${ver}-Linux-x64-Web.tar.gz`;
    const url = `${UPSTREAM_URL}/releases/download/${tag}/${name}`;
    lines.push(`\tsource_x86_64 = ${name}::${url}`, `\tsha256sums_x86_64 = ${webX64Sha256}`);
  }
  if (webArm64Sha256) {
    const name = `QuarkDriveLite-${ver}-Linux-arm64-Web.tar.gz`;
    const url = `${UPSTREAM_URL}/releases/download/${tag}/${name}`;
    lines.push(`\tsource_aarch64 = ${name}::${url}`, `\tsha256sums_aarch64 = ${webArm64Sha256}`);
  }
  lines.push('', 'pkgname = quark-drive-lite-web-bin', '');
  return lines.join('\n');
}

function parseExistingMetadata(pkgbuildPath) {
  const text = fs.readFileSync(pkgbuildPath, 'utf8').replace(/\r\n/g, '\n');
  const get = (re) => text.match(re)?.[1] || '';
  return {
    ver: get(/^_ver=(.+)$/m),
    tag: get(/^_tag=(.+)$/m),
    pkgver: get(/^pkgver=(.+)$/m),
    pkgrel: get(/^pkgrel=(.+)$/m) || '1',
    sha256: get(/^sha256sums=\('([^']+)'\)$/m),
    sha256X86_64: get(/^sha256sums_x86_64=\('([^']+)'\)$/m),
    sha256Aarch64: get(/^sha256sums_aarch64=\('([^']+)'\)$/m),
  };
}

function parseArgs(argv) {
  const opts = {
    version: '',
    tag: '',
    pkgrel: '1',
    debSha256: '',
    arm64DebSha256: '',
    srcSha256: '',
    webX64Sha256: '',
    webArm64Sha256: '',
    outDir: DEFAULT_OUT,
    check: false,
  };
  for (let i = 0; i < argv.length; i++) {
    const a = argv[i];
    if (a === '--check') opts.check = true;
    else if (a === '--version') opts.version = argv[++i] || '';
    else if (a === '--tag') opts.tag = argv[++i] || '';
    else if (a === '--pkgrel') opts.pkgrel = argv[++i] || '1';
    else if (a === '--deb-sha256') opts.debSha256 = argv[++i] || '';
    else if (a === '--arm64-deb-sha256') opts.arm64DebSha256 = argv[++i] || '';
    else if (a === '--src-sha256') opts.srcSha256 = argv[++i] || '';
    else if (a === '--web-x64-sha256') opts.webX64Sha256 = argv[++i] || '';
    else if (a === '--web-arm64-sha256') opts.webArm64Sha256 = argv[++i] || '';
    else if (a === '--out-dir') opts.outDir = path.resolve(argv[++i] || DEFAULT_OUT);
    else if (a === '-h' || a === '--help') {
      console.log(
        'Usage: node scripts/update-aur-pkgbuild.mjs [--check] [--version <ver>] [--tag <tag>] [--pkgrel <n>] [--deb-sha256 <hex>] [--arm64-deb-sha256 <hex>] [--src-sha256 <hex>] [--web-x64-sha256 <hex>] [--web-arm64-sha256 <hex>] [--out-dir <dir>]'
      );
      process.exit(0);
    } else {
      throw new Error(`Unknown argument: ${a}`);
    }
  }
  return opts;
}

function checkBashSyntax(filePath) {
  if (process.platform === 'win32') return;
  const res = spawnSync('bash', ['-n', filePath], { encoding: 'utf8' });
  if (res.error && res.error.code === 'ENOENT') return;
  if (res.status !== 0) {
    throw new Error(`bash -n failed for ${filePath}:\n${res.stderr || res.error?.message || ''}`);
  }
}

function verifyFilesMatch(filesToVerify) {
  for (const [filePath, expected] of filesToVerify) {
    if (!fs.existsSync(filePath)) {
      throw new Error(`Missing AUR file: ${path.relative(REPO_ROOT, filePath)}`);
    }
    const actual = fs.readFileSync(filePath, 'utf8').replace(/\r\n/g, '\n');
    if (actual !== expected) {
      throw new Error(`Out-of-sync AUR file: ${path.relative(REPO_ROOT, filePath)}`);
    }
    if (path.basename(filePath) === 'PKGBUILD') {
      checkBashSyntax(filePath);
    }
  }
}

function verifyCommonMeta(meta, pkgName) {
  if (!meta.ver) {
    throw new Error(`Missing _ver in ${pkgName}/PKGBUILD`);
  }
  const expectedPkgver = toArchPkgver(meta.ver);
  if (meta.pkgver !== expectedPkgver) {
    throw new Error(`${pkgName} pkgver (${meta.pkgver}) does not match SemVer -> Arch conversion (${expectedPkgver})`);
  }
}

/**
 * Verify all three official AUR packages under `outDir` against canonical templates and `bash -n`.
 */
export function checkAurPackages(outDir = DEFAULT_OUT) {
  const binDir = path.join(outDir, 'quark-drive-lite-bin');
  const srcDir = path.join(outDir, 'quark-drive-lite');
  const webDir = path.join(outDir, 'quark-drive-lite-web-bin');

  const binMeta = parseExistingMetadata(path.join(binDir, 'PKGBUILD'));
  const srcMeta = parseExistingMetadata(path.join(srcDir, 'PKGBUILD'));
  const webMeta = parseExistingMetadata(path.join(webDir, 'PKGBUILD'));

  verifyCommonMeta(binMeta, 'quark-drive-lite-bin');
  verifyCommonMeta(srcMeta, 'quark-drive-lite');
  verifyCommonMeta(webMeta, 'quark-drive-lite-web-bin');

  const debSha256 = validateSha256(binMeta.sha256X86_64, 'quark-drive-lite-bin (x86_64)');
  const arm64DebSha256 = binMeta.sha256Aarch64
    ? validateSha256(binMeta.sha256Aarch64, 'quark-drive-lite-bin (aarch64)')
    : '';
  const srcSha256 = validateSha256(srcMeta.sha256, 'quark-drive-lite');
  const webX64Sha256 = webMeta.sha256X86_64
    ? validateSha256(webMeta.sha256X86_64, 'quark-drive-lite-web-bin (x86_64)')
    : '';
  const webArm64Sha256 = webMeta.sha256Aarch64
    ? validateSha256(webMeta.sha256Aarch64, 'quark-drive-lite-web-bin (aarch64)')
    : '';
  if (!webX64Sha256 && !webArm64Sha256) {
    throw new Error('Missing x86_64/aarch64 SHA-256 sums in quark-drive-lite-web-bin/PKGBUILD');
  }

  const companionFiles = renderWebCompanionFiles();
  const filesToVerify = [
    [path.join(binDir, 'PKGBUILD'), renderBinPkgbuild({ ...binMeta, debSha256, arm64DebSha256 })],
    [path.join(binDir, '.SRCINFO'), renderBinSrcinfo({ ...binMeta, debSha256, arm64DebSha256 })],
    [path.join(srcDir, 'PKGBUILD'), renderSrcPkgbuild({ ...srcMeta, srcSha256 })],
    [path.join(srcDir, '.SRCINFO'), renderSrcSrcinfo({ ...srcMeta, srcSha256 })],
    [
      path.join(webDir, 'PKGBUILD'),
      renderWebBinPkgbuild({ ...webMeta, webX64Sha256, webArm64Sha256, companionFiles }),
    ],
    [
      path.join(webDir, '.SRCINFO'),
      renderWebBinSrcinfo({ ...webMeta, webX64Sha256, webArm64Sha256, companionFiles }),
    ],
    ...Object.entries(companionFiles).map(([name, content]) => [path.join(webDir, name), content]),
  ];

  verifyFilesMatch(filesToVerify);

  return {
    bin: binMeta,
    src: srcMeta,
    web: webMeta,
  };
}

function writePackageFiles(dir, files) {
  fs.mkdirSync(dir, { recursive: true });
  for (const [name, content] of Object.entries(files)) {
    const filePath = path.join(dir, name);
    fs.writeFileSync(filePath, content, 'utf8');
    if (name === 'PKGBUILD') {
      checkBashSyntax(filePath);
    }
  }
}

function run() {
  const opts = parseArgs(process.argv.slice(2));

  if (opts.check) {
    const checked = checkAurPackages(opts.outDir);
    console.log(
      `AUR PKGBUILD/.SRCINFO 校验通过：quark-drive-lite-bin (${checked.bin.pkgver}-${checked.bin.pkgrel})、` +
        `quark-drive-lite (${checked.src.pkgver}-${checked.src.pkgrel})、` +
        `quark-drive-lite-web-bin (${checked.web.pkgver}-${checked.web.pkgrel})`
    );
    return;
  }

  const pkg = JSON.parse(fs.readFileSync(path.join(REPO_ROOT, 'package.json'), 'utf8'));
  const ver = (opts.version || pkg.version).replace(/^v/, '');
  const tag = opts.tag || `v${ver}`;
  const pkgver = toArchPkgver(ver);
  const pkgrel = String(opts.pkgrel || '1').trim();
  if (!/^\d+$/.test(pkgrel)) {
    throw new Error(`Invalid pkgrel: ${pkgrel}`);
  }

  const hasBin = Boolean(opts.debSha256);
  const hasSrc = Boolean(opts.srcSha256);
  const hasWeb = Boolean(opts.webX64Sha256 || opts.webArm64Sha256);
  if (!hasBin && !hasSrc && !hasWeb) {
    throw new Error(
      'At least one of --deb-sha256, --src-sha256, --web-x64-sha256, or --web-arm64-sha256 is required'
    );
  }
  if (opts.arm64DebSha256 && !hasBin) {
    throw new Error('--arm64-deb-sha256 requires --deb-sha256');
  }

  const generated = [];

  if (hasBin) {
    const debSha256 = validateSha256(opts.debSha256, '--deb-sha256');
    const arm64DebSha256 = opts.arm64DebSha256
      ? validateSha256(opts.arm64DebSha256, '--arm64-deb-sha256')
      : '';
    writePackageFiles(path.join(opts.outDir, 'quark-drive-lite-bin'), {
      PKGBUILD: renderBinPkgbuild({ pkgver, pkgrel, ver, tag, debSha256, arm64DebSha256 }),
      '.SRCINFO': renderBinSrcinfo({ pkgver, pkgrel, ver, tag, debSha256, arm64DebSha256 }),
    });
    generated.push(arm64DebSha256 ? 'quark-drive-lite-bin(x86_64+aarch64)' : 'quark-drive-lite-bin(x86_64)');
  }

  if (hasSrc) {
    const srcSha256 = validateSha256(opts.srcSha256, '--src-sha256');
    writePackageFiles(path.join(opts.outDir, 'quark-drive-lite'), {
      PKGBUILD: renderSrcPkgbuild({ pkgver, pkgrel, ver, tag, srcSha256 }),
      '.SRCINFO': renderSrcSrcinfo({ pkgver, pkgrel, ver, tag, srcSha256 }),
    });
    generated.push('quark-drive-lite');
  }

  if (hasWeb) {
    const webX64Sha256 = opts.webX64Sha256 ? validateSha256(opts.webX64Sha256, '--web-x64-sha256') : '';
    const webArm64Sha256 = opts.webArm64Sha256
      ? validateSha256(opts.webArm64Sha256, '--web-arm64-sha256')
      : '';
    const companionFiles = renderWebCompanionFiles();
    writePackageFiles(path.join(opts.outDir, 'quark-drive-lite-web-bin'), {
      ...companionFiles,
      PKGBUILD: renderWebBinPkgbuild({ pkgver, pkgrel, ver, tag, webX64Sha256, webArm64Sha256, companionFiles }),
      '.SRCINFO': renderWebBinSrcinfo({ pkgver, pkgrel, ver, tag, webX64Sha256, webArm64Sha256, companionFiles }),
    });
    const webArches = [webX64Sha256 && 'x86_64', webArm64Sha256 && 'aarch64'].filter(Boolean).join('+');
    generated.push(`quark-drive-lite-web-bin(${webArches})`);
  }

  console.log(
    `已生成 AUR 打包清单：${path.relative(REPO_ROOT, opts.outDir) || '.'} [${generated.join(', ')}] (pkgver=${pkgver}, pkgrel=${pkgrel}, tag=${tag})`
  );
}

const isEntrypoint =
  Boolean(process.argv[1]) &&
  fs.realpathSync(path.resolve(process.argv[1])) === fs.realpathSync(__filename);

if (isEntrypoint) {
  run();
}
