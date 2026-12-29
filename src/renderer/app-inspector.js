'use strict';

window.QDLCoreModules = window.QDLCoreModules || {};
window.QDLCoreModules.inspector = function (ctx) {
  var API = ctx.API, ROOT_FID = ctx.ROOT_FID, dirDetailCache = ctx.dirDetailCache,
    dirDetailInflight = ctx.dirDetailInflight, el = ctx.el, refreshGates = ctx.refreshGates,
    rowMap = ctx.rowMap, state = ctx.state, h = ctx.h, icon = ctx.icon, iconFor = ctx.iconFor,
    catClass = ctx.catClass, fmtDuration = ctx.fmtDuration, fmtInt = ctx.fmtInt, fmtSize = ctx.fmtSize,
    fmtSource = ctx.fmtSource, fmtTime = ctx.fmtTime, trimMapLimit = ctx.trimMapLimit,
    toast = ctx.toast, reportError = ctx.reportError, copyText = ctx.copyText,
    canRefresh = ctx.canRefresh, refreshFailed = ctx.refreshFailed,
    needsLoginState = ctx.needsLoginState, sameAccountSession = ctx.sameAccountSession,
    isArchiveItem = ctx.isArchiveItem, invalidateDirCache = ctx.invalidateDirCache,
    findItem = function () { return ctx.findItem.apply(null, arguments); },
    selectedItems = function () { return ctx.selectedItems.apply(null, arguments); },
    updateRow = function () { return ctx.updateRow.apply(null, arguments); },
    navigate = function () { return ctx.navigate.apply(null, arguments); },
    reloadCurrent = function () { return ctx.reloadCurrent.apply(null, arguments); },
    confirmDialog = function () { return ctx.confirmDialog.apply(null, arguments); },
    doRemove = function () { return ctx.doRemove.apply(null, arguments); },
    doTransferOp = function () { return ctx.doTransferOp.apply(null, arguments); },
    downloadItems = function () { return ctx.downloadItems.apply(null, arguments); },
    onRename = function () { return ctx.onRename.apply(null, arguments); },
    openArchiveModal = function () { return ctx.openArchiveModal.apply(null, arguments); },
    openItem = function () { return ctx.openItem.apply(null, arguments); },
    previewKey = function () { return ctx.previewKey.apply(null, arguments); },
    previewLabel = function () { return ctx.previewLabel.apply(null, arguments); };

  var inspectorSeq = 0;
  var infoDetailCache = new Map();
  var infoDetailPending = new Set();

  function pickSafeInfoFields(baseItem, full) {
    var out = {};
    if (!full || typeof full !== 'object') return out;
    var keys = ['formatType', 'fullPath', 'duration', 'fps', 'source', 'md5', 'sha1', 'createdAt', 'updatedAt', 'operatedAt', 'includeItems'];
    for (var i = 0; i < keys.length; i++) {
      var k = keys[i];
      if (full[k] !== undefined && full[k] !== null && full[k] !== '') {
        out[k] = full[k];
      }
    }
    if (!baseItem.pdirFid && full.pdirFid) {
      out.pdirFid = String(full.pdirFid);
    }
    if (!baseItem.dir && full.size !== undefined && full.size !== null) {
      var sz = Number(full.size);
      if (Number.isFinite(sz) && sz >= 0) out.size = sz;
    }
    return out;
  }

  /* ================================================================== *
   * 文件详情侧栏（Inspector）+ 文件夹大小自动回填 + 历史版本
   * ================================================================== */

  function formatFullPath(fp) {
    if (!fp) return '';
    if (Array.isArray(fp)) {
      var names = fp.map(function (c) { return c && c.name ? String(c.name) : ''; }).filter(Boolean);
      return names.length ? ('/' + names.join('/')) : '';
    }
    return String(fp);
  }

  var runtimeTuning = {
    version: 0,
    dirDetailNegCacheMs: 300000,
    dirDetailConcurrency: 2
  };
  function applyRuntimeTuning(t) {
    if (!t || typeof t !== 'object') return;
    if (typeof t.version === 'number' && isFinite(t.version)) runtimeTuning.version = t.version;
    if (typeof t.dirDetailNegCacheMs === 'number' && isFinite(t.dirDetailNegCacheMs)) {
      runtimeTuning.dirDetailNegCacheMs = Math.max(10000, Math.min(3600000, t.dirDetailNegCacheMs));
    }
    if (typeof t.dirDetailConcurrency === 'number' && isFinite(t.dirDetailConcurrency)) {
      runtimeTuning.dirDetailConcurrency = Math.max(1, Math.min(4, Math.round(t.dirDetailConcurrency)));
    }
  }

  var detailServiceFailures = 0;
  function folderRetryDelay(entry) {
    return Math.min(3600000, runtimeTuning.dirDetailNegCacheMs * Math.pow(2, Math.min(6, Math.max(0, (entry.failures || 1) - 1))));
  }

  async function fetchDirDetail(fid, opts) {
    var key = String(fid || '');
    var o = opts || {};
    if (!key || !API.has('fs', 'dirDetail')) return null;
    var cached = dirDetailCache.get(key);
    var now = Date.now();
    if (!o.force && !o.manual && cached && cached.failed && (now - cached.ts) < folderRetryDelay(cached)) {
      return null;
    }
    if (!o.force && cached && !cached.failed && cached.finished && (now - cached.ts) < 60000) {
      return cached;
    }
    var inflight = dirDetailInflight.get(key);
    if (inflight && (inflight.manual || !o.manual)) return inflight.promise;
    var account = state.account;
    if (!o.manual && (document.hidden || !canRefresh('detail'))) return null;
    var request = { manual: !!o.manual, promise: null };
    dirDetailInflight.set(key, request);
    request.promise = (async function () {
      try {
        var res = await API.fs.dirDetail(key, o.manual ? undefined : { background: true });
        if (dirDetailInflight.get(key) !== request || !sameAccountSession(account)) return null;
        var validSize = res && res.size != null && Number.isFinite(Number(res.size));
        if (!res || typeof res !== 'object' || (!validSize && res.finished !== false)) {
          throw new Error('目录详情缺少有效大小');
        }
        var entry = {
          fid: key,
          size: validSize ? Math.max(0, Number(res.size)) : cached && cached.size,
          items: Math.max(0, Number(res.items) || 0),
          finished: res.finished !== false,
          failed: false,
          ts: Date.now()
        };
        detailServiceFailures = 0;
        delete refreshGates.detail;
        dirDetailCache.set(key, entry);
        trimMapLimit(dirDetailCache, 500);
        var row = rowMap.get(key);
        var it = findItem(key);
        if (row && it) updateRow(row, it);
        if (state.inspectorOpen && state.inspectorFid === key && it) {
          renderInspector(it);
        }
        return entry;
      } catch (error) {
        if (dirDetailInflight.get(key) === request && sameAccountSession(account)) {
          // Suppress a whole screen of failed requests during an outage. A
          // single unavailable folder should only cool down its own entry.
          var code = API.normalizeError(error).code;
          var transient = /^(NETWORK|TIMEOUT|SERVER|RATE_LIMIT|RATE_LIMITED)$/.test(code);
          if (!o.manual && transient) {
            detailServiceFailures += 1;
            if ((detailServiceFailures >= 2 || /^RATE_LIMIT/.test(code)) && canRefresh('detail')) {
              refreshFailed('detail', 30000);
            }
          }
          dirDetailCache.set(key, Object.assign({}, cached, { fid: key, failed: true, retryOnReconnect: transient, failures: Math.min(7, ((cached && cached.failures) || 0) + 1), ts: Date.now() }));
          trimMapLimit(dirDetailCache, 500);
          var failedItem = findItem(key);
          var failedRow = rowMap.get(key);
          if (failedItem && failedRow) updateRow(failedRow, failedItem);
          if (failedItem && state.inspectorOpen && state.inspectorFid === key) renderInspector(failedItem);
        }
        return null;
      } finally {
        if (dirDetailInflight.get(key) === request) dirDetailInflight.delete(key);
      }
    })();
    return request.promise;
  }

  /**
   * 自动后台统计当前可视区内的文件夹真实大小并即时回填列表「大小」列，
   * 无需点开详情抽屉；并发受远端热配置控制（默认 2），对 500/超时目录自动负缓存冷却。
   */
  var dirPrefetchQueue = [];
  var dirPrefetchActive = 0;

  function drainFolderPrefetch() {
    while (dirPrefetchQueue.length && dirPrefetchActive < runtimeTuning.dirDetailConcurrency) {
      var job = dirPrefetchQueue.shift();
      if (document.hidden || !canRefresh('detail') || job.seq !== ctx.getListSeq() || state.view !== 'files' || needsLoginState() || !rowMap.has(job.fid)) continue;
      if (dirDetailInflight.has(job.fid)) continue;
      dirPrefetchActive += 1;
      (async function (activeJob) {
        try {
          await fetchDirDetail(activeJob.fid);
        } finally {
          dirPrefetchActive -= 1;
          drainFolderPrefetch();
        }
      })(job);
    }
  }

  function prefetchFolderSizes(dirs, seq) {
    if (!API.injected || needsLoginState() || !API.has('fs', 'dirDetail')) return;
    var now = Date.now();
    dirPrefetchQueue = dirs.map(function (dir) { return { fid: String(dir.fid), seq: seq }; }).filter(function (job) {
      if (dirDetailInflight.has(job.fid)) return false;
      var cached = dirDetailCache.get(job.fid);
      var ttl = !cached ? 0 : cached.failed ? folderRetryDelay(cached) : cached.finished ? 60000 : 8000;
      return !cached || now - cached.ts >= ttl;
    });
    drainFolderPrefetch();
  }

  function setInspectorOpen(open) {
    state.inspectorOpen = !!open;
    if (el.fileInspector) el.fileInspector.hidden = !state.inspectorOpen;
    if (el.btnInspector) {
      el.btnInspector.classList.toggle('active', state.inspectorOpen);
      el.btnInspector.setAttribute('aria-pressed', state.inspectorOpen ? 'true' : 'false');
    }
    if (state.inspectorOpen) renderInspector();
  }

  function renderInspector(detailedItem) {
    if (!state.inspectorOpen || !el.inspectorBody) return;
    var body = el.inspectorBody;
    var sel = selectedItems();
    if (!detailedItem && sel.length > 1) {
      body.textContent = '';
      state.inspectorFid = null;
      var selDirs = sel.filter(function (x) { return x.dir; });
      var selFiles = sel.filter(function (x) { return !x.dir; });
      var fileBytes = selFiles.reduce(function (acc, x) { return acc + (Number(x.size) || 0); }, 0);
      var dirs = selDirs.length;
      var files = selFiles.length;
      var multiHero = h('div', 'inspector-hero');
      var mic = h('span', 'fileicon cat-dir');
      mic.appendChild(icon('folder'));
      multiHero.appendChild(mic);
      multiHero.appendChild(h('div', 'inspector-name', '已选中 ' + sel.length + ' 个项目'));
      body.appendChild(multiHero);

      var multiMeta = h('div', 'inspector-meta');
      function addMultiKv(k, v) {
        var row = h('div', 'inspector-kv');
        row.appendChild(h('span', 'inspector-k', k));
        row.appendChild(h('span', 'inspector-v', v));
        multiMeta.appendChild(row);
      }
      addMultiKv('文件夹', dirs + ' 个');
      addMultiKv('文件', files + ' 个');
      if (files > 0) addMultiKv('已选文件大小', fmtSize(fileBytes));

      if (dirs > 0 && API.has('fs', 'dirDetail')) {
        var allCached = selDirs.every(function (d) {
          var cached = dirDetailCache.get(String(d.fid));
          return cached && !cached.failed && cached.finished && Number.isFinite(cached.size);
        });
        if (allCached) {
          var dirBytes = 0;
          var dirItems = 0;
          selDirs.forEach(function (d) {
            var c = dirDetailCache.get(String(d.fid));
            if (c) { dirBytes += c.size; dirItems += c.items; }
          });
          addMultiKv('含文件夹总大小', fmtSize(fileBytes + dirBytes));
          addMultiKv('文件夹内含项数', fmtInt(dirItems) + ' 项');
        }
        var calcBtn = h('button', 'btn btn-sm inspector-calc-btn');
        calcBtn.type = 'button';
        calcBtn.id = 'btn-inspector-calc-multi';
        calcBtn.appendChild(icon('refresh'));
        calcBtn.appendChild(h('span', null, allCached ? '重新统计含文件夹大小' : '统计含文件夹的总大小'));
        calcBtn.addEventListener('click', async function () {
          calcBtn.disabled = true;
          calcBtn.lastChild.textContent = '正在统计文件夹大小…';
          var selectionAccount = state.account;
          var queue = selDirs.slice();
          var workers = [];
          var concurrency = Math.min(4, queue.length);
          for (var w = 0; w < concurrency; w++) {
            workers.push((async function () {
              while (queue.length && sameAccountSession(selectionAccount)) {
                var next = queue.shift();
                if (next) await fetchDirDetail(next.fid, { force: true, manual: true });
              }
            })());
          }
          await Promise.all(workers);
          if (sameAccountSession(selectionAccount) && state.inspectorOpen) renderInspector();
        });
        multiMeta.appendChild(calcBtn);
      }
      body.appendChild(multiMeta);

      var mActs = h('div', 'inspector-actions');
      if (sel.length > 0) {
        var dlAll = h('button', 'btn btn-sm btn-primary');
        dlAll.type = 'button';
        dlAll.appendChild(icon('download'));
        dlAll.appendChild(h('span', null, dirs > 0 ? ('下载已选项目 (' + sel.length + ')') : ('下载已选文件 (' + selFiles.length + ')')));
        dlAll.addEventListener('click', function () { downloadItems(sel); });
        mActs.appendChild(dlAll);

        var dlAllPick = h('button', 'btn btn-sm');
        dlAllPick.type = 'button';
        dlAllPick.appendChild(icon('folder-open'));
        dlAllPick.appendChild(h('span', null, '下载到指定位置…'));
        dlAllPick.addEventListener('click', function () { downloadItems(sel, { pickDir: true }); });
        mActs.appendChild(dlAllPick);
      }
      var mvAll = h('button', 'btn btn-sm');
      mvAll.type = 'button';
      mvAll.appendChild(icon('move'));
      mvAll.appendChild(h('span', null, '移动到…'));
      mvAll.addEventListener('click', function () { doTransferOp('move', sel); });
      mActs.appendChild(mvAll);

      var cpAll = h('button', 'btn btn-sm');
      cpAll.type = 'button';
      cpAll.appendChild(icon('copy'));
      cpAll.appendChild(h('span', null, '复制到…'));
      cpAll.addEventListener('click', function () { doTransferOp('copy', sel); });
      mActs.appendChild(cpAll);

      var rmAll = h('button', 'btn btn-sm btn-danger');
      rmAll.type = 'button';
      rmAll.appendChild(icon('trash'));
      rmAll.appendChild(h('span', null, '删除已选'));
      rmAll.addEventListener('click', function () { doRemove(sel, { bulk: true }); });
      mActs.appendChild(rmAll);

      body.appendChild(mActs);
      return;
    }
    var item = detailedItem || (sel.length === 1 ? sel[0] : (state.inspectorFid ? findItem(state.inspectorFid) : null));
    if (!item) {
      body.textContent = '';
      body.appendChild(h('div', 'inspector-empty', '单击任意文件或文件夹可在此查看详细信息与快捷操作。'));
      return;
    }
    var fidStr = String(item.fid);
    var isDir = !!item.dir;
    var cachedInfo = infoDetailCache.get(fidStr);
    var displayItem = cachedInfo ? Object.assign({}, item, cachedInfo, { dir: isDir }) : item;
    var existingRevSec = body.querySelector('.inspector-rev-section');
    var preserveRevSec = !!(
      existingRevSec &&
      existingRevSec.dataset.fid === fidStr &&
      existingRevSec.dataset.dir === String(isDir) &&
      !isDir &&
      API.has('fs', 'revisions')
    );
    state.inspectorFid = fidStr;

    var detailPane = h('div', 'inspector-detail-pane');
    detailPane.dataset.fid = fidStr;
    var hero = h('div', 'inspector-hero');
    var ic = h('span', 'fileicon ' + catClass(displayItem));
    ic.appendChild(icon(iconFor(displayItem)));
    hero.appendChild(ic);
    hero.appendChild(h('div', 'inspector-name', displayItem.name));
    detailPane.appendChild(hero);

    var meta = h('div', 'inspector-meta');
    function addKv(k, v, opts) {
      if (v === undefined || v === null || v === '') return;
      var o = typeof opts === 'boolean' ? { mono: opts } : (opts || {});
      var row = h('div', 'inspector-kv');
      row.appendChild(h('span', 'inspector-k', k));
      if (o.copyLabel || o.actionBtn) {
        var line = h('div', 'inspector-kv-line');
        line.appendChild(h('span', 'inspector-v' + (o.mono ? ' mono' : ''), String(v)));
        if (o.copyLabel) {
          var cb = h('button', 'inspector-mini-btn');
          cb.type = 'button';
          cb.title = '复制' + o.copyLabel;
          cb.setAttribute('aria-label', '复制' + o.copyLabel);
          cb.appendChild(icon('copy'));
          cb.addEventListener('click', function () { copyText(String(v), o.copyLabel); });
          line.appendChild(cb);
        }
        if (o.actionBtn) line.appendChild(o.actionBtn);
        row.appendChild(line);
      } else {
        row.appendChild(h('span', 'inspector-v' + (o.mono ? ' mono' : ''), String(v)));
      }
      meta.appendChild(row);
    }

    var typeDesc = isDir
      ? '文件夹'
      : ((displayItem.ext ? displayItem.ext.toUpperCase() + ' 文件' : '文件') + (displayItem.formatType ? ' · ' + displayItem.formatType : ''));
    addKv('类型', typeDesc);

    if (isDir) {
      var dInfo = dirDetailCache.get(fidStr);
      var refreshDirBtn = h('button', 'inspector-mini-btn');
      refreshDirBtn.type = 'button';
      refreshDirBtn.id = 'btn-inspector-dir-refresh';
      refreshDirBtn.title = '重新统计文件夹大小';
      refreshDirBtn.setAttribute('aria-label', '重新统计文件夹大小');
      refreshDirBtn.appendChild(icon('refresh'));
      refreshDirBtn.addEventListener('click', function () {
        fetchDirDetail(fidStr, { force: true, manual: true }).then(function () {
          if (state.inspectorOpen && state.inspectorFid === fidStr) renderInspector(item);
        });
      });
      if (dInfo && !Number.isFinite(dInfo.size)) {
        addKv('文件夹大小', dInfo.failed ? '暂未取得 · 可点击重试' : '正在统计…', { actionBtn: refreshDirBtn });
      } else if (dInfo) {
        var sizeStr = (dInfo.size > 0 ? fmtSize(dInfo.size) : '0 B') + '（' + fmtInt(dInfo.size) + ' 字节）';
        addKv('文件夹大小', dInfo.failed ? ('上次统计 · ' + sizeStr) : (dInfo.finished ? sizeStr : ('统计中 · 当前 ' + fmtSize(dInfo.size))), { actionBtn: refreshDirBtn });
        addKv('内含项目', fmtInt(dInfo.items) + ' 项' + (dInfo.finished ? '' : '（扫描中…）'));
      } else if (API.has('fs', 'dirDetail')) {
        addKv('文件夹大小', canRefresh('detail') ? '正在统计…' : '自动统计已暂停 · 可手动重试', { actionBtn: refreshDirBtn });
        if (displayItem.includeItems > 0) addKv('直接子项', fmtInt(displayItem.includeItems) + ' 项');
      } else if (displayItem.includeItems > 0) {
        addKv('直接子项', fmtInt(displayItem.includeItems) + ' 项');
      }
    } else {
      addKv('大小', fmtSize(displayItem.size) + '（' + fmtInt(displayItem.size) + ' 字节）');
    }

    var fullPathText = formatFullPath(displayItem.fullPath);
    if (fullPathText) {
      var pathRow = h('div', 'inspector-kv');
      pathRow.appendChild(h('span', 'inspector-k', '云端位置'));
      if (displayItem.pdirFid && (state.mode === 'search' || String(displayItem.pdirFid) !== String(state.fid))) {
        var pathBtn = h('button', 'inspector-path-link', fullPathText);
        pathBtn.type = 'button';
        pathBtn.title = '前往所在目录';
        pathBtn.addEventListener('click', function () {
          navigate(displayItem.pdirFid, displayItem.pdirFid === ROOT_FID ? '全部文件' : '上级目录');
        });
        pathRow.appendChild(pathBtn);
      } else {
        pathRow.appendChild(h('span', 'inspector-v', fullPathText));
      }
      meta.appendChild(pathRow);
    }

    var durText = fmtDuration(displayItem.duration);
    if (durText || (displayItem.fps && displayItem.fps > 0)) {
      var mediaParts = [];
      if (durText) mediaParts.push('时长 ' + durText);
      if (displayItem.fps && displayItem.fps > 0) mediaParts.push(Math.round(displayItem.fps * 10) / 10 + ' fps');
      addKv('媒体参数', mediaParts.join(' · '));
    }
    var srcText = fmtSource(displayItem.source);
    if (srcText) addKv('文件来源', srcText);
    addKv('修改时间', fmtTime(displayItem.updatedAt || displayItem.createdAt));
    if (displayItem.createdAt) addKv('创建时间', fmtTime(displayItem.createdAt));
    if (displayItem.operatedAt && displayItem.operatedAt !== displayItem.updatedAt) addKv('最近操作', fmtTime(displayItem.operatedAt));
    addKv('云端 ID (fid)', fidStr, { mono: true, copyLabel: '云端 ID' });
    if (displayItem.md5) addKv('MD5', String(displayItem.md5), { mono: true, copyLabel: 'MD5' });
    if (displayItem.sha1) addKv('SHA-1', String(displayItem.sha1), { mono: true, copyLabel: 'SHA-1' });
    detailPane.appendChild(meta);

    var acts = h('div', 'inspector-actions');
    var primary = h('button', 'btn btn-sm btn-primary');
    primary.type = 'button';
    primary.appendChild(icon(isDir ? 'folder-open' : previewKey(item) ? 'preview' : 'download'));
    primary.appendChild(h('span', null, isDir ? '打开文件夹' : previewKey(item) ? previewLabel(item) : '下载到本地'));
    primary.addEventListener('click', function () { openItem(item); });
    acts.appendChild(primary);

    if (isArchiveItem(item) && API.has('archive', 'preview')) {
      var unzipBtn = h('button', 'btn btn-sm');
      unzipBtn.type = 'button';
      unzipBtn.id = 'btn-inspector-unarchive';
      unzipBtn.appendChild(icon('file-archive'));
      unzipBtn.appendChild(h('span', null, '云解压 / 浏览内容'));
      unzipBtn.addEventListener('click', function () { openArchiveModal(item); });
      acts.appendChild(unzipBtn);
    }

    if (isDir) {
      var dlDirBtn = h('button', 'btn btn-sm');
      dlDirBtn.type = 'button';
      dlDirBtn.appendChild(icon('download'));
      dlDirBtn.appendChild(h('span', null, '下载文件夹'));
      dlDirBtn.addEventListener('click', function () { downloadItems([item]); });
      acts.appendChild(dlDirBtn);
    }

    var dlAsBtn = h('button', 'btn btn-sm');
    dlAsBtn.type = 'button';
    dlAsBtn.appendChild(icon('folder-open'));
    dlAsBtn.appendChild(h('span', null, '下载到指定位置…'));
    dlAsBtn.addEventListener('click', function () { downloadItems([item], { pickDir: true }); });
    acts.appendChild(dlAsBtn);

    var renameBtn = h('button', 'btn btn-sm');
    renameBtn.type = 'button';
    renameBtn.appendChild(icon('rename'));
    renameBtn.appendChild(h('span', null, '重命名'));
    renameBtn.addEventListener('click', function () { onRename(item); });
    acts.appendChild(renameBtn);

    var copyNameBtn = h('button', 'btn btn-sm');
    copyNameBtn.type = 'button';
    copyNameBtn.appendChild(icon('copy'));
    copyNameBtn.appendChild(h('span', null, '复制名称'));
    copyNameBtn.addEventListener('click', function () { copyText(item.name, '文件名'); });
    acts.appendChild(copyNameBtn);

    var delBtn = h('button', 'btn btn-sm btn-ghost');
    delBtn.type = 'button';
    delBtn.appendChild(icon('trash'));
    delBtn.appendChild(h('span', null, '删除'));
    delBtn.addEventListener('click', function () { doRemove([item]); });
    acts.appendChild(delBtn);
    detailPane.appendChild(acts);

    if (preserveRevSec) {
      var oldPane = body.querySelector('.inspector-detail-pane');
      if (oldPane) body.replaceChild(detailPane, oldPane);
      else body.insertBefore(detailPane, existingRevSec);
    } else {
      body.textContent = '';
      body.appendChild(detailPane);
    }

    // 历史版本（仅普通文件，按需展开查询；同 fid 详情迟到时不重建已展开区域）
    if (!isDir && API.has('fs', 'revisions') && !preserveRevSec) {
      var revSec = h('div', 'inspector-rev-section');
      revSec.dataset.fid = fidStr;
      revSec.dataset.dir = 'false';
      var revBtn = h('button', 'btn btn-sm btn-ghost inspector-rev-toggle');
      revBtn.type = 'button';
      revBtn.id = 'btn-inspector-revisions';
      var revLeft = h('span', null);
      revLeft.style.display = 'inline-flex';
      revLeft.style.alignItems = 'center';
      revLeft.style.gap = '6px';
      revLeft.appendChild(icon('history'));
      revLeft.appendChild(h('span', null, '历史版本'));
      revBtn.appendChild(revLeft);
      var revChevron = h('span', 'muted', '展开');
      revBtn.appendChild(revChevron);
      var revBox = h('div', 'inspector-rev-box');
      revBox.hidden = true;
      var revLoaded = false;
      var revBusy = false;
      var revSeen = new Set();

      revBtn.addEventListener('click', async function () {
        if (!revBox.hidden) {
          revBox.hidden = true;
          revChevron.textContent = '展开';
          return;
        }
        revBox.hidden = false;
        revChevron.textContent = '收起';
        if (!revLoaded && !revBusy) await revisionPage(1);
      });
      async function revisionPage(page) {
        if (revBusy) return;
        revBusy = true;
        var revAccount = state.account;
        if (page === 1) { revBox.textContent = ''; revSeen.clear(); }
        var note = h('div', 'inspector-rev-empty', '正在读取历史版本…');
        revBox.appendChild(note);
        function more(label, number) {
          var next = h('button', 'btn btn-sm inspector-rev-next', label);
          next.type = 'button';
          next.addEventListener('click', function () { next.remove(); revisionPage(number); });
          revBox.appendChild(next);
        }
        try {
          var res = await API.fs.revisions({ fid: fidStr, page: page, size: 50 });
          if (!revBox.isConnected || state.inspectorFid !== fidStr || !sameAccountSession(revAccount)) return;
          var list = (res && Array.isArray(res.list)) ? res.list.filter(function (rv) {
            if (revSeen.has(rv.version)) return false;
            revSeen.add(rv.version);
            return true;
          }) : [];
          revLoaded = true;
          note.remove();
          if (!list.length && page === 1) {
            revBox.appendChild(h('div', 'inspector-rev-empty', '暂无可用的历史版本记录'));
            return;
          }
          list.forEach(function (rv) {
            var row = h('div', 'inspector-rev-item');
            var left = h('div', 'inspector-rev-meta');
            left.appendChild(h('div', 'inspector-rev-time', fmtTime(rv.updatedAt) || ('版本 #' + rv.version)));
            var sub = h('div', 'inspector-rev-sub');
            sub.appendChild(h('span', null, fmtSize(rv.size)));
            if (rv.version) sub.appendChild(h('span', null, 'v' + rv.version));
            if (rv.current) sub.appendChild(h('span', 'inspector-rev-tag', '当前'));
            left.appendChild(sub);
            row.appendChild(left);
            if (!rv.current && API.has('fs', 'revertRevision')) {
              var rb = h('button', 'btn btn-sm', '恢复');
              rb.type = 'button';
              rb.addEventListener('click', async function () {
                var writeAccount = state.account;
                var ok = await confirmDialog({
                  title: '恢复历史版本',
                  message: '确认将「' + item.name + '」恢复到 ' + (fmtTime(rv.updatedAt) || ('版本 v' + rv.version)) + '？',
                  detail: '恢复后当前版本内容会被替换为该历史版本。',
                  confirmText: '恢复此版本'
                });
                if (!ok || !sameAccountSession(writeAccount)) return;
                try {
                  await API.fs.revertRevision({ _expectedSessionGeneration: writeAccount.sessionGeneration, fid: fidStr, version: rv.version });
                  if (!sameAccountSession(writeAccount)) return;
                  toast('ok', '已恢复到所选历史版本');
                  invalidateDirCache(state.fid);
                  infoDetailCache.delete(fidStr);
                  reloadCurrent();
                  revLoaded = false;
                  revBox.hidden = true;
                  revChevron.textContent = '展开';
                } catch (err) {
                  reportError(err, '恢复历史版本失败');
                }
              });
              row.appendChild(rb);
            }
            revBox.appendChild(row);
          });
          if (list.length && res.hasMore) more('更多历史版本', page + 1);
        } catch (err) {
          if (!revBox.isConnected || state.inspectorFid !== fidStr) return;
          note.remove();
          var e2 = API.normalizeError(err, '读取历史版本失败');
          more((e2.message || '读取失败') + ' · 重试', page);
        } finally { revBusy = false; }
      }
      revSec.appendChild(revBtn);
      revSec.appendChild(revBox);
      body.appendChild(revSec);
    }

    // 后台自动补齐文件夹真实大小 + 完整元信息（fs.info），同 fid 重复渲染不取消在途请求且绝不污染原列表项的 dir 类型
    if (isDir && API.has('fs', 'dirDetail') && !item._dirDetailPending) {
      var curDir = dirDetailCache.get(fidStr);
      if (!curDir) {
        item._dirDetailPending = true;
        var dirSeq = ++inspectorSeq;
        fetchDirDetail(fidStr).then(function (d) {
          item._dirDetailPending = false;
          if (!state.inspectorOpen || state.inspectorFid !== fidStr) return;
          if (d) {
            renderInspector(item);
            if (!d.finished) {
              setTimeout(function () {
                if (dirSeq !== inspectorSeq || !state.inspectorOpen || state.inspectorFid !== fidStr) return;
                fetchDirDetail(fidStr, { force: true }).then(function (d2) {
                  if (!state.inspectorOpen || state.inspectorFid !== fidStr) return;
                  if (d2) renderInspector(item);
                });
              }, 1200);
            }
          }
        }).catch(function () { item._dirDetailPending = false; });
      }
    }
    if (!infoDetailCache.has(fidStr) && !infoDetailPending.has(fidStr) && API.has('fs', 'info')) {
      infoDetailPending.add(fidStr);
      var infoListSeq = ctx.getListSeq();
      var infoAccount = state.account;
      API.fs.info(fidStr).then(function (full) {
        infoDetailPending.delete(fidStr);
        if (!sameAccountSession(infoAccount)) return;
        if (full && typeof full === 'object') {
          var safeFields = pickSafeInfoFields(item, full);
          infoDetailCache.set(fidStr, safeFields);
          trimMapLimit(infoDetailCache, 500);
          if (infoListSeq === ctx.getListSeq() && state.inspectorOpen && state.inspectorFid === fidStr) {
            renderInspector(item);
          }
        }
      }).catch(function () { infoDetailPending.delete(fidStr); });
    }
  }


  function clearDirPrefetchQueue() { dirPrefetchQueue.length = 0; }
  function resetDetailFailures() { detailServiceFailures = 0; infoDetailCache.clear(); infoDetailPending.clear(); }
  function bumpInspectorSeq() { inspectorSeq += 1; }

  return {
    formatFullPath: formatFullPath,
    applyRuntimeTuning: applyRuntimeTuning,
    folderRetryDelay: folderRetryDelay,
    fetchDirDetail: fetchDirDetail,
    drainFolderPrefetch: drainFolderPrefetch,
    prefetchFolderSizes: prefetchFolderSizes,
    setInspectorOpen: setInspectorOpen,
    renderInspector: renderInspector,
    clearDirPrefetchQueue: clearDirPrefetchQueue,
    resetDetailFailures: resetDetailFailures,
    bumpInspectorSeq: bumpInspectorSeq
  };
};
