'use strict';

window.QDLCoreModules = window.QDLCoreModules || {};
window.QDLCoreModules.fileOps = function (ctx) {
  var $ = ctx.$, API = ctx.API, ROOT_FID = ctx.ROOT_FID,
    TASK_POLL_MAX = ctx.TASK_POLL_MAX, TASK_POLL_MS = ctx.TASK_POLL_MS,
    el = ctx.el, state = ctx.state, dirDetailCache = ctx.dirDetailCache,
    h = ctx.h, icon = ctx.icon, fmtSize = ctx.fmtSize,
    itemFilterKey = ctx.itemFilterKey, sanitizeDownloadSize = ctx.sanitizeDownloadSize,
    toast = ctx.toast, recordDiag = ctx.recordDiag, reportError = ctx.reportError,
    friendlyErrorMessage = ctx.friendlyErrorMessage,
    banner = ctx.banner, clearBanner = ctx.clearBanner,
    maybeOfferCouponBanner = ctx.maybeOfferCouponBanner,
    needsLoginState = ctx.needsLoginState, sameAccountSession = ctx.sameAccountSession,
    isArchiveItem = ctx.isArchiveItem, invalidateDirCache = ctx.invalidateDirCache,
    refreshQuota = ctx.refreshQuota, silentRefreshAccountAndQuota = ctx.silentRefreshAccountAndQuota,
    sortItemsLocally = ctx.sortItemsLocally, selectedItems = ctx.selectedItems,
    loadPage = ctx.loadPage, renderRows = ctx.renderRows, renderEmpty = ctx.renderEmpty,
    renderStatusBar = ctx.renderStatusBar, updateSelectAll = ctx.updateSelectAll,
    clearSelection = ctx.clearSelection, navigate = ctx.navigate,
    reloadCurrent = ctx.reloadCurrent, reloadCurrentAsync = ctx.reloadCurrentAsync,
    openOverlay = ctx.openOverlay, confirmDialog = ctx.confirmDialog,
    promptDialog = ctx.promptDialog, pickDirDialog = ctx.pickDirDialog,
    renderInspector = ctx.renderInspector, scheduleRecycleSync = ctx.scheduleRecycleSync,
    markPendingRecycleRefresh = ctx.markPendingRecycleRefresh,
    getListSeq = ctx.getListSeq, getSessionViewId = ctx.getSessionViewId,
    hasMutedHint = ctx.hasMutedHint, invalidateFileIndex = ctx.invalidateFileIndex,
    bumpListVersion = ctx.bumpListVersion, markPendingFilesRefresh = ctx.markPendingFilesRefresh,
    getOptional = function () { return ctx.getOptional.apply(null, arguments); },
    openArchiveModal = function () { return ctx.openArchiveModal.apply(null, arguments); },
    offerPreview = function () { return ctx.offerPreview.apply(null, arguments); },
    refreshTransfers = function () { return ctx.refreshTransfers.apply(null, arguments); },
    saveSettings = function () { return ctx.saveSettings.apply(null, arguments); },
    setView = function () { return ctx.setView.apply(null, arguments); };

  /* ================================================================== *
   * 文件操作
   * ================================================================== */

  var OPS = [
    { key: 'preview', title: '预览', icon: 'preview' },
    { key: 'unarchive', title: '云解压 / 浏览', icon: 'file-archive' },
    { key: 'download', title: '下载', icon: 'download' },
    { key: 'rename', title: '重命名', icon: 'rename' },
    { key: 'move', title: '移动到', icon: 'move' },
    { key: 'copy', title: '复制到', icon: 'copy' },
    { key: 'remove', title: '删除', icon: 'trash', danger: true }
  ];

  function currentDirName() {
    var c = state.crumbs[state.crumbs.length - 1];
    return c ? c.name : '全部文件';
  }

  function previewType(item) {
    if (!item || item.dir || !API.has('preview','open')) return '';
    var key = /\.(mp4|m4v|webm|mov|mkv|avi|flv|ts|wmv|rmvb|3gp|m2ts|mpe?g|mp3|wav|flac|ogg|oga|aac|m4a)$/i.test(item.name) ? 'mediaPlayback'
      : /\.(png|jpe?g|gif|webp|avif)$/i.test(item.name) ? 'imagePreview'
      : /\.(pdf|docx?|pptx?|xlsx?)$/i.test(item.name) ? 'documentPreview'
      : /\.(txt|log|md|csv|json|lrc|srt|vtt)$/i.test(item.name) ? 'textPreview' : '';
    return key;
  }
  function previewKey(item) {
    var key = previewType(item);
    return state.settings[key] ? key : '';
  }
  function previewLabel(item) { return previewKey(item) === 'mediaPlayback' ? '在线播放' : '预览'; }

  async function openItem(item, suggest) {
    if (!item) return;
    if (item.dir) { navigate(item.fid, item.name, item.pdirFid); return; }
    var sessionId = getSessionViewId();
    var key = previewKey(item);
    if (!key && suggest) {
      var type = previewType(item);
      if (type && (suggest === 'manual' || !hasMutedHint(type)) && API.has('settings', 'set') &&
          !(type === 'imagePreview' && item.size > 16 * 1024 * 1024)) {
        offerPreview(item, type);
        return;
      }
    }
    if (key) {
      var preview = await getOptional('preview', { API, recordDiag, h, icon, state, loadPage, previewKey, toast, openOverlay, downloadItems, fmtSize, memberLabel: function () { return state.account && state.account.memberLabel; } });
      if (preview && sessionId === getSessionViewId() && previewKey(item)) preview.open(item, key);
      return;
    }
    if (item.secret) {
      toast('info', '隐私空间文件暂不支持直接下载，请先在线预览或移出隐私空间后再下载');
      return;
    }
    downloadItems([item]);
  }

  /** 从当前视图中即时移除已删除/已移走的项目，让界面立即响应无需等待异步任务轮询结束。 */
  function removeItemsLocally(fids) {
    if (!Array.isArray(fids) || !fids.length) return 0;
    var drop = new Set(fids.map(function (id) { return String(id); }));
    var removed = 0;
    var next = [];
    for (var i = 0; i < state.items.length; i++) {
      var it = state.items[i];
      var key = it && it.fid !== undefined && it.fid !== null ? String(it.fid) : '';
      if (key && drop.has(key)) {
        delete state.itemMap[key];
        state.selected.delete(key);
        dirDetailCache.delete(key);
        removed += 1;
      } else {
        next.push(it);
      }
    }
    dirDetailCache.delete(String(state.fid));
    if (state.inspectorFid && drop.has(String(state.inspectorFid))) {
      state.inspectorFid = null;
    }
    if (!removed) return 0;
    state.items = next;
    invalidateFileIndex();
    if (typeof state.total === 'number' && state.total >= 0) {
      state.total = Math.max(0, state.total - removed);
    }
    bumpListVersion();
    renderRows(getListSeq(), true);
    if (!state.items.length && !state.hasMore) {
      renderEmpty(state.mode === 'search' ? '没有找到匹配的文件' : '此文件夹为空', false);
    }
    updateSelectAll();
    renderStatusBar();
    renderInspector();
    return removed;
  }

  function collectAcceptedTaskIds(accepted) {
    if (!accepted || typeof accepted !== 'object') return [];
    var raw = Array.isArray(accepted.taskIds) && accepted.taskIds.length
      ? accepted.taskIds
      : (accepted.taskId ? [accepted.taskId] : []);
    var seen = Object.create(null);
    var out = [];
    for (var i = 0; i < raw.length; i++) {
      var id = raw[i] !== undefined && raw[i] !== null ? String(raw[i]).trim() : '';
      if (id && !seen[id]) {
        seen[id] = true;
        out.push(id);
      }
    }
    return out;
  }

  function isPartialBatchResult(accepted) {
    if (!accepted || typeof accepted !== 'object') return false;
    if (accepted.partial === true || accepted.ok === false) return true;
    if (Array.isArray(accepted.failedIds) && accepted.failedIds.length > 0) return true;
    if (Array.isArray(accepted.unprocessedIds) && accepted.unprocessedIds.length > 0) return true;
    return false;
  }

  function describePartialBatch(actionLabel, accepted, totalCount) {
    var succeededCount = Array.isArray(accepted && accepted.succeededIds) ? accepted.succeededIds.length : 0;
    var failedCount = Array.isArray(accepted && accepted.failedIds) ? accepted.failedIds.length : 0;
    var unprocessedCount = Array.isArray(accepted && accepted.unprocessedIds) ? accepted.unprocessedIds.length : 0;
    var remaining = failedCount + unprocessedCount;
    if (!remaining && totalCount > succeededCount) remaining = totalCount - succeededCount;
    var detail = (accepted && accepted.error && accepted.error.message) ? String(accepted.error.message) : '';
    var parts = [actionLabel + '部分完成：成功 ' + succeededCount + ' 项'];
    if (failedCount > 0) parts.push('失败 ' + failedCount + ' 项');
    if (unprocessedCount > 0) parts.push('未处理 ' + unprocessedCount + ' 项');
    else if (failedCount === 0 && remaining > 0) parts.push('失败/未处理 ' + remaining + ' 项');
    return parts.join('，') + (detail ? ('（' + detail + '）') : '');
  }

  /** 目录分页加载：把一条异步任务受理结果轮询到结束，失效缓存并按需刷新当前目录。 */
  async function awaitTask(accepted, what, originFid, extraInvalidateFid, opts) {
    var srcFid = originFid !== undefined ? String(originFid) : String(state.fid);
    var accountSnap = state.account;
    var o = opts || {};
    var removedSet = (Array.isArray(o.removedFids) && o.removedFids.length)
      ? new Set(o.removedFids.map(function (id) { return String(id); }))
      : null;
    var expectedFid = o.expectedFid ? String(o.expectedFid) : '';
    var expectedName = o.expectedName ? String(o.expectedName) : '';
    var hasExpectedFolder = function () {
      if (expectedFid && state.itemMap[expectedFid]) return true;
      if (expectedName) {
        return state.items.some(function (it) { return it && it.dir && it.name === expectedName; });
      }
      return false;
    };
    var maybeRefresh = function (allowRetry) {
      if (!sameAccountSession(accountSnap)) return;
      invalidateDirCache(srcFid);
      dirDetailCache.delete(srcFid);
      if (extraInvalidateFid !== undefined && extraInvalidateFid !== null) {
        invalidateDirCache(String(extraInvalidateFid));
        dirDetailCache.delete(String(extraInvalidateFid));
      }
      var inTargetDir = state.view === 'files' && (state.mode === 'search' || String(state.fid) === srcFid);
      if (inTargetDir) {
        var refreshPromise = reloadCurrentAsync();
        // 云端删除/移动大文件夹偶发短暂最终一致性延迟：若刷新后仍出现已删 fid，1.2s 后静默再校对一次
        if (allowRetry && removedSet && removedSet.size) {
          setTimeout(function () {
            if (!sameAccountSession(accountSnap)) return;
            if (state.view !== 'files' || (state.mode !== 'search' && String(state.fid) !== srcFid)) return;
            var stillPresent = false;
            removedSet.forEach(function (fid) {
              if (state.itemMap[fid]) stillPresent = true;
            });
            if (stillPresent) {
              invalidateDirCache(srcFid);
              loadPage({ reset: true, silent: true, preserveSelection: true });
            }
          }, 1200);
        }
        // 新建文件夹偶发短暂云端最终一致性延迟：若首刷未包含新建目录，按退避静默校对直到出现或达到上限
        if (allowRetry && (expectedFid || expectedName)) {
          Promise.resolve(refreshPromise).catch(function () {}).then(async function () {
            if (!sameAccountSession(accountSnap)) return;
            if (state.view !== 'files' || state.mode !== 'browse' || String(state.fid) !== srcFid) return;
            if (hasExpectedFolder()) return;
            var delays = [650, 1400, 2600];
            for (var r = 0; r < delays.length; r++) {
              await sleep(delays[r]);
              if (!sameAccountSession(accountSnap)) return;
              if (state.view !== 'files' || state.mode !== 'browse' || String(state.fid) !== srcFid) return;
              if (hasExpectedFolder()) return;
              invalidateDirCache(srcFid);
              dirDetailCache.delete(srcFid);
              try {
                await loadPage({ reset: true, silent: true, preserveSelection: true });
              } catch (_) {
                return;
              }
              if (hasExpectedFolder()) return;
            }
          });
        }
      } else {
        markPendingFilesRefresh();
      }
      if (what === '删除' || what === '复制') {
        silentRefreshAccountAndQuota({ force: true });
      }
      if (what === '删除') {
        scheduleRecycleSync(allowRetry ? 1500 : 0, accountSnap);
      }
    };
    var isPartial = !!(o.partial || isPartialBatchResult(accepted));
    if (!accepted) { setTimeout(function () { maybeRefresh(true); }, 700); return; }
    if (accepted.done === true && !isPartial) { setTimeout(function () { maybeRefresh(true); }, 260); return; }
    var pendingIds = collectAcceptedTaskIds(accepted);
    if (!pendingIds.length) { setTimeout(function () { maybeRefresh(true); }, isPartial ? 260 : 900); return; }
    for (var i = 0; i < TASK_POLL_MAX; i++) {
      await sleep(TASK_POLL_MS);
      if (!sameAccountSession(accountSnap)) return;
      try {
        var query = { taskIds: pendingIds };
        if (accountSnap && accountSnap.sessionGeneration != null) {
          query._expectedSessionGeneration = accountSnap.sessionGeneration;
        }
        var arr = await API.fs.taskStatus(query);
        var entries = Array.isArray(arr) ? arr : (arr ? [arr] : []);
        for (var j = 0; j < entries.length; j++) {
          var st = entries[j];
          if (st && (st.failed === true || st.status === 3)) {
            if (o && typeof o.onFailed === 'function') o.onFailed(st);
            reportError({ code: 'TASK_FAILED', message: st.message || ((what || '任务') + '执行失败') });
            maybeRefresh(false);
            return;
          }
        }
        var doneById = Object.create(null);
        var hasNamedEntry = false;
        for (var k = 0; k < entries.length; k++) {
          var entry = entries[k];
          var eid = entry && entry.taskId !== undefined && entry.taskId !== null ? String(entry.taskId) : '';
          if (eid) hasNamedEntry = true;
          if (entry && entry.done === true && eid) doneById[eid] = true;
        }
        if (!hasNamedEntry && entries.length >= pendingIds.length && entries.every(function (e) { return e && e.done === true; })) {
          pendingIds = [];
        } else {
          pendingIds = pendingIds.filter(function (id) { return !doneById[id]; });
        }
        if (!pendingIds.length) {
          maybeRefresh(true);
          if (what && !isPartial) toast('ok', what + '完成');
          return;
        }
      } catch (err) {
        reportError(err, '任务状态查询失败，尚未确认操作完成');
        maybeRefresh(false);
        return;
      }
    }
    toast('warn', '尚未确认任务完成，请刷新后检查结果');
    maybeRefresh(false);
  }

  function sleep(ms) { return new Promise(function (r) { setTimeout(r, ms); }); }

  function ensureLoggedInForWrite(actionName) {
    if (!API.injected) { toast('warn', '未注入桥接层，无法' + actionName); return false; }
    if (needsLoginState()) {
      toast('warn', state.expired ? '登录状态已失效，请重新登录后再' + actionName : '请先登录夸克账号后再' + actionName);
      return false;
    }
    return true;
  }

  var FOLDER_DOWNLOAD_CONFIRM_THRESHOLD = 200;
  var folderDownloadScanning = false;
  var activeFolderScan = null;

  /** Add pages and children as requests finish, including when only one root was selected. */
  async function collectDownloadEntries(items, signal, account, onProgress) {
    var entries = [];
    var queue = [];
    var seenDirs = new Set();
    var seenRootNames = new Set();
    var scannedDirs = 0;
    var failedDirs = 0;

    function addFolder(item, parent) {
      var fid = String(item.fid);
      if (seenDirs.has(fid)) return;
      seenDirs.add(fid);
      var name = String(item.name || '未命名文件夹').trim() || '未命名文件夹';
      if (!parent.length) {
        var base = name;
        var suffix = 2;
        while (seenRootNames.has(name)) name = base + ' (' + suffix++ + ')';
        seenRootNames.add(name);
      }
      queue.push({ fid: fid, relDir: parent.concat(name), page: 1, pages: new Set(), files: new Set() });
    }

    items.filter(function (item) { return item && item.fid; }).forEach(function (item) {
      if (item.dir) addFolder(item, []);
      else entries.push({
        fid: String(item.fid),
        name: item.name || String(item.fid),
        size: sanitizeDownloadSize(item),
        relDir: []
      });
    });

    return new Promise(function (resolve, reject) {
      var active = 0;
      var failure = null;
      var head = 0;
      var reportedAt = 0;
      function canceled() { return signal.aborted || !sameAccountSession(account); }
      function finish() {
        signal.removeEventListener('abort', finish);
        if (failure && !canceled()) reject(failure);
        else resolve({ entries: entries, scannedDirs: scannedDirs, failedDirs: failedDirs, canceled: canceled() });
      }
      signal.addEventListener('abort', finish, { once: true });
      async function readPage(job) {
        if (job.page === 1) scannedDirs += 1;
        try {
          var response = await API.fs.list({ pdirFid: job.fid, page: job.page, size: 100 });
          if (canceled() || failure) return;
          var list = response && response.list;
          if (!Array.isArray(list)) { failedDirs += 1; return; }
          var fingerprint = JSON.stringify(list.map(function (item) { return item && item.fid; }));
          if (job.pages.has(fingerprint) || (!list.length && response.hasMore)) {
            failedDirs += 1;
            return;
          }
          if (response.hasMore) job.pages.add(fingerprint);
          list.forEach(function (item) {
            if (!item || !item.fid) return;
            var fid = String(item.fid);
            if (item.dir) addFolder(item, job.relDir);
            else if (!job.files.has(fid)) {
              job.files.add(fid);
              entries.push({
                fid: fid,
                name: item.name || fid,
                size: sanitizeDownloadSize(item),
                relDir: job.relDir
              });
            }
          });
          if (response.hasMore && list.length) {
            job.page += 1;
            queue.push(job);
          }
          if (Date.now() - reportedAt >= 250) {
            reportedAt = Date.now();
            onProgress(scannedDirs, entries.length);
          }
        } catch (err) {
          if (canceled()) return;
          if (API.isNeedLogin(err)) failure = err;
          else failedDirs += 1;
        }
      }
      function feed() {
        while (!failure && !canceled() && active < 4 && head < queue.length) {
          var job = queue[head];
          queue[head++] = null;
          active += 1;
          readPage(job).finally(function () { active -= 1; feed(); });
        }
        if (head >= 1024) {
          queue = queue.slice(head);
          head = 0;
        }
        if (!active) finish();
      }
      feed();
    });
  }

  function extractQuarkShareLinks(rawText) {
    var text = String(rawText || '').slice(0, 16384);
    var re = /pan\.quark\.cn\/s\/([A-Za-z0-9_-]{6,64})/gi;
    var hits = [];
    var m;
    while ((m = re.exec(text)) !== null) {
      hits.push({ start: m.index, end: m.index + m[0].length, pwdId: m[1] });
    }
    var byId = Object.create(null);
    var out = [];
    var pickPwdFromQuery = function (tail) {
      var seg = tail.split(/[\s"'()>\]]|[，。！]/)[0] || '';
      var qm = seg.match(/[?&]pwd=([A-Za-z0-9]{4})(?![A-Za-z0-9])/i);
      return qm ? qm[1] : '';
    };
    var pickPwdFromText = function (slice) {
      var km = String(slice || '').match(/(?:提取码|访问码|密码|pwd|码)[\s:：=为是【\[（(]*([A-Za-z0-9]{4})(?![A-Za-z0-9])/i);
      return km ? km[1] : '';
    };
    for (var i = 0; i < hits.length; i++) {
      var h0 = hits[i];
      var nextStart = (i + 1 < hits.length) ? hits[i + 1].start : text.length;
      var tail = text.slice(h0.end);
      var afterSlice = text.slice(h0.end, Math.min(nextStart, h0.end + 160));
      var passcode = pickPwdFromQuery(tail) || pickPwdFromText(afterSlice);
      if (!passcode && hits.length === 1 && h0.start > 0) {
        passcode = pickPwdFromText(text.slice(Math.max(0, h0.start - 64), h0.start));
      }
      var key = h0.pwdId;
      if (byId[key]) {
        if (!byId[key].passcode && passcode) byId[key].passcode = passcode;
        continue;
      }
      var entry = {
        pwdId: h0.pwdId,
        passcode: passcode || '',
        url: 'https://pan.quark.cn/s/' + h0.pwdId
      };
      byId[key] = entry;
      out.push(entry);
    }
    return out;
  }

  async function downloadItems(items, opts) {
    var o = opts || {};
    if (!ensureLoggedInForWrite('下载')) return;
    var selected = (items || []).filter(Boolean);
    if (!selected.length) { toast('warn', '请先选择要下载的项目'); return; }
    if (selected.some(function (it) { return !!it.secret; })) {
      selected = selected.filter(function (it) { return !it.secret; });
      if (!selected.length) {
        toast('info', '隐私空间文件暂不支持直接下载，请先在线预览或移出隐私空间后再下载');
        return;
      }
      toast('warn', '已跳过隐私空间文件（请先移出隐私空间后再下载）');
    }
    var account = state.account;
    var hasDirs = selected.some(function (item) { return !!item.dir; });
    if (hasDirs && folderDownloadScanning) {
      toast('info', '正在处理已选文件夹，请稍候');
      return;
    }
    if (hasDirs) folderDownloadScanning = true;
    var queued = 0;
    try {
      var dir = state.settings.downloadDir;
      if (o.pickDir || state.settings.askDownloadDir || !dir) {
        var hadDefault = !!dir;
        try { dir = await API.dialog.saveDir(dir || undefined); }
        catch (err) { reportError(err, '选择下载目录失败'); return; }
        if (!dir) { toast('warn', '未选择下载目录，已取消下载'); return; }
        if (!hadDefault && !(await saveSettings({ downloadDir: dir }))) return;
      }
      if (!sameAccountSession(account)) return;

      var entries;
      if (hasDirs) {
        var scan = new AbortController();
        activeFolderScan = scan;
        banner('folder-download-scan', 'info', '正在扫描文件夹', [
          { label: '取消扫描', onClick: function () { scan.abort(); clearBanner('folder-download-scan'); } }
        ]);
        var collected;
        try {
          collected = await collectDownloadEntries(selected, scan.signal, account, function (dirs, files) {
            var label = el.banners.querySelector('[data-banner="folder-download-scan"] .banner-text');
            if (label) label.textContent = '正在扫描 · ' + dirs + ' 个目录 · 已找到 ' + files + ' 个文件';
          });
        } catch (err) { reportError(err, '扫描文件夹内容失败'); return; }
        finally {
          activeFolderScan = null;
          clearBanner('folder-download-scan');
        }
        if (collected.canceled) { toast('info', '已停止扫描'); return; }
        entries = collected.entries;
        if (!entries.length) {
          toast('warn', collected.failedDirs ? '文件夹读取失败，请重试' : '所选文件夹内没有可下载的文件');
          return;
        }
        if (entries.length > FOLDER_DOWNLOAD_CONFIRM_THRESHOLD || collected.failedDirs) {
          var confirmed = await confirmDialog({
            title: collected.failedDirs ? '部分文件夹未能完整读取' : '确认批量下载文件夹',
            message: '已找到 ' + entries.length + ' 个文件，扫描了 ' + collected.scannedDirs + ' 个目录。',
            detail: collected.failedDirs
              ? collected.failedDirs + ' 个目录未能完整读取。可以下载已找到的文件，或取消后重试。'
              : '确认后将全部加入下载队列并保留目录结构。',
            confirmText: '下载 ' + entries.length + ' 个文件'
          });
          if (!confirmed) return;
        }
      } else {
        entries = selected.map(function (file) {
          return {
            fid: file.fid,
            name: file.name,
            size: sanitizeDownloadSize(file),
            relDir: []
          };
        });
      }

      // Keep IPC requests below the Web request-body budget while allowing any number of files.
      var allQueuedIds = [];
      for (var start = 0; start < entries.length;) {
        if (!sameAccountSession(account)) break;
        var payload = { fids: [], localDir: dir, names: [], sizes: [] };
        if (account.sessionGeneration != null) payload._expectedSessionGeneration = account.sessionGeneration;
        if (state.settings.downloadChannel === 'fast') payload.sendToSelf = true;
        var relDirs = [];
        var estimatedBytes = 0;
        do {
          var file = entries[start++];
          payload.fids.push(file.fid);
          payload.names.push(file.name);
          payload.sizes.push(typeof file.size === 'number' ? file.size : null);
          relDirs.push(file.relDir);
          estimatedBytes += 3 * JSON.stringify(file).length;
        } while (start < entries.length && payload.fids.length < 2000 && estimatedBytes < 512 * 1024);
        if (relDirs.some(function (segments) { return segments.length; })) payload.relDirs = relDirs;
        var ids = await API.transfer.download(payload);
        if (Array.isArray(ids)) {
          for (var iq = 0; iq < ids.length; iq++) allQueuedIds.push(String(ids[iq]));
        }
        queued += Array.isArray(ids) ? ids.length : payload.fids.length;
      }
      if (queued) {
        var maxDownloadSz = 0;
        for (var ei = 0; ei < entries.length; ei++) {
          var esz = Number(entries[ei] && entries[ei].size);
          if (esz > maxDownloadSz) maxDownloadSz = esz;
        }
        maybeOfferCouponBanner(maxDownloadSz, allQueuedIds);
        toast(queued === entries.length ? 'ok' : 'warn', '已将 ' + queued + ' 个文件加入下载队列'
          + (queued < entries.length ? '，其余文件尚未入队' : ''));
      }
    } catch (err) {
      if (queued) toast('warn', '已有 ' + queued + ' 个文件加入下载队列');
      reportError(err, '下载失败');
    } finally {
      if (hasDirs) folderDownloadScanning = false;
      if (queued) refreshTransfers();
    }
  }

  function formatSkippedSummary(res) {
    var skippedCount = res && typeof res.skippedCount === 'number' ? res.skippedCount : 0;
    if (skippedCount <= 0) return '';
    var specials = Number(res && res.skippedSpecialCount) || 0;
    var readErrs = Number(res && res.skippedReadErrorCount) || 0;
    var names = Array.isArray(res && res.skippedItems)
      ? res.skippedItems.slice(0, 3).map(function (x) { return x && x.name ? String(x.name) : ''; }).filter(Boolean)
      : [];
    var parts = [];
    if (readErrs > 0) parts.push(readErrs + ' 个无法读取');
    if (specials > 0) parts.push(specials + ' 个符号链接/特殊项');
    var detail = parts.length ? ('（含 ' + parts.join('、') + '）') : '个无法读取或不支持的项目（如符号链接、无权限文件）';
    var sampleSuffix = names.length ? ('：' + names.join('、') + (skippedCount > names.length ? ' 等' : '')) : '';
    return parts.length
      ? ('已跳过 ' + skippedCount + ' 项' + detail + sampleSuffix)
      : ('已跳过 ' + skippedCount + ' ' + detail);
  }

  function discardStagedUpload(paths) {
    var web = window.__QDL_WEB_BRIDGE__;
    if (web && web.discardUpload) web.discardUpload(paths);
  }

  async function doUploadPaths(paths, opts) {
    if (!paths || !paths.length) return;
    var o = opts || {};
    var account = o.account || state.account;
    if (!sameAccountSession(account) ||
        (o.targetGeneration != null && o.targetGeneration !== account.sessionGeneration)) {
      discardStagedUpload(paths);
      toast('warn', '账号已切换，已取消上传，请重新选择文件');
      return;
    }
    if (!ensureLoggedInForWrite('上传')) { discardStagedUpload(paths); return; }
    var originFid = o.targetFid ? String(o.targetFid) : state.fid;
    var originName = o.targetName ? String(o.targetName) : currentDirName();
    if (!o.targetFid && state.mode === 'search') {
      discardStagedUpload(paths);
      toast('warn', '搜索状态下请先返回浏览目录再上传');
      return;
    }
    var prepToast = null;
    var prepShowTimer = null;
    var prepPollTimer = null;
    function pollUploadPrep() {
      if (!API.transfer || typeof API.transfer.activity !== 'function') return;
      API.transfer.activity().then(function (act) {
        var prep = act && act.uploadPrep;
        if (!prepToast || !prep || !prep.active) return;
        if (prep.phase === 'mkdir' && prep.totalDirs > 0) {
          prepToast.update(
            '正在准备云端目录 ' + prep.doneDirs + '/' + prep.totalDirs +
            (prep.totalFiles > 0 ? '（共 ' + prep.totalFiles + ' 个文件）…' : '…')
          );
        } else if (prep.phase === 'scanning') {
          prepToast.update(
            (prep.totalFiles > 0 || prep.totalDirs > 0)
              ? ('正在扫描本地文件：已发现 ' + prep.totalFiles + ' 个文件' + (prep.totalDirs > 0 ? ('、' + prep.totalDirs + ' 个文件夹') : '') + '…')
              : '正在扫描本地文件与目录结构…'
          );
        }
      }).catch(function () {});
    }
    prepShowTimer = setTimeout(function () {
      prepToast = toast('info', '正在扫描并准备上传目录…', 300000, { dedup: false });
      pollUploadPrep();
      prepPollTimer = setInterval(pollUploadPrep, 500);
    }, 200);
    try {
      var payload = { localPaths: paths, pdirFid: originFid, detailed: true };
      if (account.sessionGeneration != null) payload._expectedSessionGeneration = account.sessionGeneration;
      var res = await API.transfer.upload(payload);
      if (!sameAccountSession(account)) return;
      invalidateDirCache(originFid);
      var isObj = res && !Array.isArray(res) && typeof res === 'object';
      var taskIds = Array.isArray(res) ? res : (Array.isArray(res && res.taskIds) ? res.taskIds : []);
      var fileCount = isObj && typeof res.fileCount === 'number' ? res.fileCount : (Array.isArray(res) ? taskIds.length : paths.length);
      var totalDirs = isObj && typeof res.totalDirs === 'number' ? res.totalDirs : 0;
      var createdDirs = isObj && typeof res.createdDirs === 'number' ? res.createdDirs : totalDirs;
      var skipText = isObj ? formatSkippedSummary(res) : '';
      var failedCount = isObj && typeof res.failedCount === 'number' ? res.failedCount : 0;
      var isPartialUpload = isObj && (res.partial === true || failedCount > 0 || res.ok === false);
      var partialErrMsg = (isObj && res.error)
        ? friendlyErrorMessage(API.normalizeError(res.error, '部分文件或目录处理失败'), '部分文件或目录处理失败')
        : '';
      if (isPartialUpload) {
        if (fileCount > 0 || createdDirs > 0) {
          var lead = fileCount > 0
            ? ('已有 ' + fileCount + ' 个文件加入上传队列')
            : ('已创建 ' + createdDirs + ' 个云端文件夹');
          var failDesc = failedCount > 0
            ? ('，另有 ' + failedCount + ' 个文件未入队（失败）')
            : '，但后续文件或目录处理失败';
          var detail = partialErrMsg ? ('：' + partialErrMsg) : '';
          toast('warn', lead + failDesc + detail + '。已入队任务会继续上传，请勿整批重复上传整个文件夹。');
          if (skipText) toast('warn', skipText);
          if (fileCount > 0) {
            refreshTransfers();
            setView('transfers');
          } else if (state.view === 'files' && state.fid === originFid) {
            reloadCurrent();
          }
        } else {
          var failMsg = '上传失败' + (failedCount > 0 ? ('：' + failedCount + ' 个文件未能入队') : '') +
            (partialErrMsg ? ('（' + partialErrMsg + '）') : '');
          toast('error', failMsg);
          if (skipText) toast('warn', skipText);
        }
      } else if (fileCount > 0) {
        var msg = totalDirs > 0
          ? ('已加入上传队列：' + fileCount + ' 个文件（' + totalDirs + ' 个文件夹），上传到「' + originName + '」')
          : ('已加入上传队列：' + fileCount + ' 个文件，上传到「' + originName + '」');
        toast('ok', msg);
        if (skipText) toast('warn', skipText);
        refreshTransfers();
        setView('transfers');
      } else if (totalDirs > 0) {
        if (createdDirs > 0 && createdDirs === totalDirs) {
          toast('ok', '已在「' + originName + '」创建 ' + createdDirs + ' 个空文件夹');
        } else if (createdDirs > 0) {
          toast('ok', '已在「' + originName + '」处理 ' + totalDirs + ' 个文件夹（新建 ' + createdDirs + ' 个，其余已存在）');
        } else {
          toast('info', '「' + originName + '」下目标文件夹均已存在，无新文件需要上传');
        }
        if (skipText) toast('warn', skipText);
        if (state.view === 'files' && state.fid === originFid) reloadCurrent();
      } else if (skipText) {
        toast('warn', '所选项目均为空或无法读取：' + skipText);
      } else {
        toast('info', '所选目录为空，没有需要上传的文件');
      }
    } catch (err) {
      // Only discard on a definite rejection. The host also checks queue references.
      if (err && (err.code === 'ABORTED' || err.code === 'NEED_LOGIN')) discardStagedUpload(paths);
      if (!sameAccountSession(account)) return;
      var ne = API.normalizeError(err, '上传失败');
      var partial = Number(ne.enqueuedCount || (ne.details && ne.details.enqueuedCount)) || 0;
      if (partial > 0) {
        invalidateDirCache(originFid);
        refreshTransfers();
        toast('warn', '已有 ' + partial + ' 个文件加入上传队列，后续处理失败：' + friendlyErrorMessage(ne, '请勿整批重复上传'));
      } else {
        reportError(err, '上传失败');
      }
    } finally {
      if (prepShowTimer) clearTimeout(prepShowTimer);
      if (prepPollTimer) clearInterval(prepPollTimer);
      if (prepToast) prepToast.dismiss();
    }
  }

  async function onUploadClick() {
    if (!ensureLoggedInForWrite('上传')) return;
    if (state.mode === 'search') {
      toast('warn', '搜索状态下请先返回浏览目录再上传');
      return;
    }
    var targetFid = state.fid;
    var targetName = currentDirName();
    try {
      var account = state.account;
      var paths = await API.dialog.pickFiles();
      if (!paths || !paths.length) return;
      await doUploadPaths(paths, { account: account, targetFid: targetFid, targetName: targetName });
    } catch (err) {
      if (err && err.code === 'ABORTED') {
        toast('info', err.message || '已取消上传');
      } else {
        reportError(err, '选择文件失败');
      }
    }
  }

  async function onUploadDirClick() {
    if (!ensureLoggedInForWrite('上传')) return;
    if (state.mode === 'search') {
      toast('warn', '搜索状态下请先返回浏览目录再上传');
      return;
    }
    var targetFid = state.fid;
    var targetName = currentDirName();
    try {
      var account = state.account;
      var paths = await API.dialog.pickDirs({ purpose: 'upload' });
      if (!paths || !paths.length) return;
      await doUploadPaths(paths, { account: account, targetFid: targetFid, targetName: targetName });
    } catch (err) {
      if (err && err.code === 'ABORTED') {
        toast('info', err.message || '已取消上传');
      } else {
        reportError(err, '选择文件夹失败');
      }
    }
  }

  async function onMkdirClick() {
    var writeAccount = state.account;
    if (!ensureLoggedInForWrite('新建文件夹')) return;
    if (state.mode === 'search') { toast('warn', '搜索状态下不能新建文件夹，请先返回浏览目录'); return; }
    var originFid = state.fid;
    var name = await promptDialog({
      title: '新建文件夹',
      message: '将在「' + currentDirName() + '」下创建文件夹。',
      placeholder: '请输入文件夹名称',
      confirmText: '创建',
      icon: 'folder-plus',
      validate: validateName
    });
    if (name === null || !sameAccountSession(writeAccount)) return;
    try {
      var accepted = await API.fs.mkdir({ _expectedSessionGeneration: writeAccount.sessionGeneration, pdirFid: originFid, name: name });
      if (!sameAccountSession(writeAccount)) return;
      invalidateDirCache(originFid);
      toast('ok', '已提交创建「' + name + '」');
      awaitTask(accepted, '创建文件夹', originFid, undefined, {
        expectedFid: accepted && accepted.fid ? String(accepted.fid) : '',
        expectedName: name
      });
    } catch (err) {
      reportError(err, '新建文件夹失败');
    }
  }

  function validateName(name) {
    if (/[\\/:*?"<>|]/.test(name)) return '名称不能包含 \\ / : * ? " < > | 等字符';
    if (name.length > 255) return '名称过长';
    if (name === '.' || name === '..') return '名称无效';
    return null;
  }

  async function onRename(item) {
    var writeAccount = state.account;
    if (!item || !ensureLoggedInForWrite('重命名')) return;
    var originFid = state.fid;
    var session = getSessionViewId();
    var name = await promptDialog({
      title: '重命名',
      message: '原名称：' + item.name,
      value: item.name,
      selectAll: !!item.dir,
      confirmText: '保存',
      icon: 'rename',
      validate: validateName
    });
    if (session !== getSessionViewId() || name === null || name === item.name) return;
    var prevName = item.name;
    var prevExt = item.ext;
    try {
      var accepted = await API.fs.rename({ _expectedSessionGeneration: writeAccount.sessionGeneration, fid: item.fid, name: name });
      if (!sameAccountSession(writeAccount)) return;
      if (session !== getSessionViewId()) return;
      item.name = name;
      if (!item.dir) {
        var dot = name.lastIndexOf('.');
        item.ext = (dot > 0 && dot < name.length - 1) ? name.slice(dot + 1).toLowerCase() : '';
      }
      invalidateDirCache(originFid);
      if (item.pdirFid) invalidateDirCache(item.pdirFid);
      if (state.sortBy && state.sortBy.indexOf('file_name') >= 0) {
        sortItemsLocally(state.items);
      }
      invalidateFileIndex();
      if (state.filter !== 'all' && itemFilterKey(item) !== state.filter) {
        state.selected.delete(String(item.fid));
      }
      bumpListVersion();
      if (String(state.fid) === String(originFid)) {
        renderRows(getListSeq(), true);
        updateSelectAll();
        renderStatusBar();
      }
      if (state.inspectorOpen && state.inspectorFid === String(item.fid)) renderInspector();
      toast('ok', '已重命名为「' + name + '」');
      if (collectAcceptedTaskIds(accepted).length && accepted.done !== true) {
        awaitTask(accepted, '重命名', originFid, undefined, {
          onFailed: function () {
            if (session !== getSessionViewId() || item.name !== name) return;
            item.name = prevName;
            item.ext = prevExt;
            invalidateFileIndex();
            invalidateDirCache(originFid);
            if (String(state.fid) === String(originFid)) reloadCurrent();
          }
        });
      }
    } catch (err) {
      if (session === getSessionViewId()) reportError(err, '重命名失败');
    }
  }

  async function doTransferOp(kind, items) {
    var writeAccount = state.account;
    if (!ensureLoggedInForWrite(kind === 'move' ? '移动' : '复制')) return;
    var list = (items || []).filter(Boolean);
    if (!list.length) return;
    var originFid = state.fid;
    var isMove = kind === 'move';
    var exclude = list.filter(function (i) { return i.dir; }).map(function (i) { return String(i.fid); });
    var targetFid = await pickDirDialog({
      title: isMove ? '选择移动到的目录' : '选择复制到的目录',
      confirmText: isMove ? '移动到此处' : '复制到此处',
      excludeFids: exclude
    });
    if (!sameAccountSession(writeAccount) || targetFid === null || targetFid === undefined) return;
    if (isMove) {
      var sameDir = list.every(function (i) {
        var parentFid = (i && i.pdirFid !== undefined && i.pdirFid !== null && String(i.pdirFid) !== '')
          ? String(i.pdirFid)
          : (state.mode === 'browse' ? String(state.fid) : '');
        return parentFid !== '' && parentFid === String(targetFid);
      });
      if (sameDir) {
        toast('warn', '目标目录与当前目录相同，无需移动');
        return;
      }
    }
    var targetName = await dirNameOf(targetFid);
    if (!sameAccountSession(writeAccount)) return;
    var ok = await confirmDialog({
      title: isMove ? '确认移动' : '确认复制',
      message: (isMove ? '将移动 ' : '将复制 ') + list.length + ' 个项目到「' + targetName + '」',
      detail: isMove
        ? '移动后原位置将不再显示这些项目。'
        : '复制会在目标目录生成副本，可能占用额外容量。',
      confirmText: isMove ? '移动' : '复制',
      list: list.map(function (i) { return i.name + (i.dir ? '（文件夹）' : ''); })
    });
    if (!ok || !sameAccountSession(writeAccount)) return;
    try {
      var fids = list.map(function (i) { return i.fid; });
      var accepted = isMove
        ? await API.fs.move({ _expectedSessionGeneration: writeAccount.sessionGeneration, fids: fids, toFid: targetFid })
        : await API.fs.copy({ _expectedSessionGeneration: writeAccount.sessionGeneration, fids: fids, toFid: targetFid });
      if (!sameAccountSession(writeAccount)) return;
      invalidateDirCache(originFid);
      invalidateDirCache(targetFid);
      var partial = isPartialBatchResult(accepted);
      var effectiveFids = partial
        ? (Array.isArray(accepted.succeededIds) ? accepted.succeededIds.map(String) : [])
        : fids;
      if (partial) {
        toast('warn', describePartialBatch(isMove ? '移动' : '复制', accepted, list.length));
      } else {
        toast('ok', '已提交' + (isMove ? '移动' : '复制') + '：' + list.length + ' 个项目');
        clearSelection();
      }
      if (isMove && state.mode === 'browse' && String(originFid) === String(state.fid) && String(targetFid) !== String(originFid)) {
        removeItemsLocally(effectiveFids);
      } else if (partial && effectiveFids.length) {
        effectiveFids.forEach(function (id) { state.selected.delete(String(id)); });
        updateSelectAll();
        renderStatusBar();
      }
      awaitTask(accepted, isMove ? '移动' : '复制', originFid, targetFid, isMove ? { removedFids: effectiveFids, partial: partial } : { partial: partial });
      refreshQuota();
    } catch (err) {
      reportError(err, isMove ? '移动失败' : '复制失败');
    }
  }

  async function dirNameOf(fid) {
    var found = state.crumbs.filter(function (c) { return String(c.fid) === String(fid); })[0];
    if (found) return found.name;
    if (String(fid) === ROOT_FID) return '全部文件';
    try {
      var it = await API.fs.info(fid);
      if (it && it.name) return it.name;
    } catch (e) { /* 忽略 */ }
    return '所选目录';
  }

  async function doRemove(items, opts) {
    var writeAccount = state.account;
    if (!ensureLoggedInForWrite('删除')) return;
    var list = (items || []).filter(Boolean);
    if (!list.length) return;
    var originFid = state.fid;
    var o = opts || {};
    var folderCount = list.filter(function (i) { return i.dir; }).length;
    var ok = await confirmDialog({
      title: o.bulk ? '确认批量删除' : '确认删除',
      message: '即将删除 ' + list.length + ' 个项目' + (folderCount ? '（其中文件夹 ' + folderCount + ' 个）' : '') + '，删除后可在网盘回收站找回。',
      detail: '此操作不可在当前客户端撤销。',
      confirmText: '删除',
      danger: true,
      list: list.map(function (i) { return i.name + (i.dir ? '（文件夹）' : ''); })
    });
    if (!ok || !sameAccountSession(writeAccount)) return;
    try {
      var fids = list.map(function (i) { return i.fid; });
      var accepted = await API.fs.remove({ _expectedSessionGeneration: writeAccount.sessionGeneration, fids: fids });
      if (!sameAccountSession(writeAccount)) return;
      markPendingRecycleRefresh();
      invalidateDirCache(originFid);
      list.forEach(function (it) {
        if (it && it.pdirFid) invalidateDirCache(it.pdirFid);
        if (it && it.dir) invalidateDirCache(it.fid);
      });
      var partial = isPartialBatchResult(accepted);
      var effectiveFids = partial
        ? (Array.isArray(accepted.succeededIds) ? accepted.succeededIds.map(String) : [])
        : fids;
      if (!partial) clearSelection();
      removeItemsLocally(effectiveFids);
      if (partial) {
        toast('warn', describePartialBatch('删除', accepted, list.length));
      } else {
        toast('ok', (accepted && accepted.done === true ? '已删除：' : '已提交删除：') + list.length + ' 个项目');
      }
      awaitTask(accepted, '删除', originFid, null, { removedFids: effectiveFids, partial: partial });
      refreshQuota();
    } catch (err) {
      reportError(err, '删除失败');
    }
  }

  async function onBulk(action) {
    var items = selectedItems();
    if (action === 'clear') { clearSelection(); return; }
    if (!items.length) { toast('warn', '请先选择项目'); return; }
    if (action === 'download') return downloadItems(items);
    if (action === 'unarchive') {
      var arc = items.find(isArchiveItem);
      if (arc) return openArchiveModal(arc);
      toast('warn', '请选择一个压缩包文件进行云解压');
      return;
    }
    if (action === 'move') return doTransferOp('move', items);
    if (action === 'copy') return doTransferOp('copy', items);
    if (action === 'remove') return doRemove(items, { bulk: true });
  }


  return {
    OPS: OPS,
    currentDirName: currentDirName,
    previewType: previewType,
    previewKey: previewKey,
    previewLabel: previewLabel,
    openItem: openItem,
    awaitTask: awaitTask,
    removeItemsLocally: removeItemsLocally,
    collectAcceptedTaskIds: collectAcceptedTaskIds,
    isPartialBatchResult: isPartialBatchResult,
    describePartialBatch: describePartialBatch,
    sleep: sleep,
    ensureLoggedInForWrite: ensureLoggedInForWrite,
    extractQuarkShareLinks: extractQuarkShareLinks,
    downloadItems: downloadItems,
    onUploadClick: onUploadClick,
    onUploadDirClick: onUploadDirClick,
    doUploadPaths: doUploadPaths,
    discardStagedUpload: discardStagedUpload,
    onMkdirClick: onMkdirClick,
    validateName: validateName,
    onRename: onRename,
    doTransferOp: doTransferOp,
    dirNameOf: dirNameOf,
    doRemove: doRemove,
    onBulk: onBulk,
    abortFolderScan: function () { if (activeFolderScan) activeFolderScan.abort(); }
  };
};
