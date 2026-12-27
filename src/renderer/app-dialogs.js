'use strict';

window.QDLCoreModules = window.QDLCoreModules || {};
window.QDLCoreModules.dialogs = function (ctx) {
  var API = ctx.API, ROOT_FID = ctx.ROOT_FID, STORAGE_SRC_META = ctx.STORAGE_SRC_META,
    el = ctx.el, state = ctx.state, h = ctx.h, icon = ctx.icon, fmtInt = ctx.fmtInt, fmtSize = ctx.fmtSize,
    toast = ctx.toast, reportError = ctx.reportError, closeCtx = ctx.closeCtx,
    closeCrumbMenu = ctx.closeCrumbMenu, validateName = ctx.validateName,
    invalidateDirCache = ctx.invalidateDirCache, sameAccountSession = ctx.sameAccountSession,
    waitAcceptedTask = function () { return ctx.waitAcceptedTask.apply(null, arguments); },
    freeBytesOf = ctx.freeBytesOf, needsLoginState = ctx.needsLoginState,
    refreshQuota = ctx.refreshQuota, setView = function () { return ctx.setView.apply(null, arguments); };

  /* ================================================================== *
   * 自绘对话框
   * ================================================================== */

  function closeOverlay(node) {
    if (!node || !node.parentNode) return;
    node.classList.add('overlay-out');
    setTimeout(function () { if (node.parentNode) node.parentNode.removeChild(node); }, 140);
  }

  var overlayStack = [];

  var OVERLAY_FOCUSABLE_SELECTOR = 'button, input, select, textarea, a[href], video[controls], audio[controls], summary, [contenteditable]:not([contenteditable="false"]), [tabindex]:not([tabindex="-1"])';

  function getOverlayFocusables(panel) {
    if (!panel || typeof panel.querySelectorAll !== 'function') return [];
    return Array.prototype.slice.call(panel.querySelectorAll(OVERLAY_FOCUSABLE_SELECTOR))
      .filter(function (n) { return !n.disabled && !n.hidden && n.offsetParent !== null; });
  }

  function openOverlay(build, signal) {
    closeCtx();
    closeCrumbMenu();
    var prevFocus = document.activeElement;
    var wrap = h('div', 'overlay');
    var panel = h('div', 'dlg');
    panel.setAttribute('role', 'dialog');
    panel.setAttribute('aria-modal', 'true');
    wrap.appendChild(panel);
    Array.prototype.slice.call(el.overlayRoot.querySelectorAll('.overlay-out')).forEach(function (n) {
      if (n.parentNode) n.parentNode.removeChild(n);
    });
    el.overlayRoot.appendChild(wrap);
    requestAnimationFrame(function () { wrap.classList.add('overlay-in'); });
    var closed = false;
    var resolveFn = null;
    var api = { wrap: wrap, panel: panel, close: close, setResolve: function (fn) { resolveFn = fn; } };
    overlayStack.push(api);
    function close(result) {
      if (closed) return;
      closed = true;
      var sIdx = overlayStack.indexOf(api);
      if (sIdx >= 0) overlayStack.splice(sIdx, 1);
      document.removeEventListener('keydown', onKey, true);
      if (signal) signal.removeEventListener('abort', abort);
      closeOverlay(wrap);
      if (prevFocus && typeof prevFocus.focus === 'function') {
        try { prevFocus.focus(); } catch (_) {}
      }
      if (resolveFn) resolveFn(result);
    }
    function abort() { close(null); }
    wrap.addEventListener('mousedown', function (e) {
      if (e.target === wrap && overlayStack[overlayStack.length - 1] === api) api.close(null);
    });
    function onKey(e) {
      if (overlayStack[overlayStack.length - 1] !== api) return;
      if (e.key === 'Escape') {
        if (e.isComposing || e.keyCode === 229) return;
        var fsEl = document.fullscreenElement || document.webkitFullscreenElement;
        if (fsEl) {
          e.preventDefault();
          e.stopPropagation();
          var exit = document.exitFullscreen || document.webkitExitFullscreen;
          if (typeof exit === 'function') Promise.resolve(exit.call(document)).catch(function () {});
          return;
        }
        e.preventDefault(); e.stopPropagation(); api.close(null); return;
      }
      if (e.key === 'Tab') {
        var all = getOverlayFocusables(panel);
        if (all.length === 0) {
          e.preventDefault();
          if (typeof panel.focus === 'function') {
            if (!panel.hasAttribute('tabindex')) panel.tabIndex = -1;
            try { panel.focus({ preventScroll: true }); } catch (_) {}
          }
          return;
        }
        if (all.length === 1) {
          e.preventDefault();
          all[0].focus();
          return;
        }
        var idx = all.indexOf(document.activeElement);
        if (idx < 0) {
          e.preventDefault();
          (e.shiftKey ? all[all.length - 1] : all[0]).focus();
        } else if (e.shiftKey && idx === 0) {
          e.preventDefault();
          all[all.length - 1].focus();
        } else if (!e.shiftKey && idx === all.length - 1) {
          e.preventDefault();
          all[0].focus();
        }
      }
    }
    document.addEventListener('keydown', onKey, true);
    try {
      build(api);
    } catch (err) {
      close(null);
      throw err;
    }
    if (signal) {
      if (signal.aborted) abort();
      else signal.addEventListener('abort', abort, { once: true });
    }
    var autoTarget = panel.querySelector('[data-autofocus="1"]');
    var autoOk = autoTarget && !autoTarget.disabled && !autoTarget.hidden && autoTarget.offsetParent !== null;
    var visibleFocusables = getOverlayFocusables(panel);
    var focusable = autoOk ? autoTarget : (
      visibleFocusables.find(function (n) { return n.tagName === 'INPUT' || n.tagName === 'TEXTAREA' || n.tagName === 'SELECT'; })
      || visibleFocusables[0]
      || panel
    );
    if (focusable === panel && !panel.hasAttribute('tabindex')) panel.tabIndex = -1;
    if (focusable && typeof focusable.focus === 'function') {
      setTimeout(function () {
        if (closed || overlayStack[overlayStack.length - 1] !== api) return;
        try { focusable.focus({ preventScroll: true }); } catch (_) { try { focusable.focus(); } catch (__) {} }
      }, 30);
    }
    return api;
  }

  /** 二次确认对话框。danger=true 时确认按钮为红色，且默认焦点停在「取消」防止误按 Enter 删除。 */
  function confirmDialog(opts) {
    var o = opts || {};
    var pickerClosed = false;
    return new Promise(function (resolve) {
      var api = openOverlay(function (ui) {
        ui.setResolve(function (v) { pickerClosed = true; resolve(v); });
        ui.panel.classList.add('dlg-confirm');
        var head = h('div', 'dlg-head');
        head.appendChild(icon(o.danger ? 'warn' : 'info', 'dlg-ic' + (o.danger ? ' danger' : '')));
        head.appendChild(h('h3', 'dlg-title', o.title || '请确认'));
        ui.panel.appendChild(head);

        var body = h('div', 'dlg-body');
        body.appendChild(h('p', 'dlg-msg', o.message || ''));
        if (o.detail) body.appendChild(h('p', 'dlg-detail', o.detail));
        if (o.list && o.list.length) {
          var ul = h('ul', 'dlg-list');
          o.list.slice(0, 12).forEach(function (t) { ul.appendChild(h('li', null, t)); });
          if (o.list.length > 12) ul.appendChild(h('li', 'muted', '…等共 ' + o.list.length + ' 项'));
          body.appendChild(ul);
        }
        ui.panel.appendChild(body);

        var foot = h('div', 'dlg-foot');
        var cancel = h('button', 'btn');
        cancel.type = 'button';
        cancel.textContent = o.cancelText || '取消';
        cancel.addEventListener('click', function () { ui.close(false); });
        var ok = h('button', 'btn ' + (o.danger ? 'btn-danger' : 'btn-primary'));
        ok.type = 'button';
        ok.textContent = o.confirmText || '确定';
        ok.addEventListener('click', function () { ui.close(true); });
        foot.appendChild(cancel);
        foot.appendChild(ok);
        ui.panel.appendChild(foot);
        if (o.danger) cancel.dataset.autofocus = '1';
        else ok.dataset.autofocus = '1';
      }, o.signal);
      api.wrap.addEventListener('keydown', function (e) {
        // 绝不拦截按钮自身的原生 Enter（否则危险操作焦点在「取消」时按 Enter 会误删！）
        if (e.key === 'Enter' && !e.isComposing && !o.danger) {
          var tag = (e.target && e.target.tagName) || '';
          if (tag === 'BUTTON') return;
          var ok = api.panel.querySelector('.dlg-foot .btn:last-child');
          if (ok) ok.click();
        }
      });
    });
  }

  /** 文本输入对话框（新建文件夹 / 重命名）。validate 返回错误文案或 null。 */
  function promptDialog(opts) {
    var o = opts || {};
    var pickerClosed = false;
    return new Promise(function (resolve) {
      var api = openOverlay(function (ui) {
        ui.setResolve(function (v) { pickerClosed = true; resolve(v); });
        ui.panel.classList.add('dlg-prompt');
        var head = h('div', 'dlg-head');
        head.appendChild(icon(o.icon || 'rename', 'dlg-ic'));
        head.appendChild(h('h3', 'dlg-title', o.title || '请输入'));
        ui.panel.appendChild(head);

        var body = h('div', 'dlg-body');
        if (o.message) body.appendChild(h('p', 'dlg-msg', o.message));
        var input = h('input', 'input dlg-input');
        input.type = 'text';
        input.value = o.value || '';
        input.placeholder = o.placeholder || '';
        input.spellcheck = false;
        input.autocomplete = 'off';
        body.appendChild(input);
        var err = h('p', 'dlg-error');
        err.hidden = true;
        body.appendChild(err);
        ui.panel.appendChild(body);

        var foot = h('div', 'dlg-foot');
        var cancel = h('button', 'btn');
        cancel.type = 'button';
        cancel.textContent = '取消';
        cancel.addEventListener('click', function () { ui.close(null); });
        var ok = h('button', 'btn btn-primary');
        ok.type = 'button';
        ok.textContent = o.confirmText || '确定';
        ok.addEventListener('click', submit);
        foot.appendChild(cancel);
        foot.appendChild(ok);
        ui.panel.appendChild(foot);

        input.addEventListener('keydown', function (e) {
          if (e.key === 'Enter' && !e.isComposing) { e.preventDefault(); submit(); }
        });
        input.addEventListener('input', function () { err.hidden = true; });

        function submit() {
          var v = input.value.trim();
          if (!v) { err.textContent = '不能为空'; err.hidden = false; input.focus(); return; }
          if (o.validate) {
            var msg = o.validate(v);
            if (msg) { err.textContent = msg; err.hidden = false; input.focus(); return; }
          }
          ui.close(v);
        }
        setTimeout(function () {
          if (overlayStack[overlayStack.length - 1] !== ui || !input.isConnected) return;
          input.focus();
          var dot = input.value.lastIndexOf('.');
          if (dot > 0 && !o.selectAll) input.setSelectionRange(0, dot); else input.select();
        }, 30);
      });
    });
  }

  /**
   * 目录选择器：支持独立「上一级」按钮、面包屑、新建文件夹与键盘浏览，根目录 fid 恒为 '0'。
   * 返回选中的目标目录 fid，取消返回 null。
   */
  function pickDirDialog(opts) {
    var o = opts || {};
    var cur = { fid: ROOT_FID, name: '全部文件' };
    var crumbs = [{ fid: ROOT_FID, name: '全部文件' }];
    var exclude = o.excludeFids || [];
    var chosen = null;
    var chosenName = '';
    var listBox, crumbBox, confirmBtn, upBtn, mkdirBtn, hintEl, loadSeq = 0, loadingMore = false;

    var pickerClosed = false;
    return new Promise(function (resolve) {
      var api = openOverlay(function (ui) {
        ui.setResolve(function (v) { pickerClosed = true; resolve(v); });
        ui.panel.classList.add('dlg-picker');

        var head = h('div', 'dlg-head');
        head.appendChild(icon('move', 'dlg-ic'));
        head.appendChild(h('h3', 'dlg-title', o.title || '选择目标目录'));
        ui.panel.appendChild(head);

        var toolbar = h('div', 'picker-toolbar');
        upBtn = h('button', 'btn btn-sm');
        upBtn.type = 'button';
        upBtn.title = '返回上一级（Alt+↑ / Backspace）';
        upBtn.appendChild(icon('arrow-up'));
        upBtn.appendChild(h('span', null, '上一级'));
        upBtn.disabled = true;
        upBtn.addEventListener('click', pickerGoUp);
        toolbar.appendChild(upBtn);

        crumbBox = h('div', 'picker-crumbs');
        toolbar.appendChild(crumbBox);

        mkdirBtn = h('button', 'btn btn-sm btn-ghost');
        mkdirBtn.type = 'button';
        mkdirBtn.title = '在此处新建文件夹';
        mkdirBtn.appendChild(icon('folder-plus'));
        mkdirBtn.appendChild(h('span', null, '新建'));
        mkdirBtn.addEventListener('click', pickerMkdir);
        toolbar.appendChild(mkdirBtn);
        ui.panel.appendChild(toolbar);

        listBox = h('div', 'picker-list');
        var loading = h('div', 'picker-loading', '加载中…');
        listBox.appendChild(loading);
        ui.panel.appendChild(listBox);

        hintEl = h('div', 'picker-hint', '目标目录：全部文件');
        ui.panel.appendChild(hintEl);

        var foot = h('div', 'dlg-foot');
        var cancel = h('button', 'btn');
        cancel.type = 'button';
        cancel.textContent = '取消';
        cancel.addEventListener('click', function () { ui.close(null); });
        confirmBtn = h('button', 'btn btn-primary');
        confirmBtn.type = 'button';
        confirmBtn.textContent = o.confirmText || '移动到此处';
        confirmBtn.addEventListener('click', function () {
          ui.close(chosen === null ? cur.fid : chosen);
        });
        foot.appendChild(cancel);
        foot.appendChild(confirmBtn);
        ui.panel.appendChild(foot);

        ui.wrap.addEventListener('keydown', function (e) {
          var tag = (e.target && e.target.tagName) || '';
          if (tag === 'INPUT' || tag === 'TEXTAREA') return;
          if ((e.altKey && e.key === 'ArrowUp') || (e.key === 'Backspace' && !e.ctrlKey && !e.metaKey)) {
            e.preventDefault();
            pickerGoUp();
          }
        });

        loadDir(ROOT_FID);
      }, o.signal);

      function updateHint() {
        if (!hintEl) return;
        hintEl.textContent = chosen !== null
          ? ('已选目标：' + (chosenName || cur.name))
          : ('目标目录：' + cur.name);
      }

      function pickerGoUp() {
        if (crumbs.length <= 1) return;
        crumbs = crumbs.slice(0, crumbs.length - 1);
        var target = crumbs[crumbs.length - 1];
        cur = { fid: target.fid, name: target.name };
        chosen = null;
        chosenName = '';
        loadDir(target.fid);
      }

      async function pickerMkdir() {
        var writeAccount = state.account;
        var name = await promptDialog({
          title: '新建文件夹',
          message: '将在「' + cur.name + '」下创建文件夹。',
          placeholder: '请输入文件夹名称',
          confirmText: '创建',
          icon: 'folder-plus',
          validate: validateName
        });
        if (name === null || !sameAccountSession(writeAccount)) return;
        try {
          var targetFid = cur.fid;
          var accepted = await API.fs.mkdir({ _expectedSessionGeneration: writeAccount.sessionGeneration, pdirFid: targetFid, name: name });
          if (!sameAccountSession(writeAccount)) return;
          await waitAcceptedTask(accepted, writeAccount);
          invalidateDirCache(targetFid);
          toast('ok', '已创建「' + name + '」');
          if (String(cur.fid) === String(targetFid)) {
            var expectedFid = accepted && accepted.fid ? String(accepted.fid) : '';
            loadDir(targetFid, 1, false, { expectedFid: expectedFid, expectedName: name });
          }
        } catch (err) {
          reportError(err, '新建文件夹失败');
        }
      }

      function renderPickerCrumbs() {
        if (upBtn) upBtn.disabled = crumbs.length <= 1;
        crumbBox.textContent = '';
        crumbs.forEach(function (c, i) {
          if (i > 0) crumbBox.appendChild(icon('chevron', 'crumb-sep'));
          var b = h('button', 'crumb-item');
          b.type = 'button';
          b.textContent = c.name;
          b.disabled = i === crumbs.length - 1;
          b.addEventListener('click', function () {
            crumbs = crumbs.slice(0, i + 1);
            cur = { fid: c.fid, name: c.name };
            chosen = null;
            chosenName = '';
            loadDir(c.fid);
          });
          crumbBox.appendChild(b);
        });
        crumbBox.scrollLeft = crumbBox.scrollWidth;
        updateHint();
      }

      async function loadDir(fid, page, append, opts) {
        if (append && loadingMore) return;
        page = page || 1;
        opts = opts || {};
        var silent = !!(opts.silent && !append);
        var seq = append ? loadSeq : ++loadSeq;
        loadingMore = !!append;
        var more = listBox.querySelector('.picker-more');
        if (more && more.parentNode) more.parentNode.removeChild(more);
        var indicator = null;
        if (!silent) {
          if (!append) listBox.textContent = '';
          indicator = h('div', 'picker-loading', '加载中…');
          listBox.appendChild(indicator);
        }
        renderPickerCrumbs();
        try {
          var res = await API.fs.list({ pdirFid: fid, page: page, size: 100, sort: 'file_type:asc,file_name:asc' });
          if (pickerClosed || seq !== loadSeq) return;
          if (seq !== loadSeq) return;
          loadingMore = false;
          var dirs = (res && res.list ? res.list : []).filter(function (it) { return it && it.dir; });
          if (silent) {
            listBox.textContent = '';
          } else if (indicator && indicator.parentNode) {
            indicator.parentNode.removeChild(indicator);
          }
          if (dirs.length) {
            var oldEmpty = listBox.querySelector('.picker-empty');
            if (oldEmpty && oldEmpty.parentNode) oldEmpty.parentNode.removeChild(oldEmpty);
          }
          if (!dirs.length && !append && !listBox.querySelector('.picker-row')) {
            listBox.appendChild(h('div', 'picker-empty', '当前目录下没有子文件夹'));
          } else {
            dirs.forEach(function (d) {
              var row = h('button', 'picker-row');
              row.type = 'button';
              row.dataset.fid = d.fid;
              var disabled = exclude.indexOf(String(d.fid)) >= 0;
              if (disabled) { row.disabled = true; row.title = '不能选择该项自身'; }
              row.appendChild(icon('folder', 'picker-ic'));
              var nameSpan = h('span', 'picker-name', d.name);
              nameSpan.title = d.name;
              row.appendChild(nameSpan);
              var enter = h('span', 'picker-enter', '进入');
              row.appendChild(enter);
              row.addEventListener('click', function (e) {
                if (e.target && e.target.classList && e.target.classList.contains('picker-enter')) return;
                if (disabled) return;
                if (chosen === d.fid) { chosen = null; chosenName = ''; }
                else { chosen = d.fid; chosenName = d.name; }
                Array.prototype.forEach.call(listBox.querySelectorAll('.picker-row'), function (r) {
                  r.classList.toggle('selected', r.dataset.fid === chosen);
                });
                updateHint();
              });
              function enterSubdir() {
                if (disabled) return;
                crumbs = crumbs.concat([{ fid: d.fid, name: d.name }]);
                cur = { fid: d.fid, name: d.name };
                chosen = null;
                chosenName = '';
                loadDir(d.fid);
              }
              row.addEventListener('dblclick', enterSubdir);
              enter.addEventListener('click', function (e) {
                e.stopPropagation();
                enterSubdir();
              });
              listBox.appendChild(row);
            });
          }
          if (res && res.hasMore) {
            var next = h('button', 'btn picker-more', '加载更多目录');
            next.type = 'button';
            next.addEventListener('click', function () { loadDir(fid, page + 1, true); });
            listBox.appendChild(next);
          }
          if (!append && (opts.expectedFid || opts.expectedName)) {
            var expectedFound = dirs.some(function (d) {
              return (opts.expectedFid && String(d.fid) === opts.expectedFid)
                || (opts.expectedName && d.name === opts.expectedName);
            });
            var delays = [650, 1400, 2600];
            var retryIndex = opts._retryIndex || 0;
            if (!expectedFound && retryIndex < delays.length) {
              setTimeout(function () {
                if (pickerClosed || !api || !api.wrap || !api.wrap.isConnected) return;
                if (seq !== loadSeq || String(cur.fid) !== String(fid)) return;
                invalidateDirCache(fid);
                loadDir(fid, 1, false, {
                  expectedFid: opts.expectedFid,
                  expectedName: opts.expectedName,
                  silent: true,
                  _retryIndex: retryIndex + 1
                });
              }, delays[retryIndex]);
            }
          }
        } catch (err) {
          if (seq !== loadSeq) return;
          loadingMore = false;
          if (!silent) {
            listBox.textContent = '';
            var e2 = reportError(err, '读取目录失败');
            listBox.appendChild(h('div', 'picker-empty', e2.message || '读取目录失败'));
          }
        }
      }
    });
  }


  /* ================================================================== *
   * 空间占用明细弹窗（点击侧边栏空间卡片打开）
   * ================================================================== */

  function openStorageDetailModal() {
    if (!API.injected || needsLoginState()) return;
    var alive = true;
    openOverlay(function (ui) {
      ui.setResolve(function () { alive = false; });
      ui.panel.classList.add('dlg-storage');

      var head = h('div', 'dlg-head');
      head.appendChild(icon('cloud', 'dlg-ic'));
      head.appendChild(h('h3', 'dlg-title', '云盘空间占用明细'));
      ui.panel.appendChild(head);

      var body = h('div', 'dlg-body');
      var sumRow = h('div', 'storage-summary');
      var statFree = h('div', 'storage-stat');
      statFree.appendChild(h('span', 'storage-stat-k', '剩余可用空间'));
      var statFreeVal = h('span', 'storage-stat-v primary', '—');
      statFree.appendChild(statFreeVal);
      var statUsed = h('div', 'storage-stat');
      statUsed.appendChild(h('span', 'storage-stat-k', '已使用空间'));
      var statUsedVal = h('span', 'storage-stat-v', '—');
      statUsed.appendChild(statUsedVal);
      var statTotal = h('div', 'storage-stat');
      statTotal.appendChild(h('span', 'storage-stat-k', '账号总容量'));
      var statTotalVal = h('span', 'storage-stat-v', '—');
      statTotal.appendChild(statTotalVal);
      sumRow.appendChild(statFree);
      sumRow.appendChild(statUsed);
      sumRow.appendChild(statTotal);
      body.appendChild(sumRow);

      var stack = h('div', 'storage-stack');
      body.appendChild(stack);

      var rowsBox = h('div', 'storage-rows');
      rowsBox.appendChild(h('div', 'picker-loading', '正在读取各来源空间占用…'));
      body.appendChild(rowsBox);
      ui.panel.appendChild(body);

      var foot = h('div', 'dlg-foot');
      var recycleBtn = h('button', 'btn btn-sm', '打开回收站释放空间');
      recycleBtn.type = 'button';
      recycleBtn.id = 'storage-btn-recycle';
      recycleBtn.addEventListener('click', function () {
        ui.close(null);
        setView('recycle');
      });
      var refreshBtn = h('button', 'btn btn-sm', '刷新数据');
      refreshBtn.type = 'button';
      refreshBtn.id = 'storage-btn-refresh';
      var closeBtn = h('button', 'btn btn-primary', '关闭');
      closeBtn.type = 'button';
      closeBtn.addEventListener('click', function () { ui.close(null); });
      foot.appendChild(recycleBtn);
      foot.appendChild(refreshBtn);
      foot.appendChild(closeBtn);
      ui.panel.appendChild(foot);

      function paintSummary() {
        var q = state.quota;
        if (q && q.total > 0) {
          statFreeVal.textContent = fmtSize(freeBytesOf(q));
          statUsedVal.textContent = fmtSize(Math.max(0, Number(q.used) || 0));
          statTotalVal.textContent = fmtSize(q.total);
        }
      }

      async function loadBreakdown() {
        paintSummary();
        refreshBtn.disabled = true;
        rowsBox.textContent = '';
        rowsBox.appendChild(h('div', 'picker-loading', '正在读取各来源空间占用…'));
        refreshQuota(true).then(function () { if (alive) paintSummary(); });
        var detail = API.has('fs', 'storageDetail') ? await API.fs.storageDetail().catch(function () { return null; }) : null;
        if (!alive) return;
        refreshBtn.disabled = false;
        paintSummary();
        var rawList = (detail && Array.isArray(detail.items))
          ? detail.items
          : ((detail && Array.isArray(detail.list)) ? detail.list : []);
        var list = rawList.slice();
        list = list.filter(function (x) { return (Number(x.size) || 0) > 0 || (Number(x.count) || 0) > 0; });
        list.sort(function (a, b) { return (Number(b.size) || 0) - (Number(a.size) || 0); });

        stack.textContent = '';
        rowsBox.textContent = '';
        if (!list.length) {
          rowsBox.appendChild(h('div', 'picker-empty', '暂无空间分类明细，已为你刷新最新剩余容量。'));
          return;
        }
        var sumSize = list.reduce(function (acc, x) { return acc + (Number(x.size) || 0); }, 0);
        var base = Math.max(sumSize, (state.quota && state.quota.used) || 0, 1);
        list.forEach(function (entry) {
          var key = String(entry.key || entry.srcName || '').toUpperCase();
          var mapped = STORAGE_SRC_META[key];
          var meta = {
            label: (mapped && mapped.label) || entry.label || entry.key || entry.srcName || '其他',
            color: (mapped && mapped.color) || '#64748B'
          };
          var sz = Number(entry.size) || 0;
          var pct = (sz / base) * 100;
          if (sz > 0) {
            var seg = h('div', 'storage-stack-seg');
            seg.style.width = Math.max(1.2, pct).toFixed(2) + '%';
            seg.style.background = meta.color;
            seg.title = meta.label + '：' + fmtSize(sz);
            stack.appendChild(seg);
          }
          var row = h('div', 'storage-row');
          var dot = h('span', 'storage-dot');
          dot.style.background = meta.color;
          row.appendChild(dot);
          row.appendChild(h('span', 'storage-name', meta.label));
          row.appendChild(h('span', 'storage-count', entry.count > 0 ? (fmtInt(entry.count) + ' 项') : ''));
          row.appendChild(h('span', 'storage-size', sz > 0 ? fmtSize(sz) : '0 B'));
          rowsBox.appendChild(row);
        });
      }

      refreshBtn.addEventListener('click', loadBreakdown);
      loadBreakdown();
    });
  }


  function closeSessionOverlays() {
    overlayStack.slice().reverse().forEach(function (ui) {
      if (ui.panel.matches('.dlg-confirm, .dlg-prompt, .dlg-picker, .dlg-storage')) ui.close(null);
    });
  }

  return {
    closeOverlay: closeOverlay,
    getOverlayFocusables: getOverlayFocusables,
    openOverlay: openOverlay,
    closeSessionOverlays: closeSessionOverlays,
    confirmDialog: confirmDialog,
    promptDialog: promptDialog,
    pickDirDialog: pickDirDialog,
    openStorageDetailModal: openStorageDetailModal
  };
};
