'use strict';
/* Browser transport for the same renderer contract used by the desktop app. */
(function () {
  var listeners = new Map();
  var access = null;
  var unlocked = false;
  var sessionToken = null;
  var cursor = null;
  var transferRevision = null;
  var activeChatSends = 0;
  var pollTimer = null;
  var activeStageBatches = new Set();
  var stagedBatches = new WeakMap();
  var sessionGeneration = null;
  var serverPlatform = null;
  var pollEpoch = 0;
  var polling = false;
  var cursorInitPromise = null;
  var featureRevision = null;
  var shareClipboard = false;
  var clipboardDetection = false;

  function rememberSettings(settings) {
    featureRevision = settings.featureRevision;
    shareClipboard = settings.shareLinksEnabled === true;
    clipboardDetection = shareClipboard && settings.clipboardShareDetect === true;
  }

  function secret(title, detail, save) {
    return new Promise(function (resolve) {
      var dialog = document.createElement('dialog');
      dialog.className = 'dlg';
      dialog.style.color = 'var(--text)';
      dialog.innerHTML = '<div class="dlg-head"><h3 class="dlg-title"></h3></div>' +
        '<div class="dlg-body"><p class="dlg-msg"></p><input class="input dlg-input" type="password" autocomplete="off"><p class="dlg-error" role="status"></p></div>' +
        '<div class="dlg-foot"><button class="btn">取消</button><button class="btn btn-primary">确认</button></div>';
      dialog.querySelector('h3').textContent = title;
      dialog.querySelector('p').textContent = detail;
      var input = dialog.querySelector('input');
      input.setAttribute('aria-label', title);
      var confirm = dialog.querySelector('.btn-primary');
      function finish(value) { dialog.close(); dialog.remove(); resolve(value); }
      dialog.querySelector('.btn').onclick = function () { finish(null); };
      dialog.oncancel = function (event) { event.preventDefault(); finish(null); };
      confirm.onclick = async function () {
        if (confirm.disabled || !input.value.trim()) return;
        confirm.disabled = true;
        try { finish(await save(input.value.trim())); }
        catch (error) {
          dialog.querySelector('.dlg-error').textContent = error.message || '操作失败';
          confirm.disabled = false;
        }
      };
      input.onkeydown = function (event) { if (event.key === 'Enter') confirm.click(); };
      document.body.appendChild(dialog);
      dialog.showModal();
      input.focus();
    });
  }

  function withSessionOptions(options) {
    var opts = Object.assign({ credentials: 'same-origin' }, options || {});
    if (sessionToken) {
      var headers = Object.assign({}, opts.headers || {});
      headers['X-QDL-Session'] = sessionToken;
      opts.headers = headers;
    }
    return opts;
  }

  async function promptWebAccessUnlock() {
    unlocked = false;
    if (!access) {
      var waitStarted = performance.now();
      access = secret('Web 访问密钥', '从服务端显示的 web-access.key 文件读取（Docker 部署可查看容器日志或 QDL_WEB_ACCESS_KEY 环境变量），切勿分享给他人。', async function (key) {
        var auth = await request('/api/access', json({ key: key }), false);
        if (auth && typeof auth.session === 'string' && auth.session) {
          sessionToken = auth.session;
        }
        try {
          await request('/api/events?init=1&transfers=revision', undefined, false);
        } catch (verifyErr) {
          sessionToken = null;
          if (verifyErr && (verifyErr.code === 'WEB_ACCESS' || verifyErr.httpStatus === 401)) {
            throw {
              code: 'WEB_ACCESS',
              message: '密钥已校验通过，但浏览器未保存或未回传会话凭证（请检查浏览器 Cookie 设置，或反向代理是否正确透传 Cookie / Host 头）。'
            };
          }
          throw verifyErr;
        }
        return true;
      }).finally(function () {
        window.__qdlInteractiveWaitMs = (Number(window.__qdlInteractiveWaitMs) || 0) + Math.max(0, performance.now() - waitStarted);
        access = null;
      });
    }
    var ok = !!(await access);
    if (ok) unlocked = true;
    return ok;
  }

  async function request(route, options, retry) {
    var response;
    try {
      response = await fetch(route, withSessionOptions(options));
    } catch (_) {
      throw { code: 'NETWORK', message: '无法连接本地 Web 服务' };
    }
    var text = await response.text();
    var data = null;
    try {
      data = text ? JSON.parse(text) : {};
    } catch (_) {
      data = {
        error: {
          code: 'HTTP_' + response.status,
          httpStatus: response.status,
          message: '服务返回异常（HTTP ' + response.status + '）'
        }
      };
    }
    if (response.status === 401 && retry !== false) {
      sessionToken = null;
      if (await promptWebAccessUnlock()) return request(route, options, false);
    }
    if (!response.ok && (!data || !data.error)) {
      throw {
        code: 'HTTP_' + response.status,
        httpStatus: response.status,
        message: '请求失败（HTTP ' + response.status + '）'
      };
    }
    if (data && data.error) throw data.error;
    unlocked = true;
    return data;
  }

  function json(value) {
    return { method: 'POST', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify(value) };
  }

  function schedulePoll(delayMs) {
    if (pollTimer) { window.clearTimeout(pollTimer); pollTimer = null; }
    pollTimer = window.setTimeout(poll, delayMs);
  }

  function delayMs(ms) {
    return new Promise(function (resolve) { window.setTimeout(resolve, ms); });
  }

  async function fetchCursorInitOnce(epoch, updateSessionGen) {
    var res = await request('/api/events?init=1&transfers=revision', undefined, false);
    if (epoch !== pollEpoch) return null;
    if (typeof res.after === 'number') cursor = res.after;
    if (updateSessionGen && typeof res.sessionGeneration === 'number') {
      sessionGeneration = res.sessionGeneration;
    }
    if (res.transferRevision !== transferRevision) {
      transferRevision = res.transferRevision;
      emit('qk:transfer-revision', transferRevision);
    }
    return res;
  }

  async function syncCursorTip(updateSessionGen, opts) {
    var o = opts || {};
    var required = !!o.required;
    var force = !!o.force;
    var maxRetries = typeof o.retries === 'number' ? o.retries : (required ? 2 : 0);

    if (!force && cursorInitPromise) {
      try {
        await cursorInitPromise;
      } catch (_) {}
      if (typeof cursor === 'number') return true;
    }

    var epoch = force ? ++pollEpoch : pollEpoch;
    var run = (async function () {
      var lastErr = null;
      for (var attempt = 0; attempt <= maxRetries; attempt++) {
        if (attempt > 0) {
          await delayMs(attempt === 1 ? 60 : 120);
          if (epoch !== pollEpoch) return typeof cursor === 'number';
        }
        try {
          var res = await fetchCursorInitOnce(epoch, updateSessionGen);
          if (epoch !== pollEpoch) return typeof cursor === 'number';
          if (res && typeof cursor === 'number') return true;
          lastErr = { code: 'NETWORK', message: '事件游标初始化未返回有效位置，请重试' };
        } catch (err) {
          lastErr = err;
          if (err && err.code === 'WEB_ACCESS') break;
        }
      }
      if (required) {
        throw lastErr || { code: 'NETWORK', message: '事件通道尚未就绪，请重试发送' };
      }
      return false;
    })();

    cursorInitPromise = run;
    try {
      return await run;
    } finally {
      if (cursorInitPromise === run) cursorInitPromise = null;
    }
  }

  async function rpc(method, params) {
    if (method === 'chat.send') {
      if (cursor === null) {
        await syncCursorTip(false, { required: true, retries: 2 });
      }
      if (typeof cursor !== 'number') {
        throw { code: 'NETWORK', message: '事件通道尚未就绪，请重试发送' };
      }
      activeChatSends += 1;
      schedulePoll(250);
    }
    try {
      var res = (await request('/api/rpc', json({ method: method, params: params }))).result;
      if (method === 'app.info' && res && typeof res.platform === 'string') {
        serverPlatform = res.platform;
      }
      if (method === 'auth.status' && res && typeof res.sessionGeneration === 'number' && sessionGeneration === null) {
        sessionGeneration = res.sessionGeneration;
      }
      if (method === 'auth.login' && res && typeof res.sessionGeneration === 'number') {
        sessionGeneration = res.sessionGeneration;
      }
      if (method === 'auth.qrPoll' && res && res.account && typeof res.account.sessionGeneration === 'number') {
        sessionGeneration = res.account.sessionGeneration;
      }
      if (method === 'auth.logout' && res && typeof res.sessionGeneration === 'number') {
        sessionGeneration = res.sessionGeneration;
      }
      if (method === 'chat.clear' || method === 'auth.login' || method === 'auth.logout' ||
          (method === 'auth.qrPoll' && res && res.state === 'ok')) {
        await syncCursorTip(method === 'auth.login' || method === 'auth.logout' || method === 'auth.qrPoll', { force: true });
      }
      return res;
    } finally {
      if (method === 'chat.send') {
        activeChatSends = Math.max(0, activeChatSends - 1);
      }
    }
  }

  function abortStagedBatch(batchId, useBeacon) {
    if (!batchId) return;
    var payload = JSON.stringify({ batchId: batchId });
    if (useBeacon && navigator.sendBeacon) {
      try {
        if (navigator.sendBeacon('/api/upload/abort', new Blob([payload], { type: 'application/json' }))) return;
      } catch (_) {}
    }
    fetch('/api/upload/abort', withSessionOptions({
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: payload,
      keepalive: true
    })).catch(function () {});
  }

  window.addEventListener('pagehide', function () {
    activeStageBatches.forEach(function (id) { abortStagedBatch(id, true); });
    activeStageBatches.clear();
  });

  function uploadToHostOnce(file, progress, batchId, relPath, signal) {
    return new Promise(function (resolve, reject) {
      if (signal && signal.aborted) {
        reject({ code: 'ABORTED', message: '已取消发送' });
        return;
      }
      var upload = new XMLHttpRequest();
      var onAbortSignal = null;
      function cleanup() {
        if (signal && onAbortSignal) signal.removeEventListener('abort', onAbortSignal);
      }
      upload.open('POST', '/api/upload');
      upload.withCredentials = true;
      if (sessionToken) upload.setRequestHeader('X-QDL-Session', sessionToken);
      upload.setRequestHeader('X-QDL-Filename', encodeURIComponent(file.name));
      if (batchId) upload.setRequestHeader('X-QDL-Batch', batchId);
      if (relPath) upload.setRequestHeader('X-QDL-Relpath', encodeURIComponent(relPath));
      upload.responseType = 'text';
      upload.upload.onprogress = function (event) { progress(event.loaded); };
      upload.onload = function () {
        cleanup();
        var data = {};
        try { data = upload.responseText ? JSON.parse(upload.responseText) : {}; } catch (_) {}
        if (upload.status === 401) {
          reject({ code: 'WEB_ACCESS', httpStatus: 401, message: 'Web 访问凭证已失效，请重新解锁' });
          return;
        }
        if (upload.status >= 200 && upload.status < 300 && data.path) resolve(data);
        else reject(data.error || { code: 'HTTP_' + upload.status, message: '服务端未接收文件' });
      };
      upload.onerror = function () { cleanup(); reject({ code: 'NETWORK', message: '浏览器到服务端的上传已中断' }); };
      upload.onabort = function () { cleanup(); reject({ code: 'ABORTED', message: '已取消发送到服务端' }); };
      upload.ontimeout = function () { cleanup(); reject({ code: 'TIMEOUT', message: '发送到服务端超时' }); };
      if (signal) {
        onAbortSignal = function () { upload.abort(); };
        signal.addEventListener('abort', onAbortSignal, { once: true });
      }
      upload.send(file);
    });
  }

  async function uploadToHost(file, progress, batchId, relPath, signal) {
    try {
      return await uploadToHostOnce(file, progress, batchId, relPath, signal);
    } catch (err) {
      if (err && err.httpStatus === 401) {
        if (await promptWebAccessUnlock()) {
          if (signal && signal.aborted) throw { code: 'ABORTED', message: '已取消发送' };
          progress(0);
          return await uploadToHostOnce(file, progress, batchId, relPath, signal);
        }
      }
      throw err;
    }
  }

  async function mkdirOnHost(batchId, relPath, signal, retry) {
    if (signal && signal.aborted) {
      throw { code: 'ABORTED', message: '已取消发送' };
    }
    var headers = { 'X-QDL-Relpath': encodeURIComponent(relPath) };
    if (batchId) headers['X-QDL-Batch'] = batchId;
    var response;
    try {
      response = await fetch('/api/upload/mkdir', withSessionOptions({ method: 'POST', headers: headers, signal: signal }));
    } catch (err) {
      if ((signal && signal.aborted) || (err && err.name === 'AbortError')) {
        throw { code: 'ABORTED', message: '已取消发送' };
      }
      throw { code: 'NETWORK', message: '无法在主机创建暂存目录' };
    }
    if (signal && signal.aborted) {
      throw { code: 'ABORTED', message: '已取消发送' };
    }
    if (response.status === 401 && retry !== false) {
      if (await promptWebAccessUnlock()) {
        return mkdirOnHost(batchId, relPath, signal, false);
      }
      throw { code: 'WEB_ACCESS', message: 'Web 访问凭证已失效，请重新解锁' };
    }
    var text = await response.text();
    if (signal && signal.aborted) {
      throw { code: 'ABORTED', message: '已取消发送' };
    }
    var data = {};
    try { data = text ? JSON.parse(text) : {}; } catch (_) {}
    if (!response.ok) {
      if (response.status === 401) {
        throw { code: 'WEB_ACCESS', message: 'Web 访问凭证已失效，请重新解锁' };
      }
      throw (data && data.error) || { code: 'HTTP_' + response.status, message: '无法在主机创建暂存目录' };
    }
    return data;
  }

  function newBatchId() {
    if (window.crypto && typeof window.crypto.randomUUID === 'function') {
      return window.crypto.randomUUID();
    }
    return 'xxxxxxxx-xxxx-4xxx-yxxx-xxxxxxxxxxxx'.replace(/[xy]/g, function (c) {
      var r = Math.random() * 16 | 0;
      return (c === 'x' ? r : (r & 0x3 | 0x8)).toString(16);
    });
  }

  async function stage(files, asDirectories, emptyDirs) {
    emptyDirs = Array.isArray(emptyDirs) ? emptyDirs : [];
    if (!files.length && !emptyDirs.length) return [];
    var abortCtrl = typeof AbortController === 'function' ? new AbortController() : null;
    var status = document.createElement('span');
    status.className = 'web-stage-status';
    status.setAttribute('role', 'status');
    var label = document.createElement('span');
    label.textContent = '正在发送到服务端';
    var progress = document.createElement('progress');
    progress.setAttribute('aria-label', '正在发送到服务端');
    progress.max = files.reduce(function (sum, item) {
      var f = item && item.file ? item.file : item;
      return sum + (f && f.size ? f.size : 0);
    }, 0) || 1;
    progress.value = 0;
    var cancelBtn = document.createElement('button');
    cancelBtn.type = 'button';
    cancelBtn.className = 'btn btn-xs';
    cancelBtn.textContent = '取消';
    cancelBtn.onclick = function () {
      cancelBtn.disabled = true;
      if (abortCtrl) abortCtrl.abort();
    };
    status.append(label, ' ', progress, ' ', cancelBtn);
    var bar = document.getElementById('file-statusbar');
    if (bar) bar.appendChild(status);
    var paths = [];
    var seenRoots = new Set();
    var batchId = newBatchId();
    activeStageBatches.add(batchId);
    var sent = 0;
    var completed = false;
    try {
      for (var entry of files) {
        if (abortCtrl && abortCtrl.signal.aborted) throw { code: 'ABORTED', message: '已取消发送' };
        var file = entry && entry.file ? entry.file : entry;
        var relPath = entry && entry.relPath ? entry.relPath : (asDirectories && file.webkitRelativePath ? file.webkitRelativePath : '');
        var data = await uploadToHost(file, function (loaded) { progress.value = sent + loaded; }, batchId, relPath, abortCtrl && abortCtrl.signal);
        if (abortCtrl && abortCtrl.signal.aborted) throw { code: 'ABORTED', message: '已取消发送' };
        if ((asDirectories || relPath) && data.rootDir) {
          if (!seenRoots.has(data.rootDir)) {
            seenRoots.add(data.rootDir);
            paths.push(data.rootDir);
          }
        } else {
          paths.push(data.path);
        }
        sent += file.size || 0;
      }
      for (var dirRel of emptyDirs) {
        if (abortCtrl && abortCtrl.signal.aborted) throw { code: 'ABORTED', message: '已取消发送' };
        var dRes = await mkdirOnHost(batchId, dirRel, abortCtrl && abortCtrl.signal);
        if (abortCtrl && abortCtrl.signal.aborted) throw { code: 'ABORTED', message: '已取消发送' };
        if (dRes && dRes.rootDir && !seenRoots.has(dRes.rootDir)) {
          seenRoots.add(dRes.rootDir);
          paths.push(dRes.rootDir);
        }
      }
      if (abortCtrl && abortCtrl.signal.aborted) throw { code: 'ABORTED', message: '已取消发送' };
      completed = true;
      stagedBatches.set(paths, batchId);
      return paths;
    } finally {
      if (!completed) abortStagedBatch(batchId, false);
      activeStageBatches.delete(batchId);
      status.remove();
    }
  }

  function pickFiles() {
    return new Promise(function (resolve, reject) {
      var input = document.createElement('input');
      input.type = 'file';
      input.multiple = true;
      input.hidden = true;
      input.oncancel = function () { input.remove(); resolve([]); };
      input.onchange = function () {
        var files = Array.from(input.files);
        input.remove();
        stage(files, false).then(resolve, reject);
      };
      document.body.appendChild(input);
      input.click();
    });
  }

  function pickUploadDirs() {
    return new Promise(function (resolve, reject) {
      var input = document.createElement('input');
      input.type = 'file';
      input.multiple = true;
      input.webkitdirectory = true;
      input.hidden = true;
      input.oncancel = function () { input.remove(); resolve([]); };
      input.onchange = function () {
        var files = Array.from(input.files);
        input.remove();
        if (!files.length) {
          emit('qk:toast', { level: 'warn', message: '浏览器目录选择无法读取空文件夹，如需创建空目录请使用「新建文件夹」或直接拖拽文件夹上传' });
          resolve([]);
          return;
        }
        stage(files, true).then(resolve, reject);
      };
      document.body.appendChild(input);
      input.click();
    });
  }

  function emit(event, payload) {
    (listeners.get(event) || []).forEach(function (handler) {
      try { handler({ payload: payload }); } catch (_) {}
    });
  }

  function isValidServerAbsolutePath(p) {
    if (!p || p.indexOf('\0') >= 0) return false;
    if (serverPlatform === 'windows') {
      return /^[A-Za-z]:[\\/]/.test(p) || /^\\\\[^\\]+[\\][^\\]+/.test(p);
    }
    return /^\//.test(p);
  }

  function invalidServerPathError(example) {
    if (serverPlatform === 'windows') {
      return { code: 'INVALID_ARG', message: '请输入服务器上的绝对路径（例如 C:\\Downloads）' };
    }
    return { code: 'INVALID_ARG', message: '请输入服务器上的绝对路径（例如 ' + example + '），不支持 Windows 盘符路径' };
  }

  async function invoke(channel, message) {
    if (channel !== 'qk_call') throw { code: 'UNAVAILABLE', message: 'Web 端不支持这个操作' };
    var method = message.method;
    var params = message.params || {};
    if (method === 'clipboard.readText') {
      if (!shareClipboard || (params.background === true && !clipboardDetection)) return { text: '' };
      try {
        if (navigator.clipboard && typeof navigator.clipboard.readText === 'function') {
          var clipText = await navigator.clipboard.readText();
          return { text: String(clipText || '').slice(0, 4096) };
        }
      } catch (_) {}
      return { text: '' };
    }
    if (method === 'clipboard.writeText') {
      var textToCopy = String(params.text == null ? '' : params.text);
      if (!textToCopy) return { ok: false };
      try {
        if (navigator.clipboard && typeof navigator.clipboard.writeText === 'function') {
          await navigator.clipboard.writeText(textToCopy);
          return { ok: true };
        }
      } catch (_) {}
      // Plain HTTP LAN/Docker origins do not expose navigator.clipboard; fall back to execCommand.
      try {
        var ta = document.createElement('textarea');
        ta.value = textToCopy;
        ta.setAttribute('readonly', '');
        ta.style.position = 'fixed';
        ta.style.opacity = '0';
        ta.style.left = '-9999px';
        document.body.appendChild(ta);
        ta.focus();
        ta.select();
        try { ta.setSelectionRange(0, textToCopy.length); } catch (_) {}
        var copied = typeof document.execCommand === 'function' && document.execCommand('copy');
        ta.remove();
        return { ok: !!copied };
      } catch (_) {
        return { ok: false };
      }
    }
    if (method === 'auth.login') {
      return await secret('登录夸克', '输入你自己的夸克登录 Cookie 或 Cookie JSON，服务端会校验后保存。', function (cookie) {
        return rpc(method, { cookie: cookie });
      }) || { loginPending: true };
    }
    if (method === 'dialog.pickFiles') return pickFiles();
    if (method === 'dialog.pickDirs') {
      if (params.purpose === 'upload') return pickUploadDirs();
      var picked = window.prompt('服务器上的目录（绝对路径）', params.defaultPath || '');
      if (picked == null) return [];
      picked = picked.trim();
      if (!picked) return [];
      if (!isValidServerAbsolutePath(picked)) {
        throw invalidServerPathError('/home/user/data');
      }
      return [picked];
    }
    if (method === 'dialog.saveDir') {
      var dir = window.prompt('服务器上的目录（绝对路径）', params.defaultPath || '');
      if (dir == null) return null;
      dir = dir.trim();
      if (!dir) return null;
      if (!isValidServerAbsolutePath(dir)) {
        throw invalidServerPathError('/home/user/Downloads');
      }
      return dir;
    }
    if (method === 'dialog.confirm') return window.confirm([params.message, params.detail].filter(Boolean).join('\n'));
    if (method === 'dialog.showInFolder' || method === 'dialog.openPath') {
      window.alert('服务器上的位置\n' + (params.path || ''));
      return { ok: true };
    }
    if (method === 'transfer.openItem') {
      var fileUrl = '/api/file?task=' + encodeURIComponent(params.id);
      var check = await fetch(fileUrl, withSessionOptions({ method: 'HEAD' }));
      if (check.status === 401) {
        sessionToken = null;
        if (await promptWebAccessUnlock()) {
          check = await fetch(fileUrl, withSessionOptions({ method: 'HEAD' }));
        }
      }
      if (!check.ok) {
        if (check.status === 401) {
          throw { code: 'WEB_ACCESS', message: 'Web 访问凭证已失效，请重新解锁' };
        }
        throw {
          code: check.status === 403 ? 'ACCOUNT_MISMATCH' : check.status === 409 ? 'FILE_MODIFIED' : 'NOT_FOUND',
          message: check.status === 403
            ? '该下载属于之前的登录会话，无法在当前会话保存到本机'
            : check.status === 409
              ? '服务端下载文件不完整或已被修改，请重新下载'
              : '该任务没有可保存到浏览器的下载文件'
        };
      }
      var link = document.createElement('a');
      link.href = fileUrl;
      link.download = '';
      link.click();
      return { ok: true };
    }
    if (method === 'hub.openReleasePage' || method === 'hub.openExternalUrl') {
      var url;
      try {
        url = new URL(method === 'hub.openReleasePage' ? 'https://github.com/xiaodianshiuwu/QuarkDriveLite/releases' : params.url);
      } catch (_) {
        throw { code: 'INVALID_ARG', message: '链接地址格式无效' };
      }
      if (url.protocol !== 'https:') throw { code: 'FORBIDDEN', message: '仅支持 HTTPS 链接' };
      window.open(url.href, '_blank', 'noopener,noreferrer');
      return { ok: true };
    }
    var result = await rpc(method, params);
    if (result && ['settings.get', 'settings.set', 'features.applyPreset'].indexOf(method) >= 0) {
      rememberSettings(result);
    }
    return result;
  }

  async function collectDroppedItems(droppedItems) {
    var files = [];
    var emptyDirs = [];
    var failedNames = [];
    var hasDirs = false;
    function readBatch(reader) {
      return new Promise(function (resolve, reject) { reader.readEntries(resolve, reject); });
    }
    function readFile(entry) {
      return new Promise(function (resolve, reject) { entry.file(resolve, reject); });
    }
    async function walk(entry, prefix, fallbackFile) {
      if (!entry) return false;
      var rel = prefix ? prefix + '/' + entry.name : entry.name;
      if (entry.isFile) {
        try {
          files.push({ file: await readFile(entry), relPath: prefix ? rel : '' });
        } catch (_) {
          if (fallbackFile) {
            files.push({ file: fallbackFile, relPath: prefix ? rel : '' });
          } else {
            failedNames.push(rel || entry.name || '未命名文件');
          }
        }
        return true;
      }
      if (entry.isDirectory) {
        hasDirs = true;
        try {
          var reader = entry.createReader();
          var hasChildren = false;
          while (true) {
            var batch = await readBatch(reader);
            if (!batch || !batch.length) break;
            hasChildren = true;
            for (var child of batch) await walk(child, rel, null);
          }
          if (!hasChildren) emptyDirs.push(rel);
        } catch (_) {
          failedNames.push(rel || entry.name || '未命名目录');
        }
        return true;
      }
      if (fallbackFile) {
        files.push({ file: fallbackFile, relPath: prefix ? rel : '' });
        return true;
      }
      failedNames.push(rel || entry.name || '未知项目');
      return false;
    }
    for (var item of droppedItems) {
      if (item.entry) {
        await walk(item.entry, '', item.fallbackFile || null);
      } else if (item.fallbackFile) {
        files.push({ file: item.fallbackFile, relPath: '' });
      } else {
        failedNames.push('不可读项目');
      }
    }
    return { files: files, emptyDirs: emptyDirs, hasDirs: hasDirs, failedNames: failedNames };
  }

  window.addEventListener('drop', async function (event) {
    var rawItems = Array.from(event.dataTransfer && event.dataTransfer.items || []);
    var rawFiles = Array.from(event.dataTransfer && event.dataTransfer.files || []);
    var droppedItems = [];
    if (rawItems.length) {
      var fileItems = rawItems.filter(function (it) { return it && it.kind === 'file'; });
      for (var idx = 0; idx < fileItems.length; idx++) {
        var it = fileItems[idx];
        var entry = typeof it.webkitGetAsEntry === 'function' ? it.webkitGetAsEntry() : null;
        var fallbackFile = typeof it.getAsFile === 'function' ? it.getAsFile() : null;
        if (!fallbackFile && rawFiles.length === fileItems.length) {
          fallbackFile = rawFiles[idx] || null;
        }
        droppedItems.push({ entry: entry, fallbackFile: fallbackFile });
      }
      if (!droppedItems.length && rawFiles.length) {
        for (var fi = 0; fi < rawFiles.length; fi++) {
          droppedItems.push({ entry: null, fallbackFile: rawFiles[fi] });
        }
      }
    } else if (rawFiles.length) {
      for (var fj = 0; fj < rawFiles.length; fj++) {
        droppedItems.push({ entry: null, fallbackFile: rawFiles[fj] });
      }
    }
    if (!droppedItems.length) return;
    event.preventDefault();
    if (typeof window.__qdlCanAcceptFileDrop === 'function' && !window.__qdlCanAcceptFileDrop()) {
      emit('qk:toast', { level: 'info', message: '请先关闭当前弹窗并切回文件列表后再拖拽上传' });
      return;
    }
    var dropTarget = typeof window.__qdlCaptureDropTarget === 'function' ? window.__qdlCaptureDropTarget() : null;
    try {
      var collected = await collectDroppedItems(droppedItems);
      if (collected.failedNames.length) {
        var sample = collected.failedNames.slice(0, 3).join('、') + (collected.failedNames.length > 3 ? ' 等' : '');
        if (!collected.files.length && !collected.emptyDirs.length) {
          emit('qk:toast', { level: 'error', message: '无法读取拖入的 ' + collected.failedNames.length + ' 个项目（' + sample + '），请检查权限或改用选择文件上传' });
          return;
        }
        var proceed = typeof window.confirm === 'function'
          ? window.confirm('有 ' + collected.failedNames.length + ' 个拖入项目无法读取（' + sample + '）。是否继续仅上传其余 ' + (collected.files.length + collected.emptyDirs.length) + ' 个可读项目？')
          : false;
        if (!proceed) {
          emit('qk:toast', { level: 'warn', message: '已取消上传：部分拖入项目无法读取（' + sample + '）' });
          return;
        }
      }
      var staged = await stage(collected.files, collected.hasDirs, collected.emptyDirs);
      if (staged.length) {
        emit('tauri://drag-drop', {
          paths: staged,
          targetGeneration: dropTarget && dropTarget.generation,
          targetFid: dropTarget && dropTarget.fid,
          targetName: dropTarget && dropTarget.name
        });
      }
    } catch (error) {
      if (error && error.code === 'ABORTED') {
        emit('qk:toast', { level: 'info', message: error.message || '已取消上传' });
      } else {
        emit('qk:toast', { level: 'error', message: error.message || '浏览器上传已中断' });
      }
    }
  });

  async function poll() {
    if (polling) return;
    polling = true;
    var epoch = pollEpoch;
    var nextDelay = activeChatSends > 0 ? 250 : 1000;
    try {
      if (unlocked && !document.hidden) {
        var result = null;
        if (cursor === null) {
          if (cursorInitPromise) {
            await cursorInitPromise.catch(function () {});
            return;
          }
          var initEpoch = pollEpoch;
          var initRun = request('/api/events?init=1&transfers=revision', undefined, false).then(function (initRes) {
            if (initEpoch === pollEpoch && typeof initRes.after === 'number') {
              cursor = initRes.after;
            }
            return initRes;
          });
          cursorInitPromise = initRun;
          try {
            result = await initRun;
          } finally {
            if (cursorInitPromise === initRun) cursorInitPromise = null;
          }
        } else {
          result = await request('/api/events?after=' + cursor + '&transfers=revision', undefined, false);
        }
        if (epoch !== pollEpoch || !result) return;
        if (typeof result.sessionGeneration === 'number' && sessionGeneration !== null &&
            result.sessionGeneration !== sessionGeneration) {
          var account = await rpc('auth.status', {});
          if (epoch !== pollEpoch || !account || account.sessionGeneration !== result.sessionGeneration) return;
          sessionGeneration = account.sessionGeneration;
          cursor = result.after;
          transferRevision = null;
          emit('qk:auth-changed', account);
          // Events accumulated before an account switch belong to the previous view.
          result.chat = [];
        }
        if (typeof result.featureRevision === 'number' && result.featureRevision !== featureRevision) {
          var settings = await rpc('settings.get', {});
          if (epoch !== pollEpoch) return;
          rememberSettings(settings);
          emit('qk:settings-sync', settings);
        }
        cursor = result.after;
        (result.chat || []).forEach(function (event) { emit('qk:chat-event', event); });
        if (result.transferRevision !== transferRevision) {
          transferRevision = result.transferRevision;
          emit('qk:transfer-revision', transferRevision);
        }
      }
    } catch (error) {
      if (error.code === 'WEB_ACCESS') {
        unlocked = false;
        sessionToken = null;
        cursor = null;
        transferRevision = null;
        featureRevision = null;
        shareClipboard = false;
        clipboardDetection = false;
        emit('qk:transfer-access-reset');
      }
    } finally {
      polling = false;
      schedulePoll(activeChatSends > 0 ? 250 : nextDelay);
    }
  }

  window.__QDL_WEB_BRIDGE__ = {
    discardUpload: function (paths) {
      var id = stagedBatches.get(paths);
      if (id) { stagedBatches.delete(paths); abortStagedBatch(id, false); }
    },
    core: { invoke: invoke },
    event: {
      listen: function (event, handler) {
        var group = listeners.get(event);
        if (!group) { group = new Set(); listeners.set(event, group); }
        group.add(handler);
        return Promise.resolve(function () { group.delete(handler); });
      }
    }
  };
  poll();
}());
