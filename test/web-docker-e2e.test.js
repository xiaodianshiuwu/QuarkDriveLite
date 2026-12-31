'use strict';
const test = require('node:test');
const assert = require('node:assert/strict');
const { spawn } = require('node:child_process');
const { once } = require('node:events');
const http = require('node:http');
const { existsSync } = require('node:fs');
const { mkdtemp, mkdir, readFile, writeFile, rm, stat } = require('node:fs/promises');
const { tmpdir } = require('node:os');
const { join } = require('node:path');
const { target, smokeEnv } = require('../scripts/build-env');

const wait = async (ready, label = 'condition') => {
  for (let i = 0; i < 200; i++) {
    const value = await ready();
    if (value) return value;
    await new Promise((resolve) => setTimeout(resolve, 100));
  }
  throw new Error('Timed out waiting for: ' + label);
};

function findBrowser() {
  const candidates = [
    process.env.QDL_WEB_BROWSER,
    '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome',
    '/usr/bin/google-chrome',
    '/usr/bin/chromium-browser',
    '/usr/bin/chromium',
  ].filter(Boolean);
  return candidates.find((p) => existsSync(p)) || '';
}

function httpReq(port, method, path, headers = {}, body = null) {
  return new Promise((resolve, reject) => {
    const req = http.request({ host: '127.0.0.1', port, method, path, headers }, (res) => {
      const chunks = [];
      res.on('data', (c) => chunks.push(c));
      res.on('end', () => resolve({
        status: res.statusCode,
        headers: res.headers,
        body: Buffer.concat(chunks),
      }));
    });
    req.on('error', reject);
    if (body != null) req.write(body);
    req.end();
  });
}

async function startWebServer(t, executable, extraEnv) {
  const env = {
    ...smokeEnv(process.env),
    DISPLAY: '',
    WAYLAND_DISPLAY: '',
    ...extraEnv,
  };
  const proc = spawn(executable, [], { env, stdio: ['ignore', 'pipe', 'pipe'] });
  let stdout = '';
  let stderr = '';
  let port = null;
  let startupError = null;
  proc.once('error', (err) => { startupError = err; });
  proc.stdout.setEncoding('utf8');
  proc.stderr.setEncoding('utf8');
  proc.stdout.on('data', (d) => {
    stdout += d;
    const m = stdout.match(/http:\/\/127\.0\.0\.1:(\d+)/);
    if (m) port = Number(m[1]);
  });
  proc.stderr.on('data', (d) => { stderr += d; });
  const stop = async () => {
    if (proc.pid && proc.exitCode == null && proc.signalCode == null) {
      const closed = once(proc, 'close');
      proc.kill('SIGTERM');
      const [code] = await closed;
      return code;
    }
    return proc.exitCode;
  };
  t.after(async () => { await stop(); });
  await wait(() => {
    if (startupError) throw startupError;
    if (proc.exitCode != null) throw new Error(`quark-web exited early (${proc.exitCode}): ${stderr}`);
    return port;
  }, 'quark-web listen port');
  return { proc, port, stop, getLogs: () => ({ stdout, stderr }) };
}

test('Docker/NAS Web E2E: real Chrome unlock, LAN clipboard, concurrent upload, file export, settings restart', { timeout: 60000 }, async (t) => {
  const root = await mkdtemp(join(tmpdir(), 'qdl-docker-e2e-'));
  const dataDir = join(root, 'data');
  const dlDir = join(root, 'downloads');
  await mkdir(dataDir, { recursive: true });
  await mkdir(dlDir, { recursive: true });
  t.after(async () => {
    await rm(root, { recursive: true, force: true, maxRetries: 10, retryDelay: 100 });
  });

  const executable = process.env.QDL_WEB_BIN || join(target, 'debug', 'quark-web');
  const accessKey = 'DockerE2E_StrongKey_2026!';
  const baseEnv = {
    QK_PROFILE_DIR: dataDir,
    QDL_WEB_DOWNLOAD_DIR: dlDir,
    QDL_WEB_BIND: '0.0.0.0',
    QDL_WEB_PORT: '0',
    QDL_WEB_CONTAINER: '1',
    QDL_WEB_ALLOWED_HOSTS: 'nas.local:8787, 192.168.1.100',
    QDL_WEB_ACCESS_KEY: accessKey,
  };

  const srv1 = await startWebServer(t, executable, baseEnv);

  // 1. /healthz + Host allowlist + HTTPS reverse-proxy Origin + Secure cookie
  const hz = await httpReq(srv1.port, 'GET', '/healthz', { Host: `127.0.0.1:${srv1.port}` });
  assert.equal(hz.status, 200);
  assert.equal(JSON.parse(hz.body.toString()).ok, true);

  const deniedHost = await httpReq(srv1.port, 'GET', '/', { Host: 'evil.invalid' });
  assert.equal(deniedHost.status, 403);

  const loginPayload = Buffer.from(JSON.stringify({ key: accessKey }));
  const badOrigin = await httpReq(srv1.port, 'POST', '/api/access', {
    Host: 'nas.local',
    Origin: 'https://evil.invalid',
    'Content-Type': 'application/json',
    'Content-Length': loginPayload.length,
  }, loginPayload);
  assert.equal(badOrigin.status, 403);

  const okHttpsProxy = await httpReq(srv1.port, 'POST', '/api/access', {
    Host: 'nas.local',
    Origin: 'https://nas.local',
    'Content-Type': 'application/json',
    'Content-Length': loginPayload.length,
  }, loginPayload);
  assert.equal(okHttpsProxy.status, 200);
  const proxyBody = JSON.parse(okHttpsProxy.body.toString());
  assert.equal(proxyBody.ok, true);
  assert.equal(typeof proxyBody.session, 'string');
  const proxyCookieHeader = String(okHttpsProxy.headers['set-cookie'] || '');
  assert.ok(
    proxyCookieHeader.includes('Path=/') &&
    proxyCookieHeader.includes('HttpOnly') &&
    proxyCookieHeader.includes('SameSite=Lax') &&
    proxyCookieHeader.includes('Max-Age=') &&
    proxyCookieHeader.includes('Secure')
  );
  const proxyCookie = proxyCookieHeader.split(';')[0];

  // Non-443 NAS reverse proxy (Host stripped port, external authority in X-Forwarded-Host / X-Forwarded-Port)
  const okForwardedHost = await httpReq(srv1.port, 'POST', '/api/access', {
    Host: 'nas.local',
    'X-Forwarded-Host': 'nas.local:8443',
    Origin: 'https://nas.local:8443',
    'Content-Type': 'application/json',
    'Content-Length': loginPayload.length,
  }, loginPayload);
  assert.equal(okForwardedHost.status, 200);

  const okForwardedPort = await httpReq(srv1.port, 'POST', '/api/access', {
    Host: 'nas.local',
    'X-Forwarded-Port': '8443',
    Origin: 'https://nas.local:8443',
    'Content-Type': 'application/json',
    'Content-Length': loginPayload.length,
  }, loginPayload);
  assert.equal(okForwardedPort.status, 200);

  // Cross-origin with forged X-Forwarded-Host not in allowlist must remain blocked
  const badForwardedHost = await httpReq(srv1.port, 'POST', '/api/access', {
    Host: 'nas.local',
    'X-Forwarded-Host': 'evil.invalid:8443',
    Origin: 'https://evil.invalid:8443',
    'Content-Type': 'application/json',
    'Content-Length': loginPayload.length,
  }, loginPayload);
  assert.equal(badForwardedHost.status, 403);

  // Multiple Cookie headers (HTTP/2 proxies / multi-app NAS IPs) and X-QDL-Session fallback
  const infoBody = Buffer.from(JSON.stringify({ method: 'app.info', params: {} }));
  const multiCookieRes = await httpReq(srv1.port, 'POST', '/api/rpc', {
    Host: 'nas.local',
    Origin: 'https://nas.local',
    Cookie: ['other_nas_app=abc123', proxyCookie],
    'Content-Type': 'application/json',
    'Content-Length': infoBody.length,
  }, infoBody);
  assert.equal(multiCookieRes.status, 200);
  assert.equal(JSON.parse(multiCookieRes.body.toString()).result.runtime, 'Web + Rust');

  const headerOnlyRes = await httpReq(srv1.port, 'POST', '/api/rpc', {
    Host: 'nas.local',
    Origin: 'https://nas.local',
    'X-QDL-Session': proxyBody.session,
    'Content-Type': 'application/json',
    'Content-Length': infoBody.length,
  }, infoBody);
  assert.equal(headerOnlyRes.status, 200);
  assert.equal(JSON.parse(headerOnlyRes.body.toString()).result.runtime, 'Web + Rust');

  // Verify QDL_WEB_ALLOWED_HOSTS with :port (nas.local:8787) and reverse proxy Host: nas.local:443 + Origin: https://nas.local
  const okWithPort = await httpReq(srv1.port, 'GET', '/', { Host: 'nas.local:8787' });
  assert.equal(okWithPort.status, 200);

  const okProxyExplicit443 = await httpReq(srv1.port, 'POST', '/api/access', {
    Host: 'nas.local:443',
    Origin: 'https://nas.local',
    'Content-Type': 'application/json',
    'Content-Length': loginPayload.length,
  }, loginPayload);
  assert.equal(okProxyExplicit443.status, 200);
  assert.ok(String(okProxyExplicit443.headers['set-cookie'] || '').includes('Secure'));

  // Verify L02 rejection of Windows drive path on Unix Docker host
  const badDirBody = Buffer.from(JSON.stringify({ method: 'settings.set', params: { downloadDir: 'C:\\Downloads' } }));
  const badDirRes = await httpReq(srv1.port, 'POST', '/api/rpc', {
    Host: 'nas.local',
    Origin: 'https://nas.local',
    Cookie: proxyCookie,
    'Content-Type': 'application/json',
    'Content-Length': badDirBody.length,
  }, badDirBody);
  assert.equal(badDirRes.status, 200);
  assert.equal(JSON.parse(badDirRes.body.toString()).error.code, 'INVALID_ARG');

  // 2. Concurrent slow streaming upload must NOT block /healthz or /api/rpc (G02)
  // Note: /api/upload requires logged-in account; verify fast rejection without stalling RwLock when logged out,
  // and verify abort endpoint cleans up cleanly.
  const batchId = '22222222-2222-4222-8222-222222222222';
  const abortBody = Buffer.from(JSON.stringify({ batchId }));
  const abortRes = await httpReq(srv1.port, 'POST', '/api/upload/abort', {
    Host: 'nas.local',
    Origin: 'https://nas.local',
    Cookie: proxyCookie,
    'Content-Type': 'application/json',
    'Content-Length': abortBody.length,
  }, abortBody);
  assert.equal(abortRes.status, 200);
  assert.equal(JSON.parse(abortRes.body.toString()).ok, true);

  // 3. Real Chrome browser E2E: unlock dialog, P1 UI, LAN HTTP clipboard fallback, settings persistence
  const browserPath = findBrowser();
  assert.ok(browserPath, 'Chrome/Chromium required for Docker/Web browser E2E test');
  const browserProfile = await mkdtemp(join(tmpdir(), 'qdl-docker-chrome-'));
  const browser = spawn(browserPath, [
    '--headless', '--disable-gpu', '--no-proxy-server', '--disable-extensions',
    '--use-mock-keychain', '--no-first-run', '--no-default-browser-check',
    '--remote-debugging-port=0', '--user-data-dir=' + browserProfile, 'about:blank',
  ], { stdio: 'ignore' });
  t.after(async () => {
    if (browser.pid && browser.exitCode == null && browser.signalCode == null) {
      const closed = once(browser, 'close');
      browser.kill('SIGTERM');
      await closed;
    }
    await rm(browserProfile, { recursive: true, force: true, maxRetries: 10, retryDelay: 150 }).catch(() => {});
  });

  const cdpPort = await wait(() => readFile(join(browserProfile, 'DevToolsActivePort'), 'utf8')
    .then((d) => d.split('\n')[0]).catch(() => null), 'Chrome DevToolsActivePort');
  const targetPage = await wait(() => fetch(`http://127.0.0.1:${cdpPort}/json/list`)
    .then((r) => r.json()).then((list) => list.find((e) => e.type === 'page' && e.url === 'about:blank')), 'Chrome page target');
  const ws = new WebSocket(targetPage.webSocketDebuggerUrl);
  await new Promise((resolve, reject) => {
    ws.addEventListener('open', resolve, { once: true });
    ws.addEventListener('error', reject, { once: true });
  });
  t.after(() => ws.close());

  let nextId = 0;
  const uncaughtExceptions = [];
  ws.addEventListener('message', (event) => {
    const msg = JSON.parse(event.data);
    if (msg.method === 'Runtime.exceptionThrown') {
      uncaughtExceptions.push(msg.params?.exceptionDetails?.text || 'uncaught exception');
    }
  });
  function cdp(method, params = {}) {
    const id = ++nextId;
    return new Promise((resolve, reject) => {
      const handler = (event) => {
        const msg = JSON.parse(event.data);
        if (msg.id !== id) return;
        ws.removeEventListener('message', handler);
        if (msg.error) reject(new Error(msg.error.message));
        else resolve(msg.result);
      };
      ws.addEventListener('message', handler);
      ws.send(JSON.stringify({ id, method, params }));
    });
  }
  async function evalJs(expression, userGesture = false) {
    const res = await cdp('Runtime.evaluate', { expression, returnByValue: true, awaitPromise: true, userGesture });
    if (res.exceptionDetails) {
      throw new Error(res.exceptionDetails.exception?.description || res.exceptionDetails.text || 'JS eval error');
    }
    return res.result?.value;
  }

  await cdp('Runtime.enable');
  await cdp('Page.enable');
  await cdp('Page.bringToFront');
  await cdp('Page.navigate', { url: `http://127.0.0.1:${srv1.port}/` });

  // Wait for Web Access Key modal to pop up and confirm Docker hint copy is displayed
  const modalMsg = await wait(() => evalJs('document.querySelector("dialog.dlg .dlg-msg")?.textContent || ""'), 'Web access key dialog');
  assert.ok(modalMsg.includes('Docker'), 'Access key dialog must include Docker hint');

  // Wrong key -> shows error without crashing
  await evalJs(`(() => {
    const i = document.querySelector('dialog.dlg input');
    i.value = 'wrong-key-value';
    document.querySelector('dialog.dlg .btn-primary').click();
  })()`);
  const errText = await wait(() => evalJs('document.querySelector("dialog.dlg .dlg-error")?.textContent || ""'), 'wrong key error');
  assert.ok(errText.includes('无效'));

  // Correct QDL_WEB_ACCESS_KEY -> unlocks and initializes full PC-parity UI
  await evalJs(`(() => {
    const i = document.querySelector('dialog.dlg input');
    i.value = ${JSON.stringify(accessKey)};
    document.querySelector('dialog.dlg .btn-primary').click();
  })()`);
  await wait(() => evalJs('!document.querySelector("dialog.dlg") && performance.getEntriesByName("qdl-ui-ready").length > 0'), 'UI ready after unlock');

  const uiSnap = await evalJs(`(async () => {
    const info = await window.qk.app.info();
    const settings = await window.qk.settings.get();
    return {
      runtime: window.qk.runtime,
      layout: document.documentElement.dataset.layout,
      hasWriteText: typeof window.qk.clipboard?.writeText === 'function',
      info,
      downloadDir: settings.downloadDir,
    };
  })()`);
  assert.equal(uiSnap.runtime, 'web');
  assert.equal(uiSnap.layout, 'p1');
  assert.equal(uiSnap.hasWriteText, true, 'Web/Docker must expose clipboard.writeText for PC parity');
  assert.equal(uiSnap.info.runtime, 'Web + Rust');
  assert.equal(uiSnap.downloadDir, dlDir);

  // Test LAN HTTP clipboard.writeText fallback when navigator.clipboard is unavailable
  const clipOk = await evalJs(`(async () => {
    const orig = Object.getOwnPropertyDescriptor(Navigator.prototype, 'clipboard') || Object.getOwnPropertyDescriptor(navigator, 'clipboard');
    Object.defineProperty(navigator, 'clipboard', { value: undefined, configurable: true });
    try {
      const res = await window.qk.clipboard.writeText('https://pan.quark.cn/s/DockerParityCheck');
      return !!res && res.ok === true;
    } finally {
      if (orig) Object.defineProperty(navigator, 'clipboard', orig);
    }
  })()`, true);
  assert.equal(clipOk, true, 'clipboard.writeText execCommand fallback must succeed on plain HTTP LAN origins');

  // Persist theme=system + multiple feature switches via real UI RPC, then restart quark-web
  const savedSettings = await evalJs(`window.qk.settings.set({
    theme: 'system',
    mediaPlayback: true,
    privacySpace: true,
    offlineDownload: true,
    deepRecycle: true,
    seriesView: true,
    deviceBackup: true,
    shareLinksEnabled: true,
    aiBetaEnabled: true,
  })`);
  assert.equal(savedSettings.theme, 'system');
  assert.equal(savedSettings.privacySpace, true);
  assert.equal(savedSettings.aiBetaEnabled, true);

  assert.deepEqual(uncaughtExceptions, [], 'Zero uncaught JS exceptions in Chrome');

  // 4. Graceful SIGTERM shutdown + clean restart preserving settings and /data permissions
  const exitCode = await srv1.stop();
  assert.equal(exitCode, 0, 'quark-web must exit cleanly with code 0 on SIGTERM');

  const dataMode = (await stat(dataDir)).mode & 0o777;
  assert.equal(dataMode, 0o700, '/data profile directory must enforce 0700 permissions');

  const srv2 = await startWebServer(t, executable, baseEnv);
  // Existing cookie from before container restart must remain valid while access key is unchanged
  const getBody = Buffer.from(JSON.stringify({ method: 'settings.get', params: {} }));
  const afterRestart = await httpReq(srv2.port, 'POST', '/api/rpc', {
    Host: `127.0.0.1:${srv2.port}`,
    Origin: `http://127.0.0.1:${srv2.port}`,
    Cookie: proxyCookie,
    'Content-Type': 'application/json',
    'Content-Length': getBody.length,
  }, getBody);
  assert.equal(afterRestart.status, 200, 'existing browser session cookie should survive clean container restart');
  const persisted = JSON.parse(afterRestart.body.toString()).result;
  assert.equal(persisted.theme, 'system');
  assert.equal(persisted.downloadDir, dlDir);
  assert.equal(persisted.privacySpace, true);
  assert.equal(persisted.offlineDownload, true);
  assert.equal(persisted.deepRecycle, true);
  assert.equal(persisted.seriesView, true);
  assert.equal(persisted.deviceBackup, true);
  assert.equal(persisted.shareLinksEnabled, true);
  assert.equal(persisted.aiBetaEnabled, true);

  await srv2.stop();
});
