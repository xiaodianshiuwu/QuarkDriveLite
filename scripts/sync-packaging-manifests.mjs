#!/usr/bin/env node
'use strict';

import fs from 'node:fs';
import path from 'node:path';
import { spawnSync } from 'node:child_process';
import { fileURLToPath } from 'node:url';

const __filename = fileURLToPath(import.meta.url);
const __dirname = path.dirname(__filename);
const REPO_ROOT = path.resolve(__dirname, '..');
const DEFAULT_PACKAGING_DIR = path.join(REPO_ROOT, 'packaging');
const AUR_SCRIPT = path.join(__dirname, 'update-aur-pkgbuild.mjs');

const UPSTREAM_REPO = 'xiaodianshiuwu/QuarkDriveLite';
const UPSTREAM_URL = `https://github.com/${UPSTREAM_REPO}`;
const WINGET_ID = 'xiaodianshiuwu.QuarkDriveLite';
const WINGET_MANIFEST_VERSION = '1.6.0';
const ANDROID_APP_ID = 'cn.quarkdrive.lite';
const EXPECTED_APK_REGEX = 'QuarkDriveLite-.*-Android-universal\\.apk';

/**
 * Validate SemVer string (without leading `v`).
 */
function validateSemver(ver) {
  const clean = String(ver || '').trim().replace(/^v/, '');
  if (!/^\d+\.\d+\.\d+(?:-[0-9A-Za-z.-]+)?$/.test(clean)) {
    throw new Error(`Invalid SemVer version: ${ver}`);
  }
  return clean;
}

/**
 * Validate release date string in `YYYY-MM-DD` format.
 */
function validateDate(dateStr) {
  const clean = String(dateStr || '').trim();
  if (!/^\d{4}-\d{2}-\d{2}$/.test(clean)) {
    throw new Error(`Invalid release date (expected YYYY-MM-DD): ${dateStr}`);
  }
  return clean;
}

/**
 * Validate a 64-character lowercase hex SHA-256 digest.
 */
function validateSha256(value, label) {
  const clean = String(value || '').trim().toLowerCase();
  if (!/^[a-f0-9]{64}$/.test(clean)) {
    throw new Error(`Invalid SHA-256 for ${label}: ${value}`);
  }
  return clean;
}

/**
 * Parse GNU `sha256sum` formatted text into a Map of `basename -> lowercase sha256`.
 */
export function parseSha256SumsFile(filePath) {
  const text = readTextLf(filePath);
  const sums = new Map();
  for (const [idx, rawLine] of text.split(/\r?\n/).entries()) {
    const line = rawLine.trim();
    if (!line || line.startsWith('#')) continue;
    const match = line.match(/^([a-fA-F0-9]{64})\s+\*?(.+)$/);
    if (!match) {
      throw new Error(`Malformed SHA256SUMS line ${idx + 1} in ${filePath}: ${rawLine}`);
    }
    const digest = match[1].toLowerCase();
    const base = path.basename(match[2].trim());
    if (sums.has(base) && sums.get(base) !== digest) {
      throw new Error(`Conflicting SHA-256 entries for ${base} in ${filePath}`);
    }
    sums.set(base, digest);
  }
  return sums;
}

function releaseDownloadUrl(tag, filename) {
  return `${UPSTREAM_URL}/releases/download/${tag}/${filename}`;
}

/**
 * Render macOS Homebrew Cask DSL for Apple Silicon (`dmg`) and Intel (`zip` or optional `dmg`).
 */
export function renderHomebrewCask({ version, tag, arm64DmgSha256, intelSha256, intelExt = 'zip' }) {
  if (intelExt !== 'zip' && intelExt !== 'dmg') {
    throw new Error(`Unsupported Homebrew Intel asset extension: ${intelExt}`);
  }
  const tagExpr = tag === `v${version}` ? 'v#{version}' : tag;
  return `cask "quark-drive-lite" do
  version "${version}"

  on_arm do
    sha256 "${arm64DmgSha256}"

    url "${UPSTREAM_URL}/releases/download/${tagExpr}/QuarkDriveLite-#{version}-macOS-arm64.dmg"
  end
  on_intel do
    sha256 "${intelSha256}"

    url "${UPSTREAM_URL}/releases/download/${tagExpr}/QuarkDriveLite-#{version}-macOS-x64.${intelExt}"
  end

  name "Quark Drive Lite"
  name "夸克网盘极简版"
  desc "Lightweight native Quark Cloud Drive client built with Tauri 2 and Rust"
  homepage "${UPSTREAM_URL}"

  livecheck do
    url :url
    strategy :github_releases
  end

  depends_on macos: ">= :big_sur"

  app "QuarkDriveLite.app"

  zap trash: [
    "~/Library/Application Support/cn.quarkdrive.lite.tauri",
    "~/Library/Caches/cn.quarkdrive.lite.tauri",
    "~/Library/Preferences/cn.quarkdrive.lite.tauri.plist",
    "~/Library/WebKit/cn.quarkdrive.lite.tauri",
  ]

  caveats <<~EOS
    Quark Drive Lite is currently distributed without Apple Developer ID signing
    or notarization. If macOS Gatekeeper blocks the first launch, install with:
      brew install --cask --no-quarantine quark-drive-lite
    or remove the quarantine attribute manually after verifying SHA-256 checksums:
      xattr -dr com.apple.quarantine "/Applications/QuarkDriveLite.app"
  EOS
end
`;
}

/**
 * Render all 4 Windows Winget v1.6.0 multi-file YAML manifests.
 */
export function renderWingetManifests({ version, tag, releaseDate, winX64SetupSha256, winArm64SetupSha256 = '' }) {
  const x64Url = releaseDownloadUrl(tag, `QuarkDriveLite-${version}-Windows-x64-Setup.exe`);
  const installerBlocks = [
    [
      '- Architecture: x64',
      `  InstallerUrl: ${x64Url}`,
      `  InstallerSha256: ${winX64SetupSha256.toUpperCase()}`,
    ].join('\n'),
  ];

  if (winArm64SetupSha256) {
    const arm64Url = releaseDownloadUrl(tag, `QuarkDriveLite-${version}-Windows-arm64-Setup.exe`);
    installerBlocks.push(
      [
        '- Architecture: arm64',
        `  InstallerUrl: ${arm64Url}`,
        `  InstallerSha256: ${winArm64SetupSha256.toUpperCase()}`,
      ].join('\n')
    );
  }

  return {
    [`${WINGET_ID}.yaml`]: `# yaml-language-server: $schema=https://aka.ms/winget-manifest.version.${WINGET_MANIFEST_VERSION}.schema.json

PackageIdentifier: ${WINGET_ID}
PackageVersion: ${version}
DefaultLocale: zh-CN
ManifestType: version
ManifestVersion: ${WINGET_MANIFEST_VERSION}
`,
    [`${WINGET_ID}.installer.yaml`]: `# yaml-language-server: $schema=https://aka.ms/winget-manifest.installer.${WINGET_MANIFEST_VERSION}.schema.json

PackageIdentifier: ${WINGET_ID}
PackageVersion: ${version}
Platform:
- Windows.Desktop
MinimumOSVersion: 10.0.17763.0
InstallerType: nullsoft
Scope: user
InstallModes:
- interactive
- silent
- silentWithProgress
InstallerSwitches:
  Silent: /S
  SilentWithProgress: /S
UpgradeBehavior: install
ReleaseDate: ${releaseDate}
Installers:
${installerBlocks.join('\n')}
ManifestType: installer
ManifestVersion: ${WINGET_MANIFEST_VERSION}
`,
    [`${WINGET_ID}.locale.zh-CN.yaml`]: `# yaml-language-server: $schema=https://aka.ms/winget-manifest.defaultLocale.${WINGET_MANIFEST_VERSION}.schema.json

PackageIdentifier: ${WINGET_ID}
PackageVersion: ${version}
PackageLocale: zh-CN
Publisher: xiaodianshiuwu
PublisherUrl: https://github.com/xiaodianshiuwu
PublisherSupportUrl: ${UPSTREAM_URL}/issues
Author: xiaodianshiuwu
PackageName: 夸克网盘极简版
PackageUrl: ${UPSTREAM_URL}
License: AGPL-3.0-only
LicenseUrl: ${UPSTREAM_URL}/blob/main/LICENSE
ShortDescription: 基于 Tauri 2 + Rust 的轻量原生夸克网盘客户端
Description: 夸克网盘极简版是一款基于 Tauri 2 + Rust 构建的轻量、无广告、低内存原生跨平台夸克网盘客户端，内置全开源高速并发下载/上传引擎、零污染快传、在线音视频/图片/文档/文本预览、分享外链免转存直下、隐私空间、离线下载与云解压。
Moniker: quark-drive-lite
Tags:
- quark
- cloud-drive
- tauri
- rust
- 夸克网盘
ReleaseNotesUrl: ${UPSTREAM_URL}/releases/tag/${tag}
ManifestType: defaultLocale
ManifestVersion: ${WINGET_MANIFEST_VERSION}
`,
    [`${WINGET_ID}.locale.en-US.yaml`]: `# yaml-language-server: $schema=https://aka.ms/winget-manifest.locale.${WINGET_MANIFEST_VERSION}.schema.json

PackageIdentifier: ${WINGET_ID}
PackageVersion: ${version}
PackageLocale: en-US
Publisher: xiaodianshiuwu
PublisherUrl: https://github.com/xiaodianshiuwu
PublisherSupportUrl: ${UPSTREAM_URL}/issues
Author: xiaodianshiuwu
PackageName: Quark Drive Lite
PackageUrl: ${UPSTREAM_URL}
License: AGPL-3.0-only
LicenseUrl: ${UPSTREAM_URL}/blob/main/LICENSE
ShortDescription: Lightweight native Quark Cloud Drive client built with Tauri 2 and Rust
Description: Quark Drive Lite is a fast, ad-free, low-memory native desktop client for Quark Cloud Drive built with Tauri 2 and Rust, featuring a high-speed concurrent transfer engine, online media and document preview, direct share link downloads, private vault, offline downloads, and cloud archive extraction.
Tags:
- quark
- cloud-drive
- tauri
- rust
ReleaseNotesUrl: ${UPSTREAM_URL}/releases/tag/${tag}
ManifestType: locale
ManifestVersion: ${WINGET_MANIFEST_VERSION}
`,
  };
}

/**
 * Render Windows Scoop manifest JSON for portable ZIP builds.
 */
export function renderScoopManifest({ version, tag, winX64PortableSha256, winArm64PortableSha256 = '' }) {
  const architecture = {
    '64bit': {
      url: releaseDownloadUrl(tag, `QuarkDriveLite-${version}-Windows-x64-Portable.zip`),
      hash: winX64PortableSha256,
    },
  };
  const autoupdateArch = {
    '64bit': {
      url: `${UPSTREAM_URL}/releases/download/v$version/QuarkDriveLite-$version-Windows-x64-Portable.zip`,
    },
  };

  if (winArm64PortableSha256) {
    architecture.arm64 = {
      url: releaseDownloadUrl(tag, `QuarkDriveLite-${version}-Windows-arm64-Portable.zip`),
      hash: winArm64PortableSha256,
    };
    autoupdateArch.arm64 = {
      url: `${UPSTREAM_URL}/releases/download/v$version/QuarkDriveLite-$version-Windows-arm64-Portable.zip`,
    };
  }

  const manifest = {
    version,
    description: 'Lightweight native Quark Cloud Drive client built with Tauri 2 and Rust',
    homepage: UPSTREAM_URL,
    license: {
      identifier: 'AGPL-3.0-only',
      url: `${UPSTREAM_URL}/blob/main/LICENSE`,
    },
    architecture,
    extract_dir: `夸克网盘极简版-v${version}-便携版`,
    shortcuts: [['夸克网盘极简版.exe', 'Quark Drive Lite']],
    notes: ['Requires Microsoft Edge WebView2 Runtime (pre-installed on Windows 10/11).'],
    checkver: {
      github: UPSTREAM_URL,
    },
    autoupdate: {
      architecture: autoupdateArch,
      extract_dir: '夸克网盘极简版-v$version-便携版',
      hash: {
        url: '$baseurl/SHA256SUMS.txt',
      },
    },
  };

  return `${JSON.stringify(manifest, null, 2)}\n`;
}

function runTool(cmd, args, label) {
  const res = spawnSync(cmd, args, { encoding: 'utf8' });
  if (res.error) {
    throw new Error(`Failed to run ${label} (${cmd}): ${res.error.message}`);
  }
  if (res.status !== 0) {
    const details = [res.stdout, res.stderr].filter(Boolean).join('\n').trim();
    throw new Error(`${label} failed (exit ${res.status})${details ? `:\n${details}` : ''}`);
  }
  return res.stdout;
}

function readTextLf(filePath) {
  return fs.readFileSync(filePath, 'utf8').replace(/\r\n/g, '\n');
}

function hasCommand(cmd, args = ['--version']) {
  const res = spawnSync(cmd, args, { encoding: 'utf8' });
  return !res.error && res.status === 0;
}

const HAS_RUBY = process.env.QDL_NO_RUBY !== '1' && process.platform !== 'win32' && hasCommand('ruby');

function validateRubySyntax(filePath) {
  if (!HAS_RUBY) return;
  runTool('ruby', ['-c', filePath], `ruby -c ${path.relative(REPO_ROOT, filePath)}`);
}

function parseSimpleYamlFallback(filePath) {
  const text = readTextLf(filePath);
  const out = {};
  const installers = [];
  let inInstallers = false;
  let currentItem = null;
  for (const rawLine of text.split('\n')) {
    const line = rawLine.replace(/\s+$/, '');
    if (!line || line.trimStart().startsWith('#')) continue;
    if (/^Installers:\s*$/.test(line)) {
      inInstallers = true;
      currentItem = null;
      continue;
    }
    if (inInstallers && (/^\s*-\s+/.test(line) || /^\s+/.test(line))) {
      const mStart = line.match(/^\s*-\s+([A-Za-z0-9_]+):\s*(.*)$/);
      if (mStart) {
        currentItem = { [mStart[1]]: mStart[2].replace(/^['"]|['"]$/g, '') };
        installers.push(currentItem);
        continue;
      }
      const mField = line.match(/^\s+([A-Za-z0-9_]+):\s*(.*)$/);
      if (mField && currentItem) {
        currentItem[mField[1]] = mField[2].replace(/^['"]|['"]$/g, '');
      }
      continue;
    }
    inInstallers = false;
    const mTop = line.match(/^([A-Za-z0-9_-]+):\s*(.*)$/);
    if (mTop) {
      out[mTop[1]] = mTop[2].replace(/^['"]|['"]$/g, '');
    }
  }
  if (installers.length > 0) out.Installers = installers;
  return out;
}

function parseYamlWithRuby(filePath) {
  if (!HAS_RUBY) {
    return parseSimpleYamlFallback(filePath);
  }
  const rubyCode = [
    "require 'yaml'",
    "require 'psych'",
    "require 'date'",
    "require 'json'",
    'src = File.read(ARGV[0])',
    'params = YAML.method(:safe_load).parameters',
    'loaded = if params.any? { |_, name| name == :permitted_classes }',
    '  YAML.safe_load(src, permitted_classes: [Date])',
    'else',
    '  YAML.safe_load(src, [Date])',
    'end',
    'raise "YAML did not parse to a Hash" unless loaded.is_a?(Hash)',
    'to_raw = lambda do |node|',
    '  case node',
    '  when Psych::Nodes::Document then to_raw.call(node.root)',
    '  when Psych::Nodes::Mapping then node.children.each_slice(2).each_with_object({}) { |(k, v), h| h[to_raw.call(k).to_s] = to_raw.call(v) }',
    '  when Psych::Nodes::Sequence then node.children.map { |c| to_raw.call(c) }',
    '  when Psych::Nodes::Scalar then node.value',
    '  else nil',
    '  end',
    'end',
    'puts JSON.generate(to_raw.call(Psych.parse(src)))',
  ].join('; ');
  const out = runTool('ruby', ['-e', rubyCode, filePath], `ruby YAML parse ${path.relative(REPO_ROOT, filePath)}`);
  return JSON.parse(out);
}

function validateXmlFile(filePath) {
  const xmllint = spawnSync('xmllint', ['--noout', filePath], { encoding: 'utf8' });
  if (!xmllint.error) {
    if (xmllint.status !== 0) {
      throw new Error(`xmllint failed for ${filePath}:\n${xmllint.stderr}`);
    }
    return;
  }
  for (const py of ['python3', 'python']) {
    const res = spawnSync(
      py,
      ['-c', 'import sys, xml.etree.ElementTree as ET; ET.parse(sys.argv[1])', filePath],
      { encoding: 'utf8' }
    );
    if (!res.error) {
      if (res.status !== 0) {
        throw new Error(`XML parse (${py}) failed for ${filePath}:\n${res.stderr}`);
      }
      return;
    }
  }
  const xml = readTextLf(filePath);
  if (!xml.includes('<?xml') || !xml.includes('</component>')) {
    throw new Error(`Invalid XML structure in ${filePath}`);
  }
}

function checkHomebrew(outDir) {
  const caskPath = path.join(outDir, 'homebrew', 'Casks', 'quark-drive-lite.rb');
  if (!fs.existsSync(caskPath)) {
    throw new Error(`Missing Homebrew cask: ${path.relative(REPO_ROOT, caskPath)}`);
  }
  const actual = readTextLf(caskPath);
  const version = actual.match(/^\s*version\s+"([^"]+)"$/m)?.[1] || '';
  const armBlock = actual.match(/on_arm do([\s\S]*?)end/)?.[1] || '';
  const intelBlock = actual.match(/on_intel do([\s\S]*?)end/)?.[1] || '';
  const arm64DmgSha256 = validateSha256(
    armBlock.match(/sha256\s+"([^"]+)"/)?.[1],
    'homebrew on_arm sha256'
  );
  const intelSha256 = validateSha256(
    intelBlock.match(/sha256\s+"([^"]+)"/)?.[1],
    'homebrew on_intel sha256'
  );
  const armTagMatch = armBlock.match(/releases\/download\/([^/]+)\/QuarkDriveLite-#\{version\}-macOS-arm64\.dmg/);
  const intelExtMatch = intelBlock.match(/QuarkDriveLite-#\{version\}-macOS-x64\.(zip|dmg)"/);
  if (!version || !armTagMatch || !intelExtMatch) {
    throw new Error(`Failed to parse Homebrew cask metadata in ${path.relative(REPO_ROOT, caskPath)}`);
  }
  const tag = armTagMatch[1] === 'v#{version}' ? `v${version}` : armTagMatch[1];
  const expected = renderHomebrewCask({
    version: validateSemver(version),
    tag,
    arm64DmgSha256,
    intelSha256,
    intelExt: intelExtMatch[1],
  });
  if (actual !== expected) {
    throw new Error(`Out-of-sync Homebrew cask: ${path.relative(REPO_ROOT, caskPath)}`);
  }
  validateRubySyntax(caskPath);
  return { version, intelExt: intelExtMatch[1] };
}

function checkWinget(outDir) {
  const pkgRoot = path.join(outDir, 'winget', 'manifests', 'x', 'xiaodianshiuwu', 'QuarkDriveLite');
  if (!fs.existsSync(pkgRoot)) {
    throw new Error(`Missing Winget manifest directory: ${path.relative(REPO_ROOT, pkgRoot)}`);
  }
  const versions = fs
    .readdirSync(pkgRoot, { withFileTypes: true })
    .filter((entry) => entry.isDirectory())
    .map((entry) => entry.name)
    .sort();
  if (versions.length === 0) {
    throw new Error(`No version directory found under ${path.relative(REPO_ROOT, pkgRoot)}`);
  }

  for (const dirVer of versions) {
    const verDir = path.join(pkgRoot, dirVer);
    const verPath = path.join(verDir, `${WINGET_ID}.yaml`);
    const instPath = path.join(verDir, `${WINGET_ID}.installer.yaml`);
    const zhPath = path.join(verDir, `${WINGET_ID}.locale.zh-CN.yaml`);
    const enPath = path.join(verDir, `${WINGET_ID}.locale.en-US.yaml`);

    const verData = parseYamlWithRuby(verPath);
    const instData = parseYamlWithRuby(instPath);
    parseYamlWithRuby(zhPath);
    parseYamlWithRuby(enPath);

    const version = validateSemver(verData.PackageVersion);
    if (version !== dirVer) {
      throw new Error(`Winget directory ${dirVer} does not match PackageVersion ${version}`);
    }
    const releaseDate = validateDate(instData.ReleaseDate);
    if (!Array.isArray(instData.Installers) || instData.Installers.length === 0) {
      throw new Error(`Winget installer manifest missing Installers array: ${path.relative(REPO_ROOT, instPath)}`);
    }

    let winX64SetupSha256 = '';
    let winArm64SetupSha256 = '';
    let tag = '';
    for (const entry of instData.Installers) {
      const rawSha = String(entry.InstallerSha256 || '');
      if (!/^[A-F0-9]{64}$/.test(rawSha)) {
        throw new Error(
          `Winget InstallerSha256 for ${entry.Architecture} must be uppercase 64-char hex (got: ${rawSha})`
        );
      }
      const urlTag = String(entry.InstallerUrl || '').match(/\/releases\/download\/([^/]+)\//)?.[1] || '';
      if (!urlTag) {
        throw new Error(`Cannot extract release tag from Winget InstallerUrl: ${entry.InstallerUrl}`);
      }
      if (!tag) tag = urlTag;
      if (entry.Architecture === 'x64') winX64SetupSha256 = rawSha.toLowerCase();
      else if (entry.Architecture === 'arm64') winArm64SetupSha256 = rawSha.toLowerCase();
      else throw new Error(`Unexpected Winget installer architecture: ${entry.Architecture}`);
    }
    if (!winX64SetupSha256) {
      throw new Error(`Winget installer manifest missing x64 installer entry: ${path.relative(REPO_ROOT, instPath)}`);
    }

    const expectedFiles = renderWingetManifests({
      version,
      tag,
      releaseDate,
      winX64SetupSha256,
      winArm64SetupSha256,
    });
    for (const [name, expected] of Object.entries(expectedFiles)) {
      const filePath = path.join(verDir, name);
      const actual = readTextLf(filePath);
      if (actual !== expected) {
        throw new Error(`Out-of-sync Winget manifest: ${path.relative(REPO_ROOT, filePath)}`);
      }
    }
  }
  return { versions };
}

function checkScoop(outDir) {
  const scoopPath = path.join(outDir, 'scoop', 'quark-drive-lite.json');
  if (!fs.existsSync(scoopPath)) {
    throw new Error(`Missing Scoop manifest: ${path.relative(REPO_ROOT, scoopPath)}`);
  }
  const actual = readTextLf(scoopPath);
  const parsed = JSON.parse(actual);
  const version = validateSemver(parsed.version);
  const x64 = parsed.architecture?.['64bit'];
  if (!x64?.url || !x64?.hash) {
    throw new Error(`Scoop manifest missing architecture.64bit url/hash: ${path.relative(REPO_ROOT, scoopPath)}`);
  }
  const tag = String(x64.url).match(/\/releases\/download\/([^/]+)\//)?.[1] || '';
  if (!tag) {
    throw new Error(`Cannot extract release tag from Scoop URL: ${x64.url}`);
  }
  const winX64PortableSha256 = validateSha256(x64.hash, 'scoop 64bit hash');
  const winArm64PortableSha256 = parsed.architecture?.arm64?.hash
    ? validateSha256(parsed.architecture.arm64.hash, 'scoop arm64 hash')
    : '';
  const expected = renderScoopManifest({
    version,
    tag,
    winX64PortableSha256,
    winArm64PortableSha256,
  });
  if (actual !== expected) {
    throw new Error(`Out-of-sync Scoop manifest: ${path.relative(REPO_ROOT, scoopPath)}`);
  }
  return { version, hasArm64: Boolean(winArm64PortableSha256) };
}

function checkObtainium(outDir, required) {
  const filePath = path.join(outDir, 'android', 'obtainium.json');
  if (!fs.existsSync(filePath)) {
    if (required) {
      throw new Error(`Missing Obtainium config: ${path.relative(REPO_ROOT, filePath)}`);
    }
    return false;
  }
  const data = JSON.parse(readTextLf(filePath));
  if (data.id !== ANDROID_APP_ID) {
    throw new Error(`Unexpected Obtainium app id: ${data.id} (expected ${ANDROID_APP_ID})`);
  }
  if (data.url !== UPSTREAM_URL) {
    throw new Error(`Unexpected Obtainium url: ${data.url}`);
  }
  if (data.overrideSource !== 'GitHub') {
    throw new Error(`Unexpected Obtainium overrideSource: ${data.overrideSource}`);
  }
  const settings = JSON.parse(data.additionalSettings);
  if (settings.includePrereleases !== true) {
    throw new Error('Obtainium additionalSettings.includePrereleases must be true');
  }
  if (settings.verifyLatestTag !== false) {
    throw new Error('Obtainium additionalSettings.verifyLatestTag must be false');
  }
  if (settings.apkFilterRegEx !== EXPECTED_APK_REGEX) {
    throw new Error(`Unexpected Obtainium apkFilterRegEx: ${settings.apkFilterRegEx}`);
  }
  if (!new RegExp(settings.apkFilterRegEx).test('QuarkDriveLite-1.6.0-beta.1-Android-universal.apk')) {
    throw new Error('Obtainium apkFilterRegEx failed to match official universal APK filename');
  }
  return true;
}

function checkOptionalLinuxManifests(outDir) {
  const checked = [];
  const metainfoPath = path.join(outDir, 'linux', 'cn.quarkdrive.lite.tauri.metainfo.xml');
  if (fs.existsSync(metainfoPath)) {
    validateXmlFile(metainfoPath);
    const xml = readTextLf(metainfoPath);
    if (!xml.includes('<id>cn.quarkdrive.lite.tauri</id>')) {
      throw new Error(`Unexpected component id in ${path.relative(REPO_ROOT, metainfoPath)}`);
    }
    checked.push('metainfo.xml');
  }

  const flatpakPath = path.join(outDir, 'flatpak', 'cn.quarkdrive.lite.tauri.yml');
  if (fs.existsSync(flatpakPath)) {
    const flatpak = parseYamlWithRuby(flatpakPath);
    if (flatpak.id !== 'cn.quarkdrive.lite.tauri') {
      throw new Error(`Unexpected Flatpak id in ${path.relative(REPO_ROOT, flatpakPath)}: ${flatpak.id}`);
    }
    checked.push('flatpak.yml');
  }
  return checked;
}

function runCheck(outDir) {
  const isDefaultOut = path.resolve(outDir) === path.resolve(DEFAULT_PACKAGING_DIR);
  const aurArgs = [AUR_SCRIPT, '--check'];
  if (!isDefaultOut) {
    aurArgs.push('--out-dir', path.join(outDir, 'aur'));
  }
  const aurOut = runTool(process.execPath, aurArgs, 'AUR manifest check');
  process.stdout.write(aurOut);

  const brew = checkHomebrew(outDir);
  const winget = checkWinget(outDir);
  const scoop = checkScoop(outDir);
  const hasObtainium = checkObtainium(outDir, isDefaultOut);
  const optionalLinux = checkOptionalLinuxManifests(outDir);

  if (brew.version !== scoop.version || !winget.versions.includes(brew.version)) {
    throw new Error(
      `Cross-manifest version drift detected: Homebrew=${brew.version}, Scoop=${scoop.version}, Winget=[${winget.versions.join(', ')}]`
    );
  }

  const summary = [
    `Homebrew (${brew.version}, intel=${brew.intelExt})`,
    `Winget (${winget.versions.join(', ')})`,
    `Scoop (${scoop.version}${scoop.hasArm64 ? ', 64bit+arm64' : ', 64bit'})`,
    ...(hasObtainium ? ['Android Obtainium'] : []),
    ...optionalLinux,
  ];
  console.log(`全部打包清单校验通过：${summary.join(' | ')}`);
}

function generateAll(opts) {
  const pkg = JSON.parse(fs.readFileSync(path.join(REPO_ROOT, 'package.json'), 'utf8'));
  const version = validateSemver(opts.version || pkg.version);
  const tag = opts.tag || `v${version}`;
  const releaseDate = validateDate(opts.date || new Date().toISOString().slice(0, 10));
  if (!opts.sha256sums) {
    throw new Error('--sha256sums <path> is required when generating manifests');
  }
  const sums = parseSha256SumsFile(opts.sha256sums);
  const asset = (suffix) => sums.get(`QuarkDriveLite-${version}-${suffix}`) || '';

  const debX64 = asset('Linux-x64.deb');
  const debArm64 = asset('Linux-arm64.deb');
  const webX64 = asset('Linux-x64-Web.tar.gz');
  const webArm64 = asset('Linux-arm64-Web.tar.gz');
  const macArm64Dmg = asset('macOS-arm64.dmg');
  const macX64Dmg = opts.macosX64DmgSha256
    ? validateSha256(opts.macosX64DmgSha256, '--macos-x64-dmg-sha256')
    : asset('macOS-x64.dmg');
  const macX64Zip = asset('macOS-x64.zip');
  const winX64Setup = asset('Windows-x64-Setup.exe');
  const winArm64Setup = asset('Windows-arm64-Setup.exe');
  const winX64Portable = asset('Windows-x64-Portable.zip');
  const winArm64Portable = asset('Windows-arm64-Portable.zip');
  const srcSha256 = opts.srcSha256
    ? validateSha256(opts.srcSha256, '--src-sha256')
    : sums.get(`${tag}.tar.gz`) || sums.get(`QuarkDriveLite-${version}.tar.gz`) || '';

  const missingRequired = [
    ['Linux-x64.deb', debX64],
    ['macOS-arm64.dmg', macArm64Dmg],
    ['macOS-x64.(dmg|zip)', macX64Dmg || macX64Zip],
    ['Windows-x64-Setup.exe', winX64Setup],
    ['Windows-x64-Portable.zip', winX64Portable],
  ]
    .filter(([, value]) => !value)
    .map(([label]) => `QuarkDriveLite-${version}-${label}`);
  if (missingRequired.length > 0) {
    throw new Error(`Missing required assets in ${opts.sha256sums}: ${missingRequired.join(', ')}`);
  }

  // 1. AUR (delegated to scripts/update-aur-pkgbuild.mjs)
  const aurArgs = [
    AUR_SCRIPT,
    '--version',
    version,
    '--tag',
    tag,
    '--pkgrel',
    opts.pkgrel,
    '--deb-sha256',
    debX64,
    '--out-dir',
    path.join(opts.outDir, 'aur'),
  ];
  if (debArm64) aurArgs.push('--arm64-deb-sha256', debArm64);
  if (srcSha256) aurArgs.push('--src-sha256', srcSha256);
  if (webX64) aurArgs.push('--web-x64-sha256', webX64);
  if (webArm64) aurArgs.push('--web-arm64-sha256', webArm64);
  const aurOut = runTool(process.execPath, aurArgs, 'AUR manifest generation');
  process.stdout.write(aurOut);

  // 2. Homebrew Cask
  const intelExt = macX64Dmg ? 'dmg' : 'zip';
  const intelSha256 = macX64Dmg || macX64Zip;
  const caskPath = path.join(opts.outDir, 'homebrew', 'Casks', 'quark-drive-lite.rb');
  fs.mkdirSync(path.dirname(caskPath), { recursive: true });
  fs.writeFileSync(
    caskPath,
    renderHomebrewCask({ version, tag, arm64DmgSha256: macArm64Dmg, intelSha256, intelExt }),
    'utf8'
  );
  validateRubySyntax(caskPath);

  // 3. Windows Winget v1.6.0 manifests
  const wingetDir = path.join(
    opts.outDir,
    'winget',
    'manifests',
    'x',
    'xiaodianshiuwu',
    'QuarkDriveLite',
    version
  );
  fs.mkdirSync(wingetDir, { recursive: true });
  const wingetFiles = renderWingetManifests({
    version,
    tag,
    releaseDate,
    winX64SetupSha256: winX64Setup,
    winArm64SetupSha256: winArm64Setup,
  });
  for (const [name, content] of Object.entries(wingetFiles)) {
    const filePath = path.join(wingetDir, name);
    fs.writeFileSync(filePath, content, 'utf8');
    parseYamlWithRuby(filePath);
  }

  // 4. Windows Scoop manifest
  const scoopPath = path.join(opts.outDir, 'scoop', 'quark-drive-lite.json');
  fs.mkdirSync(path.dirname(scoopPath), { recursive: true });
  const scoopContent = renderScoopManifest({
    version,
    tag,
    winX64PortableSha256: winX64Portable,
    winArm64PortableSha256: winArm64Portable,
  });
  JSON.parse(scoopContent);
  fs.writeFileSync(scoopPath, scoopContent, 'utf8');

  const optionalUsed = [
    debArm64 && 'Linux-arm64.deb',
    macX64Dmg && 'macOS-x64.dmg',
    winArm64Setup && 'Windows-arm64-Setup.exe',
    winArm64Portable && 'Windows-arm64-Portable.zip',
    srcSha256 && 'source-tarball',
    webX64 && 'Linux-x64-Web.tar.gz',
    webArm64 && 'Linux-arm64-Web.tar.gz',
  ].filter(Boolean);

  console.log(
    `已同步生成全部打包清单：${path.relative(REPO_ROOT, opts.outDir) || '.'} (version=${version}, tag=${tag}, date=${releaseDate})` +
      (optionalUsed.length ? `；包含扩展资产：${optionalUsed.join(', ')}` : '')
  );
}

function parseArgs(argv) {
  const opts = {
    check: false,
    version: '',
    tag: '',
    date: '',
    pkgrel: '1',
    sha256sums: '',
    srcSha256: '',
    macosX64DmgSha256: '',
    outDir: DEFAULT_PACKAGING_DIR,
  };
  for (let i = 0; i < argv.length; i++) {
    const a = argv[i];
    if (a === '--check') opts.check = true;
    else if (a === '--version') opts.version = argv[++i] || '';
    else if (a === '--tag') opts.tag = argv[++i] || '';
    else if (a === '--date') opts.date = argv[++i] || '';
    else if (a === '--pkgrel') opts.pkgrel = argv[++i] || '1';
    else if (a === '--sha256sums') opts.sha256sums = path.resolve(argv[++i] || '');
    else if (a === '--src-sha256') opts.srcSha256 = argv[++i] || '';
    else if (a === '--macos-x64-dmg-sha256') opts.macosX64DmgSha256 = argv[++i] || '';
    else if (a === '--out-dir') opts.outDir = path.resolve(argv[++i] || DEFAULT_PACKAGING_DIR);
    else if (a === '-h' || a === '--help') {
      console.log(
        'Usage:\n' +
          '  node scripts/sync-packaging-manifests.mjs --check [--out-dir <dir>]\n' +
          '  node scripts/sync-packaging-manifests.mjs --version <ver> --tag <tag> --date <YYYY-MM-DD> --sha256sums <path> [--src-sha256 <hex>] [--macos-x64-dmg-sha256 <hex>] [--pkgrel <n>] [--out-dir <dir>]'
      );
      process.exit(0);
    } else {
      throw new Error(`Unknown argument: ${a}`);
    }
  }
  return opts;
}

const isEntrypoint =
  Boolean(process.argv[1]) &&
  fs.realpathSync(path.resolve(process.argv[1])) === fs.realpathSync(__filename);

if (isEntrypoint) {
  const opts = parseArgs(process.argv.slice(2));
  if (opts.check) {
    runCheck(opts.outDir);
  } else {
    generateAll(opts);
  }
}
