#!/usr/bin/env node
/**
 * Local lightweight pre-flight check before pushing or dispatching a GitHub release.
 * Reuses existing local Rust target/ and system Chrome (zero extra disk space / no Docker).
 *
 * Usage:
 *   node scripts/preflight.mjs                 # Fast full local preflight (~1-2 min)
 *   node scripts/preflight.mjs --with-native   # Also run native WKWebView/WebView smoke
 *   node scripts/preflight.mjs --skip-rust     # JS + static flake guard only
 */
import fs from 'node:fs';
import path from 'node:path';
import { spawnSync } from 'node:child_process';
import { fileURLToPath } from 'node:url';

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const root = path.resolve(__dirname, '..');
const args = new Set(process.argv.slice(2));
const withNative = args.has('--with-native');
const skipRust = args.has('--skip-rust');
const npmBin = process.platform === 'win32' ? 'npm.cmd' : 'npm';

function runStep(title, cmd, cmdArgs, extraEnv = {}) {
  const started = Date.now();
  console.log(`\n==> [preflight] ${title}`);
  const res = spawnSync(cmd, cmdArgs, {
    cwd: root,
    stdio: 'inherit',
    env: { ...process.env, ...extraEnv },
  });
  const sec = ((Date.now() - started) / 1000).toFixed(1);
  if (res.status !== 0) {
    console.error(`\n[preflight] FAILED: ${title} (${sec}s, exit=${res.status ?? 'signal'})`);
    process.exit(res.status || 1);
  }
  console.log(`[preflight] OK: ${title} (${sec}s)`);
}

function walkFiles(dir, ext, out = []) {
  if (!fs.existsSync(dir)) return out;
  for (const entry of fs.readdirSync(dir, { withFileTypes: true })) {
    if (entry.name === 'node_modules' || entry.name === 'target' || entry.name === '.git') continue;
    const full = path.join(dir, entry.name);
    if (entry.isDirectory()) walkFiles(full, ext, out);
    else if (entry.name.endsWith(ext)) out.push(full);
  }
  return out;
}

function checkTestHygiene() {
  const started = Date.now();
  console.log('\n==> [preflight] Static hardware-independence & flake guard');
  const violations = [];

  // Guard 1: Non-ignored Rust tests must not assert tight (< 3s) wall-clock elapsed upper bounds.
  for (const dir of ['crates', path.join('src-tauri', 'src')]) {
    for (const file of walkFiles(path.join(root, dir), '.rs')) {
      const rel = path.relative(root, file);
      const lines = fs.readFileSync(file, 'utf8').split(/\r?\n/);
      let inTest = false;
      let ignored = false;
      for (let i = 0; i < lines.length; i++) {
        const line = lines[i];
        if (/^\s*#\[(?:tokio::)?test\b/.test(line)) {
          inTest = true;
          ignored = false;
          for (let j = Math.max(0, i - 2); j <= Math.min(lines.length - 1, i + 3); j++) {
            if (/^\s*#\[ignore\b/.test(lines[j])) ignored = true;
          }
        }
        if (inTest && !ignored) {
          const m = line.match(/elapsed\(\)\s*<\s*(?:std::time::)?Duration::from_(secs|millis)\((\d+)\)/);
          if (m) {
            const ms = m[1] === 'secs' ? Number(m[2]) * 1000 : Number(m[2]);
            if (ms < 3000) {
              violations.push(`${rel}:${i + 1}: tight wall-clock upper bound (< ${ms}ms) in non-ignored test: ${line.trim()}`);
            }
          }
        }
      }
    }
  }

  // Guard 2: Release notes / CHANGELOG top section must never leak internal audit IDs.
  const changelogPath = path.join(root, 'CHANGELOG.md');
  if (fs.existsSync(changelogPath)) {
    const topSection = fs.readFileSync(changelogPath, 'utf8').split('\n---')[0] || '';
    const leaked = topSection.match(/\b(?:AUD-\d{2}|UI-0\d|CI-0\d|A-0\d)\b/g);
    if (leaked) {
      violations.push(`CHANGELOG.md top section contains internal audit IDs: ${[...new Set(leaked)].join(', ')}`);
    }
  }

  const sec = ((Date.now() - started) / 1000).toFixed(1);
  if (violations.length > 0) {
    console.error('\n[preflight] FAILED: Static hardware-independence & flake guard:');
    for (const v of violations) console.error('  - ' + v);
    process.exit(1);
  }
  console.log(`[preflight] OK: Static hardware-independence & flake guard (${sec}s)`);
}

const totalStarted = Date.now();
runStep('JS syntax, manifests & third-party licenses', npmBin, ['run', 'check:js']);
runStep('Git commit identity check', process.execPath, [path.join('scripts', 'check-git-identity.mjs'), '--ref', 'HEAD']);
checkTestHygiene();
runStep('JS & headless Chrome renderer tests', npmBin, ['test']);
if (!skipRust) {
  runStep('Rust workspace clippy (-D warnings)', 'cargo', ['clippy', '--workspace', '--all-targets', '--', '-D', 'warnings']);
  runStep('Rust deterministic workspace unit tests', 'cargo', ['test', '--workspace', '--locked', '--', '--test-threads=1']);
}
if (withNative) {
  runStep('Native WebView smoke test', npmBin, ['run', 'verify:native']);
}
const totalSec = ((Date.now() - totalStarted) / 1000).toFixed(1);
console.log(`\n==> [preflight] ALL LOCAL CHECKS PASSED in ${totalSec}s — safe to push/release.`);
