#!/usr/bin/env node
'use strict';

import fs from 'node:fs';
import path from 'node:path';
import { spawnSync } from 'node:child_process';
import { fileURLToPath } from 'node:url';

const __dirname = path.dirname(fileURLToPath(import.meta.url));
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

function validateSha256(value, label) {
  if (value === 'SKIP') return value;
  const clean = String(value || '').trim().toLowerCase();
  if (!/^[a-f0-9]{64}$/.test(clean)) {
    throw new Error(`Invalid SHA-256 for ${label}: ${value}`);
  }
  return clean;
}

function formatBashArray(items) {
  return items.map((item) => `'${item.replace(/'/g, "'\\''")}'`).join(' ');
}

function renderBinPkgbuild({ pkgver, pkgrel, ver, tag, debSha256 }) {
  const debName = `QuarkDriveLite-\${_ver}-Linux-x64.deb`;
  const debUrl = `${UPSTREAM_URL}/releases/download/\${_tag}/${debName}`;
  return `# Maintainer: ${MAINTAINER}
pkgname=quark-drive-lite-bin
_ver=${ver}
_tag=${tag}
pkgver=${pkgver}
pkgrel=${pkgrel}
pkgdesc='Lightweight native Quark Cloud Drive desktop client built with Tauri 2 + Rust (prebuilt binary)'
arch=('x86_64')
url='${UPSTREAM_URL}'
license=('AGPL-3.0-only')
depends=(${formatBashArray(DESKTOP_DEPENDS)})
optdepends=(${formatBashArray(DESKTOP_OPTDEPENDS)})
provides=('quark-drive-lite')
conflicts=('quark-drive-lite' 'quark-drive-lite-git')
options=('!strip' '!debug')
source_x86_64=("${debName}::${debUrl}")
sha256sums_x86_64=('${debSha256}')

package() {
    local data_tar
    data_tar=$(find "$srcdir" -maxdepth 1 -type f -name 'data.tar.*' | head -n 1)
    if [[ -z "$data_tar" ]]; then
        echo "ERROR: data.tar.* not found inside ${debName}" >&2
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

function renderBinSrcinfo({ pkgver, pkgrel, ver, tag, debSha256 }) {
  const debName = `QuarkDriveLite-${ver}-Linux-x64.deb`;
  const debUrl = `${UPSTREAM_URL}/releases/download/${tag}/${debName}`;
  const lines = [
    'pkgbase = quark-drive-lite-bin',
    '\tpkgdesc = Lightweight native Quark Cloud Drive desktop client built with Tauri 2 + Rust (prebuilt binary)',
    `\tpkgver = ${pkgver}`,
    `\tpkgrel = ${pkgrel}`,
    `\turl = ${UPSTREAM_URL}`,
    '\tarch = x86_64',
    '\tlicense = AGPL-3.0-only',
    ...DESKTOP_DEPENDS.map((d) => `\tdepends = ${d}`),
    ...DESKTOP_OPTDEPENDS.map((d) => `\toptdepends = ${d}`),
    '\tprovides = quark-drive-lite',
    '\tconflicts = quark-drive-lite',
    '\tconflicts = quark-drive-lite-git',
    '\toptions = !strip',
    '\toptions = !debug',
    `\tsource_x86_64 = ${debName}::${debUrl}`,
    `\tsha256sums_x86_64 = ${debSha256}`,
    '',
    'pkgname = quark-drive-lite-bin',
    '',
  ];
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

function parseExistingMetadata(pkgbuildPath) {
  const text = fs.readFileSync(pkgbuildPath, 'utf8');
  const get = (re) => text.match(re)?.[1] || '';
  return {
    ver: get(/^_ver=(.+)$/m),
    tag: get(/^_tag=(.+)$/m),
    pkgver: get(/^pkgver=(.+)$/m),
    pkgrel: get(/^pkgrel=(.+)$/m) || '1',
    sha256: get(/^sha256sums(?:_x86_64)?=\('([^']+)'\)$/m),
  };
}

function parseArgs(argv) {
  const opts = {
    version: '',
    tag: '',
    pkgrel: '1',
    debSha256: '',
    srcSha256: '',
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
    else if (a === '--src-sha256') opts.srcSha256 = argv[++i] || '';
    else if (a === '--out-dir') opts.outDir = path.resolve(argv[++i] || DEFAULT_OUT);
    else if (a === '-h' || a === '--help') {
      console.log(
        'Usage: node scripts/update-aur-pkgbuild.mjs [--check] [--version <ver>] [--tag <tag>] [--pkgrel <n>] [--deb-sha256 <hex>] [--src-sha256 <hex>] [--out-dir <dir>]'
      );
      process.exit(0);
    } else {
      throw new Error(`Unknown argument: ${a}`);
    }
  }
  return opts;
}

function checkBashSyntax(filePath) {
  const res = spawnSync('bash', ['-n', filePath], { encoding: 'utf8' });
  if (res.status !== 0) {
    throw new Error(`bash -n failed for ${filePath}:\n${res.stderr}`);
  }
}

function run() {
  const opts = parseArgs(process.argv.slice(2));
  const binDir = path.join(opts.outDir, 'quark-drive-lite-bin');
  const srcDir = path.join(opts.outDir, 'quark-drive-lite');

  if (opts.check) {
    const binMeta = parseExistingMetadata(path.join(binDir, 'PKGBUILD'));
    const srcMeta = parseExistingMetadata(path.join(srcDir, 'PKGBUILD'));
    if (!binMeta.ver || !srcMeta.ver) {
      throw new Error('Missing _ver in AUR PKGBUILD files');
    }
    const binExpectedPkgver = toArchPkgver(binMeta.ver);
    const srcExpectedPkgver = toArchPkgver(srcMeta.ver);
    if (binMeta.pkgver !== binExpectedPkgver || srcMeta.pkgver !== srcExpectedPkgver) {
      throw new Error('AUR pkgver does not match SemVer -> Arch conversion');
    }
    validateSha256(binMeta.sha256, 'quark-drive-lite-bin');
    validateSha256(srcMeta.sha256, 'quark-drive-lite');

    const binExpected = {
      pkgbuild: renderBinPkgbuild({ ...binMeta, debSha256: binMeta.sha256 }),
      srcinfo: renderBinSrcinfo({ ...binMeta, debSha256: binMeta.sha256 }),
    };
    const srcExpected = {
      pkgbuild: renderSrcPkgbuild({ ...srcMeta, srcSha256: srcMeta.sha256 }),
      srcinfo: renderSrcSrcinfo({ ...srcMeta, srcSha256: srcMeta.sha256 }),
    };

    const filesToVerify = [
      [path.join(binDir, 'PKGBUILD'), binExpected.pkgbuild],
      [path.join(binDir, '.SRCINFO'), binExpected.srcinfo],
      [path.join(srcDir, 'PKGBUILD'), srcExpected.pkgbuild],
      [path.join(srcDir, '.SRCINFO'), srcExpected.srcinfo],
    ];
    for (const [filePath, expected] of filesToVerify) {
      const actual = fs.readFileSync(filePath, 'utf8');
      if (actual !== expected) {
        throw new Error(`Out-of-sync AUR file: ${path.relative(REPO_ROOT, filePath)}`);
      }
      if (path.basename(filePath) === 'PKGBUILD') {
        checkBashSyntax(filePath);
      }
    }
    console.log(
      `AUR PKGBUILD/.SRCINFO 校验通过：quark-drive-lite-bin (${binMeta.pkgver}-${binMeta.pkgrel}) & quark-drive-lite (${srcMeta.pkgver}-${srcMeta.pkgrel})`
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
  const debSha256 = validateSha256(opts.debSha256, '--deb-sha256');
  const srcSha256 = opts.srcSha256 ? validateSha256(opts.srcSha256, '--src-sha256') : '';

  fs.mkdirSync(binDir, { recursive: true });
  fs.writeFileSync(
    path.join(binDir, 'PKGBUILD'),
    renderBinPkgbuild({ pkgver, pkgrel, ver, tag, debSha256 }),
    'utf8'
  );
  fs.writeFileSync(
    path.join(binDir, '.SRCINFO'),
    renderBinSrcinfo({ pkgver, pkgrel, ver, tag, debSha256 }),
    'utf8'
  );
  checkBashSyntax(path.join(binDir, 'PKGBUILD'));

  if (srcSha256) {
    fs.mkdirSync(srcDir, { recursive: true });
    fs.writeFileSync(
      path.join(srcDir, 'PKGBUILD'),
      renderSrcPkgbuild({ pkgver, pkgrel, ver, tag, srcSha256 }),
      'utf8'
    );
    fs.writeFileSync(
      path.join(srcDir, '.SRCINFO'),
      renderSrcSrcinfo({ pkgver, pkgrel, ver, tag, srcSha256 }),
      'utf8'
    );
    checkBashSyntax(path.join(srcDir, 'PKGBUILD'));
  }

  console.log(
    `已生成 AUR 打包清单：${path.relative(REPO_ROOT, opts.outDir)} (pkgver=${pkgver}, pkgrel=${pkgrel}, tag=${tag})`
  );
}

run();
