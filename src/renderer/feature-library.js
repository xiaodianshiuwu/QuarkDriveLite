'use strict';

// An open panel owns its results. Closing it also ends pagination and any scan.
window.QDLFeatureFactories.library = function (ctx, signal) {
  const { API, h, openOverlay, fmtTime, fmtSize, copyText, toast, state, openItem, previewKey, previewType,
    navigate, resetLayout, toolNames, currentDirName, confirmDialog,
    pickDirDialog, reloadCurrent, openShareImportModal, sameAccountSession, awaitTask, invalidateDirCache } = ctx;
  const request = (action, args) => API.fs.library(Object.assign({ action }, args));
  function button(parent, text, fn, cls) {
    const b = h('button', cls || 'btn btn-sm', text);
    b.type = 'button';
    b.onclick = async () => {
      b.disabled = true;
      try { await fn(b); }
      catch (e) { if (!signal.aborted && b.isConnected) toast('error', e.message || '操作失败'); }
      finally { if (b.isConnected) b.disabled = false; }
    };
    parent.appendChild(b);
    return b;
  }
  function when(ts) { return fmtTime(ts > 0 && ts < 1e11 ? ts * 1000 : ts); }
  function open(keys, payload) {
    if (signal.aborted) return;
    const isDirectTab = payload && typeof payload === 'object' && typeof payload.tab === 'string' && keys.includes(payload.tab);
    const initialKey = isDirectTab ? payload.tab : keys[0];
    const pinTarget = !isDirectTab && payload && payload.fid ? payload : null;
    openOverlay(ui => {
      const head = h('div', 'dlg-head');
      const nav = h('div', 'lib-tabs');
      const controls = h('div', 'lib-actions');
      const status = h('div', 'lib-status');
      status.setAttribute('role', 'status');
      const list = h('div', 'lib-list');
      const foot = h('div', 'lib-actions');
      head.append(h('h3', 'dlg-title', '文件工具'));
      button(head, '关闭', () => ui.close());
      ui.panel.classList.add('lib-panel');
      ui.panel.setAttribute('aria-label', '文件工具');
      ui.panel.append(head, nav, controls, status, list, foot);
      let epoch = 0;
      ui.setResolve(() => { epoch++; });
      function select(key, target) {
        for (const el of nav.children) el.setAttribute('aria-pressed', String(el.dataset.key === key));
        controls.replaceChildren();
        const id = ++epoch;
        const active = () => epoch === id && !signal.aborted;
        const options = (name, fn, cls) => button(controls, name, fn, cls);
        let serial = 0;
        function begin(note) {
          const n = ++serial;
          list.replaceChildren();
          foot.replaceChildren();
          status.textContent = note;
          return () => active() && serial === n;
        }
        function row(title, detail) {
          const line = h('div', 'lib-row');
          const info = h('div', 'lib-info');
          const name = h('strong', null, title || '未命名');
          name.title = name.textContent;
          info.append(name, h('small', null, detail));
          line.append(info);
          list.append(line);
          return line;
        }
        function file(it, detail, pins, extraOpts) {
          const opts = extraOpts || {};
          const line = row(it.name, detail || [it.dir ? '文件夹' : fmtSize(it.size), when(it.eventAt || it.updatedAt)].join('　'));
          if (pins) button(line, '取消固定', async () => {
            await request('unpin', { scope: pins.scope, fid: String(it.fid) });
            if (ctx.updateShortcuts) ctx.updateShortcuts();
            if (active()) select(key);
          });
          if (opts.starred) button(line, '取消星标', async () => {
            await request('unstar', { fids: [String(it.fid)] });
            if (active()) { toast('ok', '已取消星标'); line.remove(); }
          });
          if (it.dir || previewKey(it)) button(line, it.dir ? '打开' : '预览', async () => {
            const found = it.dir && pins ? await API.fs.info(it.fid) : it;
            if (!active()) return;
            ui.close();
            openItem(found);
          });
          if (!it.dir && it.pdirFid && !it.secret) button(line, '所在目录', () => {
            ui.close();
            navigate(String(it.pdirFid), it.pdirFid === '0' ? '全部文件' : '所在目录');
          });
        }
        async function pages(action, params, pinned) {
          const valid = begin('正在读取…');
          const seen = new Set();
          let page = 1, cursor;
          async function load() {
            foot.replaceChildren();
            status.textContent = '正在读取…';
            try {
              const result = await request(action, Object.assign({ page, cursor }, params));
              if (!valid()) return;
              for (const it of (result.list || [])) {
                const dedupKey = it.fid || it.shareId || it.recordId || '';
                if (dedupKey && seen.has(dedupKey)) continue;
                if (dedupKey) seen.add(dedupKey);
                if (action === 'shares') {
                  const expires = it.expires > 0 && it.expires < 1e11 ? it.expires * 1000 : it.expires;
                  const expired = expires > 0 && expires < Date.now();
                  const detail = (expires > 0 ? (expired ? '已过期' : when(expires) + ' 到期') : '永久有效')
                    + (it.passcode ? ('　·　提取码 ' + it.passcode) : '')
                    + '　·　' + it.visits + ' 人访问'
                    + (it.status !== 1 ? '　·　状态 ' + it.status : '');
                  const line = row(it.name, detail);
                  if (it.url && !expired) {
                    const copyVal = it.passcode ? (it.url + ' 提取码：' + it.passcode) : it.url;
                    button(line, it.passcode ? '复制链接与码' : '复制链接', () => copyText(copyVal, '分享链接'));
                  }
                  if (it.shareId) {
                    button(line, '取消分享', async () => {
                      if (!await confirmDialog({ title: '取消分享', message: '确认取消分享「' + (it.name || '未命名') + '」？取消后原链接将立即失效。', danger: true }) || !valid()) return;
                      await request('shareDelete', { shareIds: [it.shareId] });
                      if (valid()) { toast('ok', '已取消分享'); line.remove(); }
                    });
                  }
                } else if (action === 'shareUpdates') {
                  const detail = (it.updateCount > 0 ? ('新增 ' + it.updateCount + ' 个更新文件　·　') : '') + (it.fileNum || 0) + ' 个文件';
                  const line = row(it.name, detail);
                  if (it.url) {
                    button(line, '查看/转存', () => {
                      ui.close();
                      if (openShareImportModal) openShareImportModal({ text: it.url, passcode: it.passcode || '', autoResolve: true });
                    });
                    button(line, '复制链接', () => copyText(it.url, '分享链接'));
                  }
                } else {
                  file(it, '', pinned && result, { starred: action === 'starred' });
                }
              }
              const hasNext = result.hasMore && (action !== 'recent' || result.cursor && JSON.stringify(result.cursor) !== JSON.stringify(cursor));
              status.textContent = list.children.length
                ? ('已显示 ' + list.children.length + ' 项')
                : (action === 'pins' ? '右键点击文件夹即可固定在这里。'
                  : action === 'starred' ? '暂无云端星标文件，可在文件列表中右键「加入云端星标」。'
                  : '没有符合条件的记录');
              if (action === 'content') status.textContent += '　·　仅含云端已索引的内容';
              page++;
              cursor = result.cursor;
              if (hasNext) button(foot, '加载更多', load);
            } catch (e) {
              if (!valid()) return;
              status.textContent = e.message || '读取失败';
              button(foot, '重试', load);
            }
          }
          await load();
        }

        if (key === 'privacySpace') {
          let crumbs = [{ fid: '2', name: '隐私空间' }];
          let currentFid = '2';
          let unlocked = false;
          let secretSeq = 0;
          let secretSeen = new Set();

          async function loadSecretDir(dirFid, pageNum, append) {
            const page = Math.max(1, pageNum || 1);
            const targetFid = dirFid || '2';
            const isAppend = !!append && page > 1 && targetFid === currentFid;
            let valid;
            if (!isAppend) {
              secretSeq += 1;
              secretSeen = new Set();
              currentFid = targetFid;
              const myDirSeq = secretSeq;
              const baseValid = begin('正在读取隐私空间…');
              valid = () => baseValid() && myDirSeq === secretSeq;
            } else {
              const myDirSeq = secretSeq;
              foot.replaceChildren();
              status.textContent = '正在加载更多隐私文件…';
              valid = () => active() && myDirSeq === secretSeq && currentFid === targetFid;
            }
            try {
              const res = await API.secret.list({ pdirFid: currentFid, page: page, size: 100 });
              if (!valid()) return;
              unlocked = true;
              renderSecretControls();
              const rawItems = Array.isArray(res.list) ? res.list : [];
              const items = [];
              for (const it of rawItems) {
                const k = String(it && it.fid != null ? it.fid : '');
                if (k && secretSeen.has(k)) continue;
                if (k) secretSeen.add(k);
                items.push(it);
              }
              for (const it of items) {
                const secretItem = Object.assign({}, it, { secret: true });
                const line = row(it.name, [it.dir ? '文件夹' : fmtSize(it.size), when(it.updatedAt)].join('　'));
                if (it.dir) {
                  button(line, '进入', () => {
                    crumbs = crumbs.concat([{ fid: String(it.fid), name: it.name }]);
                    loadSecretDir(String(it.fid), 1, false);
                  });
                } else if (previewType && previewType(secretItem)) {
                  const pType = previewType(secretItem);
                  button(line, pType === 'mediaPlayback' ? '播放视频' : '预览', () => {
                    ui.close();
                    openItem(secretItem, 'manual');
                  }, 'btn btn-sm btn-primary');
                }
                button(line, '移出隐私空间', async () => {
                  const writeAccount = state.account;
                  let destFid = '0';
                  if (pickDirDialog) {
                    const picked = await pickDirDialog({ title: '选择移出到的普通目录', confirmText: '移出到此处' });
                    if (picked === null || picked === undefined || !valid()) return;
                    if (sameAccountSession && !sameAccountSession(writeAccount)) return;
                    destFid = String(picked);
                  }
                  const moved = await API.secret.move({
                    _expectedSessionGeneration: writeAccount && writeAccount.sessionGeneration,
                    fids: [String(it.fid)],
                    direction: 'out',
                    toPdirFid: destFid
                  });
                  if (!valid() || (sameAccountSession && !sameAccountSession(writeAccount))) return;
                  if (invalidateDirCache) invalidateDirCache(destFid);
                  const partial = !!(moved && (moved.partial === true || moved.ok === false));
                  if (partial) {
                    const okIds = Array.isArray(moved.succeededIds) ? moved.succeededIds.map(String) : [];
                    const detail = moved.error && moved.error.message ? ('（' + moved.error.message + '）') : '';
                    toast('warn', '移出隐私空间部分完成：成功 ' + okIds.length + ' 项' + detail);
                    if (okIds.includes(String(it.fid))) line.remove();
                  } else {
                    toast('ok', moved && moved.done ? '已移出到普通网盘' : '已提交移出任务');
                    line.remove();
                  }
                  if (awaitTask) {
                    await awaitTask(moved, '移出隐私空间', destFid, undefined, { partial: partial });
                  } else if (reloadCurrent) {
                    reloadCurrent();
                  }
                });
              }
              const shown = list.children.length;
              status.textContent = shown
                ? (crumbs.map(c => c.name).join(' / ') + ' · 已显示 ' + shown + ' 项（支持直接播放隐私视频）')
                : (crumbs.map(c => c.name).join(' / ') + ' 中暂无文件');
              if (res.hasMore && items.length > 0) {
                button(foot, '加载更多', () => loadSecretDir(currentFid, page + 1, true));
              }
            } catch (e) {
              if (!valid()) return;
              if (e && e.code === 'SECRET_LOCKED') {
                unlocked = false;
                renderUnlockForm('隐私空间已锁定，请输入隐私密码解锁。');
              } else {
                status.textContent = e.message || '读取隐私空间失败';
                button(foot, '重试', () => loadSecretDir(currentFid, page, isAppend));
              }
            }
          }

          function renderSecretControls() {
            controls.replaceChildren();
            if (!unlocked) return;
            if (crumbs.length > 1) {
              options('返回上级', () => {
                crumbs = crumbs.slice(0, -1);
                loadSecretDir(crumbs[crumbs.length - 1].fid);
              });
            }
            options('刷新', () => loadSecretDir(currentFid));
            options('立即锁定', async () => {
              await API.secret.lock();
              if (!active()) return;
              unlocked = false;
              crumbs = [{ fid: '2', name: '隐私空间' }];
              renderUnlockForm('已锁定隐私空间并清除内存令牌。');
            });
          }

          function renderUnlockForm(note) {
            const valid = begin(note || '隐私密码仅用于本次内存态解锁，绝不写入本地磁盘。');
            controls.replaceChildren();
            const pwdInput = h('input', 'input');
            pwdInput.type = 'password';
            pwdInput.placeholder = '输入隐私空间密码';
            pwdInput.autocomplete = 'off';
            pwdInput.maxLength = 64;
            pwdInput.setAttribute('aria-label', '隐私空间密码');
            controls.append(pwdInput);
            const unlockBtn = options('解锁隐私空间', async () => {
              const pwd = pwdInput.value.trim();
              if (!pwd) { status.textContent = '请输入隐私空间密码'; pwdInput.focus(); return; }
              pwdInput.value = '';
              status.textContent = '正在加密验证隐私密码…';
              await API.secret.login({ password: pwd });
              if (!valid()) return;
              unlocked = true;
              crumbs = [{ fid: '2', name: '隐私空间' }];
              loadSecretDir('2');
            }, 'btn btn-sm btn-primary');
            pwdInput.onkeydown = e => { if (e.key === 'Enter' && !e.isComposing) unlockBtn.click(); };
            pwdInput.focus();
          }

          (async () => {
            const valid = begin('正在检查隐私空间状态…');
            try {
              const st = await API.secret.status();
              if (!valid()) return;
              if (!st.hasRegister) {
                status.textContent = '当前账号尚未在夸克网盘开通隐私空间，请先在夸克 App 设置隐私密码。';
                return;
              }
              if (st.unlocked) {
                unlocked = true;
                loadSecretDir('2');
              } else {
                renderUnlockForm('隐私空间已开启（' + (st.hasSecretFile ? '内含加密文件' : '当前为空') + '），请输入密码解锁。密码与令牌仅驻留内存，退出或锁定即销毁。');
              }
            } catch (e) {
              if (valid()) status.textContent = e.message || '无法读取隐私空间状态';
            }
          })();
        } else if (key === 'offlineDownload') {
          let targetDir = { fid: '0', name: '根目录（自动读取云端默认目录中…）' };
          let parsed = null;
          const valid = begin('粘贴 magnet / http / https / ed2k / ftp 链接，解析后可一键提交到夸克云端离线下载。');
          const urlInput = h('input', 'input');
          urlInput.type = 'search';
          urlInput.placeholder = '粘贴磁力链 / HTTP / ED2K 离线链接…';
          urlInput.maxLength = 8192;
          urlInput.setAttribute('aria-label', '离线下载链接');
          controls.append(urlInput);

          async function loadTasks() {
            const v2 = begin('正在读取云端离线任务…');
            try {
              const res = await API.offline.tasks();
              if (!v2()) return;
              const items = Array.isArray(res.list) ? res.list : [];
              for (const t of items) {
                const stText = t.status === 2 ? '已完成' : t.status === 3 ? '失败' : (t.progress ? ('进行中 ' + t.progress + '%') : '排队/处理中');
                row(t.title || t.taskId, [stText, t.size ? fmtSize(t.size) : '', when(t.createdAt)].filter(Boolean).join('　·　'));
              }
              status.textContent = items.length ? ('当前有 ' + items.length + ' 个进行中的云端任务') : '当前没有进行中的云端离线任务';
            } catch (e) {
              if (v2()) status.textContent = e.message || '读取云端任务失败';
            }
          }

          const parseBtn = options('解析链接', async () => {
            const url = urlInput.value.trim();
            if (!url) { status.textContent = '请先输入离线链接'; urlInput.focus(); return; }
            const v2 = begin('正在通过加密通道解析资源…');
            try {
              parsed = await API.offline.parse({ url });
              if (!v2()) return;
              const files = Array.isArray(parsed.files) ? parsed.files : [];
              row(parsed.title || '已解析资源', '共 ' + files.length + ' 个文件 · 总大小 ' + fmtSize(parsed.totalSize) + ' · 保存至：' + targetDir.name);
              for (const f of files.slice(0, 80)) {
                row(f.name || f.path || '文件', f.dir ? '文件夹' : fmtSize(f.size));
              }
              if (files.length > 80) row('… 其余 ' + (files.length - 80) + ' 个文件', '提交后将全部自动保存');
              status.textContent = '解析成功，点击下方按钮提交离线任务到云端。';
              button(foot, '更改目标目录', async () => {
                if (!pickDirDialog) return;
                const picked = await pickDirDialog({ title: '选择离线保存目录', confirmText: '保存到此处' });
                if (picked !== null && picked !== undefined && v2()) {
                  targetDir = { fid: String(picked), name: picked === '0' ? '全部文件' : ('目录 ' + String(picked).slice(0, 8)) };
                  status.textContent = '保存目标已更新为：' + targetDir.name;
                }
              });
              button(foot, '提交离线下载', async () => {
                if (!parsed || !parsed.token) return;
                const sub = await API.offline.submit({ token: parsed.token, pdirFid: targetDir.fid || '0' });
                if (!v2()) return;
                toast('ok', '离线下载任务已提交云端' + (sub && sub.taskId ? ('（任务 ' + sub.taskId.slice(0, 8) + '）') : ''));
                status.textContent = '已提交离线下载任务，云端将自动拉取并保存到目标目录。';
                if (reloadCurrent) reloadCurrent();
              }, 'btn btn-sm btn-primary');
            } catch (e) {
              if (v2()) status.textContent = e.message || '离线链接解析失败';
            }
          }, 'btn btn-sm btn-primary');
          options('云端任务', loadTasks);
          urlInput.onkeydown = e => { if (e.key === 'Enter' && !e.isComposing) parseBtn.click(); };
          urlInput.focus();
          API.offline.targetDir().then(d => {
            if (valid() && d && d.fid) targetDir = { fid: String(d.fid), name: d.name || '离线下载目录' };
          }).catch(() => {});
        } else if (key === 'deepRecycle') {
          async function loadDeep(pageNum) {
            const currentPage = Math.max(1, pageNum || 1);
            const valid = begin('正在读取深度回收站记录…');
            try {
              const res = await request('deepRecycle', { page: currentPage });
              if (!valid()) return;
              const items = Array.isArray(res.list) ? res.list : [];
              for (const it of items) {
                const detail = [
                  it.dir ? '文件夹' : fmtSize(it.size),
                  it.pdirName ? ('原位置：' + it.pdirName) : '',
                  when(it.moveDeepRecycleAt || it.updatedAt)
                ].filter(Boolean).join('　·　');
                const line = row(it.name, detail);
                if (it.recordId) {
                  button(line, '找回恢复', async () => {
                    const r = await request('deepRecycleRecover', { recordIds: [it.recordId] });
                    if (!valid()) return;
                    toast('ok', r && r.done ? '已恢复到原目录' : '已提交深度恢复任务');
                    line.remove();
                    if (reloadCurrent) reloadCurrent();
                  }, 'btn btn-sm btn-primary');
                  button(line, '移回回收站', async () => {
                    if (!await confirmDialog({
                      title: '移回普通回收站',
                      message: '确认将「' + it.name + '」从深度回收站移回普通回收站？',
                      detail: '移回后可在「回收站」中继续还原或彻底删除。',
                      confirmText: '移回回收站'
                    }) || !valid()) return;
                    await request('deepRecycleRemove', { recordIds: [it.recordId] });
                    if (valid()) { toast('ok', '已提交移回回收站任务'); line.remove(); }
                  });
                }
              }
              status.textContent = '深度回收站第 ' + currentPage + ' 页 · 共 ' + (res.total || items.length) + ' 项' + (res.serviceDisabled ? '（云端恢复服务当前已关闭）' : '');
              if (currentPage > 1) button(foot, '上一页', () => loadDeep(currentPage - 1));
              if (res.hasMore) button(foot, '下一页', () => loadDeep(currentPage + 1));
            } catch (e) {
              if (valid()) { status.textContent = e.message || '读取深度回收站失败'; button(foot, '重试', () => loadDeep(currentPage)); }
            }
          }
          options('刷新列表', () => loadDeep(1));
          loadDeep(1);
        } else if (key === 'seriesView') {
          async function loadSeries(pageNum) {
            const currentPage = Math.max(1, pageNum || 1);
            const valid = begin('正在读取剧集与合集…');
            try {
              const res = await request('series', { page: currentPage });
              if (!valid()) return;
              const items = Array.isArray(res.list) ? res.list : [];
              for (const s of items) {
                const line = row(s.title || '未命名合集', '共 ' + (s.count || 0) + ' 集 · 更新于 ' + when(s.updatedAt));
                const firstFile = Array.isArray(s.files) && s.files[0];
                if (firstFile && previewKey(firstFile)) {
                  button(line, '播放首集', () => { ui.close(); openItem(firstFile); }, 'btn btn-sm btn-primary');
                }
                if (firstFile && firstFile.pdirFid) {
                  button(line, '打开目录', () => { ui.close(); navigate(String(firstFile.pdirFid), s.title || '剧集目录'); });
                }
              }
              status.textContent = items.length
                ? ('第 ' + currentPage + ' 页 · 已显示 ' + items.length + ' 个剧集/合集')
                : (currentPage > 1 ? ('第 ' + currentPage + ' 页暂无更多剧集/合集') : '当前账号暂无自动聚合的剧集或合集');
              if (currentPage > 1) button(foot, '上一页', () => loadSeries(currentPage - 1));
              if (res.hasMore) button(foot, '下一页', () => loadSeries(currentPage + 1));
            } catch (e) {
              if (valid()) { status.textContent = e.message || '读取剧集失败'; button(foot, '重试', () => loadSeries(currentPage)); }
            }
          }
          options('刷新', () => loadSeries(1));
          loadSeries(1);
        } else if (key === 'deviceBackup') {
          async function loadDevices() {
            const valid = begin('正在读取已绑定设备与云端备份概览…');
            try {
              const res = await request('devices');
              if (!valid()) return;
              const storage = Array.isArray(res.storageByDevice) ? res.storageByDevice : [];
              const devices = Array.isArray(res.devices) ? res.devices : [];
              const backups = Array.isArray(res.backups) ? res.backups : [];
              if (storage.length) {
                for (const s of storage) {
                  row('空间分布 · ' + (s.name || '设备'), fmtSize(s.size) + '　·　' + (s.count || 0) + ' 个文件　·　' + (s.deviceCount || 0) + ' 台设备');
                }
              }
              for (const d of devices) {
                row('设备 · ' + (d.name || d.uploadDm || '未命名设备'), '来源标识：' + (d.uploadDm || '—'));
              }
              for (const b of backups) {
                row('云备份 · ' + (b.name || b.deviceModel || b.id), [b.platform, b.deviceModel, (b.fileCount || 0) + ' 个文件', fmtSize(b.size)].filter(Boolean).join('　·　'));
              }
              const ins = res.insight;
              const summary = ins && ins.backupStatus ? (' · 备份状态：' + ins.backupStatus) : '';
              status.textContent = '已读取 ' + devices.length + ' 台设备、' + backups.length + ' 条备份记录' + summary;
            } catch (e) {
              if (valid()) { status.textContent = e.message || '读取设备与备份信息失败'; button(foot, '重试', loadDevices); }
            }
          }
          options('刷新', loadDevices);
          loadDevices();
        } else if (key === 'docConvert') {
          const docItem = target && target.item ? target.item : null;
          if (!docItem) {
            begin('请在文件列表中右键任意 PDF / Word / Excel / PPT 文件，选择「云端格式转换…」。');
          } else {
            const ext = (docItem.name.split('.').pop() || '').toUpperCase();
            const originType = ext === 'PDF' ? 'PDF'
              : (ext === 'DOC' || ext === 'DOCX') ? 'WORD'
              : (ext === 'XLS' || ext === 'XLSX') ? 'EXCEL'
              : (ext === 'PPT' || ext === 'PPTX') ? 'PPT' : 'PDF';
            const targets = originType === 'PDF'
              ? [['WORD', '转为 Word (.docx)'], ['EXCEL', '转为 Excel (.xlsx)'], ['PPT', '转为 PPT (.pptx)'], ['LONG_IMG', '转为长图']]
              : [['PDF', '转为 PDF (.pdf)'], ['LONG_IMG', '转为长图']];
            const valid = begin('选择目标格式后将在云端发起转换，生成的新文件会自动保存在网盘中。');
            row(docItem.name, '当前格式：' + originType + ' · 大小 ' + fmtSize(docItem.size));
            const selFmt = h('select', 'input');
            selFmt.setAttribute('aria-label', '目标转换格式');
            for (const [val, label] of targets) {
              const opt = h('option', null, label);
              opt.value = val;
              selFmt.append(opt);
            }
            controls.append(selFmt);
            options('开始云端转换', async () => {
              status.textContent = '正在提交云端文档转换任务…';
              const res = await request('docConvert', {
                fid: String(docItem.fid),
                originType,
                targetType: selFmt.value,
                secret: !!docItem.secret
              });
              if (!valid()) return;
              if (res.done || !res.taskId) {
                toast('ok', '文档转换已完成');
                status.textContent = '转换已完成，可在网盘文件列表中查看结果。';
                if (reloadCurrent) reloadCurrent();
                return;
              }
              status.textContent = '云端转换中，正在轮询进度…';
              for (let i = 0; i < 30 && valid(); i++) {
                await new Promise(r => setTimeout(r, 1200));
                if (!valid()) return;
                const st = await request('docConvertTask', { taskId: res.taskId, retryIndex: i });
                if (!valid()) return;
                if (st.done) {
                  toast('ok', '文档转换已完成');
                  status.textContent = '转换已完成，已自动保存到网盘。';
                  if (reloadCurrent) reloadCurrent();
                  return;
                }
                if (st.failed) {
                  status.textContent = '云端转换失败，请检查文件是否加密或受限。';
                  return;
                }
                status.textContent = '云端转换中… ' + (st.progress || 0) + '%';
              }
              if (valid()) status.textContent = '转换仍在云端后台进行，请稍后刷新目录查看结果。';
            }, 'btn btn-sm btn-primary');
          }
        } else if (key === 'favoriteFolders') {
          options('本机固定', () => pages('pins', {}, true));
          options('云端星标', () => pages('starred'));
          options('云端常用', () => pages('common'));
          if (target && target.fid) {
            const valid = begin('正在固定…');
            request('pins').then(p => valid() && request('pin', { fid: String(target.fid), name: target.name, scope: p.scope }))
              .then(() => {
                if (ctx.updateShortcuts) ctx.updateShortcuts();
                if (valid()) pages('pins', {}, true);
              })
              .catch(e => { if (valid()) status.textContent = e.message; });
          } else pages('pins', {}, true);
        } else if (key === 'myShares') {
          function openCreateShareUI(createItems) {
            const valid = begin('为选中的 ' + createItems.length + ' 个项目创建分享链接。');
            const titleInput = h('input', 'input');
            titleInput.value = createItems[0] ? String(createItems[0].name || '分享文件') : '分享文件';
            titleInput.placeholder = '分享标题';
            titleInput.maxLength = 128;
            const pwdInput = h('input', 'input');
            pwdInput.placeholder = '4位提取码（留空公开）';
            pwdInput.maxLength = 4;
            const expSel = h('select', 'input');
            [[1, '永久有效'], [2, '1 天有效'], [3, '7 天有效'], [4, '30 天有效']].forEach(([v, lbl]) => {
              const o = h('option', null, lbl); o.value = String(v); expSel.append(o);
            });
            controls.replaceChildren(titleInput, pwdInput, expSel);
            options('生成分享链接', async () => {
              status.textContent = '正在云端生成分享链接…';
              const res = await request('shareCreate', {
                fids: createItems.map(x => String(x.fid)),
                title: titleInput.value.trim() || '分享文件',
                passcode: pwdInput.value.trim(),
                expiredType: Number(expSel.value) || 1
              });
              if (!valid()) return;
              const sh = res && res.share;
              if (sh && sh.url) {
                const fullText = sh.passcode ? (sh.url + ' 提取码：' + sh.passcode) : sh.url;
                const line = row(sh.name || '已创建分享', fullText);
                button(line, '复制链接', () => copyText(fullText, '分享链接'), 'btn btn-sm btn-primary');
                status.textContent = '分享链接创建成功！';
                toast('ok', '分享链接已创建');
              }
            }, 'btn btn-sm btn-primary');
            options('返回列表', () => select('myShares'));
          }
          if (target && Array.isArray(target.createItems) && target.createItems.length) {
            openCreateShareUI(target.createItems);
          } else {
            options('我创建的分享', () => pages('shares'));
            options('转存追更动态', () => pages('shareUpdates'));
            pages('shares');
          }
        } else if (key === 'recentFiles') {
          options('全部记录', () => pages('recent'));
          options('最近播放', () => pages('recent', { video: true }));
          pages('recent');
        } else if (key === 'recentSaved') {
          options('最近新增', () => pages('created'));
          options('分享转存', () => pages('saved'));
          pages('created');
        } else if (key === 'contentSearch') {
          begin('搜索夸克已索引的文件正文。仅在提交时查询。');
          const input = h('input', 'input');
          input.type = 'search';
          input.placeholder = '输入正文关键词';
          input.setAttribute('aria-label', input.placeholder);
          input.maxLength = 128;
          controls.append(input);
          const search = options('搜索', () => input.value.trim() && pages('content', { keyword: input.value.trim() }));
          input.onkeydown = e => { if (e.key === 'Enter' && !e.isComposing) search.click(); };
          input.focus();
        } else if (key === 'folderLayout') {
          begin('在文件夹中切换排序或视图就会自动保存。');
          if (state.mode === 'browse') button(row(currentDirName(), '仅此文件夹'), '恢复全局设置', async () => {
            await resetLayout();
            if (active()) ui.close();
          });
        } else if (key === 'resumePlayback') {
          begin('播放进度仅保存在当前账号的本机加密配置中。');
          options('清除本机播放进度', async () => {
            if (!await confirmDialog({ title: '清除播放进度', message: '清除当前账号保存在这台设备上的全部播放位置？', danger: true }) || !active()) return;
            const binding = await request('progress', { fid: '0' });
            if (!active()) return;
            await request('clearProgress', { scope: binding.scope });
            if (active()) status.textContent = '已清除本机进度。';
          });
        } else if (key === 'duplicateFinder') {
          begin(state.mode === 'browse' ? '只检查当前目录，不进入子目录，不删除文件。' : '请先进入要检查的文件夹。');
          if (state.mode !== 'browse') return;
          const fid = String(state.fid);
          options('检查当前目录', async () => {
            const valid = begin('正在读取文件信息…');
            const stop = button(foot, '停止', () => begin('已停止检查。'));
            const sizes = new Map(), seen = new Set();
            const seenPages = new Set();
            let page = 0, more = true;
            try {
              while (more && page < 100) {
                const result = await request('scan', { fid, page: ++page });
                if (!valid()) return;
                more = result.hasMore;
                const ids = JSON.stringify(result.list.map(it => it.fid));
                if (more && (!result.list.length || seenPages.has(ids))) throw new Error('返回的目录没有更新，请稍后重试。');
                seenPages.add(ids);
                for (const it of result.list) {
                  if (it.dir || !it.size || seen.has(it.fid)) continue;
                  seen.add(it.fid);
                  if (!sizes.has(it.size)) sizes.set(it.size, []);
                  sizes.get(it.size).push(it);
                }
                status.textContent = '已检查 ' + seen.size + ' 个非空文件';
              }
              stop.remove();
              let count = 0;
              for (const [size, group] of sizes) {
                if (group.length < 2) continue;
                count++;
                if (count > 100) continue;
                const heading = row(fmtSize(size) + '　·　' + group.length + ' 个同大小文件', '大小相同仅供排查');
                const details = h('div');
                list.append(details);
                function display() {
                  const hashes = new Map();
                  for (const it of group) {
                    const hash = it.sha256 || it.sha1 || it.md5;
                    if (hash) hashes.set(hash, (hashes.get(hash) || 0) + 1);
                  }
                  details.replaceChildren();
                  for (const it of group.slice(0, 100)) {
                    const hash = it.sha256 || it.sha1 || it.md5;
                    file(it, !hash ? '未核对' : hashes.get(hash) > 1 ? '摘要相同 · ' + hash.slice(0, 12) : '摘要已读取 · ' + hash.slice(0, 12));
                    details.append(list.lastElementChild);
                  }
                  if (group.length > 100) details.append(h('small', 'muted', '仅展示本组前 100 项'));
                }
                display();
                if (size <= 4194304 && group.length <= 20) button(heading, '核对内容', async b => {
                  if (!await confirmDialog({ title: '读取并核对本组文件', message: '将读取约 ' + fmtSize(size * group.length) + ' 并在内存中计算 SHA-256，不会修改云端文件。' }) || !valid()) return;
                  for (const item of group) {
                    const res = await request('digest', { fid: String(item.fid) });
                    if (!valid()) return;
                    if (res.size !== size) throw new Error('文件大小变化，请重新检查');
                    item.sha256 = res.sha256;
                  }
                  display();
                  b.remove();
                });
              }
              status.textContent = (more ? '已达 100 页上限，' : '') + '检查了 ' + seen.size + ' 个非空文件，有 ' + count + ' 组大小相同' + (count > 100 ? '，仅列出前 100 组' : '');
            } catch (e) {
              if (valid()) { stop.remove(); status.textContent = e.message || '无法完成检查'; }
            }
          });
        }
      }
      for (const key of keys) button(nav, toolNames[key], () => select(key)).dataset.key = key;
      select(initialKey, isDirectTab ? payload : pinTarget);
    }, signal);
  }
  return { open };
};
