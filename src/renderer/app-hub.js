'use strict';

window.QDLCoreModules = window.QDLCoreModules || {};
window.QDLCoreModules.hub = function (ctx) {
  var $ = ctx.$, API = ctx.API, HUB_POLL_MS = ctx.HUB_POLL_MS,
    state = ctx.state, el = ctx.el,
    hubUpdatePoll = ctx.hubUpdatePoll, hubFeedbackPoll = ctx.hubFeedbackPoll,
    optionalViews = ctx.optionalViews,
    h = ctx.h, icon = ctx.icon, fmtBytes = ctx.fmtBytes, fmtTime = ctx.fmtTime,
    trimMapLimit = ctx.trimMapLimit,
    toast = ctx.toast, recordDiag = ctx.recordDiag, reportError = ctx.reportError,
    banner = ctx.banner, clearBanner = ctx.clearBanner, hasActiveOverlay = ctx.hasActiveOverlay,
    openOverlay = ctx.openOverlay, applyRuntimeTuning = ctx.applyRuntimeTuning,
    startHubPollLoop = ctx.startHubPollLoop, finishHubPollAttempt = ctx.finishHubPollAttempt,
    stopHubPollLoop = ctx.stopHubPollLoop, getOptional = ctx.getOptional,
    disposeOptional = ctx.disposeOptional, pickDownloadDir = ctx.pickDownloadDir,
    setView = function () { return ctx.setView.apply(null, arguments); };

  var hubStartupTimer = null;

  /* ================================================================== *
   * 可选作者服务器（在线更新直链 / 脱敏性能日志 / 应用内反馈）
   *
   * 隐私硬约定：
   *  - 正式版默认关闭作者服务器连接，官方 Beta 固定启用脱敏遥测；
   *  - 开启后仅在 X25519+AES-256-GCM 端到端加密下上传经脱敏的非敏感摘要；
   *  - 更新清单经 Ed25519 验签，直链下载包经 SHA-256 校验后才落盘。
   * ================================================================== */

  function hubBridgeReady() {
    return !!API.injected && API.has('hub', 'setOptIn');
  }

  function hubAvailable() {
    return hubBridgeReady() && !(state.hub.config && state.hub.config.available === false);
  }

  function renderHubSettings() {
    var avail = hubAvailable();
    if (el.hubCard) el.hubCard.hidden = !avail;
    var navFb = $('nav-feedback');
    if (navFb) navFb.hidden = !avail || !state.settings.serverOptIn;
    if (state.view === 'feedback' && !state.settings.serverOptIn) setView('files');
    if (!avail) {
      if (state.view === 'feedback') setView('files');
      return;
    }
    var on = !!state.settings.serverOptIn;
    var required = !!(state.hub.config && state.hub.config.telemetryRequired);
    var needsConfirmation = on && !required && !state.settings.telemetryOptIn;
    var connectionLabel = $('hub-connection-label');
    if (connectionLabel) connectionLabel.textContent = required ? '作者服务器连接（Beta 强制启用 · 不可关闭）' : '作者服务器连接（可选）';
    var privacyNote = $('hub-privacy-note');
    if (privacyNote) privacyNote.textContent = required
      ? '重要提醒：当前为官方 Beta 测试版，强制上报脱敏的运行、错误与上传下载性能统计且应用内不可关闭（绝不采集文件名、路径、内容与账号凭据）。如不希望上报，请改用默认零外传的正式版或自行从公开源码编译。'
      : '开启后可检查更新、接收公告、提交反馈，并自动上报脱敏的运行、错误和传输性能统计。关闭连接将同时停止上报。';
    if (el.hubConsentNote) el.hubConsentNote.hidden = !needsConfirmation;
    if (el.hubStatusBadge) {
      el.hubStatusBadge.textContent = required ? 'Beta · 强制启用遥测（不可关闭）' : !on ? '已关闭 · 零外传'
        : (needsConfirmation ? '已连接 · 统计未启用' : '已开启 · 加密连接');
      el.hubStatusBadge.classList.toggle('hub-badge-on', on);
    }
    if (el.setHubOptIn) {
      el.setHubOptIn.hidden = required;
      Array.prototype.forEach.call(el.setHubOptIn.querySelectorAll('.seg'), function (b) {
        var active = (b.dataset.hubOptin === 'on') === on;
        b.classList.toggle('active', active);
        b.setAttribute('aria-checked', active ? 'true' : 'false');
        b.disabled = required || !hubBridgeReady() || !!state.hub.connectionChanging;
        if (b.dataset.hubOptin === 'on') {
          b.textContent = needsConfirmation ? '确认开启' : '开启连接';
        }
      });
    }
    var channel = $('hub-update-channel');
    if (channel) {
      channel.value = state.settings.updateChannel || (required ? 'beta' : 'stable');
      channel.disabled = state.hub.checking || state.hub.downloading || !!state.hub.installing;
    }
    var targeted = $('hub-ann-targeting');
    if (targeted) {
      targeted.checked = state.settings.announcementTargeting;
      targeted.disabled = !on;
    }
    var recipient = $('hub-ann-recipient');
    if (recipient) {
      var id = on && state.settings.announcementTargeting && state.hub.config && state.hub.config.announcementRecipient;
      recipient.hidden = !id;
      recipient.textContent = id ? '本设备公告编号：' + id : '';
    }
    if (el.btnHubCheck) el.btnHubCheck.disabled = !hubBridgeReady() || !on || state.hub.checking;
    if (el.btnHubLogs) el.btnHubLogs.disabled = !hubBridgeReady();
    if (el.hubCryptoText && state.hub.config && state.hub.config.cryptoSummary) {
      el.hubCryptoText.textContent = '链路安全：' + state.hub.config.cryptoSummary + ' · 节点：' + (state.hub.config.region || '海外节点');
    }
    if (!on && el.hubUpdatePanel) {
      el.hubUpdatePanel.hidden = true;
    }
  }

  function renderFeedbackView() {
    var ready = hubBridgeReady();
    var on = !!state.settings.serverOptIn;
    if (el.fbGateCard) el.fbGateCard.hidden = !ready || on;
    var disabled = !ready || !on || state.hub.submittingFeedback;
    if (el.fbCategory) el.fbCategory.disabled = !ready || !on;
    if (el.fbContact) el.fbContact.disabled = !ready || !on;
    if (el.fbMessage) el.fbMessage.disabled = !ready || !on;
    if (el.fbIncludeLogs) el.fbIncludeLogs.disabled = !ready || !on;
    if (el.fbBtnPreview) el.fbBtnPreview.disabled = !ready;
    if (el.fbBtnSubmit) el.fbBtnSubmit.disabled = disabled;
    if (el.fbBtnEnable) el.fbBtnEnable.disabled = !ready;
    if (el.fbBtnRefreshHistory) {
      el.fbBtnRefreshHistory.disabled = !ready || !on || state.hub.feedbackLoading || !API.has('hub', 'listFeedback');
    }
    var author = authorView();
    if (author) author.renderFeedbackHistory();
  }

  function authorView() {
    var entry = optionalViews.get('author');
    return entry && entry.view;
  }

  async function useAuthor(action) {
    if (!state.settings.serverOptIn) return null;
    var extra = Array.prototype.slice.call(arguments, 1);
    var author = await getOptional('author', { API, trimMapLimit, isHubRollback, isHubChannelSwitch, HUB_POLL_MS, applyRuntimeTuning, banner,
      canInstallHubUpdate, clearBanner, el, finishHubPollAttempt, fmtBytes, fmtTime, h, hubBridgeReady,
      hubFeedbackPoll, hubUpdatePoll, hasActiveOverlay, icon, openAnnouncementLink, openCurrentRelease, openOverlay,
      openUpdateSettings, renderFeedbackView, renderHubSettings, renderHubUpdateResult, reportError,
      state, toast });
    if (author && state.settings.serverOptIn) return author[action].apply(null, extra);
    return null;
  }

  function checkHubUpdate(options) { return useAuthor('checkHubUpdate', options); }
  function loadMyFeedback(options) { return useAuthor('loadMyFeedback', options); }
  function downloadHubUpdate(install) { return useAuthor('downloadHubUpdate', install); }
  function installHubUpdate(silent, cleanupSource) { return useAuthor('installHubUpdate', silent, cleanupSource); }
  function sendHubTelemetry(kind) { return useAuthor('sendHubTelemetry', kind); }
  function flushPendingTelemetry(minIntervalMs) {
    var author = authorView();
    if (author && typeof author.flushPendingTelemetry === 'function') {
      return author.flushPendingTelemetry(minIntervalMs);
    }
    return null;
  }
  function submitFeedbackForm() { return useAuthor('submitFeedbackForm'); }

  function currentHubCheck() {
    var author = authorView();
    return author && author.pendingCheck();
  }

  function resetAuthorUi() {
    stopHubPollLoop();
    disposeOptional('author');
    Object.assign(state.hub, {
      latest: null, checking: false, applyingHotfix: false, downloading: false, installing: false,
      downloadedPath: '', downloadedVersion: '', downloadedAssetKey: '', downloadedManaged: false, submittingFeedback: false, feedbackLoading: false,
      feedbackLoaded: false, feedbackItems: [], feedbackError: '', replyingId: null, unreadReplies: 0
    });
    ['hub-update', 'hub-live-banner', 'hub-hot-ui'].forEach(clearBanner);
    if (el.feedbackBadge) el.feedbackBadge.hidden = true;
    if (el.hubDlProgress) el.hubDlProgress.hidden = true;
    if (el.fbHistoryList) el.fbHistoryList.textContent = '';
    if (el.fbHistorySummary) el.fbHistorySummary.textContent = '';
    if (el.fbMessage) el.fbMessage.value = '';
    if (el.fbContact) el.fbContact.value = '';
    if (el.fbStatus) el.fbStatus.textContent = '';
    if (el.hubUpdateSummary) el.hubUpdateSummary.textContent = '开启连接后可检查更新和公告。';
    renderHubUpdateResult(null);
  }

  async function setHubOptIn(wantOn, opts) {
    var o = opts || {};
    var on = !!wantOn;
    if (!hubBridgeReady()) {
      toast('warn', '当前环境未接入服务器模块');
      return false;
    }
    if (state.hub.connectionChanging) return false;
    if (state.hub.config && state.hub.config.telemetryRequired) return on;
    var wasReporting = state.settings.telemetryOptIn;
    if (on && state.settings.serverOptIn && wasReporting) return true;
    state.hub.connectionChanging = true;
    renderHubSettings();
    try {
      var cfg = await API.hub.setOptIn({ optIn: on, includeTelemetry: on });
      state.settings.serverOptIn = cfg && typeof cfg.optIn === 'boolean' ? cfg.optIn : on;
      on = state.settings.serverOptIn;
      state.settings.telemetryOptIn = !!(cfg && cfg.telemetryOptIn);
      if (wasReporting !== state.settings.telemetryOptIn) state.hub.telemetrySent = false;
      if (on && !wasReporting && state.settings.telemetryOptIn) sendHubTelemetry('opt_in');
      state.settings.serverPrompted = true;
      if (cfg && typeof cfg === 'object') state.hub.config = cfg;
      renderHubSettings();
      renderFeedbackView();
      if (!o.silent) {
        toast(on ? 'ok' : 'info', on
          ? '已开启作者服务器连接，运行与传输统计将自动脱敏上报'
          : '已关闭作者服务器连接并停止自动上报');
      }
      if (on && !o.skipProbe) {
        startHubPollLoop();
        checkHubUpdate({ silent: true });
        loadMyFeedback({ silent: true, background: state.view !== 'feedback' });
      } else if (!on) {
        resetAuthorUi();
      }
      return true;
    } catch (err) {
      reportError(err, '更新连接设置失败');
      renderFeedbackView();
      return false;
    } finally {
      state.hub.connectionChanging = false;
      renderHubSettings();
    }
  }

  function isHubRollback(info) {
    if (!info || info.hasUpdate) return false;
    return !!(
      info.rollbackRecommended ||
      info.recommendedRollback ||
      info.recalled ||
      info.action === 'downgrade' ||
      info.updateState === 'rollback_recommended' ||
      (info.versionAheadOfLatest && info.forceUpgrade) ||
      (!info.hasUpdate && info.forceUpgrade && info.latestVersion && info.latestVersion !== info.currentVersion)
    );
  }

  function isHubChannelSwitch(info) {
    if (!info || info.hasUpdate || isHubRollback(info)) return false;
    return !!(
      info.versionAheadOfLatest &&
      info.latestVersion &&
      info.latestVersion !== info.currentVersion &&
      (info.channel === 'stable' || state.settings.updateChannel === 'stable')
    );
  }

  function renderHubUpdateResult(info) {
    if (!el.hubUpdatePanel) return;
    if (!info) { el.hubUpdatePanel.hidden = true; return; }
    el.hubUpdatePanel.hidden = false;
    var rollback = isHubRollback(info);
    var channelSwitch = isHubChannelSwitch(info);
    var actionable = !!(info.hasUpdate || rollback || channelSwitch);
    if (el.hubUpdateTitle) {
      if (info.hasUpdate) {
        el.hubUpdateTitle.textContent = '发现新版本 v' + info.latestVersion + '（当前 v' + info.currentVersion + '）';
      } else if (rollback) {
        el.hubUpdateTitle.textContent = '当前版本 v' + info.currentVersion + ' 已撤回，请回退至稳定版 v' + info.latestVersion;
      } else if (channelSwitch) {
        el.hubUpdateTitle.textContent = '当前测试版 v' + info.currentVersion + ' 高于稳定版 v' + info.latestVersion;
      } else {
        el.hubUpdateTitle.textContent = '已是最新版本 v' + info.currentVersion;
      }
    }
    if (el.hubUpdateMeta) {
      var metaParts = [];
      if (info.releaseDate) metaParts.push(info.releaseDate);
      if (info.signatureVerified) metaParts.push('Ed25519 验签通过');
      if (info.serverRegion) metaParts.push(info.serverRegion);
      if (info.tuning && info.tuning.version > 0) metaParts.push('热配置 v' + info.tuning.version);
      if (info.hotUi && info.hotUi.activeVersion) metaParts.push('热更 UI ' + info.hotUi.activeVersion);
      el.hubUpdateMeta.textContent = metaParts.join(' · ');
    }
    if (el.hubUpdateNotice) {
      if (info.notice) {
        el.hubUpdateNotice.hidden = false;
        el.hubUpdateNotice.textContent = '作者公告：' + info.notice;
      } else {
        el.hubUpdateNotice.hidden = true;
        el.hubUpdateNotice.textContent = '';
      }
    }
    if (el.hubUpdateChangelog) {
      el.hubUpdateChangelog.textContent = info.changelog || '（暂无更新说明）';
    }
    var rec = actionable && info.recommendedAsset && info.recommendedAsset.filename ? info.recommendedAsset : null;
    var isAppImage = info.installType === 'appimage' || /^linux-.*-appimage$/i.test(info.recommendedAssetKey || '');
    var isAur = info.installType === 'aur';
    var isDocker = info.installType === 'docker';
    var isWeb = info.installType === 'web' || (typeof window !== 'undefined' && window.qk && window.qk.runtime === 'web' && !isDocker);
    var canAuto = canInstallHubUpdate(info);
    if (el.btnHubUpdateAll) {
      el.btnHubUpdateAll.hidden = !canAuto;
      el.btnHubUpdateAll.disabled = state.hub.downloading || !!state.hub.installing;
      el.btnHubUpdateAll.textContent = state.hub.installing
        ? '正在自动替换并重启…'
        : state.hub.downloading
          ? '正在下载并校验…'
          : rollback
            ? ('一键回退至 v' + info.latestVersion)
            : channelSwitch
              ? ('切换回稳定版 v' + info.latestVersion)
              : ('一键更新到 v' + info.latestVersion);
    }
    if (el.btnHubDownload) {
      el.btnHubDownload.hidden = !rec;
      el.btnHubDownload.disabled = state.hub.downloading || !!state.hub.installing;
      el.btnHubDownload.classList.toggle('btn-ghost', canAuto);
      if (rec) {
        el.btnHubDownload.textContent = canAuto
          ? ('仅下载安装包（' + (rec.size ? fmtBytes(rec.size) : rec.filename) + '）')
          : ('直链下载 ' + rec.filename + (rec.size ? '（' + fmtBytes(rec.size) + '）' : ''));
      }
    }
    if (el.hubUpdateFallbackHint) {
      if (!rec && actionable) {
        el.hubUpdateFallbackHint.hidden = false;
        el.hubUpdateFallbackHint.textContent = isAur
          ? '当前为 Arch Linux (AUR) 安装，请使用包管理器升级：yay -Syu quark-drive-lite-bin（或 paru -Syu / makepkg -si），也可前往 GitHub Releases 查看版本说明。'
          : isDocker
            ? '当前运行于 Docker 容器内，请在宿主机执行 docker compose pull && docker compose up -d 拉取最新多架构镜像完成升级。'
            : isWeb
              ? '当前运行于无桌面静态 Web 服务端，请前往 GitHub Releases 下载对应架构的 -Web.tar.gz 替换 quark-web 二进制后重启服务。'
              : isAppImage
                ? '当前运行的是 Linux AppImage 便携版（因打包了完整 WebKitGTK/GTK3 运行库约 80 MB，不走海外中转直链）。请点击下方按钮前往 GitHub Releases 下载对应 .AppImage 覆盖即可；如使用 Ubuntu/Debian 或 Fedora/RHEL，也可改用约 5 MB 的 .deb / .rpm 安装包以获得应用内更新。'
                : '当前系统架构对应的安装包未托管在海外中转服务器，请点击下方按钮前往 GitHub Releases 页面下载完整安装包。';
      } else {
        el.hubUpdateFallbackHint.hidden = true;
        el.hubUpdateFallbackHint.textContent = '';
      }
    }
    if (el.btnHubGithub) {
      var showGithub = actionable || (!rec && isAppImage);
      el.btnHubGithub.hidden = !showGithub;
      if (showGithub) {
        var primaryGithub = !rec;
        el.btnHubGithub.classList.toggle('btn-primary', primaryGithub);
        el.btnHubGithub.classList.toggle('btn-ghost', !primaryGithub);
        if (primaryGithub) {
          el.btnHubGithub.textContent = isAppImage
            ? '前往 GitHub Releases 下载 AppImage'
            : '前往 GitHub Releases 下载';
        } else {
          el.btnHubGithub.textContent = 'GitHub Releases 备用下载';
        }
      }
    }
    if (el.btnHubOpenPkg) {
      el.btnHubOpenPkg.hidden = !state.hub.downloadedPath;
      if (state.hub.downloadedPath) {
        el.btnHubOpenPkg.textContent = canInstallHubUpdate(info) ? '一键安装并升级' : '打开安装包';
      }
    }
    if (el.btnHubReveal) {
      el.btnHubReveal.hidden = !state.hub.downloadedPath;
    }
  }

  function canInstallHubUpdate(info) {
    if (!info || (!info.hasUpdate && !isHubRollback(info) && !isHubChannelSwitch(info)) || !info.recommendedAsset || !API.has('hub', 'installUpdate')) return false;
    var key = info.recommendedAssetKey || '';
    var filename = info.recommendedAsset.filename || '';
    return /^macos-/.test(key) && /[.](?:zip|dmg)$/i.test(filename) ||
      /^windows-(?:x64|arm64)-(?:setup|msi)$/.test(key) && /[.](?:exe|msi)$/i.test(filename) ||
      /^windows-(?:x64|arm64)-portable$/.test(key) && /[.]zip$/i.test(filename) ||
      /^linux-(?:x64|arm64)-appimage$/.test(key) && /[.]appimage$/i.test(filename) ||
      /^linux-.*-deb$/.test(key) && /[.]deb$/i.test(filename) ||
      /^linux-.*-rpm(?:-github)?$/.test(key) && /[.]rpm$/i.test(filename);
  }

  function collectActiveTransfersForFeedback() {
    return (state.transfers || []).filter(function (t) {
      return t && (t.status === 'running' || t.status === 'pending');
    }).slice(0, 6).map(function (t) {
      return {
        kind: t.kind,
        sizeBytes: Number(t.size) || 0,
        transferredBytes: Number(t.transferred) || 0,
        speedBps: Number(t.speed) || 0
      };
    });
  }

  async function openHubLogPreviewModal() {
    if (!API.has('hub', 'logPreview')) return toast('info', '此环境暂不支持运行诊断');
    var res;
    try {
      res = await API.hub.logPreview({
        includeFeedbackContext: true,
        activeTransfers: collectActiveTransfersForFeedback()
      });
    } catch (err) { return reportError(err, '读取本机诊断失败'); }
    var logs = res && Array.isArray(res.logs) ? res.logs : [];
    var calls = res && Array.isArray(res.calls) ? res.calls : [];
    var labels = {
      'fs.list': '浏览文件', 'fs.info': '文件详情', 'fs.search': '搜索文件', 'fs.category': '分类浏览',
      'fs.library': '文件工具', 'fs.dirDetail': '目录统计', 'fs.storageDetail': '空间用量',
      'preview.open': '打开预览', 'preview.close': '关闭预览', 'preview.read': '读取预览',
      'transfer.download': '新建下载', 'transfer.upload': '新建上传', 'transfer.sync': '同步进度',
      'auth.verify': '验证登录', 'auth.status': '登录状态', 'auth.quota': '剩余空间',
      'auth.qrStart': '生成二维码', 'auth.qrPoll': '等待扫码', 'auth.getUserInfo': '账号信息',
      'settings.get': '读取设置', 'settings.set': '保存设置', 'recycle.list': '浏览回收站'
    };
    calls.sort(function (a, b) { return b.errorCount - a.errorCount || b.slowCount - a.slowCount || b.count - a.count; });
    await new Promise(function (resolve) {
      openOverlay(function (ui) {
        ui.setResolve(resolve);
        ui.panel.classList.add('diagnostic-panel');
        var head = h('div', 'dlg-head');
        head.append(icon('shield', 'dlg-ic'), h('h3', 'dlg-title', '运行诊断'));
        var body = h('div', 'dlg-body');
        body.appendChild(h('p', 'dlg-msg', '本次启动以来的操作统计。耗时包括等待网络的时间，取消单独统计。'));
        var metrics = h('div', 'diag-metrics');
        [['count','调用'],['successCount','成功'],['errorCount','失败'],['cancelCount','取消'],['slowCount','慢调用']].forEach(function (pair) {
          var cell = h('div', null, pair[1]);
          cell.appendChild(h('strong', null, String(calls.reduce(function (sum, row) { return sum + (Number(row[pair[0]]) || 0); }, 0))));
          metrics.appendChild(cell);
        });
        var filter = h('label', 'diag-filter');
        var failures = h('input');
        failures.type = 'checkbox';
        filter.append(failures, h('span', null, '只看失败或慢调用'));
        var wrap = h('div', 'diag-wrap');
        var table = h('table');
        var header = h('tr');
        ['操作','调用','失败','慢调用','平均','最长'].forEach(function (txt) { header.appendChild(h('th', null, txt)); });
        var thead = h('thead');
        thead.appendChild(header);
        var rows = h('tbody');
        table.append(thead, rows);
        var empty = h('p', 'muted');
        function draw() {
          rows.replaceChildren();
          var selected = calls.filter(function (r) { return !failures.checked || r.errorCount || r.slowCount; });
          selected.forEach(function (r) {
            var tr = h('tr');
            tr.title = r.method;
            [(labels[r.method] || r.method) + (r.background ? ' · 后台' : ''), r.count, r.errorCount, r.slowCount, r.meanMs + ' ms', r.maxMs + ' ms'].forEach(function (v) {
              tr.appendChild(h('td', null, String(v)));
            });
            rows.appendChild(tr);
          });
          empty.hidden = !!selected.length;
          table.hidden = !selected.length;
          empty.textContent = failures.checked ? '暂无失败或慢调用' : '尚无操作统计';
        }
        failures.addEventListener('change', draw);
        draw();
        wrap.append(table, empty);
        var detail = h('details', 'diag-events');
        detail.append(h('summary', null, '脱敏日志与反馈上下文（' + logs.length + ' 条）'),
          h('pre', 'log-preview-pre', logs.length ? JSON.stringify(logs, null, 2) : '暂无运行日志记录'));
        body.append(metrics, filter, wrap, detail);
        var foot = h('div', 'dlg-foot');
        var ok = h('button', 'btn btn-primary', '关闭');
        ok.type = 'button';
        ok.addEventListener('click', function () { ui.close(); });
        foot.appendChild(ok);
        ui.panel.append(head, body, foot);
      });
    });
  }

  var TUTORIAL_STEPS = [
    {
      icon: 'folder',
      title: '欢迎使用夸克网盘极简版',
      showVersion: true,
      sub: '基于 Tauri 2 + Rust 原生打造，轻巧流畅、零广告干扰，30 秒即可轻松上手。',
      points: [
        { icon: 'arrow-up', title: '深层目录高效导航', desc: '支持后退 / 前进 / 上一级按钮、深层面包屑「···」下拉一键跳级，以及鼠标滚轮与 Alt+↑ / Backspace 快捷键。' },
        { icon: 'info', title: '文件夹真实大小自动统计', desc: '进入任意目录即自动在主列表回填文件夹真实大小，无需逐个点开；支持多选合计与列表 / 网格双视图切换。' },
        { icon: 'search', title: '快筛、搜索与键盘流', desc: '按文件夹 / 图片 / 视频 / 文档 / 音频 / 压缩包一键筛选；Ctrl/⌘+F 快速搜索，F2 重命名，支持拖拽直接上传。' }
      ]
    },
    {
      icon: 'transfer',
      title: '自研高速并发传输与整目录下载',
      sub: 'Rust 事件驱动并发引擎，空闲零轮询，大文件断点续传与校验一步到位。',
      points: [
        { icon: 'download', title: '支持整个文件夹递归批量下载', desc: '可直接下载单个或多个文件夹（及混合选中），自动保留嵌套子目录结构；也支持每次询问或按项指定下载位置。' },
        { icon: 'upload', title: '不设死的并发调节', desc: '可在设置中自由调整上传/下载并发数与分片连接数，超出推荐阈值时自动提醒，兼顾极速与稳定。' },
        { icon: 'refresh', title: '实时传输胶囊与自动刷新', desc: '活跃传输时子工具栏常驻速度与进度胶囊；上传/删除文件夹后即时响应并自动同步目录与剩余空间。' }
      ]
    },
    {
      icon: 'file-archive',
      title: '五大极简实用云工具',
      sub: '把高频刚需云工具收纳得恰到好处，保持极简清爽不臃肿。',
      points: [
        { icon: 'file-archive', title: '压缩包云解压与在线浏览', desc: '在 zip / rar / 7z 等压缩包上点击云解压，支持包内目录钻取、密码解锁、勾选部分解压、同名覆盖与实时进度。' },
        { icon: 'history', title: '增强文件详情与历史版本', desc: '打开右侧详情抽屉查看云端路径、媒体时长/帧率、来源与一键复制 MD5/SHA-1，并支持展开恢复历史版本。' },
        { icon: 'trash', title: '空间占用明细与轻量回收站', desc: '点击左下角「剩余可用空间」卡片查看分类占用占比；左侧「回收站」支持还原、彻底删除或一键清空释放空间。' }
      ]
    },
    {
      icon: 'shield',
      title: '隐私安全承诺与可选在线更新',
      sub: '你的网盘数据与登录凭据始终由你自己掌控。',
      points: [
        { icon: 'lock', title: '凭据本地加密 · 零外泄', desc: '扫码登录在独立原生窗口完成，Cookie 经 AES-256-GCM 加密存放在本机资料目录，所有网盘请求直连夸克官方接口。' },
        { icon: 'cloud', title: '自动更新检测与双向意见反馈', desc: '可选开启作者服务器连接：启动及运行期间自动静默检测新版本与作者回复提醒，支持直链验签下载和反馈历史追问；关闭则严格零外传。' },
        { icon: 'settings', title: '随时可重看本教程', desc: '之后可随时前往「设置 → 版本与运行环境 → 查看使用教程」再次打开，祝你使用愉快！' }
      ]
    }
  ];

  function showOnboardingTutorial(opts) {
    var o = opts || {};
    return new Promise(function (resolve) {
      var settled = false;
      var step = 0;
      var markDone = function (result) {
        if (settled) return;
        settled = true;
        if (!state.settings.tutorialSeen && API.injected && API.has('settings', 'set')) {
          state.settings.tutorialSeen = true;
          API.settings.set({ tutorialSeen: true }).catch(function () { /* 静默 */ });
        } else {
          state.settings.tutorialSeen = true;
        }
        resolve(result);
      };
      openOverlay(function (ui) {
        ui.setResolve(function (val) { markDone(val || 'skipped'); });
        ui.panel.classList.add('dlg-tutorial');

        var head = h('div', 'tut-head');
        var badge = h('span', 'tut-badge');
        badge.appendChild(icon('cloud'));
        badge.appendChild(h('span', null, '新手使用教程'));
        var counter = h('span', 'tut-step-counter', '1 / ' + TUTORIAL_STEPS.length);
        head.appendChild(badge);
        head.appendChild(counter);
        ui.panel.appendChild(head);

        var body = h('div', 'tut-body');
        var hero = h('div', 'tut-hero');
        var heroIc = h('div', 'tut-hero-ic');
        var heroText = h('div', 'tut-hero-text');
        var titleEl = h('h3', 'tut-title', '');
        var subEl = h('p', 'tut-sub', '');
        heroText.appendChild(titleEl);
        heroText.appendChild(subEl);
        hero.appendChild(heroIc);
        hero.appendChild(heroText);
        body.appendChild(hero);

        var pointsBox = h('div', 'tut-points');
        body.appendChild(pointsBox);

        var dotsBox = h('div', 'tut-dots');
        TUTORIAL_STEPS.forEach(function (_, idx) {
          var dot = h('button', 'tut-dot');
          dot.type = 'button';
          dot.setAttribute('aria-label', '第 ' + (idx + 1) + ' 步');
          dot.addEventListener('click', function () {
            step = idx;
            paint();
          });
          dotsBox.appendChild(dot);
        });
        body.appendChild(dotsBox);
        ui.panel.appendChild(body);

        var foot = h('div', 'tut-foot');
        var skipBtn = h('button', 'btn btn-ghost', '全部跳过');
        skipBtn.type = 'button';
        skipBtn.id = 'tut-btn-skip';
        skipBtn.addEventListener('click', function () { ui.close('skipped'); });
        foot.appendChild(skipBtn);

        var right = h('div', 'tut-foot-right');
        var prevBtn = h('button', 'btn', '上一步');
        prevBtn.type = 'button';
        prevBtn.id = 'tut-btn-prev';
        prevBtn.addEventListener('click', function () {
          if (step > 0) { step -= 1; paint(); }
        });
        var nextBtn = h('button', 'btn btn-primary', '下一步');
        nextBtn.type = 'button';
        nextBtn.id = 'tut-btn-next';
        nextBtn.dataset.autofocus = '1';
        nextBtn.addEventListener('click', function () {
          if (step < TUTORIAL_STEPS.length - 1) {
            step += 1;
            paint();
          } else {
            ui.close('completed');
          }
        });
        var folderBtn = h('button', 'btn', '选择下载目录');
        folderBtn.type = 'button';
        folderBtn.hidden = true;
        folderBtn.addEventListener('click', pickDownloadDir);
        right.appendChild(prevBtn);
        right.appendChild(folderBtn);
        right.appendChild(nextBtn);
        foot.appendChild(right);
        ui.panel.appendChild(foot);

        function paint() {
          var s = TUTORIAL_STEPS[step];
          counter.textContent = (step + 1) + ' / ' + TUTORIAL_STEPS.length;
          heroIc.textContent = '';
          heroIc.appendChild(icon(s.icon));
          var ver = (state.appInfo && state.appInfo.version) ? (' v' + state.appInfo.version) : '';
          titleEl.textContent = s.showVersion ? (s.title + ver) : s.title;
          subEl.textContent = s.sub;
          pointsBox.textContent = '';
          s.points.forEach(function (pt) {
            var card = h('div', 'tut-point');
            card.appendChild(icon(pt.icon));
            var t = h('div', 'tut-point-text');
            t.appendChild(h('div', 'tut-point-title', pt.title));
            t.appendChild(h('div', 'tut-point-desc', pt.desc));
            card.appendChild(t);
            pointsBox.appendChild(card);
          });
          Array.prototype.forEach.call(dotsBox.children, function (d, i) {
            d.classList.toggle('active', i === step);
          });
          prevBtn.hidden = step === 0;
          var isLast = step === TUTORIAL_STEPS.length - 1;
          folderBtn.hidden = !isLast || !state.appInfo || state.appInfo.platform !== 'macos';
          nextBtn.textContent = isLast ? (o.manual ? '知道了' : '开始使用') : '下一步';
          skipBtn.hidden = isLast;
        }
        paint();
      });
    });
  }

  var updateSettingsVisit = 0;
  async function openUpdateSettings() {
    var visit = ++updateSettingsVisit;
    setView('settings');
    var waitingForCheck = !!(currentHubCheck() || (!state.hub.latest && state.settings.serverOptIn));
    function reveal(useResult) {
      if (state.view !== 'settings' || visit !== updateSettingsVisit) return;
      var choices = useResult
        ? [el.btnHubDownload, el.btnHubGithub, el.hubUpdatePanel, el.hubUpdateSummary, el.btnHubCheck]
        : [el.hubUpdateSummary, el.btnHubCheck];
      var target = choices.find(function (element) {
          return element && !element.hidden && typeof element.scrollIntoView === 'function'
            && (!element.closest || !element.closest('[hidden]'));
        });
      if (!target) return;
      target.scrollIntoView({ block: 'center' });
      if (target.tagName === 'BUTTON' && !target.disabled) target.focus({ preventScroll: true });
    }
    requestAnimationFrame(function () { reveal(!waitingForCheck); });
    recordDiag('info', 'hub', 'UPDATE_FLOW', '', { meta: { phase: 'settings_open' } });
    if (waitingForCheck) {
      var result = await checkHubUpdate({ silent: true });
      requestAnimationFrame(function () { reveal(!!result); });
    }
  }

  async function openCurrentRelease() {
    var release = state.hub.latest;
    try {
      if (release && release.hasUpdate && release.channel === 'beta' && API.has('hub', 'openExternalUrl')
          && /^\d+\.\d+\.\d+-beta\.\d+$/.test(release.latestVersion)) {
        await API.hub.openExternalUrl({ url: 'https://github.com/xiaodianshiuwu/QuarkDriveLite/releases/tag/v' + encodeURIComponent(release.latestVersion) });
      } else if (API.has('hub', 'openReleasePage')) {
        await API.hub.openReleasePage();
      } else {
        toast('info', '请访问 GitHub Releases 下载最新安装包');
      }
    } catch (err) {
      reportError(err, '打开 GitHub 发布页失败');
    }
  }

  function openAnnouncementLink(url, action) {
    var releases = /^https:\/\/github\.com\/xiaodianshiuwu\/(?:quark-drive-lite|QuarkDriveLite)\/releases(?:[/?#]|$)/i;
    if (action === 'update' || !url || releases.test(url) || !API.has('hub', 'openExternalUrl')) {
      recordDiag('info', 'hub', 'UPDATE_FLOW', '', { meta: { phase: 'notice_click' } });
      return openUpdateSettings();
    }
    return API.hub.openExternalUrl({ url: url }).catch(openUpdateSettings);
  }

  function showServerOptInModal() {
    return new Promise(function (resolve) {
      var settled = false;
      var commit = function (choice) {
        if (settled) return;
        settled = true;
        setHubOptIn(choice).then(function () { resolve(choice); });
      };
      openOverlay(function (ui) {
        ui.setResolve(function (val) {
          commit(val === true);
        });
        var head = h('div', 'dlg-head');
        head.appendChild(icon('shield', 'dlg-ic'));
        head.appendChild(h('h3', 'dlg-title', '连接作者服务器（可选）'));
        ui.panel.appendChild(head);

        var body = h('div', 'dlg-body');
        body.appendChild(h('p', 'dlg-msg', '是否开启可选的「连接作者服务器」功能？本功能完全自愿，可随时在设置中开启或关闭。'));

        var ul = h('ul', 'optin-list');
        ul.appendChild(h('li', null, '不开启承诺：选择「暂不开启」后，客户端底层严格拦截，绝对不会向作者服务器发送任何请求或数据。'));
        ul.appendChild(h('li', null, '开启后作用：① 接收作者最新更新日志、公告通知并直链下载经签名与 SHA-256 校验的安装包；② 在侧边栏「反馈」直接向作者反馈问题（可自选是否附带脱敏日志）。'));
        ul.appendChild(h('li', null, '连接还会自动上报脱敏的运行、错误和传输性能统计，用于定位问题。关闭连接可停止上报并丢弃待发送的样本。'));
        body.appendChild(ul);

        var note = h('div', 'optin-callout');
        note.appendChild(h('strong', null, '海外服务器提示：'));
        note.appendChild(document.createTextNode('该服务器位于海外节点（日本东京），国内直连可能出现连接失败或卡顿；如果您有梯子/代理开启后一般即可顺畅连接，没有也没关系，完全不影响网盘本地核心使用。'));
        body.appendChild(note);
        ui.panel.appendChild(body);

        var foot = h('div', 'dlg-foot');
        var declineBtn = h('button', 'btn', '暂不开启（零外传）');
        declineBtn.type = 'button';
        declineBtn.id = 'optin-btn-decline';
        declineBtn.addEventListener('click', function () { ui.close(false); });
        var acceptBtn = h('button', 'btn btn-primary', '开启连接并允许统计上报');
        acceptBtn.type = 'button';
        acceptBtn.id = 'optin-btn-accept';
        acceptBtn.addEventListener('click', function () { ui.close(true); });
        foot.appendChild(declineBtn);
        foot.appendChild(acceptBtn);
        ui.panel.appendChild(foot);
      });
    });
  }

  async function initHubOnBoot() {
    if (!hubBridgeReady()) {
      renderHubSettings();
      renderFeedbackView();
      return;
    }
    try {
      var cfg = await API.hub.config();
      if (cfg && typeof cfg === 'object') {
        state.hub.config = cfg;
        state.settings.serverOptIn = cfg.optIn === true;
        state.settings.telemetryOptIn = cfg.telemetryOptIn === true;
        state.settings.serverPrompted = cfg.prompted === true;
        if (cfg.telemetryRequired && !state.settings.updateChannel) state.settings.updateChannel = 'beta';
      }
    } catch (_) { /* 静默 */ }
    renderHubSettings();
    renderFeedbackView();

    if (!hubAvailable()) {
      renderHubSettings();
      renderFeedbackView();
      return;
    }
    if (!API.isMock && !state.settings.serverPrompted) {
      await showServerOptInModal();
      return;
    }
    if (state.hub.config && state.hub.config.telemetryRequired) {
      try {
        if (!localStorage.getItem('qk-beta-telemetry-notice')) {
          toast('warn', '重要提醒：当前为官方 Beta 测试版，强制启用脱敏运行与传输诊断遥测且应用内不可关闭（不采集文件与账号信息）。如需关闭请改用正式版。', 14000);
          localStorage.setItem('qk-beta-telemetry-notice', 'shown');
        }
      } catch (_) { /* 设置页仍会显示说明 */ }
    }
    if (state.settings.serverOptIn) {
      startHubPollLoop();
      checkHubUpdate({ silent: true });
      loadMyFeedback({ silent: true, background: true });
      hubStartupTimer = setTimeout(function () {
        hubStartupTimer = null;
        if (state.settings.telemetryOptIn && !state.hub.telemetrySent) sendHubTelemetry('startup');
      }, 4500);
    }
  }


  return {
    hubBridgeReady: hubBridgeReady,
    renderHubSettings: renderHubSettings,
    renderFeedbackView: renderFeedbackView,
    authorView: authorView,
    checkHubUpdate: checkHubUpdate,
    loadMyFeedback: loadMyFeedback,
    downloadHubUpdate: downloadHubUpdate,
    installHubUpdate: installHubUpdate,
    flushPendingTelemetry: flushPendingTelemetry,
    submitFeedbackForm: submitFeedbackForm,
    currentHubCheck: currentHubCheck,
    resetAuthorUi: resetAuthorUi,
    setHubOptIn: setHubOptIn,
    renderHubUpdateResult: renderHubUpdateResult,
    canInstallHubUpdate: canInstallHubUpdate,
    openHubLogPreviewModal: openHubLogPreviewModal,
    showOnboardingTutorial: showOnboardingTutorial,
    openCurrentRelease: openCurrentRelease,
    showServerOptInModal: showServerOptInModal,
    initHubOnBoot: initHubOnBoot,
    clearStartupTimer: function () {
      if (hubStartupTimer !== null) {
        clearTimeout(hubStartupTimer);
        hubStartupTimer = null;
      }
    }
  };
};
