import { createHash } from 'node:crypto';
import { existsSync, mkdirSync, rmSync, writeFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { brotliDecompressSync, gunzipSync } from 'node:zlib';

// The full high-speed transfer engine now lives in `crates/quark-transfer/src/engine/`
// under AGPL-3.0-only. This script stages only the optional official Hub service
// overlay (`crates/quark-core/src/hub.rs`) while keeping legacy `ENGINE_*` env vars
// optional and harmless for backward compatibility with existing release workflows.

const builtInEngine = join('crates', 'quark-transfer', 'src', 'engine', 'mod.rs');
if (!existsSync(builtInEngine)) {
  throw new Error(`Built-in open-source transfer engine is missing: ${builtInEngine}`);
}

const legacyRef = process.env.ENGINE_REF?.trim() ?? '';
if (legacyRef && !/^[0-9a-f]{40}$/.test(legacyRef)) {
  throw new Error('QDL_PRIVATE_ENGINE_REF, when provided, must be a full, lowercase commit SHA.');
}

const expectedOverlayHash = process.env.OVERLAY_SHA256;
if (!/^[0-9a-f]{64}$/.test(expectedOverlayHash ?? '')) {
  throw new Error('QDL_PRIVATE_OVERLAY_SHA256 must be the SHA-256 of the uncompressed overlay.');
}

if (process.argv[2] === '--preflight') {
  if (!process.env.OVERLAY_B64?.trim()) {
    throw new Error('Official Hub overlay (QDL_PRIVATE_OVERLAY_B64) is missing.');
  }
} else {
  const legacyStage = '_qdl_private_engine_stage';
  const legacyEngine = join('crates', 'quark-transfer', 'src', 'engine_private');
  if (existsSync(legacyStage)) rmSync(legacyStage, { recursive: true, force: true });
  if (existsSync(legacyEngine)) rmSync(legacyEngine, { recursive: true, force: true });

  let overlay;
  try {
    const encoded = Buffer.from(process.env.OVERLAY_B64 ?? '', 'base64');
    overlay = encoded.length >= 2 && encoded[0] === 0x1f && encoded[1] === 0x8b
      ? gunzipSync(encoded)
      : brotliDecompressSync(encoded);
  } catch {
    throw new Error('The official Hub overlay could not be decoded.');
  }
  if (createHash('sha256').update(overlay).digest('hex') !== expectedOverlayHash) {
    throw new Error('The official Hub overlay failed its SHA-256 check.');
  }

  writeFileSync(join('crates', 'quark-core', 'src', 'hub.rs'), overlay);
  const receipt = process.env.BUILD_RECEIPT;
  if (receipt) {
    const fingerprint = createHash('sha256')
      .update('qdl-official-inputs-v2\nopen-source-engine\n' + expectedOverlayHash)
      .digest('hex');
    mkdirSync(dirname(receipt), { recursive: true });
    writeFileSync(receipt, fingerprint + '\n');
  }
  process.stdout.write('Verified and staged the official Hub overlay (built-in AGPL-3.0-only transfer engine active).\n');
}
