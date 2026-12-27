#!/usr/bin/env node
/**
 * Build QuarkDriveLite Android native Rust core (`libquark_android.so`) + Kotlin/Compose APK.
 *
 * Usage:
 *   node scripts/build-android.mjs [--abi arm64-v8a[,x86_64]] [--release] [--proprietary] [--skip-apk] [--test]
 */
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { execFileSync } from 'node:child_process';
import { fileURLToPath } from 'node:url';

const __filename = fileURLToPath(import.meta.url);
const __dirname = path.dirname(__filename);
const ROOT = path.resolve(__dirname, '..');
const ANDROID_DIR = path.join(ROOT, 'android');
const JNI_LIBS_DIR = path.join(ANDROID_DIR, 'app', 'src', 'main', 'jniLibs');

const ABI_MAP = {
  'arm64-v8a': { triple: 'aarch64-linux-android', clangPrefix: 'aarch64-linux-android26-clang' },
  'armeabi-v7a': { triple: 'armv7-linux-androideabi', clangPrefix: 'armv7a-linux-androideabi26-clang' },
  'x86_64': { triple: 'x86_64-linux-android', clangPrefix: 'x86_64-linux-android26-clang' },
};

function parseArgs(argv) {
  const opts = {
    abis: ['arm64-v8a'],
    release: false,
    proprietary: false,
    skipApk: false,
    runTests: false,
  };
  for (let i = 0; i < argv.length; i++) {
    const a = argv[i];
    if (a === '--release') opts.release = true;
    else if (a === '--proprietary') opts.proprietary = true;
    else if (a === '--skip-apk') opts.skipApk = true;
    else if (a === '--test') opts.runTests = true;
    else if (a === '--abi' && argv[i + 1]) {
      opts.abis = argv[++i].split(',').map((s) => s.trim()).filter(Boolean);
    } else if (a === '-h' || a === '--help') {
      console.log('Usage: node scripts/build-android.mjs [--abi arm64-v8a[,x86_64,armeabi-v7a]] [--release] [--proprietary] [--skip-apk] [--test]');
      process.exit(0);
    } else {
      throw new Error(`Unknown argument: ${a}`);
    }
  }
  for (const abi of opts.abis) {
    if (!ABI_MAP[abi]) throw new Error(`Unsupported ABI: ${abi} (supported: ${Object.keys(ABI_MAP).join(', ')})`);
  }
  return opts;
}

function findAndroidSdk() {
  const candidates = [
    process.env.ANDROID_HOME,
    process.env.ANDROID_SDK_ROOT,
    path.join(os.homedir(), 'Library', 'Android', 'sdk'),
    path.join(os.homedir(), 'Android', 'Sdk'),
  ].filter(Boolean);
  for (const dir of candidates) {
    if (fs.existsSync(dir)) return dir;
  }
  throw new Error('Android SDK not found. Set ANDROID_HOME or install Android SDK.');
}

function findNdkBin(sdkDir) {
  const ndkRoot = path.join(sdkDir, 'ndk');
  if (!fs.existsSync(ndkRoot)) throw new Error(`Android NDK not found under ${ndkRoot}`);
  const versions = fs.readdirSync(ndkRoot).filter((d) => /^\d+\./.test(d)).sort().reverse();
  if (!versions.length) throw new Error(`No NDK versions found under ${ndkRoot}`);
  const prebuiltRoot = path.join(ndkRoot, versions[0], 'toolchains', 'llvm', 'prebuilt');
  const hosts = fs.readdirSync(prebuiltRoot).filter((d) => !d.startsWith('.'));
  if (!hosts.length) throw new Error(`No NDK prebuilt toolchain found under ${prebuiltRoot}`);
  return { version: versions[0], binDir: path.join(prebuiltRoot, hosts[0], 'bin') };
}

function buildRustForAbi(abi, opts, ndkBin) {
  const spec = ABI_MAP[abi];
  const clang = path.join(ndkBin, spec.clangPrefix);
  const ar = path.join(ndkBin, 'llvm-ar');
  const strip = path.join(ndkBin, 'llvm-strip');
  if (!fs.existsSync(clang)) throw new Error(`NDK compiler missing: ${clang}`);

  const tripleEnv = spec.triple.toUpperCase().replace(/-/g, '_');
  const ccTriple = spec.triple.replace(/-/g, '_');
  const env = {
    ...process.env,
    [`CARGO_TARGET_${tripleEnv}_LINKER`]: clang,
    [`CARGO_TARGET_${tripleEnv}_AR`]: ar,
    [`CC_${ccTriple}`]: clang,
    [`AR_${ccTriple}`]: ar,
    RUSTFLAGS: [process.env.RUSTFLAGS, '-C', 'link-arg=-Wl,-z,max-page-size=16384'].filter(Boolean).join(' '),
  };

  const args = ['build', '-p', 'quark-android', '--target', spec.triple];
  if (opts.release) args.push('--release');
  if (opts.proprietary) args.push('--features', 'quark-android/proprietary-engine');

  console.log(`\n==> Building libquark_android.so (${abi} / ${spec.triple}, ${opts.release ? 'release' : 'debug'})...`);
  execFileSync('cargo', args, { cwd: ROOT, env, stdio: 'inherit' });

  const profileDir = opts.release ? 'release' : 'debug';
  const builtSo = path.join(ROOT, 'target', spec.triple, profileDir, 'libquark_android.so');
  if (!fs.existsSync(builtSo)) throw new Error(`Expected .so not found: ${builtSo}`);

  const destDir = path.join(JNI_LIBS_DIR, abi);
  fs.mkdirSync(destDir, { recursive: true });
  const destSo = path.join(destDir, 'libquark_android.so');
  fs.copyFileSync(builtSo, destSo);
  if (opts.release && fs.existsSync(strip)) {
    execFileSync(strip, ['--strip-unneeded', destSo], { stdio: 'inherit' });
  }
  const sizeMb = (fs.statSync(destSo).size / 1048576).toFixed(2);
  console.log(`    Staged ${destSo} (${sizeMb} MB)`);
}

function main() {
  const opts = parseArgs(process.argv.slice(2));
  const sdkDir = findAndroidSdk();
  const { version: ndkVersion, binDir: ndkBin } = findNdkBin(sdkDir);
  console.log(`Android SDK: ${sdkDir} | NDK: ${ndkVersion}`);

  // Clean any stale ABI directories not requested in this build so Gradle only stages matching .so libs.
  if (fs.existsSync(JNI_LIBS_DIR)) {
    for (const entry of fs.readdirSync(JNI_LIBS_DIR)) {
      if (!opts.abis.includes(entry)) {
        fs.rmSync(path.join(JNI_LIBS_DIR, entry), { recursive: true, force: true });
      }
    }
  }

  for (const abi of opts.abis) {
    buildRustForAbi(abi, opts, ndkBin);
  }

  if (opts.skipApk && !opts.runTests) return;

  const gradlew = path.join(ANDROID_DIR, process.platform === 'win32' ? 'gradlew.bat' : 'gradlew');
  const gradleCmd = fs.existsSync(gradlew) ? gradlew : 'gradle';
  const env = { ...process.env, ANDROID_HOME: sdkDir, ANDROID_SDK_ROOT: sdkDir };
  const abiProp = `-PqdlAbis=${opts.abis.join(',')}`;

  if (opts.runTests) {
    console.log('\n==> Running Android Kotlin JVM unit tests...');
    execFileSync(gradleCmd, ['testDebugUnitTest', abiProp], { cwd: ANDROID_DIR, env, stdio: 'inherit' });
  }

  if (!opts.skipApk) {
    const task = opts.release ? 'assembleRelease' : 'assembleDebug';
    console.log(`\n==> Running Gradle ${task} (${abiProp})...`);
    execFileSync(gradleCmd, [task, abiProp], { cwd: ANDROID_DIR, env, stdio: 'inherit' });
    const variant = opts.release ? 'release' : 'debug';
    const apkDir = path.join(ANDROID_DIR, 'app', 'build', 'outputs', 'apk', variant);
    if (fs.existsSync(apkDir)) {
      const apks = fs.readdirSync(apkDir).filter((f) => f.endsWith('.apk'));
      for (const apk of apks) {
        const full = path.join(apkDir, apk);
        const mb = (fs.statSync(full).size / 1048576).toFixed(2);
        console.log(`\n✅ Built APK: ${full} (${mb} MB)`);
      }
    }
  }
}

main();
