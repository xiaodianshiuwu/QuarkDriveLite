'use strict';

window.QDLCoreModules = window.QDLCoreModules || {};
window.QDLCoreModules.recycle = function (ctx) {
  var API = ctx.API, TASK_POLL_MAX = ctx.TASK_POLL_MAX, TASK_POLL_MS = ctx.TASK_POLL_MS,
    el = ctx.el, state = ctx.state, h = ctx.h, icon = ctx.icon, iconFor = ctx.iconFor,
    catClass = ctx.catClass, fmtSize = ctx.fmtSize, friendlyErrorMessage = ctx.friendlyErrorMessage,
    toast = ctx.toast, recordDiag = ctx.recordDiag, reportError = ctx.reportError,
    needsLoginState = ctx.needsLoginState, sameAccountSession = ctx.sameAccountSession,
    invalidateDirCache = ctx.invalidateDirCache,
    silentRefreshAccountAndQuota = ctx.silentRefreshAccountAndQuota,
    confirmDialog = function () { return ctx.confirmDialog.apply(null, arguments); },
    doQrLogin = function () { return ctx.doQrLogin.apply(null, arguments); },
    ensureLoggedInForWrite = function () { return ctx.ensureLoggedInForWrite.apply(null, arguments); },
    sleep = function () { return ctx.sleep.apply(null, arguments); },
    checkExpiry = function () { return ctx.checkExpiry.apply(null, arguments); };

  var recycleSeq = 0;
  var pendingRecycleRefresh = false;
  var pendingRecycleTimer = null;

  /* ================================================================== *
   * 回收站视图（极简查看、还原、彻底删除、清空释放空间）
   * ================================================================== */

  function updateRecycleControls() {
    if (!el.recycleCheckAll) return;
    var items = state.recycle.items || [];
    var selCount = state.recycle.selected.size;
    el.recycleCheckAll.checked = items.length > 0 && selCount >= items.length;
    el.recycleCheckAll.indeterminate = selCount > 0 && selCount < items.length;
    el.recycleCheckAll.disabled = items.length === 0;
    if (el.btnRecycleRecover) el.btnRecycleRecover.disabled = selCount === 0;
    if (el.btnRecycleRemove) el.btnRecycleRemove.disabled = selCount === 0;
    if (el.btnRecycleClear) el.btnRecycleClear.disabled = items.length === 0 && !state.recycle.total;
    if (el.recycleSummary) {
      if (!API.injected) el.recycleSummary.textContent = '未连接后端';
      else if (needsLoginState()) el.recycleSummary.textContent = '请先登录';
      else if (selCount > 0) el.recycleSummary.textContent = '已选 ' + selCount + ' / ' + (state.recycle.total || items.length) + ' 项';
      else if (state.recycle.loadedOnce) el.recycleSummary.textContent = '共 ' + (state.recycle.total || items.length) + ' 项 · 到期自动清理';
      else el.recycleSummary.textContent = '';
    }
  }

  function renderRecycle() {
    if (!el.recycleList) return;
    var box = el.recycleList;
    box.textContent = '';
    if (el.recycleFoot) el.recycleFoot.textContent = '';
    updateRecycleControls();

    if (!API.injected) {
      var nb = h('div', 'empty');
      nb.appendChild(icon('trash', 'empty-ic'));
      nb.appendChild(h('div', 'empty-title', '未注入桥接层，无法访问回收站'));
      box.appendChild(nb);
      return;
    }
    if (needsLoginState()) {
      var nl = h('div', 'empty');
      nl.appendChild(icon('cloud', 'empty-ic'));
      nl.appendChild(h('div', 'empty-title', '登录夸克账号后可查看并还原回收站文件'));
      var lb = h('button', 'btn btn-primary empty-action', '登录夸克账号');
      lb.type = 'button';
      lb.addEventListener('click', doQrLogin);
      nl.appendChild(lb);
      box.appendChild(nl);
      return;
    }
    if (state.recycle.loading && !state.recycle.items.length) {
      box.appendChild(h('div', 'picker-loading', '正在加载回收站…'));
      return;
    }
    var items = state.recycle.items || [];
    if (!items.length) {
      if (state.recycle.error) {
        var er = h('div', 'empty empty-error');
        er.appendChild(icon('warn', 'empty-ic'));
        er.appendChild(h('div', 'empty-title', '回收站加载失败'));
        er.appendChild(h('div', 'empty-sub', state.recycle.error));
        var retryRec = h('button', 'btn btn-primary empty-action', '重新加载');
        retryRec.type = 'button';
        retryRec.addEventListener('click', function () { loadRecycle({ reset: true }); });
        er.appendChild(retryRec);
        box.appendChild(er);
        return;
      }
      var em = h('div', 'empty');
      em.appendChild(icon('trash', 'empty-ic'));
      em.appendChild(h('div', 'empty-title', '回收站是空的'));
      em.appendChild(h('div', 'empty-sub', '已删除的文件会暂存在这里，支持随时还原或彻底清理释放空间。'));
      box.appendChild(em);
      return;
    }

    items.forEach(function (it) {
      var rid = String(it.recordId || it.fid);
      var selected = state.recycle.selected.has(rid);
      var row = h('div', 'recycle-row' + (selected ? ' selected' : ''));
      row.dataset.recordId = rid;
      row.setAttribute('role', 'listitem');

      var cbCell = h('span', 'cb-cell');
      var cbLabel = h('label', 'cb');
      var cb = h('input');
      cb.type = 'checkbox';
      cb.checked = selected;
      cb.setAttribute('aria-label', '选择 ' + it.name);
      cb.addEventListener('change', function () {
        if (cb.checked) state.recycle.selected.add(rid);
        else state.recycle.selected.delete(rid);
        row.classList.toggle('selected', cb.checked);
        updateRecycleControls();
      });
      cbLabel.appendChild(cb);
      cbLabel.appendChild(h('i'));
      cbCell.appendChild(cbLabel);
      row.appendChild(cbCell);

      var nameCol = h('span', 'col-name');
      var icWrap = h('span', 'fileicon ' + catClass(it));
      icWrap.appendChild(icon(iconFor(it)));
      var fname = h('span', 'fname', it.name);
      fname.title = it.name;
      nameCol.appendChild(icWrap);
      nameCol.appendChild(fname);
      row.appendChild(nameCol);

      var originText = it.pdirName || '全部文件';
      var originEl = h('span', 'recycle-origin', originText);
      originEl.title = originText;
      row.appendChild(originEl);

      row.appendChild(h('span', 'col-size', it.dir ? '—' : fmtSize(it.size)));

      var days = it.remainMs > 0 ? Math.max(1, Math.ceil(it.remainMs / 86400000)) : 0;
      var remainText = days > 0 ? (days + ' 天') : '即将清理';
      row.appendChild(h('span', 'recycle-remain' + (days <= 3 ? ' soon' : ''), remainText));

      var ops = h('span', 'col-ops');
      var recBtn = h('button', 'op');
      recBtn.type = 'button';
      recBtn.title = '还原到原位置';
      recBtn.setAttribute('aria-label', '还原 ' + it.name);
      recBtn.appendChild(icon('restore'));
      recBtn.addEventListener('click', function () { doRecycleRecover([it]); });
      ops.appendChild(recBtn);

      var delBtn = h('button', 'op danger');
      delBtn.type = 'button';
      delBtn.title = '彻底删除';
      delBtn.setAttribute('aria-label', '彻底删除 ' + it.name);
      delBtn.appendChild(icon('trash'));
      delBtn.addEventListener('click', function () { doRecycleRemove([it]); });
      ops.appendChild(delBtn);
      row.appendChild(ops);

      box.appendChild(row);
    });

    if (el.recycleFoot) {
      if (state.recycle.hasMore) {
        var more = h('button', 'btn btn-sm', state.recycle.loading ? '加载中…' : '加载更多');
        more.type = 'button';
        more.disabled = !!state.recycle.loading;
        more.addEventListener('click', function () {
          if (more.disabled || state.recycle.loading) return;
          more.disabled = true;
          more.textContent = '加载中…';
          loadRecycle({ append: true });
        });
        var wrap = h('div', 'foot-line');
        wrap.appendChild(more);
        el.recycleFoot.appendChild(wrap);
      } else {
        el.recycleFoot.appendChild(h('div', 'foot-line muted', '共 ' + items.length + ' 项'));
      }
    }
  }

  function clearPendingRecycleTimer() {
    if (pendingRecycleTimer) {
      clearTimeout(pendingRecycleTimer);
      pendingRecycleTimer = null;
    }
  }

  function scheduleRecycleFollowUp(delayMs, accountSnap) {
    clearPendingRecycleTimer();
    if (!(delayMs > 0)) return;
    pendingRecycleTimer = setTimeout(function () {
      pendingRecycleTimer = null;
      if (accountSnap && !sameAccountSession(accountSnap)) return;
      if (state.view === 'recycle' && !needsLoginState()) {
        loadRecycle({ reset: true, silent: true });
      }
    }, delayMs);
  }

  function scheduleRecycleSync(followUpDelayMs, accountSnap) {
    clearPendingRecycleTimer();
    if (accountSnap && !sameAccountSession(accountSnap)) return;
    if (state.view === 'recycle') {
      pendingRecycleRefresh = false;
      loadRecycle({ reset: true, silent: true });
      scheduleRecycleFollowUp(followUpDelayMs, accountSnap);
    } else {
      pendingRecycleRefresh = true;
    }
  }

  async function loadRecycle(opts) {
    var o = opts || {};
    var silent = !!o.silent;
    if (!API.injected || needsLoginState() || !API.has('recycle', 'list')) {
      renderRecycle();
      return;
    }
    if (o.append && state.recycle.loading) return;
    var seq = o.append ? recycleSeq : ++recycleSeq;
    var nextPage = o.append ? (state.recycle.page + 1) : 1;
    state.recycle.loading = true;
    if (!o.append) state.recycle.error = '';
    if (!o.append && !silent) {
      state.recycle.selected.clear();
      renderRecycle();
    }
    try {
      if (!o.append && !silent && state.settings.expiryNotice) checkExpiry();
      var res = await API.recycle.list({ page: nextPage, size: 50 });
      if (seq !== recycleSeq) return;
      var list = (res && Array.isArray(res.list)) ? res.list : [];
      var previousCount = o.append ? state.recycle.items.length : 0;
      if (o.append) {
        var seenIds = new Set(state.recycle.items.map(function (x) { return String(x.recordId || x.fid); }));
        list.forEach(function (it) {
          var id = String(it.recordId || it.fid);
          if (!seenIds.has(id)) {
            seenIds.add(id);
            state.recycle.items.push(it);
          }
        });
      } else {
        state.recycle.items = list;
      }
      state.recycle.page = nextPage;
      state.recycle.error = '';
      state.recycle.total = (res && typeof res.total === 'number' && res.total > 0) ? res.total : state.recycle.items.length;
      state.recycle.hasMore = !!(res && res.hasMore) && state.recycle.items.length > previousCount;
      if (res && res.hasMore && !state.recycle.hasMore) {
        recordDiag('warn', 'recycle', 'PAGE_NO_PROGRESS');
        toast('warn', '回收站没有返回新项目，已停止翻页。');
      }
      state.recycle.loadedOnce = true;
      if (silent && !o.append && state.recycle.selected.size) {
        var presentIds = new Set(state.recycle.items.map(function (x) { return String(x.recordId || x.fid); }));
        Array.from(state.recycle.selected).forEach(function (rid) {
          if (!presentIds.has(rid)) state.recycle.selected.delete(rid);
        });
      }
    } catch (err) {
      if (seq !== recycleSeq) return;
      var ne = API.normalizeError(err, '读取回收站失败');
      if (!o.append && !state.recycle.items.length) {
        state.recycle.error = friendlyErrorMessage(ne, '读取回收站失败');
      }
      if (!silent) reportError(err, '读取回收站失败');
    } finally {
      if (seq === recycleSeq) {
        state.recycle.loading = false;
        renderRecycle();
      }
    }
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

  async function waitAcceptedTask(accepted, account) {
    if (!accepted || typeof accepted !== 'object') return { status: 'unconfirmed' };
    var pendingIds = collectAcceptedTaskIds(accepted);
    var unconfirmed = accepted.unconfirmed === true || (accepted.done === false && !pendingIds.length);
    if (accepted.done === true && !isPartialBatchResult(accepted) && !unconfirmed) return { status: 'done' };
    if (!pendingIds.length) return { status: unconfirmed ? 'unconfirmed' : 'done' };
    for (var i = 0; i < TASK_POLL_MAX; i++) {
      await sleep(TASK_POLL_MS);
      if (account && !sameAccountSession(account)) return { status: 'canceled' };
      var arr = await API.fs.taskStatus({ taskIds: pendingIds, _expectedSessionGeneration: account && account.sessionGeneration });
      var entries = Array.isArray(arr) ? arr : (arr ? [arr] : []);
      for (var j = 0; j < entries.length; j++) {
        var st = entries[j];
        if (st && (st.failed === true || st.status === 3)) {
          throw API.normalizeError({ code: 'TASK_FAILED', message: st.message || '云端任务执行失败' });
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
      if (!pendingIds.length) return { status: unconfirmed ? 'unconfirmed' : 'done' };
    }
    return { status: 'timeout' };
  }

  function removeRecycleLocally(recordIds) {
    var drop = new Set((recordIds || []).map(String));
    if (!drop.size) return;
    state.recycle.items = state.recycle.items.filter(function (x) { return !drop.has(String(x.recordId)); });
    drop.forEach(function (id) { state.recycle.selected.delete(id); });
    state.recycle.total = Math.max(0, state.recycle.total - drop.size);
    renderRecycle();
  }

  async function doRecycleRecover(items) {
    var writeAccount = state.account;
    if (!ensureLoggedInForWrite('还原')) return;
    var list = (items || []).filter(Boolean);
    if (!list.length) return;
    var rids = list.map(function (x) { return x.recordId; });
    var waitingToast = null;
    try {
      var accepted = await API.recycle.recover({ _expectedSessionGeneration: writeAccount.sessionGeneration, recordIds: rids });
      if (!sameAccountSession(writeAccount)) return;
      invalidateDirCache();
      var partial = isPartialBatchResult(accepted);
      if (collectAcceptedTaskIds(accepted).length && accepted && accepted.done !== true) {
        waitingToast = toast('info', '正在提交还原请求并等待云端确认…', 30000, { dedup: false });
      }
      var res = await waitAcceptedTask(accepted, writeAccount);
      if (waitingToast) waitingToast.dismiss();
      if (!sameAccountSession(writeAccount) || (res && res.status === 'canceled')) return;
      var effectiveRids = partial
        ? (Array.isArray(accepted.succeededIds) ? accepted.succeededIds.map(String) : [])
        : rids;
      var preserveSelection = false;
      if (partial) {
        preserveSelection = true;
        if (effectiveRids.length && (!res || res.status === 'done')) removeRecycleLocally(effectiveRids);
        var suffix = res && res.status === 'unconfirmed'
          ? '（部分批次暂未收到云端确认，请稍后刷新查看）'
          : (res && res.status === 'timeout' ? '（部分任务仍在后台处理）' : '');
        toast('warn', describePartialBatch('还原', accepted, list.length) + suffix);
      } else if (res && res.status === 'unconfirmed') {
        preserveSelection = true;
        toast('warn', '已提交还原请求，暂未收到云端确认，请稍后刷新查看');
      } else if (res && res.status === 'timeout') {
        preserveSelection = true;
        toast('warn', '还原任务仍在云端后台处理中，请稍后刷新查看');
      } else {
        removeRecycleLocally(rids);
        toast('ok', '已还原 ' + list.length + ' 个项目到原目录');
      }
      loadRecycle({ reset: true, silent: preserveSelection });
      silentRefreshAccountAndQuota({ force: true });
    } catch (err) {
      if (waitingToast) waitingToast.dismiss();
      if (!sameAccountSession(writeAccount)) return;
      reportError(err, '还原失败');
      loadRecycle({ reset: true, silent: true });
    }
  }

  async function doRecycleRemove(items) {
    var writeAccount = state.account;
    if (!ensureLoggedInForWrite('彻底删除')) return;
    var list = (items || []).filter(Boolean);
    if (!list.length) return;
    var ok = await confirmDialog({
      title: '确认彻底删除',
      message: '即将彻底删除选中的 ' + list.length + ' 个项目，删除后无法找回。',
      detail: '彻底删除将释放对应的云盘空间。',
      confirmText: '彻底删除',
      danger: true,
      list: list.map(function (i) { return i.name + (i.dir ? '（文件夹）' : ''); })
    });
    if (!ok || !sameAccountSession(writeAccount)) return;
    var rids = list.map(function (x) { return x.recordId; });
    var waitingToast = null;
    try {
      var accepted = await API.recycle.remove({ _expectedSessionGeneration: writeAccount.sessionGeneration, recordIds: rids, clearAll: false });
      if (!sameAccountSession(writeAccount)) return;
      var partial = isPartialBatchResult(accepted);
      if (collectAcceptedTaskIds(accepted).length && accepted && accepted.done !== true) {
        waitingToast = toast('info', '正在提交删除请求并等待云端确认…', 30000, { dedup: false });
      }
      var res = await waitAcceptedTask(accepted, writeAccount);
      if (waitingToast) waitingToast.dismiss();
      if (!sameAccountSession(writeAccount) || (res && res.status === 'canceled')) return;
      var effectiveRids = partial
        ? (Array.isArray(accepted.succeededIds) ? accepted.succeededIds.map(String) : [])
        : rids;
      var preserveSelection = false;
      if (partial) {
        preserveSelection = true;
        if (effectiveRids.length && (!res || res.status === 'done')) removeRecycleLocally(effectiveRids);
        var suffix = res && res.status === 'unconfirmed'
          ? '（部分批次暂未收到云端确认，请稍后刷新查看）'
          : (res && res.status === 'timeout' ? '（部分任务仍在后台处理）' : '');
        toast('warn', describePartialBatch('彻底删除', accepted, list.length) + suffix);
      } else if (res && res.status === 'unconfirmed') {
        preserveSelection = true;
        toast('warn', '已提交彻底删除请求，暂未收到云端确认，请稍后刷新查看');
      } else if (res && res.status === 'timeout') {
        preserveSelection = true;
        toast('warn', '删除任务仍在云端后台处理中，请稍后刷新查看');
      } else {
        removeRecycleLocally(rids);
        toast('ok', '已彻底删除 ' + list.length + ' 个项目');
      }
      loadRecycle({ reset: true, silent: preserveSelection });
      silentRefreshAccountAndQuota({ force: true });
    } catch (err) {
      if (waitingToast) waitingToast.dismiss();
      if (!sameAccountSession(writeAccount)) return;
      reportError(err, '彻底删除失败');
      loadRecycle({ reset: true, silent: true });
    }
  }

  async function doRecycleClearAll() {
    var writeAccount = state.account;
    if (!ensureLoggedInForWrite('清空回收站')) return;
    var ok = await confirmDialog({
      title: '确认清空回收站',
      message: '即将永久清空回收站中的全部文件，此操作不可撤销！',
      detail: '清空后所有文件将无法恢复，并会立即释放云盘占用空间。',
      confirmText: '清空回收站',
      danger: true
    });
    if (!ok || !sameAccountSession(writeAccount)) return;
    var waitingToast = null;
    try {
      var accepted = await API.recycle.remove({ _expectedSessionGeneration: writeAccount.sessionGeneration, clearAll: true });
      if (!sameAccountSession(writeAccount)) return;
      var partial = isPartialBatchResult(accepted);
      if (collectAcceptedTaskIds(accepted).length && accepted && accepted.done !== true) {
        waitingToast = toast('info', '正在清空回收站并等待云端确认…', 30000, { dedup: false });
      }
      var res = await waitAcceptedTask(accepted, writeAccount);
      if (waitingToast) waitingToast.dismiss();
      if (!sameAccountSession(writeAccount) || (res && res.status === 'canceled')) return;
      var preserveSelection = false;
      if (partial) {
        preserveSelection = true;
        var suffix = res && res.status === 'unconfirmed'
          ? '（部分批次暂未收到云端确认，请稍后刷新查看）'
          : (res && res.status === 'timeout' ? '（部分任务仍在后台处理）' : '');
        toast('warn', describePartialBatch('清空回收站', accepted, state.recycle.items.length) + suffix);
      } else if (res && res.status === 'unconfirmed') {
        preserveSelection = true;
        toast('warn', '已提交清空回收站请求，暂未收到云端确认，请稍后刷新查看');
      } else if (res && res.status === 'timeout') {
        preserveSelection = true;
        toast('warn', '清空回收站任务仍在云端后台处理中，请稍后刷新查看');
      } else {
        state.recycle.items = [];
        state.recycle.selected.clear();
        state.recycle.total = 0;
        renderRecycle();
        toast('ok', '回收站已清空');
      }
      loadRecycle({ reset: true, silent: preserveSelection });
      silentRefreshAccountAndQuota({ force: true });
    } catch (err) {
      if (waitingToast) waitingToast.dismiss();
      if (!sameAccountSession(writeAccount)) return;
      reportError(err, '清空回收站失败');
      loadRecycle({ reset: true, silent: true });
    }
  }


  function resetRecycleState() {
    pendingRecycleRefresh = false;
    clearPendingRecycleTimer();
    recycleSeq += 1;
  }
  function markPendingRecycleRefresh() { pendingRecycleRefresh = true; }
  function takePendingRecycleRefresh() {
    var had = pendingRecycleRefresh;
    pendingRecycleRefresh = false;
    return had;
  }

  return {
    updateRecycleControls: updateRecycleControls,
    renderRecycle: renderRecycle,
    clearPendingRecycleTimer: clearPendingRecycleTimer,
    scheduleRecycleFollowUp: scheduleRecycleFollowUp,
    scheduleRecycleSync: scheduleRecycleSync,
    loadRecycle: loadRecycle,
    waitAcceptedTask: waitAcceptedTask,
    doRecycleRecover: doRecycleRecover,
    doRecycleRemove: doRecycleRemove,
    doRecycleClearAll: doRecycleClearAll,
    resetRecycleState: resetRecycleState,
    markPendingRecycleRefresh: markPendingRecycleRefresh,
    takePendingRecycleRefresh: takePendingRecycleRefresh
  };
};
