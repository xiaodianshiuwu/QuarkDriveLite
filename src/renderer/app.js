'use strict';
/**
 * src/renderer/app.js —— 视图层（纯原生 DOM，无框架）
 *
 * 依赖：window.QKAPI（api.js 提供），绝不直接访问 window.qk。
 * 只负责渲染与交互；所有网络/磁盘操作都交给桥接层。
 */

(function () {
  var API = window.QKAPI;
  // UI-only preferences. Default to the new P1 layout while preserving a 1-click switch
  // back to Classic in Settings without losing view state or running transfers.
  var layoutKey = 'qdl.renderer.layout.v1';
  var denseKey = 'qdl.renderer.dense.v1';
  var useP1 = true, compactQueue = true, shortcutRevision = 0;
  try {
    useP1 = window.localStorage.getItem(layoutKey) !== 'classic';
    compactQueue = window.localStorage.getItem(denseKey) !== 'no';
  } catch (_) { /* A restricted webview can still switch for this session. */ }
  document.documentElement.dataset.layout = useP1 ? 'p1' : 'classic';
  if (window.qk && window.qk.runtime === 'tauri' && window.qk.platform === 'darwin') {
    document.documentElement.dataset.macosOverlay = '1';
  }

  /* ================================================================== *
   * 常量与状态
   * ================================================================== */

  var PAGE_SIZE = 100;
  var VIRTUAL_OVERSCAN = 8;      // 只挂载可见行及前后缓冲行
  var ROOT_FID = '0';
  var TASK_POLL_MS = 600;
  var TASK_POLL_MAX = 40;       // 最多轮询 40 次（约 24s）
  var DIR_CACHE_TTL = 45000;    // 目录 SWR 内存缓存 45 秒
  var DIR_CACHE_MAX = 30;       // 最多缓存 30 个目录
  var AUTO_REFRESH_MS = 60000;  // 文件列表每 60 秒后台静默刷新
  var QUOTA_REFRESH_MS = 90000; // 账号状态与剩余空间每 90 秒（1~2 分钟）后台同步一次
  var BULK_REFRESH_MS = 15000;  // 传输任务 >= 10 个时按 15 秒节流刷新
  var HUB_POLL_MS = 15 * 60 * 1000; // 开启作者服务器后每 15 分钟静默检测更新与作者新回复
  var HUB_POLL_TICK_MS = 30 * 1000;
  var DEFAULT_SORT = 'file_type:asc,updated_at:desc';

  var STATUS_TEXT = {
    pending: '等待中', running: '进行中', paused: '已暂停',
    error: '失败', done: '已完成', canceled: '已取消'
  };

  var state = {
    view: 'files',                 // files | recycle | transfers | chat | settings | feedback
    fid: ROOT_FID,                 // 当前目录
    crumbs: [{ fid: ROOT_FID, name: '全部文件' }],
    history: [],                   // 前进/后退导航栈
    historyIndex: -1,
    mode: 'browse',                // browse | search
    keyword: '',
    category: '',
    filter: 'all',                 // all | dir | image | video | doc | audio | archive
    sortBy: DEFAULT_SORT,
    viewMode: 'list',              // list | grid
    inspectorOpen: false,
    inspectorFid: '',
    focusIndex: -1,
    items: [],                     // 已加载的条目（按顺序）
    itemMap: Object.create(null),                   // fid -> FileItem
    page: 0,
    hasMore: false,
    total: -1,
    loading: false,
    loadedOnce: false,
    selected: new Set(),
    lastIndex: -1,
    account: null,
    quota: null,
    appInfo: null,
    settings: {
      downloadDir: '',
      askDownloadDir: false,
      uploadConcurrency: 3,
      downloadConcurrency: 2,
      downloadParallel: 16,
      downloadStrategy: 'auto',
      downloadChannel: 'standard',
      backgroundMetadataTimeoutSeconds: 10,
      uploadPartConcurrency: 4,
      allowHttpTransfer: false,
      theme: 'light',
      aiBetaEnabled: false,
      serverOptIn: false,
      telemetryOptIn: false,
      updateChannel: 'stable',
      announcementTargeting: false,
      serverPrompted: false,
      tutorialSeen: false,
      clipboardShareDetect: false,
      shareLinksEnabled: false,
      cloudArchiveEnabled: false,
      featurePreset: 'minimal',
      featuresConfigured: true,
      featureRevision: 0,
      viewMode: 'list',
      sortBy: DEFAULT_SORT
    },
    searchOrigin: null,
    silentLoading: false,
    hub: {
      config: null,
      checking: false,
      downloading: false,
      latest: null,
      downloadedPath: '',
      submittingFeedback: false,
      telemetrySent: false,
      feedbackItems: [],
      feedbackLoading: false,
      feedbackLoaded: false,
      feedbackHasMore: false,
      feedbackTotal: 0,
      feedbackNextCursor: null,
      feedbackError: '',
      replyingId: null,
      unreadReplies: 0,
      dismissedUpdateVersion: '',
      dismissedNotice: ''
    },
    transfers: [],
    transfersLoaded: false,
    transferFilter: 'all',
    transferQuery: '',
    transfersDirty: false,
    transferSummary: null,
    shareMetrics: {
      shareParseOk: 0,
      shareParseErr: 0,
      shareSaveOk: 0,
      shareDirectDlOk: 0,
      clipboardAutoDetect: 0
    },
    betaMetrics: {
      qrLoginAttempts: 0,
      qrLoginOk: 0,
      channelSwitches: 0,
      couponChecks: 0,
      couponConsumes: 0
    },
    recycle: {
      items: [],
      selected: new Set(),
      page: 0,
      hasMore: false,
      total: 0,
      loading: false,
      loadedOnce: false,
      error: ''
    },
    expired: false,
    uploading: false,
    agent: null,
    chat: null
  };

  var el = {};
  var rowMap = new Map();          // fid -> row element (currently mounted)
  var rowPool = [];                // 离屏行节点复用池（减少快速滚动 GC）
  var dirCache = new Map();        // cacheKey -> { items, total, page, hasMore, ts }
  var dirDetailCache = new Map();  // fid -> { size, items, finished, ts }
  var dirDetailInflight = new Map(); // fid -> Promise
  var scrollPosMap = new Map();    // fid -> scrollTop
  var recentToasts = new Map();    // key -> timestamp (去重)
  var unsubs = [];
  var toastSeq = 0;
  var listSeq = 0;
  var bulkDockTimer = null;
  var deferBulkDockOnce = false;
  var listVersion = 0;
  var lastRenderKey = '';
  var cachedRowHeight = 46;
  var listFrame = null;
  var TRANSFER_PAGE_SIZE = 120;
  var prevTaskStatus = new Map();  // id -> previous status (驱动下载/上传完成自动刷新)
  var autoRefreshTimer = null;
  var quotaRefreshTimer = null;
  var hubPollTimer = null;
  var hubUpdatePoll = { nextAt: 0, failures: 0 };
  var hubFeedbackPoll = { nextAt: 0, failures: 0 };
  var lastQuotaAttemptAt = 0;
  var quotaRefresh = null;
  var profileRefresh = null;
  var quotaRefreshTicks = 0;
  var uploadQuotaTimer = null;
  var uploadQuotaDue = false;
  var transferRefreshTimer = null;
  var transferRefreshLastAt = 0;
  var transferBatchWasBulk = false;
  var pendingFilesRefresh = false;
  var crumbEllipsisBtn = null;
  var topSpacer = null;
  var bottomSpacer = null;
  var shareTaskOrigin = new Map();
  var activeUnarchivePolls = new Map();

  function $(id) { return document.getElementById(id); }

  function isWebRuntime() {
    return !!(API && API.runtime === 'web');
  }

  var _utils = window.QDLCoreUtils || {};
  var sanitizeDownloadSize = _utils.sanitizeDownloadSize, trimMapLimit = _utils.trimMapLimit,
    h = _utils.h, icon = _utils.icon, pad2 = _utils.pad2, fmtInt = _utils.fmtInt, fmtBytes = _utils.fmtBytes,
    fmtSize = _utils.fmtSize, fmtTime = _utils.fmtTime, fmtSpeed = _utils.fmtSpeed,
    fmtEta = _utils.fmtEta, iconFor = _utils.iconFor, catClass = _utils.catClass,
    itemFilterKey = _utils.itemFilterKey, fmtDuration = _utils.fmtDuration,
    fmtSource = _utils.fmtSource, STORAGE_SRC_META = _utils.STORAGE_SRC_META,
    friendlyFallbackReason = _utils.friendlyFallbackReason;

  // Replace on reset, append incrementally, invalidate on an in-place rename.
  // A selection, focus change or scroll never rebuilds the category index.
  var fileIndex = null;
  function displayItems() {
    var source = state.items;
    if (!fileIndex || fileIndex.source !== source || fileIndex.length > source.length) {
      fileIndex = { source: source, length: 0, dirs: 0, buckets: new Map() };
    }
    var index = fileIndex;
    for (var i = index.length; i < source.length; i++) {
      var item = source[i];
      var key = itemFilterKey(item);
      if (key === 'dir') index.dirs++;
      if (!index.buckets.has(key)) index.buckets.set(key, []);
      index.buckets.get(key).push(item);
    }
    index.length = source.length;
    return state.filter === 'all' ? source : index.buckets.get(state.filter) || [];
  }
  function matchesFilter(it) {
    return !!it && (state.filter === 'all' || itemFilterKey(it) === state.filter);
  }

  function needsLoginState() {
    if (!API.injected) return false;
    var a = state.account;
    return !!(state.expired || !a || !a.loggedIn || a.expired);
  }

  function hasActiveOverlay() {
    if (typeof document !== 'undefined' && document.querySelector && document.querySelector('dialog[open]')) {
      return true;
    }
    if (!el.overlayRoot) return false;
    var kids = el.overlayRoot.children || [];
    for (var i = 0; i < kids.length; i++) {
      if (kids[i] && kids[i].classList && !kids[i].classList.contains('overlay-out')) return true;
    }
    return false;
  }

  function canAcceptFileDrop() {
    return state.view === 'files' && state.mode === 'browse' && !hasActiveOverlay() && !needsLoginState();
  }

  if (typeof window !== 'undefined') {
    window.__qdlCanAcceptFileDrop = canAcceptFileDrop;
    window.__qdlCaptureDropTarget = function () {
      if (!canAcceptFileDrop()) return null;
      return { fid: state.fid, name: currentDirName(), generation: state.account.sessionGeneration };
    };
  }

  function copyViaTextarea(value) {
    try {
      var ta = document.createElement('textarea');
      ta.value = value;
      ta.style.position = 'fixed';
      ta.style.opacity = '0';
      document.body.appendChild(ta);
      ta.select();
      var ok = typeof document.execCommand === 'function' && document.execCommand('copy') === true;
      document.body.removeChild(ta);
      return ok;
    } catch (_) {
      return false;
    }
  }

  async function copyTextToClipboard(text) {
    var value = String(text || '');
    if (!value) return false;
    try {
      if (typeof navigator !== 'undefined' && navigator.clipboard && typeof navigator.clipboard.writeText === 'function') {
        await navigator.clipboard.writeText(value);
        return true;
      }
    } catch (_) { /* fallback below */ }
    if (copyViaTextarea(value)) return true;
    try {
      if (API.has('clipboard', 'writeText')) {
        var res = await API.clipboard.writeText(value);
        if (res && res.ok) return true;
      }
    } catch (_) {}
    return false;
  }

  async function copyText(text, label) {
    var ok = await copyTextToClipboard(text);
    if (ok) {
      toast('ok', '已复制' + (label || '内容'));
    } else if (String(text || '')) {
      toast('warn', '无法写入剪贴板，请手动复制');
    }
    return ok;
  }

  function dirCacheKey(fid, sortBy) {
    var uid = (state.account && state.account.userId) ? String(state.account.userId) : 'anon';
    return uid + '|' + String(fid) + '|' + String(sortBy || state.sortBy || DEFAULT_SORT);
  }

  function getCachedDir(fid, sortBy) {
    var key = dirCacheKey(fid, sortBy);
    var entry = dirCache.get(key);
    if (!entry) return null;
    if (Date.now() - entry.ts > DIR_CACHE_TTL) {
      dirCache.delete(key);
      return null;
    }
    // LRU touch
    dirCache.delete(key);
    dirCache.set(key, entry);
    return entry;
  }

  function putCachedDir(fid, sortBy, data) {
    var key = dirCacheKey(fid, sortBy);
    if (dirCache.has(key)) dirCache.delete(key);
    while (dirCache.size >= DIR_CACHE_MAX) {
      var oldest = dirCache.keys().next().value;
      dirCache.delete(oldest);
    }
    dirCache.set(key, {
      items: data.items.slice(),
      total: data.total,
      page: data.page,
      hasMore: data.hasMore,
      ts: Date.now()
    });
  }

  function isArchiveItem(item) {
    if (!state.settings.cloudArchiveEnabled) return false;
    if (!item || item.dir) return false;
    var ext = String(item.ext || (String(item.name || '').includes('.') && String(item.name).split('.').pop()) || '').toLowerCase();
    if (!ext && item.name) {
      var dot = String(item.name).lastIndexOf('.');
      if (dot > 0 && dot < item.name.length - 1) ext = item.name.slice(dot + 1).toLowerCase();
    }
    if (['zip', 'rar', '7z', 'tar', 'gz', 'tgz', 'bz2', 'xz', 'cbz', 'cbr'].indexOf(ext) >= 0) return true;
    return item.category === 5;
  }

  function invalidateDirCache(fid) {
    if (fid === undefined || fid === null) {
      dirCache.clear();
      dirDetailCache.clear();
      dirDetailInflight.clear();
      return;
    }
    var keyStr = String(fid);
    dirDetailCache.delete(keyStr);
    dirDetailInflight.delete(keyStr);
    var needle = '|' + keyStr + '|';
    Array.from(dirCache.keys()).forEach(function (k) {
      if (k.indexOf(needle) >= 0) dirCache.delete(k);
    });
  }

  /* ================================================================== *
   * toast
   * ================================================================== */

  function toast(level, message, ms, opts) {
    var noop = { update: function () {}, dismiss: function () {} };
    if (!message || !el.toasts) return noop;
    var lv = (level === 'warn' || level === 'error' || level === 'ok') ? level : 'info';
    var msgStr = String(message);
    var dedup = !(opts && opts.dedup === false);
    var dedupKey = lv + '|' + msgStr;
    var nowTs = Date.now();
    if (dedup && recentToasts.has(dedupKey) && nowTs - recentToasts.get(dedupKey) < 1200) return noop;
    if (dedup) {
      recentToasts.set(dedupKey, nowTs);
      if (recentToasts.size > 24) {
        recentToasts.forEach(function (t, k) { if (nowTs - t > 5000) recentToasts.delete(k); });
      }
    }

    if (el.toasts.childElementCount >= 3) {
      var oldest = el.toasts.firstChild;
      if (oldest && typeof oldest._cancelTimer === 'function') oldest._cancelTimer();
      el.toasts.removeChild(oldest);
    }
    var node = h('div', 'toast toast-' + lv);
    var icName = lv === 'error' ? 'error' : (lv === 'warn' ? 'warn' : (lv === 'ok' ? 'check' : 'info'));
    var titleText = lv === 'error' ? '出错了' : (lv === 'warn' ? '注意' : (lv === 'ok' ? '已完成' : '提示'));
    node.appendChild(icon(icName, 'toast-ic'));
    var body = h('div', 'toast-body');
    body.appendChild(h('div', 'toast-title', titleText));
    var msgEl = h('div', 'toast-msg', msgStr);
    body.appendChild(msgEl);
    node.appendChild(body);
    var close = h('button', 'toast-close');
    close.type = 'button';
    close.title = '关闭';
    close.appendChild(icon('close'));
    close.addEventListener('click', function () { remove(); });
    node.appendChild(close);
    el.toasts.appendChild(node);
    var id = ++toastSeq;
    node.dataset.toastId = String(id);
    var duration = ms || (lv === 'error' ? 5600 : 3000);
    var timer = setTimeout(remove, duration);
    node._cancelTimer = function () { clearTimeout(timer); };
    node.addEventListener('mouseenter', function () { clearTimeout(timer); });
    node.addEventListener('mouseleave', function () {
      clearTimeout(timer);
      timer = setTimeout(remove, 1500);
    });
    function remove() {
      clearTimeout(timer);
      if (!node.parentNode) return;
      node.classList.add('toast-out');
      setTimeout(function () { if (node.parentNode) node.parentNode.removeChild(node); }, 160);
    }
    return {
      update: function (nextMessage) {
        if (nextMessage && node.parentNode) {
          msgEl.textContent = String(nextMessage);
          clearTimeout(timer);
          timer = setTimeout(remove, duration);
        }
      },
      dismiss: function () {
        if (dedup) recentToasts.delete(dedupKey);
        remove();
      }
    };
  }

  function recordDiag(level, category, code, msg, extra) {
    try {
      if (API.injected && API.has('hub', 'recordEvent')) {
        var payload = {
          level: level || 'info',
          category: category || 'ui',
          code: code || undefined,
          msg: String(msg || '').slice(0, 280)
        };
        if (extra && typeof extra === 'object') {
          if (extra.httpStatus) payload.httpStatus = extra.httpStatus;
          if (extra.bizCode !== undefined && extra.bizCode !== null) payload.bizCode = extra.bizCode;
          if (extra.durationMs !== undefined && extra.durationMs !== null) payload.durationMs = extra.durationMs;
          if (extra.meta && typeof extra.meta === 'object') payload.meta = extra.meta;
        }
        API.hub.recordEvent(payload).catch(function () {});
      }
    } catch (_) {}
  }

  /** 将底层技术错误转译为用户易懂的中文原因与操作建议（保留原有明确中文提示，仅兜底生硬报错）。 */
  function friendlyErrorMessage(err, fallback) {
    var code = (err && err.code) ? String(err.code) : '';
    var rawMsg = (err && err.message) ? String(err.message).trim() : '';
    var biz = err && err.bizCode;
    var hasReadableZh = /[\u4e00-\u9fa5]{4,}/.test(rawMsg)
      && !/^(请求失败|操作失败|服务异常|未知错误|HTTP \d+|SERVER|NETWORK|TIMEOUT|LOCAL_IO|PARSE|CONFLICT)$/i.test(rawMsg);

    if (API.isNeedLogin(err) || code === 'NEED_LOGIN') {
      return '登录状态已失效，请重新登录';
    }
    if (biz === 15000 || (code === 'SERVER' && /15000/.test(rawMsg))) {
      return '夸克云端处理超时（该目录内容较多时可能出现），请稍后再试';
    }
    if (code === 'RATE_LIMIT') {
      return '操作稍微有点快，夸克服务器暂时限流，请等几秒再试';
    }
    if (code === 'NO_SPACE') {
      return '云盘剩余空间不足，请清理文件或清空回收站后再试';
    }
    if (code === 'ARCHIVE_DAMAGED') {
      return '这个压缩包可能已损坏，暂时无法在线解压';
    }
    if (code === 'ARCHIVE_NEED_PWD' || code === 'ARCHIVE_PASSWORD') {
      return '这个压缩包已加密，请输入解压密码后再试';
    }
    if (code === 'ARCHIVE_PWD_ERROR') {
      return '解压密码不对，请核对后重新输入';
    }
    if (code === 'ARCHIVE_TOO_LARGE' || code === 'ARCHIVE_LIMIT') {
      return '压缩包体积或解压次数已超出当前账号云解压上限';
    }
    if (code === 'ARCHIVE_UNSUPPORTED') {
      return '暂不支持在线云解压该压缩格式，建议下载到本地解压';
    }
    if (code === 'ARCHIVE_TOO_MANY_FILES') {
      return '压缩包内文件数量过多，超出了云端在线解压限制';
    }
    if (code === 'PROBE_TIMEOUT' || code === 'PROBE_CONNECT_TIMEOUT') {
      return '下载服务器未及时响应。可重试，若持续超时请检查网络或代理。';
    }
    if (code === 'STALL_TIMEOUT') {
      return '下载连接长时间没有收到数据，点击重试可继续下载';
    }
    if (code === 'LINK_EXPIRED') {
      return '下载链接已过期，点击重试即可重新获取继续下载';
    }
    if (code === 'ACCOUNT_MISMATCH') {
      return '该任务属于之前的登录会话或另一账号，重新登录后无法直接续传，请移除后重新创建任务';
    }
    if (code === 'CHECKPOINT_VERSION') {
      return '旧版断点记录不兼容，请取消该任务后重新下载（原文件已保留）';
    }
    if (code === 'SHARE_NEED_PASSCODE') {
      return '该分享已加密，请输入提取码';
    }
    if (code === 'SHARE_BAD_PASSCODE') {
      return '提取码不正确，请核对后重新输入';
    }
    if (code === 'SHARE_NOT_FOUND' || code === 'SHARE_EXPIRED') {
      return rawMsg || '该分享链接不存在或已失效';
    }
    if (code === 'SHARE_ILLEGAL' || code === 'SHARE_AUDITING' || code === 'SHARE_FORBIDDEN' || code === 'SHARE_READER_LIMIT') {
      if (code === 'SHARE_FORBIDDEN' && biz === 41020) {
        return '该分享限制免转存直接下载，建议先点击「保存到网盘…」后再下载';
      }
      return rawMsg || '当前分享暂不支持访问或转存';
    }
    if (code === 'SHARE_STOKEN_EXPIRED') {
      return '分享访问凭证已过期，请点击重新解析';
    }
    if (code === 'SHARE_DIRECT_FORBIDDEN') {
      return '该分享限制免转存直接下载，请点击「保存到网盘…」后再下载';
    }
    if (code === 'COMMIT_UNCERTAIN') {
      return '上次上传结果未确认，请先检查云盘目录是否已有该文件，再决定是否重新上传';
    }
    if (code === 'SIGNATURE_INVALID' || code === 'CHECKSUM_MISMATCH') {
      return '安装包完整性校验未通过，为保障安全已拦截，请稍后重试下载';
    }
    if (code === 'OPT_IN_REQUIRED') {
      return '当前未开启「连接作者服务器」，如需使用请在设置中手动开启';
    }
    if (hasReadableZh) return rawMsg;
    if (err && Number(err.httpStatus) === 426) return '当前版本已停止在线接口支持，请升级到最新版本后重试';
    if (code === 'TIMEOUT') return '网络请求超时，请检查网络连接或代理设置后再试';
    if (code === 'NETWORK') return '网络连接不稳定，请检查网络或代理后重试';
    if (code === 'LOCAL_IO') return '本地文件读写失败，请检查保存目录权限和磁盘剩余空间';
    if (code === 'PARSE') return '服务器返回的数据格式异常，请稍后重试';
    if (code === 'CONFLICT') return '目标位置已存在同名文件或状态已变化，请刷新后重试';
    if (code === 'NOT_FOUND') return '目标文件或文件夹已不存在，请刷新目录后重试';
    if (code === 'FORBIDDEN') return '当前操作没有权限，请检查账号权益或目录权限';
    if (code === 'SERVER') return '夸克云端服务暂时繁忙，请稍后再试';
    if (code === 'CONTENT_MISMATCH') return '文件内容校验不一致，原文件已保留，请重试';
    if (code === 'INVALID_ARG') return '输入的参数格式有误，请检查后重试';
    return rawMsg || fallback || '操作暂时未能完成，请稍后重试';
  }

  /** 统一错误上报：NEED_LOGIN 由 QKAPI.onNeedLogin 统一驱动提示条，这里只负责文案。 */
  function reportError(err, fallback) {
    var e = API.normalizeError(err, fallback);
    if (API.isNeedLogin(e)) {
      toast('error', '登录状态已失效，请重新登录');
      return e;
    }
    if (e.code !== 'ABORTED' && e.code !== 'OPT_IN_REQUIRED') {
      recordDiag(
        'error',
        'ui',
        e.code || 'UI_ERROR',
        (fallback ? fallback + ': ' : '') + (e.message || ''),
        {
          httpStatus: e.httpStatus,
          bizCode: e.bizCode,
          meta: { view: state.view, fallback: fallback || '' }
        }
      );
    }
    toast('error', friendlyErrorMessage(e, fallback));
    return e;
  }

  /* ================================================================== *
   * 顶部提示条
   * ================================================================== */

  function syncTopBannerState() {
    var hasBanner = !!(
      (el.banners && el.banners.childElementCount > 0) ||
      (el.featureWelcome && !el.featureWelcome.hidden)
    );
    if (hasBanner) document.documentElement.dataset.hasBanner = '1';
    else delete document.documentElement.dataset.hasBanner;
  }

  function findBanner(key) {
    var target = String(key);
    var children = el.banners && el.banners.children ? el.banners.children : [];
    for (var i = 0; i < children.length; i++) {
      if (children[i] && children[i].getAttribute('data-banner') === target) return children[i];
    }
    return null;
  }

  function banner(key, level, text, actions) {
    var old = findBanner(key);
    if (old && old.parentNode) old.parentNode.removeChild(old);
    var node = h('div', 'banner banner-' + level);
    node.setAttribute('data-banner', String(key));
    node.appendChild(icon(level === 'error' ? 'error' : (level === 'warn' ? 'warn' : 'info'), 'banner-ic'));
    node.appendChild(h('div', 'banner-text', text));
    (actions || []).forEach(function (a) {
      var b = h('button', 'btn btn-sm ' + (a.primary ? 'btn-primary' : ''));
      b.type = 'button';
      b.textContent = a.label;
      var handler = typeof a.onClick === 'function' ? a.onClick : a.run;
      if (typeof handler === 'function') b.addEventListener('click', handler);
      node.appendChild(b);
    });
    var close = h('button', 'banner-close');
    close.type = 'button';
    close.title = '关闭';
    close.appendChild(icon('close'));
    close.addEventListener('click', function () {
      if (node.parentNode) node.parentNode.removeChild(node);
      syncTopBannerState();
    });
    node.appendChild(close);
    el.banners.appendChild(node);
    syncTopBannerState();
  }

  function clearBanner(key) {
    var old = findBanner(key);
    if (old && old.parentNode) old.parentNode.removeChild(old);
    syncTopBannerState();
  }

  function showNoBridgeBanner(info) {
    banner('bridge', 'warn', '未注入桥接层（window.qk 不存在）：当前只能查看界面，文件与传输功能不可用。' +
      '请通过桌面端或 Web 服务打开应用后再试。', [
      { label: '重新检测', onClick: function () { location.reload(); } }
    ]);
  }

  function showExpiredBanner() {
    state.expired = true;
    renderAccount();
    banner('auth', 'error', '登录状态已失效，请重新登录', [
      {
        label: '重新登录', primary: true, onClick: function () {
          doQrLogin();
        }
      }
    ]);
  }

  function clearExpiredBanner() {
    state.expired = false;
    clearBanner('auth');
  }

  function isAccountAlreadyApplied(next) {
    var cur = state.account;
    if (!cur || !next || typeof next !== 'object') return false;
    if (Number.isSafeInteger(cur.sessionGeneration) && Number.isSafeInteger(next.sessionGeneration)) {
      return cur.sessionGeneration === next.sessionGeneration &&
        !!cur.loggedIn === !!next.loggedIn &&
        !!cur.expired === !!next.expired;
    }
    return false;
  }

  var loginViewGeneration = 0;
  async function doLogin() {
    // Focusing an existing login must not invalidate its pending success.
    var current = loginViewGeneration;
    try {
      var s = await API.auth.login();
      if (current !== loginViewGeneration || (s && s.loginPending)) return;
      loginViewGeneration += 1;
      var alreadyApplied = isAccountAlreadyApplied(s);
      invalidateDirCache();
      if (!alreadyApplied) resetSessionViews();
      if (state.chat) state.chat.loaded = false;
      applyAccount(s, { skipReset: !alreadyApplied });
      clearExpiredBanner();
      toast('ok', '登录成功');
      refreshQuota();
      refreshTransfers();
      if (state.view === 'files') reloadCurrent();
      else pendingFilesRefresh = true;
    } catch (err) {
      if (current !== loginViewGeneration) return;
      var e = API.normalizeError(err, '登录失败');
      if (e.code === 'ABORTED') return;
      if (e.code === 'TIMEOUT') {
        toast('warn', friendlyErrorMessage(e, '登录等待超时，请重新点击登录'));
      } else {
        reportError(err, '登录失败');
      }
    }
  }

  var qrOpen = false;
  async function doQrLogin() {
    if (qrOpen) return;
    var title = '扫码登录';
    if (!API.has('auth', 'qrStart') || !API.has('auth', 'qrPoll')) {
      return doLogin();
    }
    qrOpen = true;
    loginViewGeneration += 1;
    var qrResult = 'QR_CLOSED';
    recordDiag('info', 'auth', 'QR_OPEN');
    state.betaMetrics.qrLoginAttempts += 1;
    var closed = false;
    var timer = null;
    var activeToken = '';
    var activeFlowId = 0;
    var qrSeq = 0;
    var pollDeadline = 0;
    var consecutiveErrors = 0;

    await new Promise(function (resolve) {
      openOverlay(function (ui) {
        function stopPoll() {
          if (closed) return;
          qrOpen = false;
          recordDiag('info', 'auth', qrResult);
          closed = true;
          qrSeq += 1;
          if (timer) { clearTimeout(timer); timer = null; }
          if (activeToken && API.has('auth', 'qrCancel')) {
            var cancelArgs = { token: activeToken };
            if (activeFlowId > 0) cancelArgs.flowId = activeFlowId;
            API.auth.qrCancel(cancelArgs).catch(function () {});
          }
          activeToken = '';
          activeFlowId = 0;
        }
        ui.setResolve(function (v) { stopPoll(); resolve(v); });
        ui.panel.classList.add('dlg-qr');
        ui.panel.setAttribute('aria-label', title);
        var head = h('div', 'dlg-head');
        head.appendChild(icon('user', 'dlg-ic'));
        head.appendChild(h('h3', 'dlg-title', title));
        ui.panel.appendChild(head);

        var box = h('div', 'qr-modal-box');
        var svgWrap = h('div', 'qr-svg-wrap');
        svgWrap.textContent = '正在生成二维码…';
        var statusEl = h('div', 'qr-status-text', '请使用夸克扫码');
        statusEl.setAttribute('role', 'status');
        box.appendChild(svgWrap);
        box.appendChild(statusEl);
        box.appendChild(h('div', 'qr-status-text', '网盘与快传共用这次登录。'));
        ui.panel.appendChild(box);

        var foot = h('div', 'dlg-foot');
        var fallbackBtn = h('button', 'btn btn-sm btn-ghost', isWebRuntime() ? '使用 Cookie 手动登录' : '网页 / 短信登录');
        fallbackBtn.type = 'button';
        fallbackBtn.setAttribute('data-qr-fallback', '1');
        fallbackBtn.addEventListener('click', function () {
          qrResult = 'QR_SWITCH_WEB';
          ui.close(false);
          doLogin();
        });
        foot.appendChild(fallbackBtn);
        var refreshBtn = h('button', 'btn btn-sm', '刷新二维码');
        refreshBtn.type = 'button';
        var closeBtn = h('button', 'btn btn-sm btn-ghost', '关闭');
        closeBtn.type = 'button';
        closeBtn.addEventListener('click', function () { ui.close(false); });
        foot.appendChild(refreshBtn);
        foot.appendChild(closeBtn);
        ui.panel.appendChild(foot);

        function mountSvg(svgText) {
          svgWrap.textContent = '';
          var raw = String(svgText || '').trim();
          if (raw.indexOf('<svg') >= 0) {
            var img = document.createElement('img');
            img.alt = '登录二维码';
            img.src = 'data:image/svg+xml;charset=utf-8,' + encodeURIComponent(raw);
            svgWrap.appendChild(img);
            return;
          }
          svgWrap.textContent = '二维码渲染失败，请点击刷新';
        }

        async function startQr() {
          qrResult = 'QR_CLOSED';
          var seq = ++qrSeq;
          var prevToken = activeToken;
          var prevFlowId = activeFlowId;
          activeToken = '';
          activeFlowId = 0;
          consecutiveErrors = 0;
          if (timer) { clearTimeout(timer); timer = null; }
          if (prevToken && API.has('auth', 'qrCancel')) {
            var cancelArgs = { token: prevToken };
            if (prevFlowId > 0) cancelArgs.flowId = prevFlowId;
            API.auth.qrCancel(cancelArgs).catch(function () {});
          }
          svgWrap.textContent = '正在生成二维码…';
          svgWrap.style.opacity = '';
          statusEl.style.color = '';
          statusEl.textContent = '正在连接夸克…';
          refreshBtn.disabled = true;
          try {
            var res = await API.auth.qrStart();
            if (closed || seq !== qrSeq) {
              if (res && res.token && API.has('auth', 'qrCancel')) API.auth.qrCancel({ token: res.token, flowId: res.flowId }).catch(function () {});
              return;
            }
            if (!res || !res.token || !res.qrSvg) throw new Error('未能生成二维码，请刷新');
            recordDiag('info', 'auth', 'QR_READY');
            var token = res && res.token ? String(res.token) : '';
            var flowId = res && typeof res.flowId === 'number' ? res.flowId : 0;
            var reqId = res && res.requestId ? String(res.requestId) : '';
            activeToken = token;
            activeFlowId = flowId;
            pollDeadline = Date.now() + ((Number(res && res.expiresInSec) || 180) * 1000);
            mountSvg(res && res.qrSvg ? res.qrSvg : '');
            statusEl.textContent = '请使用夸克 App 扫码并在手机上确认登录';
            refreshBtn.disabled = false;
            schedulePoll(seq, token, flowId, reqId, 2000);
          } catch (err) {
            if (closed || seq !== qrSeq) return;
            refreshBtn.disabled = false;
            statusEl.style.color = 'var(--danger, #e11d48)';
            qrResult = 'QR_START_FAILED';
            statusEl.textContent = friendlyErrorMessage(API.normalizeError(err, '获取二维码失败'), '获取二维码失败，请重试');
          }
        }

        function schedulePoll(seq, token, flowId, reqId, delayMs) {
          if (closed || seq !== qrSeq || !token) return;
          if (pollDeadline && Date.now() >= pollDeadline) {
            qrResult = 'QR_EXPIRED';
            svgWrap.style.opacity = '0.35';
            statusEl.textContent = '二维码已过期，请点击“刷新二维码”重新扫码';
            return;
          }
          timer = setTimeout(async function () {
            if (closed || seq !== qrSeq || !token) return;
            if (Date.now() >= pollDeadline) { schedulePoll(seq, token, flowId, reqId, 0); return; }
            try {
              var pollArgs = { token: token, requestId: reqId };
              if (flowId > 0) pollArgs.flowId = flowId;
              var p = await API.auth.qrPoll(pollArgs);
              if (closed || seq !== qrSeq) return;
              if (consecutiveErrors) statusEl.textContent = '请使用夸克 App 扫码并在手机上确认登录';
              consecutiveErrors = 0;
              if (p && p.state === 'canceled') { qrResult = 'QR_CANCELED'; statusEl.textContent = '扫码已取消，请刷新二维码'; svgWrap.style.opacity = '0.35'; return; }
              if (p && p.state === 'ok') {
                var acct = p.account || { loggedIn: true, expired: false };
                var alreadyApplied = isAccountAlreadyApplied(acct);
                invalidateDirCache();
                if (!alreadyApplied) resetSessionViews();
                if (state.chat) state.chat.loaded = false;
                applyAccount(acct, { skipReset: !alreadyApplied });
                clearExpiredBanner();
                state.betaMetrics.qrLoginOk += 1;
                qrResult = 'QR_OK';
                activeToken = '';
                toast('ok', '登录成功');
                refreshQuota();
                refreshTransfers();
                if (state.view === 'files') reloadCurrent();
                else pendingFilesRefresh = true;
                if (state.view === 'recycle') loadRecycle({ reset: true });
                ui.close(true);
                return;
              }
              if (p && p.state === 'expired') {
                qrResult = 'QR_EXPIRED';
                svgWrap.style.opacity = '0.35';
                statusEl.textContent = '二维码已过期，请点击“刷新二维码”重新扫码';
                return;
              }
              schedulePoll(seq, token, flowId, reqId, 2000);
            } catch (err) {
              if (closed || seq !== qrSeq) return;
              var ne = API.normalizeError(err, '扫码状态检查失败');
              var fatal = ne.code === 'INVALID_ARG' || ne.code === 'EXPIRED' || ne.code === 'NEED_LOGIN' || ne.code === 'UNAVAILABLE';
              if (!fatal && consecutiveErrors < 5) {
                consecutiveErrors += 1;
                statusEl.textContent = '网络波动，正在自动重试检查扫码状态…（' + consecutiveErrors + '/5）';
                schedulePoll(seq, token, flowId, reqId, Math.min(8000, 2000 * consecutiveErrors));
                return;
              }
              svgWrap.style.opacity = '0.35';
              statusEl.style.color = 'var(--danger, #e11d48)';
              qrResult = 'QR_POLL_FAILED';
              var errText = ne.code === 'NETWORK' || ne.code === 'TIMEOUT'
                ? '无法连接登录服务，请检查网络后刷新二维码'
                : '扫码验证失败，请点击“刷新二维码”重试';
              statusEl.textContent = errText;
              toast('error', errText);
            }
          }, typeof delayMs === 'number' ? delayMs : 2000);
        }

        refreshBtn.addEventListener('click', startQr);
        startQr();
      });
    });
  }

  var activeCouponTaskIds = null;

  function hasActiveLargeDownload(taskIds) {
    var minBytes = 50 * 1024 * 1024;
    var idSet = Array.isArray(taskIds) && taskIds.length ? new Set(taskIds.map(String)) : null;
    if (idSet) {
      var matchedAny = false;
      for (var j = 0; j < state.transfers.length; j++) {
        var tj = state.transfers[j];
        if (!tj || tj.kind !== 'download') continue;
        if (!idSet.has(String(tj.id))) continue;
        matchedAny = true;
        if (tj.status === 'pending' || tj.status === 'running') return true;
      }
      return !matchedAny;
    }
    for (var i = 0; i < state.transfers.length; i++) {
      var t = state.transfers[i];
      if (!t || t.kind !== 'download') continue;
      if (t.status !== 'pending' && t.status !== 'running') continue;
      if ((Number(t.size) || 0) >= minBytes) return true;
    }
    return false;
  }

  async function maybeOfferCouponBanner(maxSizeBytes, taskIds) {
    if (!maxSizeBytes || maxSizeBytes < 50 * 1024 * 1024) return;
    if (!API.has('coupon', 'check') || !API.has('coupon', 'consume')) return;
    var tier = (state.account && state.account.memberTier) ? String(state.account.memberTier).toUpperCase() : 'UNKNOWN';
    if (tier !== 'NORMAL' && tier !== 'UNKNOWN') return;
    state.betaMetrics.couponChecks += 1;
    try {
      var account = state.account;
      var res = await API.coupon.check();
      if (!sameAccountSession(account)) return;
      if (!res || !res.available || !res.productId) return;
      activeCouponTaskIds = Array.isArray(taskIds) && taskIds.length ? taskIds.map(String) : null;
      var dur = Number(res.durationSec) || 30;
      var ratioVal = Number(res.accelRatio ?? res.ratio);
      var ratioHint = isFinite(ratioVal) && ratioVal > 1 ? '（预计约 ' + (Math.round(ratioVal * 10) / 10) + ' 倍提速）' : '';
      banner('coupon', 'info', '检测到可用 ' + dur + ' 秒极速下载体验券' + ratioHint + '，是否立即激活？', [
        {
          label: '立即激活加速券',
          primary: true,
          onClick: async function () {
            activeCouponTaskIds = null;
            clearBanner('coupon');
            if (!sameAccountSession(account)) return;
            if (!hasActiveLargeDownload(taskIds)) {
              toast('info', '目标下载任务已结束，未消耗体验券');
              return;
            }
            try {
              var consumed = await API.coupon.consume({
                productId: res.productId,
                durationSec: dur,
                taskId: Array.isArray(taskIds) && taskIds.length === 1 ? taskIds[0] : undefined,
                _expectedSessionGeneration: account.sessionGeneration
              });
              if (!sameAccountSession(account)) return;
              if (!consumed || consumed.ok === false || consumed.effective === false || consumed.consumed === false) {
                toast('warn', (consumed && consumed.message) || '未确认加速生效，请稍后查看下载状态');
                return;
              }
              state.betaMetrics.couponConsumes += 1;
              dur = Number(consumed.durationSec) || dur;
              var ratio = Number(consumed.accelRatio ?? consumed.ratio);
              var actualRatio = ratio > 1
                ? '，预计 ' + (Math.round(ratio * 10) / 10) + ' 倍提速'
                : '';
              toast('ok', '加速体验券已激活（' + dur + ' 秒' + actualRatio + '），当前大文件下载将享受加速');
            } catch (err) {
              reportError(err, '激活加速体验券失败');
            }
          }
        },
        {
          label: '暂不使用',
          onClick: function () { activeCouponTaskIds = null; clearBanner('coupon'); }
        }
      ]);
    } catch (_) {}
  }

  var FAST_TIP_DISMISSED_KEY = 'qk-fast-tip-dismissed';
  function isFastTipDismissed() {
    try { return localStorage.getItem(FAST_TIP_DISMISSED_KEY) === '1'; } catch (_) { return false; }
  }

  function renderFastChannelBanner() {
    if (!el.transferFastBanner) return;
    var loggedIn = !needsLoginState();
    var isFast = state.settings.downloadChannel === 'fast';
    var tier = String((state.account && state.account.memberTier) || '').toUpperCase();
    var isVip = tier === 'SUPER_VIP' || tier === '88VIP' || tier === 'VIP';
    var showNormalTip = !isFast && loggedIn && tier === 'NORMAL' && canSelectFast() && !isFastTipDismissed();
    el.transferFastBanner.hidden = (!isFast || !loggedIn) && !showNormalTip;
    if (el.btnSwitchStandard) el.btnSwitchStandard.hidden = !isFast;
    if (el.btnOpenFastFeature) el.btnOpenFastFeature.hidden = !showNormalTip;
    if (el.btnDismissFastTip) el.btnDismissFastTip.hidden = !showNormalTip;
    if (el.transferFastBannerBadge) el.transferFastBannerBadge.textContent = isFast ? '快传通道' : '提速提示';
    if (!el.transferFastBanner.hidden && el.transferFastBannerText) {
      if (isFast) {
        el.transferFastBannerText.textContent = isVip
          ? '快传优先 · 新下载会在「发给自己」留下记录（≤ 2 MiB 小文件自动直走普通通道）。会员普通通道通常更快且无记录，不可用时自动转普通下载。'
          : '快传优先 · 新下载会在「发给自己」留下记录（≤ 2 MiB 小文件自动直走普通通道），不可用时自动转普通下载。';
      } else {
        el.transferFastBannerText.textContent = '免费用户可在「功能管理」开启「快传优先」尝试提速（新下载会留存自发记录，≤ 2 MiB 小文件自动直走普通通道）。';
      }
    }
  }

  async function doLogout() {
    var ok = await confirmDialog({
      title: '退出登录',
      message: '确定要退出当前账号吗？',
      detail: '退出后本地保存的登录凭证会被清除，需要重新登录才能继续使用。',
      confirmText: '退出登录'
    });
    if (!ok) return;
    loginViewGeneration += 1;
    try {
      var logoutRes = await API.auth.logout();
      var nextAcct = { loggedIn: false, expired: false };
      if (logoutRes && Number.isSafeInteger(logoutRes.sessionGeneration)) {
        nextAcct.sessionGeneration = logoutRes.sessionGeneration;
      }
      var alreadyApplied = isAccountAlreadyApplied(nextAcct);
      invalidateDirCache();
      scrollPosMap.clear();
      state.history = [];
      state.historyIndex = -1;
      if (!alreadyApplied) resetSessionViews();
      applyAccount(nextAcct, { skipReset: !alreadyApplied });
      clearExpiredBanner();
      refreshTransfers();
      toast('info', '已退出登录');
    } catch (err) {
      reportError(err, '退出登录失败');
    }
  }

  /** 登出或切换账号时清空对话视图、传输队列与回收站中的上个账号状态（保留大模型连接配置）。 */
  function resetSessionViews() {
    sessionViewId++;
    refreshGates = Object.create(null);
    _inspectorMod.resetDetailFailures();
    clearBanner('coupon');
    // Invalidate outstanding write decisions before another account can confirm.
    closeSessionOverlays();
    state.transferQuery = '';
    if (el.transferQuery) el.transferQuery.value = '';
    if (pendingHint) pendingHint.close();
    prevTaskStatus.clear();
    transferBatchWasBulk = false;
    pendingFilesRefresh = false;
    _recycleMod.resetRecycleState();
    resetTransferView();
    quotaRefresh = null;
    profileRefresh = null;
    lastQuotaAttemptAt = 0;
    quotaRefreshTicks = 0;
    clearUploadQuotaTimer();
    uploadQuotaDue = false;
    dirDetailCache.clear();
    dirDetailInflight.clear();
    _inspectorMod.clearDirPrefetchQueue();
    disposeOptional('share');
    disposeOptional('archive');
    disposeOptional('preview');
    disposeOptional('library');
    layoutState = null;
    layoutSeq++;
    clearExpiry();
    var author = optionalViews.get('author');
    if (author && author.view) author.view.clearDrafts();
    activeCouponTaskIds = null;
    shareTaskOrigin.clear();
    if (_fileOpsMod) _fileOpsMod.abortFolderScan();
    state.recycle.items = [];
    state.recycle.selected.clear();
    state.recycle.page = 0;
    state.recycle.hasMore = false;
    state.recycle.total = 0;
    state.recycle.loading = false;
    state.recycle.loadedOnce = false;
    state.recycle.error = '';
    if (el.recycleList) renderRecycle();
    var ai = optionalViews.get('ai');
    if (ai && ai.view) ai.view.resetChat();
  }

  /* ================================================================== *
   * 账号区
   * ================================================================== */

  function applyAccount(s, opts) {
    if (!s || typeof s !== 'object') return;
    var skipReset = !!(opts && opts.skipReset);
    var previous = state.account;
    if (previous && Number.isSafeInteger(previous.sessionGeneration) &&
        Number.isSafeInteger(s.sessionGeneration) && s.sessionGeneration < previous.sessionGeneration) return;
    state.account = s;
    if (!s.loggedIn || s.expired || typeof s.fastSelected === 'boolean') {
      state.settings.downloadChannel = s.loggedIn && !s.expired && s.fastSelected ? 'fast' : 'standard';
    }
    if (s.expired || !s.loggedIn) stopAutoRefreshLoop(true);
    else if (!autoRefreshTimer && previous && (!previous.loggedIn || previous.expired)) startAutoRefreshLoop();
    var hasPrevGen = !!(previous && Number.isSafeInteger(previous.sessionGeneration));
    var hasNextGen = Number.isSafeInteger(s.sessionGeneration);
    var switched = false;
    if (previous && previous.loggedIn) {
      if (!s.loggedIn || s.expired) {
        switched = true;
      } else if (hasPrevGen && hasNextGen) {
        switched = previous.sessionGeneration !== s.sessionGeneration;
      } else {
        var prevUid = previous.userId ? String(previous.userId) : '';
        var nextUid = s.userId ? String(s.userId) : '';
        if (prevUid && nextUid) {
          switched = prevUid !== nextUid;
        } else if (!prevUid && !nextUid && previous.nickname && s.nickname) {
          switched = String(previous.nickname) !== String(s.nickname);
        }
      }
    }
    if (switched) {
      // Invalidate cache, history and in-flight pages on account changes.
      invalidateDirCache();
      scrollPosMap.clear();
      state.history = [];
      state.historyIndex = -1;
      state.searchOrigin = null;
      state.quota = null;
      state.fid = ROOT_FID;
      state.mode = 'browse';
      state.keyword = '';
      state.category = '';
      globalScope = false;
      state.filter = 'all';
      state.crumbs = [{ fid: ROOT_FID, name: '全部文件' }];
      if (el.searchInput) el.searchInput.value = '';
      if (el.searchClear) el.searchClear.hidden = true;
      if (el.searchKbd) el.searchKbd.hidden = false;
      resetList();
      renderCrumbs();
      updateFilterPills();
      if (!skipReset) {
        resetSessionViews();
        refreshTransfers();
      }
      if (s.loggedIn && !s.expired) {
        pendingFilesRefresh = true;
      } else {
        renderEmpty(s.expired ? '登录状态已失效，请重新登录' : '登录夸克账号后即可浏览、上传和下载你的网盘文件', false, { login: true });
      }
    } else if ((!previous || !previous.loggedIn) && s.loggedIn) {
      invalidateDirCache();
      state.loadedOnce = false;
      pendingFilesRefresh = true;
      if (state.chat) state.chat.loaded = false;
      if (!skipReset && previous && Number.isSafeInteger(previous.sessionGeneration)) {
        resetSessionViews();
        refreshTransfers();
      }
    }
    if (s.expired === true) showExpiredBanner();
    else if (s.loggedIn === true) clearExpiredBanner();
    renderAccount();
    renderSettings();
    if (s.loggedIn && !s.expired && (!state.quota || !(state.quota.total > 0))) {
      refreshQuota();
    }
  }

  function sameAccountSession(snapshot) {
    var cur = state.account;
    if (!cur || !cur.loggedIn || cur.expired) return false;
    if (!snapshot || !snapshot.loggedIn || snapshot.expired) return false;
    var hasSnapGen = Number.isSafeInteger(snapshot.sessionGeneration);
    var hasCurGen = Number.isSafeInteger(cur.sessionGeneration);
    if (hasSnapGen && hasCurGen) {
      return snapshot.sessionGeneration === cur.sessionGeneration;
    }
    if (snapshot.userId && cur.userId && String(snapshot.userId) !== String(cur.userId)) return false;
    if (!snapshot.userId && !cur.userId && snapshot.nickname && cur.nickname &&
        String(snapshot.nickname) !== String(cur.nickname)) return false;
    return true;
  }

  function freeBytesOf(q) {
    if (!q || !(q.total > 0)) return 0;
    if (typeof q.free === 'number' && isFinite(q.free) && q.free >= 0) return q.free;
    return Math.max(0, q.total - (Number(q.used) || 0));
  }

  function renderSidebarQuota() {
    if (!el.sidebarQuota) return;
    var a = state.account;
    var q = state.quota;
    if (!API.injected || !a || !a.loggedIn || a.expired || !q || !(q.total > 0)) {
      el.sidebarQuota.hidden = true;
      return;
    }
    el.sidebarQuota.hidden = false;
    var usedSpace = Math.max(0, Number(q.used) || 0);
    var freeSpace = freeBytesOf(q);
    var pct = Math.min(100, Math.max(0, (usedSpace / q.total) * 100));
    var isWarn = pct >= 80 && pct < 95;
    var isDanger = pct >= 95;
    el.sidebarQuota.classList.toggle('warn', isWarn);
    el.sidebarQuota.classList.toggle('danger', isDanger);
    el.sidebarQuota.title = '剩余可用 ' + fmtSize(freeSpace) + ' · 已用 ' + fmtSize(usedSpace) + ' / 共 ' + fmtSize(q.total) + '（点击查看空间明细）';
    if (el.sidebarQuotaFree) el.sidebarQuotaFree.textContent = fmtSize(freeSpace);
    if (el.sidebarQuotaPct) el.sidebarQuotaPct.textContent = pct.toFixed(pct >= 10 ? 0 : 1) + '%';
    if (el.sidebarQuotaFill) {
      el.sidebarQuotaFill.style.width = (pct > 0 && pct < 1 ? 1 : pct).toFixed(2) + '%';
      var bar = el.sidebarQuotaFill.parentNode;
      if (bar && bar.classList) {
        bar.classList.toggle('warn', isWarn);
        bar.classList.toggle('danger', isDanger);
      }
    }
    if (el.sidebarQuotaText) {
      el.sidebarQuotaText.textContent = '已用 ' + fmtSize(usedSpace) + ' / ' + fmtSize(q.total);
    }
  }

  function renderSettingsAccountHint() {
    if (!el.setAccountHint) return;
    var a = state.account;
    var q = state.quota;
    var quotaSuffix = (q && q.total > 0)
      ? (' · 剩余可用 ' + fmtSize(freeBytesOf(q)) + '（已用 ' + fmtSize(Math.max(0, Number(q.used) || 0)) + ' / 共 ' + fmtSize(q.total) + '）')
      : '';
    el.setAccountHint.textContent = !API.injected
      ? '未注入桥接层，无法读取登录状态。'
      : (a && a.expired ? '登录状态已失效，请点击「重新登录」。'
        : (a && a.loggedIn ? '当前已登录：' + (a.nickname || '未知账号') + '（' + (a.memberLabel || '会员等级暂不可用') + '）' + quotaSuffix
          : '当前未登录。'));
  }

  function renderAccount() {
    updateShortcuts();
    var ai = optionalViews.get('ai');
    if (ai && ai.view) ai.view.renderAgent();
    renderSidebarQuota();
    renderSettingsAccountHint();
    var box = el.account;
    box.textContent = '';
    var a = state.account;

    if (!API.injected) {
      box.appendChild(h('span', 'acct-hint', '未连接后端'));
      return;
    }
    if (!a || (!a.loggedIn && !a.expired)) {
      box.appendChild(h('span', 'acct-hint', a && a.expired ? '登录已失效' : '未登录'));
      var lb = h('button', 'btn btn-sm btn-primary');
      lb.type = 'button';
      lb.textContent = '登录';
      lb.addEventListener('click', doQrLogin);
      box.appendChild(lb);
      return;
    }
    if (a.expired) {
      box.appendChild(h('span', 'acct-hint', '登录已失效'));
      var rb = h('button', 'btn btn-sm btn-primary');
      rb.type = 'button';
      rb.textContent = '重新登录';
      rb.addEventListener('click', doQrLogin);
      box.appendChild(rb);
      return;
    }

    // 头像：仅接受 data: 内联图，避免任何外部网络请求
    var av = h('span', 'avatar');
    if (a.avatar && /^data:image\//i.test(a.avatar)) {
      var img = h('img');
      img.src = a.avatar;
      img.alt = '';
      av.appendChild(img);
    } else {
      var ch = (a.nickname || '用').trim().charAt(0) || '用';
      av.appendChild(h('span', 'avatar-text', ch));
    }
    box.appendChild(av);

    var meta = h('div', 'acct-meta');
    meta.appendChild(h('div', 'acct-name', a.nickname || '已登录'));
    var sub = h('div', 'acct-sub');
    sub.appendChild(h('span', 'acct-tag', a.memberLabel || '会员等级暂不可用'));
    var q = state.quota;
    if (q && q.total > 0) {
      var freeTop = freeBytesOf(q);
      var usedTop = Math.max(0, Number(q.used) || 0);
      var pctTop = Math.min(100, Math.max(0, (usedTop / q.total) * 100));
      var topCls = 'acct-quota-text' + (pctTop >= 95 ? ' danger' : (pctTop >= 80 ? ' warn' : ''));
      var qt = h('span', topCls, '可用 ' + fmtSize(freeTop));
      qt.title = '剩余可用 ' + fmtSize(freeTop) + ' · 已用 ' + fmtSize(usedTop) + ' / 共 ' + fmtSize(q.total);
      sub.appendChild(qt);
    }
    meta.appendChild(sub);
    if (q && q.total > 0) {
      var usedBar = Math.max(0, Number(q.used) || 0);
      var pct = Math.min(100, Math.max(0, (usedBar / q.total) * 100));
      var bar = h('div', 'quota-bar' + (pct >= 95 ? ' danger' : (pct >= 80 ? ' warn' : '')));
      bar.title = '已用 ' + pct.toFixed(pct >= 10 ? 0 : 1) + '%（剩余可用 ' + fmtSize(freeBytesOf(q)) + '）';
      var fill = h('i');
      fill.style.width = (pct < 0.6 && pct > 0 ? 0.6 : pct) + '%';
      bar.appendChild(fill);
      meta.appendChild(bar);
    }
    box.appendChild(meta);

    var out = h('button', 'btn btn-icon btn-ghost');
    out.type = 'button';
    out.title = '退出登录';
    out.setAttribute('aria-label', '退出登录');
    out.appendChild(icon('logout'));
    out.addEventListener('click', doLogout);
    box.appendChild(out);
  }

  // All gates are passive. A failed background request never creates a retry timer.
  var refreshGates = Object.create(null);
  function canRefresh(kind) {
    return (!window.navigator || window.navigator.onLine !== false) &&
      (!refreshGates[kind] || Date.now() >= refreshGates[kind].until);
  }
  function refreshFailed(kind, interval) {
    var failures = Math.min(5, ((refreshGates[kind] || {}).failures || 0) + 1);
    refreshGates[kind] = { failures: failures, until: Date.now() + Math.min(900000, interval * Math.pow(2, failures)) };
  }

  function clearUploadQuotaTimer() {
    if (uploadQuotaTimer !== null) clearTimeout(uploadQuotaTimer);
    uploadQuotaTimer = null;
  }

  // A burst of completions only changes capacity. Never refresh the profile for each upload.
  function queueUploadQuota(finishing) {
    if (!uploadQuotaDue || document.hidden || needsLoginState() || quotaRefresh) return;
    if (uploadQuotaTimer !== null && !finishing) return;
    clearUploadQuotaTimer();
    var delay = finishing ? 450 : Math.max(450, 15000 - (Date.now() - lastQuotaAttemptAt));
    uploadQuotaTimer = setTimeout(function () {
      uploadQuotaTimer = null;
      if (uploadQuotaDue && !document.hidden) refreshQuota();
    }, delay);
  }

  async function refreshQuota(manual) {
    var account = state.account;
    if (!API.injected || !account || !account.loggedIn || account.expired) return;
    if (!manual && !canRefresh('quota')) return;
    if (quotaRefresh && sameAccountSession(quotaRefresh.account) && (!manual || quotaRefresh.manual)) return quotaRefresh.promise;
    clearUploadQuotaTimer();
    uploadQuotaDue = false;
    var request = { account: account, manual: !!manual };
    quotaRefresh = request;
    lastQuotaAttemptAt = Date.now();
    request.promise = API.auth.quota(manual ? undefined : { background: true }).then(function (q) {
      if (quotaRefresh !== request || !sameAccountSession(account) || !q || typeof q.total !== 'number' || q.total <= 0) return;
      delete refreshGates.quota;
      state.quota = q;
      renderAccount();
      if (state.view === 'settings') renderSettings();
    }).catch(function () {
      if (quotaRefresh === request && sameAccountSession(account)) refreshFailed('quota', QUOTA_REFRESH_MS);
    }).finally(function () {
      if (quotaRefresh === request) {
        quotaRefresh = null;
        // Completions during a slow request must still get one trailing refresh.
        if (uploadQuotaDue) queueUploadQuota(!state.transfers.some(function (t) {
          return t.kind === 'upload' && (t.status === 'running' || t.status === 'pending');
        }));
      }
    });
    return request.promise;
  }

  /** 可见时按需刷新容量。账号资料独立刷新，避免上游慢请求拖住容量显示。 */
  async function silentRefreshAccountAndQuota(opts) {
    var o = opts || {};
    if (!API.injected || needsLoginState()) return;
    if (!o.force && typeof document !== 'undefined' && document.hidden) return;
    var account = state.account;
    if (!account || !account.loggedIn || account.expired) return;
    if (!quotaRefresh || !sameAccountSession(quotaRefresh.account)) quotaRefreshTicks += 1;
    var quota = refreshQuota(o.manual);
    // An available profile can be refreshed less often than capacity.
    var syncProfile = !!o.withAccount || quotaRefreshTicks === 1 || quotaRefreshTicks % 4 === 0;
    if (syncProfile && (o.manual || canRefresh('profile')) && API.has('auth', 'getUserInfo') && (!profileRefresh || !sameAccountSession(profileRefresh))) {
      profileRefresh = account;
      API.auth.getUserInfo({ background: true }).then(function (info) {
        if (profileRefresh !== account || !sameAccountSession(account) || !info || typeof info !== 'object') return;
        if (info.sessionGeneration != null && account.sessionGeneration != null &&
            info.sessionGeneration !== account.sessionGeneration) return;
        if (info.userId && account.userId && info.userId !== account.userId) return;
        delete refreshGates.profile;
        var changed = false;
        ['nickname', 'memberLabel', 'avatar'].forEach(function (k) {
          if (info[k] && info[k] !== state.account[k]) {
            state.account[k] = info[k];
            changed = true;
          }
        });
        if (info.memberTier && info.memberTier !== 'UNKNOWN' && info.memberTier !== state.account.memberTier) {
          state.account.memberTier = info.memberTier;
          changed = true;
        }
        if (changed) {
          renderAccount();
          renderDownloadChannel();
          renderModulePanel();
          if (state.view === 'settings') renderSettings();
        }
      }).catch(function () {
        if (profileRefresh === account && sameAccountSession(account)) refreshFailed('profile', QUOTA_REFRESH_MS);
      }).finally(function () {
        if (profileRefresh === account) profileRefresh = null;
      });
    }
    return quota;
  }

  var selectAllCanceled = false;
  var _dialogsMod = window.QDLCoreModules.dialogs({
    API: API, ROOT_FID: ROOT_FID, STORAGE_SRC_META: STORAGE_SRC_META, el: el, state: state,
    h: h, icon: icon, fmtInt: fmtInt, fmtSize: fmtSize, toast: toast, reportError: reportError,
    closeCtx: function () { return closeCtx.apply(null, arguments); },
    closeCrumbMenu: function () { return closeCrumbMenu.apply(null, arguments); },
    validateName: function () { return validateName.apply(null, arguments); },
    invalidateDirCache: invalidateDirCache, sameAccountSession: sameAccountSession,
    waitAcceptedTask: function () { return waitAcceptedTask.apply(null, arguments); },
    freeBytesOf: freeBytesOf, needsLoginState: needsLoginState,
    refreshQuota: refreshQuota, setView: function () { return setView.apply(null, arguments); }
  });
  var closeOverlay = _dialogsMod.closeOverlay, getOverlayFocusables = _dialogsMod.getOverlayFocusables,
    openOverlay = _dialogsMod.openOverlay, closeSessionOverlays = _dialogsMod.closeSessionOverlays,
    confirmDialog = _dialogsMod.confirmDialog, promptDialog = _dialogsMod.promptDialog,
    pickDirDialog = _dialogsMod.pickDirDialog, openStorageDetailModal = _dialogsMod.openStorageDetailModal;

  /* ================================================================== *
   * 右键菜单
   * ================================================================== */

  function closeCtx() { el.ctx.hidden = true; el.ctx.textContent = ''; }

  function openCtx(x, y, entries) {
    el.ctx.textContent = '';
    entries.forEach(function (en) {
      if (en.sep) { el.ctx.appendChild(h('div', 'ctx-sep')); return; }
      var b = h('button', 'ctx-item' + (en.danger ? ' danger' : ''));
      b.type = 'button';
      b.appendChild(icon(en.icon || 'file'));
      b.appendChild(h('span', null, en.label));
      b.disabled = !!en.disabled;
      b.addEventListener('click', function () { closeCtx(); en.run(); });
      el.ctx.appendChild(b);
    });
    el.ctx.style.left = '0px';
    el.ctx.style.top = '0px';
    el.ctx.hidden = false;
    var r = el.ctx.getBoundingClientRect();
    var left = Math.min(x, window.innerWidth - r.width - 8);
    var top = Math.min(y, window.innerHeight - r.height - 8);
    el.ctx.style.left = Math.max(8, left) + 'px';
    el.ctx.style.top = Math.max(8, top) + 'px';
  }

  /* ================================================================== *
   * 顶部栏：导航历史 / 返回上一级 / 面包屑 / 搜索 / 账号
   * ================================================================== */

  function cloneCrumbs(cs) {
    return (cs || []).map(function (c) { return { fid: String(c.fid), name: String(c.name || '') }; });
  }

  function pushHistoryEntry(entry) {
    var cur = state.history[state.historyIndex];
    if (cur && cur.mode === entry.mode) {
      if (entry.mode === 'browse' && cur.fid === entry.fid) {
        cur.crumbs = cloneCrumbs(entry.crumbs);
        return;
      }
      if (entry.mode === 'search' && cur.keyword === entry.keyword && cur.category === entry.category) return;
    }
    state.history = state.history.slice(0, state.historyIndex + 1);
    state.history.push(entry);
    if (state.history.length > 60) state.history.shift();
    state.historyIndex = state.history.length - 1;
    updateHistoryButtons();
  }

  function updateHistoryButtons() {
    if (el.btnBack) el.btnBack.disabled = state.historyIndex <= 0;
    if (el.btnForward) el.btnForward.disabled = state.historyIndex < 0 || state.historyIndex >= state.history.length - 1;
  }

  function applyHistoryEntry(entry) {
    if (!entry) return;
    if (Array.isArray(entry.crumbs) && entry.crumbs.length) {
      state.crumbs = cloneCrumbs(entry.crumbs);
    }
    if (entry.mode === 'search') {
      state.searchOrigin = entry.originFid
        ? { fid: entry.originFid, crumbs: cloneCrumbs(entry.originCrumbs || []) }
        : null;
      if (entry.category && !state.settings.globalCategories) { leaveSearch(); return; }
      el.searchInput.value = entry.category ? '' : entry.keyword;
      runSearch(entry.keyword, { fromHistory: true, category: entry.category });
      return;
    }
    navigate(entry.fid, entry.name, undefined, { fromHistory: true, restoreScroll: true });
  }

  function goBack() {
    if (state.view !== 'files') return;
    if (state.historyIndex <= 0) return;
    state.historyIndex -= 1;
    updateHistoryButtons();
    applyHistoryEntry(state.history[state.historyIndex]);
  }

  function goForward() {
    if (state.view !== 'files') return;
    if (state.historyIndex < 0 || state.historyIndex >= state.history.length - 1) return;
    state.historyIndex += 1;
    updateHistoryButtons();
    applyHistoryEntry(state.history[state.historyIndex]);
  }

  function closeCrumbMenu() {
    if (el.crumbMenu) {
      el.crumbMenu.hidden = true;
      el.crumbMenu.textContent = '';
    }
    if (crumbEllipsisBtn) {
      crumbEllipsisBtn.setAttribute('aria-expanded', 'false');
      crumbEllipsisBtn = null;
    }
  }

  function openCrumbMenu(anchorBtn, hiddenCrumbs) {
    if (!el.crumbMenu || !hiddenCrumbs || !hiddenCrumbs.length) return;
    if (!el.crumbMenu.hidden && crumbEllipsisBtn === anchorBtn) {
      closeCrumbMenu();
      return;
    }
    closeCtx();
    el.crumbMenu.textContent = '';
    hiddenCrumbs.forEach(function (entry) {
      var b = h('button', 'ctx-item');
      b.type = 'button';
      b.appendChild(icon('folder'));
      b.appendChild(h('span', 'crumb-depth', 'L' + entry.depth));
      b.appendChild(h('span', 'crumb-pop-name', entry.crumb.name));
      b.title = '跳转到 ' + entry.crumb.name;
      b.addEventListener('click', function () {
        closeCrumbMenu();
        navigate(entry.crumb.fid, entry.crumb.name, undefined, { restoreScroll: true });
      });
      el.crumbMenu.appendChild(b);
    });
    el.crumbMenu.style.left = '0px';
    el.crumbMenu.style.top = '0px';
    el.crumbMenu.hidden = false;
    crumbEllipsisBtn = anchorBtn;
    anchorBtn.setAttribute('aria-expanded', 'true');
    var ar = anchorBtn.getBoundingClientRect();
    var mr = el.crumbMenu.getBoundingClientRect();
    var left = Math.min(ar.left, window.innerWidth - mr.width - 8);
    var top = Math.min(ar.bottom + 6, window.innerHeight - mr.height - 8);
    el.crumbMenu.style.left = Math.max(8, left) + 'px';
    el.crumbMenu.style.top = Math.max(8, top) + 'px';
  }

  function updateCrumbScrollBtns() {
    if (!el.crumbs || !el.btnCrumbsPrev || !el.btnCrumbsNext) return;
    var overflow = el.crumbs.scrollWidth - el.crumbs.clientWidth > 4;
    if (!overflow) {
      el.btnCrumbsPrev.hidden = true;
      el.btnCrumbsNext.hidden = true;
      return;
    }
    el.btnCrumbsPrev.hidden = el.crumbs.scrollLeft <= 2;
    el.btnCrumbsNext.hidden = el.crumbs.scrollLeft + el.crumbs.clientWidth >= el.crumbs.scrollWidth - 2;
  }

  function makeCrumbBtn(c, last, extraClass) {
    var b = h('button', 'crumb-item' + (last ? ' current' : '') + (extraClass ? ' ' + extraClass : ''));
    b.type = 'button';
    var label = useP1 && c.fid === ROOT_FID ? '我的文件' : c.name;
    b.textContent = label;
    b.title = last ? label : ('返回 ' + label);
    b.disabled = last;
    if (!last) {
      b.addEventListener('click', function () {
        closeCrumbMenu();
        navigate(c.fid, c.name, undefined, { restoreScroll: true });
      });
    }
    return b;
  }

  function renderCrumbs() {
    closeCrumbMenu();
    var box = el.crumbs;
    box.textContent = '';
    var searching = state.mode === 'search';
    el.btnUp.disabled = !searching && state.fid === ROOT_FID;
    el.btnUpLabel.textContent = searching ? '返回目录' : '上一级';
    el.btnUp.title = searching ? '返回搜索前的目录（Alt+↑ / Esc）' : '返回上一级目录（Alt+↑ / Backspace）';
    el.btnUp.setAttribute('aria-label', searching ? '返回搜索前的目录' : '返回上一级目录');
    updateHistoryButtons();
    if (state.mode === 'search') {
      box.appendChild(h('span', 'crumb-search-label', state.category ? '全盘分类' : '搜索结果'));
      box.appendChild(h('span', 'crumb-current', state.keyword));
      updateCrumbScrollBtns();
      return;
    }
    var list = state.crumbs;
    box.classList.toggle('crumbs-deep', list.length >= 4);
    // 深层目录（>= 4 级）常驻「全部文件 › ··· › 当前目录」，中间所有祖先收纳到「···」下拉菜单；
    // 兼顾窄顶栏零遮挡与 Windows/Mac 鼠标用户一键直达任意层级
    if (list.length >= 4) {
      box.appendChild(makeCrumbBtn(list[0], false, 'crumb-root'));
      box.appendChild(icon('chevron', 'crumb-sep'));
      var hiddenCrumbs = [];
      for (var k = 1; k <= list.length - 2; k++) {
        hiddenCrumbs.push({ depth: k, crumb: list[k] });
      }
      var ell = h('button', 'crumb-ellipsis', '···');
      ell.type = 'button';
      ell.setAttribute('aria-haspopup', 'menu');
      ell.setAttribute('aria-expanded', 'false');
      ell.setAttribute('aria-label', '展开已折叠的上级目录');
      ell.title = '点击展开全部上级路径：' + hiddenCrumbs.map(function (x) { return x.crumb.name; }).join(' › ');
      ell.addEventListener('click', function (e) {
        e.stopPropagation();
        openCrumbMenu(ell, hiddenCrumbs);
      });
      box.appendChild(ell);
      box.appendChild(icon('chevron', 'crumb-sep'));
      box.appendChild(makeCrumbBtn(list[list.length - 1], true, ''));
    } else {
      list.forEach(function (c, i) {
        if (i > 0) box.appendChild(icon('chevron', 'crumb-sep'));
        box.appendChild(makeCrumbBtn(c, i === list.length - 1, i === 0 ? 'crumb-root' : ''));
      });
    }
    box.scrollLeft = box.scrollWidth;
    updateCrumbScrollBtns();
  }

  function normalizeCrumbPath(cs, fid) {
    var seen = new Set();
    var out = [];
    (cs || []).forEach(function (c, i) {
      if (!c || c.fid === undefined || c.fid === null) return;
      var id = String(c.fid).trim();
      if (!id || seen.has(id)) return;
      seen.add(id);
      out.push({ fid: id, name: c.name || (id === ROOT_FID ? '全部文件' : (i === 0 ? '全部文件' : '未命名')) });
    });
    // 若后端按子→父逆序返回（如末尾是根），反转回 根→子
    if (out.length > 1 && out[out.length - 1].fid === ROOT_FID && out[0].fid !== ROOT_FID) {
      out.reverse();
    }
    if (out.length && out[0].fid !== ROOT_FID) {
      out.unshift({ fid: ROOT_FID, name: '全部文件' });
    }
    return out;
  }

  async function resolvePlaceholderCrumb(seq, fid) {
    if (!API.has('fs', 'info')) return;
    var idx = state.crumbs.findIndex(function (c) { return c.name === '上级目录' && c.fid !== ROOT_FID; });
    if (idx < 0) return;
    var targetFid = state.crumbs[idx].fid;
    try {
      var info = await API.fs.info(targetFid);
      if (seq !== listSeq || state.mode !== 'browse' || String(fid) !== state.fid) return;
      if (info && info.name) {
        var nowIdx = state.crumbs.findIndex(function (c) { return c.fid === targetFid; });
        if (nowIdx >= 0) {
          state.crumbs[nowIdx].name = info.name;
          renderCrumbs();
        }
      }
    } catch (_) { /* 静默兜底 */ }
  }

  async function loadCrumbs(fid) {
    var seq = listSeq;
    var id = String(fid);
    if (id === ROOT_FID) {
      state.crumbs = [{ fid: ROOT_FID, name: '全部文件' }];
      renderCrumbs();
      return;
    }
    try {
      var cs = await API.fs.crumbs(id);
      if (seq !== listSeq || state.mode !== 'browse' || id !== state.fid) return;
      if (Array.isArray(cs) && cs.length) {
        var path = normalizeCrumbPath(cs, id);
        var currentIndex = path.findIndex(function (c) { return c.fid === id; });
        var localHasPlaceholder = state.crumbs.some(function (c) { return c.name === '上级目录'; });
        if (currentIndex >= 0) {
          var candidate = path.slice(0, currentIndex + 1);
          // 绝不让残缺的 [root, cur] 抹掉已有的更深层合法本地父链
          if (candidate.length < state.crumbs.length && state.crumbs[state.crumbs.length - 1].fid === id && !localHasPlaceholder) {
            state.crumbs[state.crumbs.length - 1].name = candidate[candidate.length - 1].name || state.crumbs[state.crumbs.length - 1].name;
          } else {
            state.crumbs = candidate;
          }
        } else if (path.length > 1) {
          // 仅返回祖先链时保留当前目录节点，同时用更丰富的祖先链补全本地路径
          var current = state.crumbs[state.crumbs.length - 1] || { fid: id, name: '未命名' };
          state.crumbs = path.concat([current]);
        }
      }
    } catch (err) {
      if (seq !== listSeq) return;
      // 本地已有可用路径链时不弹红色错误提示打扰用户；NEED_LOGIN 仍由 QKAPI 统一触发
      if (API.isNeedLogin(err)) reportError(err, '读取路径失败');
    }
    if (seq !== listSeq || state.mode !== 'browse' || id !== state.fid) return;
    renderCrumbs();
    resolvePlaceholderCrumb(seq, id);
  }

  function setTopbarForView() {
    var filesView = state.view === 'files';
    var heading = $('view-heading');
    if (heading) {
      var info = {
        features: ['功能管理', '选择预设或单独开关，自动保存'],
        transfers: ['传输列表', '查看进度、重试或清理记录'],
        recycle: ['回收站', '还原误删的文件'],
        settings: ['设置', '更改后自动保存'],
        chat: ['AI 对话', '仅在授权范围内访问文件'],
        feedback: ['反馈', '向开发者报告问题']
      }[state.view];
      heading.hidden = !info;
      if (info) { $('view-name').textContent = info[0]; $('view-help').textContent = info[1]; }
    }
    [el.directoryNav, el.searchBox, el.btnMkdir, el.btnUpload, el.btnUploadDir, el.btnRefresh].forEach(function (n) {
      if (n) n.hidden = !filesView;
    });
    $('p1-add').hidden = !useP1;
    if (el.btnShareImport) el.btnShareImport.hidden = !filesView || !state.settings.shareLinksEnabled;
  }

  /* ================================================================== *
   * 文件列表：导航 / 缓存 / 排序 / 筛选 / 虚拟滚动 / 详情面板
   * ================================================================== */

  var globalScope = false;
  var categoryNames = {image:'image',video:'video',doc:'document',audio:'audio',archive:'package'};
  function syncScope() {
    var button = $('category-scope');
    if (!button) return;
    button.hidden = !state.settings.globalCategories || !API.has('fs', 'category');
    button.setAttribute('aria-pressed', String(globalScope));
    button.textContent = globalScope ? '全盘分类 ⇄' : '当前目录 ⇄';
    button.title = globalScope ? '切换到当前目录' : '切换到全盘分类';
    button.setAttribute('aria-label', button.title);
    el.filterPills.setAttribute('aria-label', globalScope ? '按类型浏览全盘' : '按类型筛选当前列表');
  }
  function updateFilterPills() {
    syncScope();
    if (!el.filterPills) return;
    Array.prototype.forEach.call(el.filterPills.querySelectorAll('.pill'), function (b) {
      var on = state.category ? categoryNames[b.dataset.filter] === state.category : b.dataset.filter === state.filter;
      b.classList.toggle('active', on);
      b.setAttribute('aria-selected', on ? 'true' : 'false');
    });
  }

  function setFilter(filter) {
    var next = filter || 'all';
    if (state.filter === next) return;
    state.filter = next;
    state.focusIndex = -1;
    state.lastIndex = -1;
    if (state.selected.size) {
      state.selected.forEach(function (fid) {
        if (!matchesFilter(findItem(fid))) state.selected.delete(fid);
      });
    }
    updateFilterPills();
    el.listwrap.scrollTop = 0;
    listVersion += 1;
    renderRows(listSeq, true);
    updateSelectAll();
    renderStatusBar();
    maybeAutoFill();
  }

  function updateSortIndicators() {
    if (el.sortSelect && el.sortSelect.value !== state.sortBy) {
      el.sortSelect.value = state.sortBy;
    }
    if (!el.listhead) return;
    var parts = String(state.sortBy || DEFAULT_SORT).split(',');
    var last = parts[parts.length - 1] || 'updated_at:desc';
    var pair = last.split(':');
    var activeCol = pair[0];
    var activeDir = pair[1] === 'asc' ? 'asc' : 'desc';
    Array.prototype.forEach.call(el.listhead.querySelectorAll('.sort-btn'), function (b) {
      var col = b.dataset.sortCol;
      var active = col === activeCol;
      b.classList.toggle('sort-active', active);
      var ind = b.querySelector('.sort-ind');
      if (ind) ind.textContent = active ? (activeDir === 'asc' ? '▲' : '▼') : '';
    });
  }

  function sortItemsLocally(items) {
    var parts = String(state.sortBy || DEFAULT_SORT).split(',');
    var pair = (parts[parts.length - 1] || 'updated_at:desc').split(':');
    var col = pair[0];
    var mul = pair[1] === 'asc' ? 1 : -1;
    items.sort(function (a, b) {
      if (!!a.dir !== !!b.dir) return a.dir ? -1 : 1;
      if (col === 'file_name') {
        return String(a.name || '').localeCompare(String(b.name || ''), 'zh-CN') * mul;
      }
      if (col === 'size') {
        return ((Number(a.size) || 0) - (Number(b.size) || 0)) * mul;
      }
      var ta = Number(a.updatedAt || a.createdAt) || 0;
      var tb = Number(b.updatedAt || b.createdAt) || 0;
      return (ta - tb) * mul;
    });
  }

  function setSortBy(sortBy, persist) {
    if (!sortBy || sortBy === state.sortBy) {
      updateSortIndicators();
      return;
    }
    state.sortBy = sortBy;
    state.focusIndex = -1;
    state.lastIndex = -1;
    updateSortIndicators();
    if (persist) saveLayout({ sortBy: sortBy });
    // Reissue the query so ordering includes results outside the loaded page.
    resetList();
    loadPage({ reset: true, skipLayoutRestore: !!persist });
  }

  function toggleSortColumn(col) {
    var parts = String(state.sortBy || DEFAULT_SORT).split(',');
    var pair = (parts[parts.length - 1] || 'updated_at:desc').split(':');
    var nextDir = (pair[0] === col && pair[1] === 'asc') ? 'desc' : (pair[0] === col ? 'asc' : (col === 'file_name' ? 'asc' : 'desc'));
    setSortBy('file_type:asc,' + col + ':' + nextDir, true);
  }

  function applyViewMode(mode, persist) {
    var m = mode === 'grid' ? 'grid' : 'list';
    state.viewMode = m;
    if (el.list) el.list.classList.toggle('view-grid', m === 'grid');
    if (el.listhead) el.listhead.hidden = m === 'grid';
    if (el.viewModeSeg) {
      Array.prototype.forEach.call(el.viewModeSeg.querySelectorAll('.seg'), function (b) {
        var on = b.dataset.mode === m;
        b.classList.toggle('active', on);
        b.setAttribute('aria-checked', on ? 'true' : 'false');
      });
    }
    if (persist) saveLayout({ viewMode: m });
    listVersion += 1;
    renderRows(listSeq, true);
  }

  async function navigate(fid, name, parentFid, navOpts) {
    var opts = navOpts || {};
    var id = String(fid);
    if (state.mode === 'browse' && state.fid) {
      scrollPosMap.set(state.fid, el.listwrap ? el.listwrap.scrollTop : 0);
      trimMapLimit(scrollPosMap, 200);
    }
    var knownIndex = state.crumbs.findIndex(function (c) { return c.fid === id; });
    if (id === ROOT_FID) {
      state.crumbs = [{ fid: ROOT_FID, name: '全部文件' }];
    } else if (knownIndex >= 0) {
      state.crumbs = state.crumbs.slice(0, knownIndex + 1);
    } else {
      var parent = parentFid == null || String(parentFid).trim() === ''
        ? (state.mode === 'browse' ? state.fid : ROOT_FID) : String(parentFid);
      var parentIndex = state.crumbs.findIndex(function (c) { return c.fid === parent; });
      state.crumbs = parentIndex >= 0 ? state.crumbs.slice(0, parentIndex + 1) : [{ fid: ROOT_FID, name: '全部文件' }];
      if (parent !== ROOT_FID && parentIndex < 0) state.crumbs.push({ fid: parent, name: '上级目录' });
      state.crumbs.push({ fid: id, name: name || '未命名' });
    }
    state.mode = 'browse';
    state.keyword = '';
    state.category = '';
    globalScope = false;
    state.fid = id;
    state.filter = 'all';
    state.focusIndex = -1;
    state.selected.clear();
    state.lastIndex = -1;
    if (el.searchInput) el.searchInput.value = '';
    if (el.searchClear) el.searchClear.hidden = true;
    if (el.searchKbd) el.searchKbd.hidden = false;
    updateFilterPills();
    if (!opts.fromHistory) {
      pushHistoryEntry({ mode: 'browse', fid: id, name: currentDirName(), crumbs: cloneCrumbs(state.crumbs) });
    }
    var seq = resetList();
    renderCrumbs();
    loadCrumbs(state.fid);

    if (state.settings.folderLayout) {
      await restoreLayout(id);
      if (seq !== listSeq) return;
    }
    var targetScroll = opts.restoreScroll ? (scrollPosMap.get(id) || 0) : 0;
    var cached = !opts.skipCache ? getCachedDir(id, state.sortBy) : null;
    if (cached) {
      applyLoadedList(cached.items, cached.total, cached.page, cached.hasMore);
      renderRows(seq, true);
      if (el.listwrap) el.listwrap.scrollTop = targetScroll;
      renderRows(seq, true);
      renderListFoot();
      updateSelectAll();
      renderStatusBar();
      // SWR：后台静默拉取最新列表，无闪屏且保留用户刚刚做出的勾选
      loadPage({ reset: true, silent: true, preserveSelection: true, restoreScroll: targetScroll });
      return;
    }

    await loadPage({ reset: true });
    if (seq === listSeq && el.listwrap) {
      el.listwrap.scrollTop = targetScroll;
      if (targetScroll > 0) renderRows(seq, true);
    }
  }

  async function goUp() {
    if (state.view !== 'files') return;
    if (state.mode === 'search') { leaveSearch(); return; }
    if (state.fid === ROOT_FID) return;
    if (state.crumbs.length > 1) {
      var parent = state.crumbs[state.crumbs.length - 2];
      if (parent && parent.fid !== undefined && parent.fid !== null) {
        navigate(parent.fid, parent.name, undefined, { restoreScroll: true });
        return;
      }
    }
    // 兜底：若本地面包屑缺失父级，向服务端查当前目录的 pdirFid
    if (API.has('fs', 'info')) {
      try {
        var info = await API.fs.info(state.fid);
        var pdir = info && info.pdirFid !== undefined && info.pdirFid !== null ? String(info.pdirFid).trim() : '';
        if (pdir && pdir !== String(state.fid)) {
          navigate(pdir, pdir === ROOT_FID ? '全部文件' : '', undefined, { restoreScroll: true });
          return;
        }
      } catch (_) { /* 回落到根目录 */ }
    }
    navigate(ROOT_FID, '全部文件', undefined, { restoreScroll: true });
  }

  function reloadCurrentAsync() {
    if (state.view !== 'files') return Promise.resolve();
    if (state.mode === 'search') { return Promise.resolve(runSearch(state.keyword, { fromHistory: true, category: state.category })); }
    invalidateDirCache(state.fid);
    if (el.btnRefresh) {
      el.btnRefresh.classList.add('btn-spinning');
      setTimeout(function () { if (el.btnRefresh) el.btnRefresh.classList.remove('btn-spinning'); }, 520);
    }
    resetList();
    loadCrumbs(state.fid);
    return loadPage({ reset: true });
  }

  function reloadCurrent() {
    reloadCurrentAsync();
  }

  function recycleRow(row) {
    if (row.parentNode) row.parentNode.removeChild(row);
    if (rowPool.length < 48) rowPool.push(row);
  }

  function resetList() {
    closeCtx();
    closeCrumbMenu();
    listSeq += 1;
    _inspectorMod.bumpInspectorSeq();
    silentLoadSeq += 1;
    state.silentLoading = false;
    listVersion += 1;
    lastRenderKey = '';
    state.selected.clear();
    state.inspectorFid = '';
    state.lastIndex = -1;
    state.focusIndex = -1;
    rowMap.forEach(function (n) { recycleRow(n); });
    rowMap.clear();
    state.items = [];
    fileIndex = null;
    state.itemMap = Object.create(null);
    state.page = 0;
    state.hasMore = false;
    state.total = -1;
    state.loading = false;
    state.loadedOnce = false;
    el.list.textContent = '';
    topSpacer = null;
    bottomSpacer = null;
    el.listwrap.scrollTop = 0;
    clearEmpty();
    renderListFoot();
    updateSelectAll();
    renderStatusBar();
    renderInspector();
    return listSeq;
  }

  function applyLoadedList(items, total, page, hasMore) {
    state.items = [];
    fileIndex = null;
    state.itemMap = Object.create(null);
    items.forEach(function (it) {
      if (!it || !it.fid) return;
      var key = String(it.fid);
      if (state.itemMap[key]) return;
      state.itemMap[key] = it;
      state.items.push(it);
    });
    state.page = page;
    state.total = total;
    state.hasMore = hasMore;
    state.loadedOnce = true;
    listVersion += 1;
  }

  function findItem(fid) { return state.itemMap[String(fid)] || null; }

  function visibleSelectedItems() {
    var out = [];
    state.selected.forEach(function (fid) {
      var it = findItem(fid);
      if (matchesFilter(it)) out.push(it);
    });
    return out;
  }

  function selectedItems() {
    return visibleSelectedItems();
  }

  function renderSkeleton() {
    if (state.items.length || !el.list) return;
    if ($('list-skel')) return;
    clearEmpty();
    var wrap = h('div', 'skel-wrap');
    wrap.id = 'list-skel';
    wrap.setAttribute('aria-hidden', 'true');
    var widths = ['42%', '56%', '34%', '62%', '48%', '38%', '52%'];
    for (var i = 0; i < widths.length; i++) {
      var r = h('div', 'skel-row');
      r.appendChild(h('span', 'skel-bar skel-cb'));
      r.appendChild(h('span', 'skel-bar skel-ic'));
      var nameBar = h('span', 'skel-bar');
      nameBar.style.width = widths[i];
      r.appendChild(nameBar);
      var sizeBar = h('span', 'skel-bar');
      sizeBar.style.width = '64%';
      r.appendChild(sizeBar);
      var timeBar = h('span', 'skel-bar');
      timeBar.style.width = '78%';
      r.appendChild(timeBar);
      wrap.appendChild(r);
    }
    el.list.appendChild(wrap);
  }

  function clearSkeleton() {
    var n = $('list-skel');
    if (n && n.parentNode) n.parentNode.removeChild(n);
  }

  var silentLoadSeq = 0;

  function clampListIndices() {
    var len = displayItems().length;
    if (len <= 0) {
      state.focusIndex = -1;
      state.lastIndex = -1;
      return;
    }
    if (state.focusIndex >= len) state.focusIndex = len - 1;
    if (state.lastIndex >= len) state.lastIndex = len - 1;
  }

  async function loadPage(opts) {
    var o = opts || {};
    var silent = !!o.silent;
    if (silent) {
      if (state.loading || state.silentLoading) return false;
    } else if (state.loading) {
      return false;
    }
    if (!o.reset && !state.hasMore) return false;
    if (!silent) {
      silentLoadSeq += 1;
      state.silentLoading = false;
    }
    var seq = listSeq;
    var mySilentSeq = silent ? ++silentLoadSeq : 0;
    var loadOk = false;
    if (silent) {
      state.silentLoading = true;
    } else {
      state.loading = true;
      state.appendError = '';
      if (o.reset && !state.items.length) renderSkeleton();
      renderListFoot();
    }
    var nextPage = o.reset ? 1 : state.page + 1;
    var targetFid = state.fid;
    if (o.reset && !silent && !o.skipLayoutRestore && state.mode === 'browse' && state.settings.folderLayout && !layoutState) {
      await restoreLayout(targetFid);
      if (seq !== listSeq) return false;
    }
    var reqSort = state.sortBy || DEFAULT_SORT;
    try {
      var params = { page: nextPage, size: PAGE_SIZE };
      var res;
      if (state.mode === 'search') {
        params.keyword = state.keyword;
        params.sort = reqSort;
        res = state.category ? await API.fs.category({ cat: state.category, page: nextPage, size: PAGE_SIZE, sort: reqSort }) : await API.fs.search(params);
      } else {
        params.pdirFid = targetFid;
        params.sort = reqSort;
        if (silent) params.background = true;
        res = await API.fs.list(params);
      }
      if (seq !== listSeq) return false;
      if (silent && (mySilentSeq !== silentLoadSeq || state.page > 1)) return false;
      if (state.mode === 'browse') delete refreshGates.list;
      clearSkeleton();
      var list = (res && Array.isArray(res.list)) ? res.list.filter(function (x) { return x && x.fid; }) : [];
      if (o.reset) {
        state.items = [];
        fileIndex = null;
        state.itemMap = Object.create(null);
        state.page = 0;
      }
      state.page = Number(res && res.page) > 0 ? Number(res.page) : nextPage;
      state.total = res && typeof res.total === 'number' ? res.total : -1;
      state.hasMore = !!(res && res.hasMore);
      var appended = [];
      list.forEach(function (it) {
        var key = String(it.fid);
        if (state.itemMap[key]) return;
        state.itemMap[key] = it;
        state.items.push(it);
        appended.push(it);
      });
      if (state.hasMore && !appended.length) {
        state.hasMore = false;
        recordDiag('warn', 'fs', 'PAGE_NO_PROGRESS');
        toast('warn', '没有收到新的文件，已停止翻页。请刷新后重试。');
      }
      if (o.selectNewItems) {
        appended.forEach(function (it) {
          if (state.filter === 'all' || itemFilterKey(it) === state.filter) {
            state.selected.add(String(it.fid));
          }
        });
      }
      if (o.preserveSelection && state.selected.size) {
        state.selected.forEach(function (fid) {
          if (!matchesFilter(findItem(fid))) state.selected.delete(fid);
        });
      }
      if (!state.hasMore && appended.length && list.length >= PAGE_SIZE && (state.total < 0 || state.items.length < state.total)) {
        state.hasMore = true;
      }
      clampListIndices();
      state.loadedOnce = true;
      state.appendError = '';
      listVersion += 1;
      if (state.mode === 'browse' && state.page === 1) {
        putCachedDir(targetFid, reqSort, {
          items: state.items,
          total: state.total,
          page: state.page,
          hasMore: state.hasMore
        });
      }
      var initialScroll = el.listwrap ? el.listwrap.scrollTop : 0;
      renderRows(seq, true);
      if (typeof o.restoreScroll === 'number' && isFinite(o.restoreScroll) && el.listwrap) {
        var userMoved = typeof o.initialScrollAtRequest === 'number' && Math.abs(initialScroll - o.initialScrollAtRequest) > 4;
        if (!userMoved) {
          el.listwrap.scrollTop = o.restoreScroll;
          renderRows(seq, true);
        }
      }
      updateSelectAll();
      loadOk = true;
      return true;
    } catch (err) {
      if (seq !== listSeq) return false;
      if (silent) {
        if (mySilentSeq === silentLoadSeq) refreshFailed('list', AUTO_REFRESH_MS);
        return false;
      }
      clearSkeleton();
      state.loadedOnce = true;
      var e = reportError(err, '读取目录失败');
      if (state.items.length === 0) {
        renderEmpty(e.message || '读取目录失败', true, { login: API.isNeedLogin(e) });
      } else if (!o.reset) {
        state.appendError = e.message || '加载下一页失败';
      }
      return false;
    } finally {
      if (silent) {
        if (mySilentSeq === silentLoadSeq) state.silentLoading = false;
      }
      if (seq === listSeq && !silent) {
        state.loading = false;
        renderListFoot();
        updateSelectAll();
        renderStatusBar();
        if (loadOk) maybeAutoFill();
      }
    }
  }

  /**
   * 后台静默刷新当前目录（不闪屏、保留选中与滚动位置）。
   * 若用户正处于弹窗/右键菜单/非文件视图/后台标签页中，则延后至回到文件视图再刷新。
   */
  function silentRefreshFiles() {
    if (!canRefresh('list')) { pendingFilesRefresh = true; return; }
    if (!API.injected || needsLoginState() || !state.loadedOnce || state.loading || state.silentLoading) return;
    if (state.view !== 'files' || state.mode !== 'browse') {
      pendingFilesRefresh = true;
      return;
    }
    if (typeof document !== 'undefined' && document.hidden) return;
    if (hasActiveOverlay()) return;
    if ((el.ctx && !el.ctx.hidden) || (el.crumbMenu && !el.crumbMenu.hidden)) return;
    if (state.page > 1) return;
    var savedScroll = el.listwrap ? el.listwrap.scrollTop : 0;
    pendingFilesRefresh = false;
    invalidateDirCache(state.fid);
    loadPage({ reset: true, silent: true, preserveSelection: true, restoreScroll: savedScroll, initialScrollAtRequest: savedScroll });
  }

  function startAutoRefreshLoop() {
    stopAutoRefreshLoop(true);
    if (!API.injected || needsLoginState() || document.hidden) return;
    autoRefreshTimer = setInterval(function () {
      silentRefreshFiles();
    }, AUTO_REFRESH_MS);
    quotaRefreshTimer = setInterval(function () {
      silentRefreshAccountAndQuota();
    }, QUOTA_REFRESH_MS);
  }

  function stopAutoRefreshLoop(onlyMetadata) {
    if (autoRefreshTimer) {
      clearInterval(autoRefreshTimer);
      autoRefreshTimer = null;
    }
    if (quotaRefreshTimer) {
      clearInterval(quotaRefreshTimer);
      quotaRefreshTimer = null;
    }
    clearUploadQuotaTimer();
    if (!onlyMetadata) uploadQuotaDue = false;
    if (!onlyMetadata && transferRefreshTimer) {
      clearTimeout(transferRefreshTimer);
      transferRefreshTimer = null;
    }
  }

  function startHubPollLoop() {
    stopHubPollLoop();
    if (!hubBridgeReady() || !state.settings.serverOptIn) return;
    hubPollTimer = setInterval(pollHubInBackground, HUB_POLL_TICK_MS);
  }

  function pollHubInBackground() {
    if (!state.settings.serverOptIn) { stopHubPollLoop(); return; }
    if (document.hidden) return;
    if (typeof navigator !== 'undefined' && navigator.onLine === false) return;
    var now = Date.now();
    if (now >= hubUpdatePoll.nextAt) checkHubUpdate({ silent: true });
    if (now >= hubFeedbackPoll.nextAt) loadMyFeedback({ silent: true, background: true });
    flushPendingTelemetry(10 * 60 * 1000);
  }

  function finishHubPollAttempt(poll, startedAt, succeeded) {
    poll.failures = succeeded ? 0 : Math.min(poll.failures + 1, 3);
    poll.nextAt = startedAt + HUB_POLL_MS * Math.pow(2, poll.failures);
  }

  function stopHubPollLoop() {
    if (_hubMod) _hubMod.clearStartupTimer();
    if (hubPollTimer) {
      clearInterval(hubPollTimer);
      hubPollTimer = null;
    }
  }

  /**
   * 按下载/上传任务完成节奏触发文件管理自动刷新：
   * - 活跃队列 < 10 个：每个任务完成（status -> 'done'）后自动静默刷新；
   * - 活跃队列 >= 10 个：每 15 秒节流刷新一次，批次全部结束后补一次最终刷新。
   */
  function handleTransferCompletionRefresh(tasks) {
    var list = Array.isArray(tasks) ? tasks : [];
    var newlyDone = 0;
    var newlyUploaded = 0;
    var uploading = false;
    var activeNow = 0;
    var activeIds = new Set();
    var hadPrev = prevTaskStatus.size > 0;
    for (var i = 0; i < list.length; i++) {
      var t = list[i];
      if (!t || !t.id) continue;
      activeIds.add(t.id);
      var prev = prevTaskStatus.get(t.id);
      if (t.status === 'running' || t.status === 'pending') {
        activeNow += 1;
        if (t.kind === 'upload') uploading = true;
      }
      if (hadPrev && prev && prev !== 'done' && t.status === 'done') {
        newlyDone += 1;
        if (t.kind === 'upload') newlyUploaded += 1;
      }
      prevTaskStatus.set(t.id, t.status);
    }
    if (newlyUploaded > 0) {
      uploadQuotaDue = true;
      queueUploadQuota(!uploading);
    }
    prevTaskStatus.forEach(function (_st, id) {
      if (!activeIds.has(id)) prevTaskStatus.delete(id);
    });

    var batchSize = activeNow + newlyDone;
    if (batchSize >= 10) transferBatchWasBulk = true;
    if (!newlyDone) {
      if (activeNow === 0 && transferBatchWasBulk) {
        transferBatchWasBulk = false;
        silentRefreshFiles();
      }
      return;
    }

    var useBulkThrottle = transferBatchWasBulk || batchSize >= 10;
    if (!useBulkThrottle) {
      // 小于 10 个任务：每个下载/上传完成后自动刷新（300ms 合并同一帧内并发完成）
      if (transferRefreshTimer) clearTimeout(transferRefreshTimer);
      transferRefreshTimer = setTimeout(function () {
        transferRefreshTimer = null;
        transferRefreshLastAt = Date.now();
        silentRefreshFiles();
      }, 300);
      return;
    }

    // 大于等于 10 个任务：15 秒节流刷新；全部结束后立即补一次收尾刷新
    if (activeNow === 0) {
      transferBatchWasBulk = false;
      if (transferRefreshTimer) { clearTimeout(transferRefreshTimer); transferRefreshTimer = null; }
      transferRefreshLastAt = Date.now();
      silentRefreshFiles();
      return;
    }
    var elapsed = Date.now() - transferRefreshLastAt;
    if (elapsed >= BULK_REFRESH_MS) {
      if (transferRefreshTimer) { clearTimeout(transferRefreshTimer); transferRefreshTimer = null; }
      transferRefreshLastAt = Date.now();
      silentRefreshFiles();
    } else if (!transferRefreshTimer) {
      transferRefreshTimer = setTimeout(function () {
        transferRefreshTimer = null;
        transferRefreshLastAt = Date.now();
        silentRefreshFiles();
      }, BULK_REFRESH_MS - elapsed);
    }
  }

  /** 首屏不足一屏且仍有下一页时继续拉取，保证滚动容器可滚动。 */
  function maybeAutoFill() {
    if (!state.hasMore || state.loading) return;
    if (el.listwrap.scrollHeight <= el.listwrap.clientHeight + 8) {
      loadPage({});
    }
  }

  function acquireRow(item) {
    var row = rowPool.pop();
    if (!row) {
      row = h('div', 'row');
      row.setAttribute('role', 'listitem');

      var cbCell = h('span', 'cb-cell');
      var label = h('label', 'cb');
      var input = h('input');
      input.type = 'checkbox';
      label.appendChild(input);
      label.appendChild(h('i'));
      cbCell.appendChild(label);
      row.appendChild(cbCell);

      var nameCell = h('span', 'col-name');
      var ic = h('span', 'fileicon');
      nameCell.appendChild(ic);
      var fname = h('span', 'fname');
      nameCell.appendChild(fname);
      row.appendChild(nameCell);

      var sizeEl = h('span', 'col-size');
      var timeEl = h('span', 'col-time');
      row.appendChild(sizeEl);
      row.appendChild(timeEl);

      var ops = h('span', 'col-ops');
      var opButtons = {};
      OPS.forEach(function (op) {
        var b = h('button', 'op' + (op.danger ? ' danger' : ''));
        b.type = 'button';
        b.dataset.op = op.key;
        b.title = op.title;
        b.setAttribute('aria-label', op.title);
        b.appendChild(icon(op.icon));
        ops.appendChild(b);
        opButtons[op.key] = b;
      });
      row.appendChild(ops);

      row._refs = {
        cb: input,
        icWrap: ic,
        icName: '',
        fname: fname,
        sizeEl: sizeEl,
        timeEl: timeEl,
        opButtons: opButtons
      };
    }
    row.dataset.fid = String(item.fid);
    updateRow(row, item);
    return row;
  }

  function updateRow(row, item) {
    var r = row._refs;
    if (!r) return;
    var fid = String(item.fid);
    if (row.dataset.fid !== fid) row.dataset.fid = fid;
    if (r.fname.textContent !== item.name) {
      r.fname.textContent = item.name;
      r.fname.title = item.name;
      r.cb.setAttribute('aria-label', '选择 ' + item.name);
    }
    var cachedDir = item.dir ? dirDetailCache.get(fid) : null;
    var hasDirSize = cachedDir && Number.isFinite(cachedDir.size);
    var sizeText = item.dir ? (hasDirSize ? fmtSize(cachedDir.size) : '—') : fmtSize(item.size);
    if (r.sizeEl.textContent !== sizeText) r.sizeEl.textContent = sizeText;
    var sizeTitle = hasDirSize
      ? ('共 ' + fmtInt(cachedDir.items) + ' 项' + (cachedDir.failed ? '（上次统计）' : cachedDir.finished ? '' : '（统计中）'))
      : (cachedDir && cachedDir.failed ? '暂未取得文件夹大小' : '');
    if (r.sizeEl.title !== sizeTitle) r.sizeEl.title = sizeTitle;
    var timeText = fmtTime(item.updatedAt || item.createdAt);
    if (r.timeEl.textContent !== timeText) r.timeEl.textContent = timeText;
    var wantCls = 'fileicon ' + catClass(item);
    var wantIcon = iconFor(item);
    if (r.icWrap.className !== wantCls || r.icName !== wantIcon) {
      r.icWrap.className = wantCls;
      r.icName = wantIcon;
      r.icWrap.textContent = '';
      r.icWrap.appendChild(icon(wantIcon));
    }
    var preview = previewKey(item);
    var previewTitle = preview === 'mediaPlayback' ? '在线播放' : '预览';
    if (r.opButtons.preview.hidden !== !preview) r.opButtons.preview.hidden = !preview;
    if (r.opButtons.preview.title !== previewTitle) {
      r.opButtons.preview.title = previewTitle;
      r.opButtons.preview.setAttribute('aria-label', previewTitle);
    }
    if (r.opButtons.download) {
      var dlTitle = item.dir ? '下载文件夹' : '下载';
      if (r.opButtons.download.title !== dlTitle) {
        r.opButtons.download.title = dlTitle;
        r.opButtons.download.setAttribute('aria-label', dlTitle);
      }
    }
    if (r.opButtons.unarchive) {
      r.opButtons.unarchive.hidden = !isArchiveItem(item);
    }
    var sel = state.selected.has(fid);
    if (r.cb.checked !== sel) r.cb.checked = sel;
    if (row.classList.contains('selected') !== sel) row.classList.toggle('selected', sel);
  }

  function refreshCachedRowHeight() {
    if (typeof getComputedStyle === 'function' && el.list) {
      var parsed = parseFloat(getComputedStyle(el.list).getPropertyValue('--row-h'));
      if (isFinite(parsed) && parsed > 0) cachedRowHeight = parsed;
    }
  }

  function gridMetrics() {
    var listW = (el.list && el.list.clientWidth) || (el.listwrap && el.listwrap.clientWidth) || 800;
    var pad = 12;
    var gap = 10;
    var cardH = 150;
    var availW = Math.max(158, listW - pad * 2);
    var cols = Math.max(1, Math.floor((availW + gap) / (158 + gap)));
    return {
      cols: cols,
      pad: pad,
      gap: gap,
      cardH: cardH,
      rowStride: cardH + gap
    };
  }

  /** 可见行虚拟挂载：不销毁业务状态，缓存行节点引用与行高，60fps 零回流。 */
  function renderRows(seq, force) {
    if (seq !== listSeq) return;
    var items = displayItems();
    var count = items.length;
    var isGrid = state.viewMode === 'grid';

    if (!count) {
      rowMap.forEach(function (row) { recycleRow(row); });
      rowMap.clear();
      if (el.list) el.list.style.gridTemplateColumns = '';
      if (topSpacer && topSpacer.parentNode) { topSpacer.parentNode.removeChild(topSpacer); topSpacer = null; }
      if (bottomSpacer && bottomSpacer.parentNode) { bottomSpacer.parentNode.removeChild(bottomSpacer); bottomSpacer = null; }
      lastRenderKey = '';
      if (state.loadedOnce && !state.loading) {
        if (state.filter !== 'all' && state.items.length > 0) {
          renderEmpty('当前分类下没有匹配的项目', false, { clearFilter: true });
        } else if (needsLoginState()) {
          renderEmpty(state.expired ? '登录状态已失效，请重新登录' : '登录夸克账号后即可浏览、上传和下载你的网盘文件', false, { login: true });
        } else {
          renderEmpty(state.mode === 'search' ? '没有找到匹配的文件' : '这个文件夹是空的', false);
        }
      }
      return;
    }
    clearEmpty();
    clearSkeleton();

    if (!topSpacer) {
      topSpacer = h('div', 'list-spacer');
      bottomSpacer = h('div', 'list-spacer');
      topSpacer.setAttribute('aria-hidden', 'true');
      bottomSpacer.setAttribute('aria-hidden', 'true');
      el.list.appendChild(topSpacer);
      el.list.appendChild(bottomSpacer);
    }

    var range;
    if (isGrid) {
      var gm = gridMetrics();
      el.list.style.gridTemplateColumns = 'repeat(' + gm.cols + ', minmax(0, 1fr))';
      var totalRows = Math.ceil(count / gm.cols);
      var rowRange = window.QKVirtualList.range(totalRows, Math.max(0, (el.listwrap.scrollTop || 0) - gm.pad),
        el.listwrap.clientHeight || 600, gm.rowStride, 3);
      range = {
        start: Math.min(count, rowRange.start * gm.cols),
        end: Math.min(count, rowRange.end * gm.cols),
        before: rowRange.before > 0 ? Math.max(0, rowRange.before - gm.gap) : 0,
        after: rowRange.after > 0 ? Math.max(0, rowRange.after - gm.gap) : 0
      };
      topSpacer.style.gridColumn = '1 / -1';
      bottomSpacer.style.gridColumn = '1 / -1';
      topSpacer.style.display = rowRange.before > 0 ? 'block' : 'none';
      bottomSpacer.style.display = rowRange.after > 0 ? 'block' : 'none';
    } else {
      el.list.style.gridTemplateColumns = '';
      topSpacer.style.gridColumn = '';
      bottomSpacer.style.gridColumn = '';
      topSpacer.style.display = '';
      bottomSpacer.style.display = '';
      range = window.QKVirtualList.range(count, el.listwrap.scrollTop,
        el.listwrap.clientHeight || 600, cachedRowHeight, VIRTUAL_OVERSCAN);
    }

    var renderKey = range.start + ':' + range.end + ':' + count + ':' + listVersion + ':' + state.viewMode + ':' + state.focusIndex;
    if (!force && renderKey === lastRenderKey) return;
    lastRenderKey = renderKey;

    var visible = new Set();
    for (var i = range.start; i < range.end; i++) visible.add(String(items[i].fid));
    rowMap.forEach(function (row, fid) {
      if (!visible.has(fid)) {
        recycleRow(row);
        rowMap.delete(fid);
      }
    });

    topSpacer.style.height = range.before + 'px';
    bottomSpacer.style.height = range.after + 'px';
    var ref = topSpacer.nextSibling;
    var setSize = String(state.filter === 'all' && state.total >= 0 ? state.total : count);
    var visibleDirs = [];
    for (var j = range.start; j < range.end; j++) {
      var item = items[j];
      var key = String(item.fid);
      var row = rowMap.get(key);
      if (!row) {
        row = acquireRow(item);
        rowMap.set(key, row);
      } else {
        updateRow(row, item);
      }
      if (item.dir) visibleDirs.push(item);
      row.dataset.index = String(j);
      row.classList.toggle('focused', j === state.focusIndex);
      row.setAttribute('aria-posinset', String(j + 1));
      row.setAttribute('aria-setsize', setSize);
      if (row === ref) ref = ref.nextSibling;
      else el.list.insertBefore(row, ref || bottomSpacer);
    }
    if (visibleDirs.length) {
      prefetchFolderSizes(visibleDirs, seq);
    }
  }

  var listFrameTimer = null;
  function scheduleRows() {
    if (listFrame !== null || listFrameTimer !== null) return;
    var flush = function () {
      if (listFrame !== null) { cancelAnimationFrame(listFrame); listFrame = null; }
      if (listFrameTimer !== null) { clearTimeout(listFrameTimer); listFrameTimer = null; }
      if (state.view === 'files') renderRows(listSeq, false);
    };
    listFrame = requestAnimationFrame(flush);
    listFrameTimer = setTimeout(flush, 60);
  }

  function renderEmpty(message, isError, opts) {
    clearEmpty();
    clearSkeleton();
    var o = opts || {};
    var showLogin = o.login === true || (!o.clearFilter && needsLoginState());
    var box = h('div', 'empty' + (isError ? ' empty-error' : ''));
    box.id = 'list-empty';
    box.appendChild(icon(isError ? 'error' : (showLogin ? 'cloud' : 'folder-open'), 'empty-ic'));
    box.appendChild(h('div', 'empty-title', message));
    if (o.clearFilter) {
      box.appendChild(h('div', 'empty-sub', '当前目录共有 ' + state.items.length + ' 项，可切回「全部」查看。'));
      var resetBtn = h('button', 'btn btn-sm empty-action', '查看全部文件');
      resetBtn.type = 'button';
      resetBtn.addEventListener('click', function () { setFilter('all'); });
      box.appendChild(resetBtn);
    } else if (showLogin) {
      var loginBtn = h('button', 'btn btn-primary empty-action', state.expired ? '重新登录夸克账号' : '登录夸克账号');
      loginBtn.type = 'button';
      loginBtn.addEventListener('click', doQrLogin);
      box.appendChild(loginBtn);
      var msgStr = String(message || '');
      if (msgStr.indexOf('登录后即可') < 0 && msgStr.indexOf('登录夸克账号后即可') < 0) {
        box.appendChild(h('div', 'empty-sub', '通过夸克网页账户登录，无需安装官方客户端。'));
      }
    } else if (isError) {
      var retryBtn = h('button', 'btn btn-sm btn-primary empty-action', '重新加载');
      retryBtn.type = 'button';
      retryBtn.addEventListener('click', function () { reloadCurrent(); });
      box.appendChild(retryBtn);
    } else {
      box.appendChild(h('div', 'empty-sub', state.mode === 'search'
        ? '换个关键词试试，或点击「返回目录」恢复浏览。'
        : '把文件或文件夹拖拽到窗口，或点击下方快捷操作开始使用。'));
      if (state.mode === 'browse') {
        var emptyBtns = h('div', 'empty-actions');
        emptyBtns.style.display = 'inline-flex';
        emptyBtns.style.gap = '8px';
        emptyBtns.style.marginTop = '10px';
        var upBtn = h('button', 'btn btn-sm btn-primary', '上传文件');
        upBtn.type = 'button';
        upBtn.addEventListener('click', onUploadClick);
        var upDirBtn = h('button', 'btn btn-sm', '上传文件夹');
        upDirBtn.type = 'button';
        upDirBtn.addEventListener('click', onUploadDirClick);
        var mkBtn = h('button', 'btn btn-sm', '新建文件夹');
        mkBtn.type = 'button';
        mkBtn.addEventListener('click', onMkdirClick);
        emptyBtns.appendChild(upBtn);
        emptyBtns.appendChild(upDirBtn);
        emptyBtns.appendChild(mkBtn);
        box.appendChild(emptyBtns);
      }
    }
    // 关键：挂载在 #list 内部，确保空态/登录引导始终居中显示在可视区
    el.list.appendChild(box);
  }

  function clearEmpty() {
    var n = $('list-empty');
    if (n && n.parentNode) n.parentNode.removeChild(n);
  }

  function renderListFoot() {
    var foot = el.listfoot;
    foot.textContent = '';
    if (state.loading && state.items.length) {
      var l = h('div', 'foot-line');
      l.appendChild(h('span', 'spinner'));
      l.appendChild(h('span', null, '加载中…'));
      foot.appendChild(l);
      return;
    }
    if (!state.loadedOnce) return;
    if (state.hasMore) {
      var moreWrap = h('div', 'foot-line muted');
      var moreBtn = h('button', 'btn btn-sm btn-ghost', state.appendError ? '加载下一页失败，点击重试' : '加载更多');
      moreBtn.type = 'button';
      if (state.appendError) moreBtn.title = state.appendError;
      moreBtn.addEventListener('click', function () { loadPage({}); });
      moreWrap.appendChild(moreBtn);
      foot.appendChild(moreWrap);
      return;
    }
    // Totals are already in the always-visible status bar.
  }

  function renderStatusBar(knownBytes) {
    if (!el.statusbarSummary) return;
    if (!API.injected) {
      el.statusbarSummary.textContent = '未连接客户端后端';
      return;
    }
    if (needsLoginState()) {
      el.statusbarSummary.textContent = state.expired ? '登录态已失效' : '未登录';
      return;
    }
    var visible = displayItems();
    var dirs = state.filter === 'all' ? fileIndex.dirs : state.filter === 'dir' ? visible.length : 0;
    var files = visible.length - dirs;
    var parts = [];
    if (state.mode === 'search') parts.push((state.category ? '全盘分类' : '搜索') + '「' + state.keyword + '」');
    if (state.total >= 0 && state.filter === 'all') {
      if (visible.length < state.total) parts.push('已加载 ' + visible.length + ' / ' + state.total + ' 项');
      else parts.push('共 ' + visible.length + ' 项　' + dirs + ' 个文件夹 · ' + files + ' 个文件');
    } else if (state.filter !== 'all') {
      var filterNames = { dir: '文件夹', image: '图片', video: '视频', doc: '文档', audio: '音频', archive: '压缩包' };
      parts.push('已筛选「' + (filterNames[state.filter] || state.filter) + '」：' + visible.length + ' / ' + state.items.length + ' 项');
    } else {
      parts.push('当前显示 ' + visible.length + ' 项（' + dirs + ' 文件夹 · ' + files + ' 文件）');
    }
    if (state.selected.size > 0) {
      var selBytes = knownBytes || 0;
      if (knownBytes === undefined) state.selected.forEach(function (fid) {
        var it = state.itemMap[fid];
        if (it && !it.dir && it.size > 0) selBytes += Number(it.size) || 0;
      });
      parts.push('已选 ' + state.selected.size + ' 项' + (selBytes > 0 ? ' · ' + fmtSize(selBytes) : ''));
    }
    el.statusbarSummary.textContent = parts.join('  |  ');
  }

  function updateSelectAll() {
    var box = el.checkAll;
    var items = displayItems();
    var loaded = items.length;
    var visibleSelCount = 0;
    var totalSelCount = 0;
    var selBytes = 0;
    var singleSelectedItem = null;
    state.selected.forEach(function (fid) {
      var it = state.itemMap[fid];
      if (matchesFilter(it)) {
        totalSelCount += 1;
        visibleSelCount += 1;
        singleSelectedItem = it;
        if (!it.dir && it.size > 0) selBytes += Number(it.size) || 0;
      }
    });
    box.checked = loaded > 0 && visibleSelCount >= loaded;
    box.indeterminate = visibleSelCount > 0 && visibleSelCount < loaded;
    box.disabled = loaded === 0;

    if (el.bulkUnarchive) {
      var showBulkUnarchive = totalSelCount === 1
        && !!singleSelectedItem
        && isArchiveItem(singleSelectedItem)
        && API.has('archive', 'preview');
      el.bulkUnarchive.hidden = !showBulkUnarchive;
    }

    if (el.fileCard) el.fileCard.classList.toggle('has-selection', totalSelCount > 0);
    if (totalSelCount > 0) {
      el.bulkCount.textContent = '已选 ' + totalSelCount + ' 项'
        + (selBytes > 0 ? ' · ' + fmtSize(selBytes) : '');
      var shouldDefer = deferBulkDockOnce && el.bulkbar.hidden;
      deferBulkDockOnce = false;
      if (shouldDefer) {
        if (bulkDockTimer) { clearTimeout(bulkDockTimer); bulkDockTimer = null; }
        el.bulkbar.classList.add('bulk-dock-delay');
        el.bulkbar.hidden = false;
        bulkDockTimer = setTimeout(function () {
          bulkDockTimer = null;
          if (!el.bulkbar.hidden) el.bulkbar.classList.remove('bulk-dock-delay');
        }, 180);
      } else {
        if (bulkDockTimer) { clearTimeout(bulkDockTimer); bulkDockTimer = null; }
        el.bulkbar.classList.remove('bulk-dock-delay');
        el.bulkbar.hidden = false;
      }
    } else {
      deferBulkDockOnce = false;
      if (bulkDockTimer) { clearTimeout(bulkDockTimer); bulkDockTimer = null; }
      el.bulkbar.classList.remove('bulk-dock-delay');
      el.bulkbar.hidden = true;
    }
    renderStatusBar(selBytes);
    if (state.inspectorOpen) renderInspector();
  }

  function setSelected(fid, on) {
    fid = String(fid);
    if (on) state.selected.add(fid); else state.selected.delete(fid);
    var row = rowMap.get(fid);
    if (row) {
      row.classList.toggle('selected', on);
      var cb = row._refs ? row._refs.cb : row.querySelector('input[type=checkbox]');
      if (cb) cb.checked = on;
    }
    listVersion += 1;
    updateSelectAll();
  }

  function clearSelection() {
    selectAllCanceled = true;
    var fids = Array.from(state.selected);
    state.selected.clear();
    fids.forEach(function (fid) {
      var row = rowMap.get(fid);
      if (row) {
        row.classList.remove('selected');
        var cb = row._refs ? row._refs.cb : row.querySelector('input[type=checkbox]');
        if (cb) cb.checked = false;
      }
    });
    state.lastIndex = -1;
    listVersion += 1;
    updateSelectAll();
  }

  /**
   * 切换选中态：
   * - 勾选复选框始终为增量多选（不清空其他已选项）；Ctrl/Cmd 点击同理；
   * - Shift 支持连续区间选中；
   * - 绝不对复选框 click 调用 preventDefault，以原生 checked 为准同步 state。
   */
  function toggleSelect(fid, index, e) {
    fid = String(fid);
    var shift = e && e.shiftKey;
    var ctrl = e && (e.ctrlKey || e.metaKey);
    var row = rowMap.get(fid);
    var box = row ? (row._refs ? row._refs.cb : row.querySelector('input[type=checkbox]')) : null;
    var checkboxClick = e && e.target && e.target.type === 'checkbox';
    var on = checkboxClick && box ? !!box.checked : !state.selected.has(fid);
    var items = displayItems();

    if (shift && state.lastIndex >= 0 && items.length > 0) {
      var clampedAnchor = Math.max(0, Math.min(items.length - 1, state.lastIndex));
      var clampedIdx = Math.max(0, Math.min(items.length - 1, index));
      var a = Math.min(clampedAnchor, clampedIdx);
      var b = Math.max(clampedAnchor, clampedIdx);
      for (var i = a; i <= b; i++) {
        var it = items[i];
        if (it) {
          if (on) state.selected.add(String(it.fid)); else state.selected.delete(String(it.fid));
        }
      }
      listVersion += 1;
      renderRows(listSeq, true);
      updateSelectAll();
      state.lastIndex = clampedIdx;
      return;
    }
    if (ctrl || checkboxClick) {
      setSelected(fid, on);
      state.lastIndex = index;
      return;
    }
    clearSelection();
    if (on) setSelected(fid, true);
    state.lastIndex = index;
  }

  var _inspectorMod = window.QDLCoreModules.inspector({
    API: API, ROOT_FID: ROOT_FID, dirDetailCache: dirDetailCache, dirDetailInflight: dirDetailInflight,
    el: el, refreshGates: refreshGates, rowMap: rowMap, state: state,
    getListSeq: function () { return listSeq; },
    h: h, icon: icon, iconFor: iconFor, catClass: catClass, fmtDuration: fmtDuration,
    fmtInt: fmtInt, fmtSize: fmtSize, fmtSource: fmtSource, fmtTime: fmtTime, trimMapLimit: trimMapLimit,
    toast: toast, reportError: reportError, copyText: copyText,
    canRefresh: canRefresh, refreshFailed: refreshFailed,
    needsLoginState: needsLoginState, sameAccountSession: sameAccountSession,
    isArchiveItem: isArchiveItem, invalidateDirCache: invalidateDirCache,
    findItem: function () { return findItem.apply(null, arguments); },
    selectedItems: function () { return selectedItems.apply(null, arguments); },
    updateRow: function () { return updateRow.apply(null, arguments); },
    navigate: function () { return navigate.apply(null, arguments); },
    reloadCurrent: function () { return reloadCurrent.apply(null, arguments); },
    confirmDialog: confirmDialog,
    doRemove: function () { return doRemove.apply(null, arguments); },
    doTransferOp: function () { return doTransferOp.apply(null, arguments); },
    downloadItems: function () { return downloadItems.apply(null, arguments); },
    onRename: function () { return onRename.apply(null, arguments); },
    openArchiveModal: function () { return openArchiveModal.apply(null, arguments); },
    openItem: function () { return openItem.apply(null, arguments); },
    previewKey: function () { return previewKey.apply(null, arguments); },
    previewLabel: function () { return previewLabel.apply(null, arguments); }
  });
  var formatFullPath = _inspectorMod.formatFullPath, applyRuntimeTuning = _inspectorMod.applyRuntimeTuning,
    prefetchFolderSizes = _inspectorMod.prefetchFolderSizes, setInspectorOpen = _inspectorMod.setInspectorOpen,
    renderInspector = _inspectorMod.renderInspector;

  var _recycleMod = window.QDLCoreModules.recycle({
    API: API, TASK_POLL_MAX: TASK_POLL_MAX, TASK_POLL_MS: TASK_POLL_MS,
    el: el, state: state, h: h, icon: icon, iconFor: iconFor, catClass: catClass,
    fmtSize: fmtSize, friendlyErrorMessage: friendlyErrorMessage, toast: toast,
    recordDiag: recordDiag, reportError: reportError, needsLoginState: needsLoginState,
    sameAccountSession: sameAccountSession, invalidateDirCache: invalidateDirCache,
    silentRefreshAccountAndQuota: silentRefreshAccountAndQuota, confirmDialog: confirmDialog,
    doQrLogin: doQrLogin,
    ensureLoggedInForWrite: function () { return ensureLoggedInForWrite.apply(null, arguments); },
    sleep: function () { return sleep.apply(null, arguments); },
    checkExpiry: function () { return checkExpiry.apply(null, arguments); }
  });
  var updateRecycleControls = _recycleMod.updateRecycleControls, renderRecycle = _recycleMod.renderRecycle,
    scheduleRecycleFollowUp = _recycleMod.scheduleRecycleFollowUp, scheduleRecycleSync = _recycleMod.scheduleRecycleSync,
    loadRecycle = _recycleMod.loadRecycle, waitAcceptedTask = _recycleMod.waitAcceptedTask,
    doRecycleRecover = _recycleMod.doRecycleRecover, doRecycleRemove = _recycleMod.doRecycleRemove,
    doRecycleClearAll = _recycleMod.doRecycleClearAll;

  var _fileOpsMod = window.QDLCoreModules.fileOps({
    $: $, API: API, ROOT_FID: ROOT_FID,
    TASK_POLL_MAX: TASK_POLL_MAX, TASK_POLL_MS: TASK_POLL_MS,
    el: el, state: state, dirDetailCache: dirDetailCache,
    h: h, icon: icon, fmtSize: fmtSize,
    itemFilterKey: itemFilterKey, sanitizeDownloadSize: sanitizeDownloadSize,
    toast: toast, recordDiag: recordDiag, reportError: reportError,
    friendlyErrorMessage: friendlyErrorMessage,
    banner: banner, clearBanner: clearBanner,
    maybeOfferCouponBanner: maybeOfferCouponBanner,
    needsLoginState: needsLoginState, sameAccountSession: sameAccountSession,
    isArchiveItem: isArchiveItem, invalidateDirCache: invalidateDirCache,
    refreshQuota: refreshQuota, silentRefreshAccountAndQuota: silentRefreshAccountAndQuota,
    sortItemsLocally: sortItemsLocally, selectedItems: selectedItems,
    loadPage: loadPage, renderRows: renderRows, renderEmpty: renderEmpty,
    renderStatusBar: renderStatusBar, updateSelectAll: updateSelectAll,
    clearSelection: clearSelection, navigate: navigate,
    reloadCurrent: reloadCurrent, reloadCurrentAsync: reloadCurrentAsync,
    openOverlay: openOverlay, confirmDialog: confirmDialog,
    promptDialog: promptDialog, pickDirDialog: pickDirDialog,
    renderInspector: renderInspector, scheduleRecycleSync: scheduleRecycleSync,
    markPendingRecycleRefresh: function () { _recycleMod.markPendingRecycleRefresh(); },
    getListSeq: function () { return listSeq; },
    getSessionViewId: function () { return sessionViewId; },
    hasMutedHint: function (t) { return mutedHints.has(t); },
    invalidateFileIndex: function () { fileIndex = null; },
    bumpListVersion: function () { listVersion += 1; },
    markPendingFilesRefresh: function () { pendingFilesRefresh = true; },
    getOptional: function () { return getOptional.apply(null, arguments); },
    openArchiveModal: function () { return openArchiveModal.apply(null, arguments); },
    offerPreview: function () { return offerPreview.apply(null, arguments); },
    refreshTransfers: function () { return refreshTransfers.apply(null, arguments); },
    saveSettings: function () { return saveSettings.apply(null, arguments); },
    setView: function () { return setView.apply(null, arguments); }
  });
  var OPS = _fileOpsMod.OPS, currentDirName = _fileOpsMod.currentDirName,
    previewType = _fileOpsMod.previewType, previewKey = _fileOpsMod.previewKey,
    previewLabel = _fileOpsMod.previewLabel, openItem = _fileOpsMod.openItem,
    awaitTask = _fileOpsMod.awaitTask, removeItemsLocally = _fileOpsMod.removeItemsLocally,
    isPartialBatchResult = _fileOpsMod.isPartialBatchResult,
    describePartialBatch = _fileOpsMod.describePartialBatch, sleep = _fileOpsMod.sleep,
    ensureLoggedInForWrite = _fileOpsMod.ensureLoggedInForWrite,
    extractQuarkShareLinks = _fileOpsMod.extractQuarkShareLinks,
    downloadItems = _fileOpsMod.downloadItems, onUploadClick = _fileOpsMod.onUploadClick,
    onUploadDirClick = _fileOpsMod.onUploadDirClick, doUploadPaths = _fileOpsMod.doUploadPaths,
    discardStagedUpload = _fileOpsMod.discardStagedUpload, onMkdirClick = _fileOpsMod.onMkdirClick,
    validateName = _fileOpsMod.validateName, onRename = _fileOpsMod.onRename,
    doTransferOp = _fileOpsMod.doTransferOp, dirNameOf = _fileOpsMod.dirNameOf,
    doRemove = _fileOpsMod.doRemove, onBulk = _fileOpsMod.onBulk;
  var _transfersMod = window.QDLCoreModules.transfers({
    API: API, STATUS_TEXT: STATUS_TEXT, TRANSFER_PAGE_SIZE: TRANSFER_PAGE_SIZE,
    el: el, state: state, shareTaskOrigin: shareTaskOrigin,
    h: h, icon: icon, fmtSize: fmtSize, fmtSpeed: fmtSpeed, fmtEta: fmtEta,
    friendlyErrorMessage: friendlyErrorMessage, friendlyFallbackReason: friendlyFallbackReason,
    isWebRuntime: isWebRuntime, toast: toast, reportError: reportError,
    findBanner: findBanner, clearBanner: clearBanner,
    hasActiveLargeDownload: hasActiveLargeDownload, renderFastChannelBanner: renderFastChannelBanner,
    getActiveCouponTaskIds: function () { return activeCouponTaskIds; },
    clearActiveCouponTaskIds: function () { activeCouponTaskIds = null; },
    confirmDialog: confirmDialog,
    navigate: function () { return navigate.apply(null, arguments); },
    openItem: function () { return openItem.apply(null, arguments); },
    openShareImportModal: function () { return openShareImportModal.apply(null, arguments); },
    setView: function () { return setView.apply(null, arguments); },
    handleTransferCompletionRefresh: function () { return handleTransferCompletionRefresh.apply(null, arguments); }
  });
  var canRemoveTransfer = _transfersMod.canRemoveTransfer, matchTransferFilter = _transfersMod.matchTransferFilter,
    changeTransferFilter = _transfersMod.changeTransferFilter, renderTransfers = _transfersMod.renderTransfers,
    syncTransferSelection = _transfersMod.syncTransferSelection, receiveTransferRows = _transfersMod.receiveTransferRows,
    resetTransferView = _transfersMod.resetTransferView, refreshTransfers = _transfersMod.refreshTransfers,
    onTransferBatch = _transfersMod.onTransferBatch, onTransferAction = _transfersMod.onTransferAction,
    clearFinished = _transfersMod.clearFinished, removeSelectedTransfers = _transfersMod.removeSelectedTransfers;

  /* ================================================================== *
   * Agent 接入（设置页卡片）
   *
   * 设计约束：
   *  - 只做「启停 / 授权范围 / 操作记录 / MCP 配置」，不做聊天窗口；
   *  - 状态里只展示路径与计数，**绝不展示 token、Cookie 或凭据文件内容**；
   *  - 目录名与 fid 来自网盘，属不可信数据：一律用 textContent / createElement 渲染，
   *    不用 innerHTML 拼接；
   *  - 桥接层未注入或后端命令未接线时整块面板只显示提示，不发任何调用、不抛异常。
   * ================================================================== */

  /* ================================================================== *
   * 设置
   * ================================================================== */

  var optionalAssets = new Map();
  var optionalViews = new Map();
  window.QDLFeatureFactories = Object.create(null);

  function loadOptionalFactory(name) {
    var pending = optionalAssets.get(name);
    if (!pending) {
      pending = new Promise(function (resolve, reject) {
        var script = document.createElement('script');
        script.src = 'feature-' + name + '.js';
        script.onload = function () {
          script.remove();
          var create = window.QDLFeatureFactories[name];
          if (typeof create === 'function') resolve(create);
          else reject(new Error('功能资源无效'));
        };
        script.onerror = function () { script.remove(); reject(new Error('无法读取功能资源')); };
        (document.head || document.body).appendChild(script);
      }).catch(function (error) { optionalAssets.delete(name); throw error; });
      optionalAssets.set(name, pending);
    }
    return pending;
  }

  function mountOptionalTemplate(id) {
    var template = $(id);
    var children = Array.from(template.content.cloneNode(true).childNodes);
    children.forEach(function (node) { template.parentNode.appendChild(node); });
    return function () { children.forEach(function (node) { node.remove(); }); };
  }

  function getOptional(name, context) {
    var entry = optionalViews.get(name);
    if (!entry) {
      entry = { controller: new AbortController(), view: null, ready: null };
      optionalViews.set(name, entry);
      entry.ready = loadOptionalFactory(name).then(function (create) {
        if (entry.controller.signal.aborted) return null;
        entry.view = create(context, entry.controller.signal);
        return entry.view;
      }).catch(function (error) {
        if (!entry.controller.signal.aborted) {
          optionalViews.delete(name);
          reportError(error, '加载功能失败');
        }
        return null;
      });
    }
    return entry.ready;
  }

  function disposeOptional(name) {
    var entry = optionalViews.get(name);
    if (!entry) return;
    optionalViews.delete(name);
    entry.controller.abort();
    if (entry.view && entry.view.dispose) entry.view.dispose();
  }

  async function showAiSection(section) {
    if (!state.settings.aiBetaEnabled) return;
    var ai = await getOptional('ai', { API, ROOT_FID, confirmDialog, currentDirName, h,
      pad2, reportError, state, toast, mount: mountOptionalTemplate });
    if (!ai || !state.settings.aiBetaEnabled || state.view !== section) return;
    if (section === 'chat') ai.ensureChat();
    else ai.ensureAgent();
  }

  function shareUi() {
    return getOptional('share', { API, sameAccountSession, sanitizeDownloadSize, shareTaskOrigin, trimMapLimit, maybeOfferCouponBanner, DEFAULT_SORT, ROOT_FID, awaitTask, el,
      ensureLoggedInForWrite, extractQuarkShareLinks, fmtSize, fmtTime, friendlyErrorMessage, h,
      hasActiveOverlay, icon, iconFor, invalidateDirCache, isPartialBatchResult, describePartialBatch, openOverlay, pickDirDialog,
      refreshQuota, refreshTransfers, reloadCurrent, saveSettings, state, toast });
  }

  async function openShareImportModal(initial) {
    if (!state.settings.shareLinksEnabled) return;
    var share = await shareUi();
    if (share) return share.open(initial);
  }

  async function openArchiveModal(item) {
    if (!state.settings.cloudArchiveEnabled) return;
    var archive = await getOptional('archive', { API, activeUnarchivePolls, ROOT_FID, confirmDialog, currentDirName,
      dirNameOf, ensureLoggedInForWrite, fmtInt, fmtSize, friendlyErrorMessage, h, icon, iconFor,
      invalidateDirCache, navigate, openOverlay, pickDirDialog, reloadCurrent, sameAccountSession,
      setView, silentRefreshAccountAndQuota, state, toast });
    if (archive) return archive.open(item);
  }

  var clipboardListening = false;

  function clipboardAvailable() {
    if (!state.settings.shareLinksEnabled || !state.settings.clipboardShareDetect || !API.has('clipboard', 'readText')) return false;
    var web = window.qk && window.qk.runtime === 'web';
    return !web || !!(navigator.clipboard && typeof navigator.clipboard.readText === 'function');
  }

  async function checkClipboardForShareLink(force) {
    if (!clipboardAvailable() || !state.account || !state.account.loggedIn || state.account.expired) return;
    var share = await shareUi();
    if (share && clipboardAvailable()) await share.checkClipboard(force);
  }

  function onClipboardFocus() { checkClipboardForShareLink(false); }
  function onClipboardVisibility() { if (!document.hidden) onClipboardFocus(); }

  function syncClipboard() {
    var enabled = clipboardAvailable();
    if (enabled === clipboardListening) return;
    clipboardListening = enabled;
    if (enabled) {
      window.addEventListener('focus', onClipboardFocus);
      document.addEventListener('visibilitychange', onClipboardVisibility);
    } else {
      window.removeEventListener('focus', onClipboardFocus);
      document.removeEventListener('visibilitychange', onClipboardVisibility);
      var share = optionalViews.get('share');
      if (share && share.view) share.view.resetClipboard();
    }
  }

  var layoutState = null;
  var layoutSeq = 0;
  var expirySeq = 0;
  var toolsSignature = '';
  var toolNames = {
    privacySpace: '隐私空间',
    offlineDownload: '离线下载',
    favoriteFolders: '常用与星标',
    myShares: '我的分享',
    deepRecycle: '深度回收站',
    seriesView: '剧集与合集',
    deviceBackup: '设备与备份',
    docConvert: '文档转换',
    recentFiles: '最近使用',
    recentSaved: '最近保存',
    contentSearch: '内容搜索',
    duplicateFinder: '查找重复',
    folderLayout: '目录视图',
    resumePlayback: '播放记录'
  };

  function clearExpiry() {
    expirySeq++;
    if ($('expiry-tip')) $('expiry-tip').hidden = true;
  }

  async function checkExpiry() {
    clearExpiry();
    var seq = expirySeq;
    try {
      var res = await API.fs.library({ action: 'expiry' });
      if (seq !== expirySeq || !state.settings.expiryNotice || state.view !== 'recycle') return;
      var tip = $('expiry-tip');
      tip.hidden = !res.total;
      tip.textContent = '回收站有 ' + res.total + ' 项即将过期，请查看剩余保留时间。';
    } catch (_) { /* The regular recycle list continues to show individual deadlines. */ }
  }

  function useLayout(value) {
    state.sortBy = value && value.sortBy || state.settings.sortBy || DEFAULT_SORT;
    updateSortIndicators();
    applyViewMode(value && value.viewMode || state.settings.viewMode, false);
  }

  async function restoreLayout(fid) {
    var seq = ++layoutSeq;
    layoutState = null;
    try {
      var saved = await API.fs.library({ action: 'layout', fid: String(fid) });
      if (seq !== layoutSeq || !state.settings.folderLayout || state.mode !== 'browse' || fid !== state.fid) return;
      layoutState = { fid: String(fid), scope: saved.scope };
      useLayout(saved.value);
    } catch (_) { if (seq === layoutSeq) useLayout(null); }
  }

  async function saveLayout(change) {
    if (!state.settings.folderLayout || state.mode !== 'browse') return saveSettings(change);
    var seq = ++layoutSeq;
    var fid = String(state.fid);
    var view = { sortBy: state.sortBy, viewMode: state.viewMode };
    try {
      var binding = layoutState && layoutState.fid === fid ? layoutState : await API.fs.library({ action: 'layout', fid: fid });
      if (seq !== layoutSeq || !state.settings.folderLayout) return;
      layoutState = { fid: fid, scope: binding.scope };
      await API.fs.library(Object.assign({ action: 'setLayout' }, layoutState, view));
    } catch (e) { if (seq === layoutSeq) reportError(e, '保存当前目录视图失败'); }
  }

  async function resetLayout() {
    var fid = String(state.fid);
    var seq = ++layoutSeq;
    var binding = await API.fs.library({ action: 'layout', fid: fid });
    if (seq !== layoutSeq || !state.settings.folderLayout) return;
    await API.fs.library({ action: 'clearLayout', scope: binding.scope, fid: fid });
    if (seq !== layoutSeq) return;
    useLayout(null);
    reloadCurrent();
  }

  function toolKeys() {
    return Object.keys(toolNames).filter(function (k) {
      return state.settings[k] && (k !== 'resumePlayback' || state.settings.mediaPlayback);
    });
  }

  async function openTools(target) {
    if (needsLoginState()) return doQrLogin();
    var keys = toolKeys();
    var isPin = target && target.fid && !target.tab;
    if (!keys.length || (isPin && !state.settings.favoriteFolders)) return;
    if (target && target.tab && keys.indexOf(target.tab) < 0) {
      toast('info', '请先在「功能管理」开启对应模块');
      return;
    }
    var tools = await getOptional('library', { API, h, icon, openOverlay, fmtTime, fmtSize, copyText, toast,
      state, openItem, previewKey, previewType, navigate, resetLayout, toolNames, currentDirName, confirmDialog,
      pickDirDialog, promptDialog, reloadCurrent, openShareImportModal, downloadItems, updateShortcuts,
      sameAccountSession, awaitTask, invalidateDirCache });
    if (tools && !needsLoginState()) tools.open(keys, target);
  }

  function onToolsClick() { openTools(); }

  // Show only enabled modules. No account-specific values are stored by the renderer.
  function updateShortcuts() {
    $('p1-tools').hidden = !useP1;
    var rev = ++shortcutRevision;
    var strip = $('p1-shortcuts');
    if (!strip) return;
    strip.hidden = true;
    strip.textContent = '';
    if (!useP1 || !API.injected || needsLoginState() || !state.settings) return;
    function shortcut(title, symbol, fn) {
      var b = h('button', 'p1-shortcut');
      b.type = 'button';
      b.title = title;
      b.appendChild(icon(symbol));
      b.appendChild(h('span', null, title));
      b.addEventListener('click', fn);
      return b;
    }
    var pins = h('div', 'p1-pins');
    strip.appendChild(pins);
    var keys = toolKeys();
    [['favoriteFolders','folder-open'], ['recentFiles','refresh'], ['myShares','link'],
      ['contentSearch','search'], ['offlineDownload','download']].forEach(function (item) {
      var key = item[0];
      if (keys.indexOf(key) < 0) return;
      strip.appendChild(shortcut(toolNames[key], item[1], function () { openTools({ tab: key }); }));
      strip.hidden = false;
    });
    if (keys.indexOf('favoriteFolders') < 0) return;
    API.fs.library({ action: 'pins' }).then(function (data) {
      if (rev !== shortcutRevision || !useP1 || needsLoginState()) return;
      (data.list || []).slice(0, 3).forEach(function (dir) {
        pins.appendChild(shortcut(dir.name || '文件夹', 'folder', function () {
          if (rev === shortcutRevision) navigate(String(dir.fid), dir.name);
        }));
      });
    }).catch(function () { /* The full library reports errors on explicit access. */ });
  }

  function displayLayout() {
    document.documentElement.dataset.layout = useP1 ? 'p1' : 'classic';
    document.documentElement.dataset.queueDensity = compactQueue ? 'compact' : 'regular';
    var settingsToggle = $('settings-layout-toggle');
    if (settingsToggle) {
      settingsToggle.textContent = useP1 ? '切回经典旧版' : '切回新版 P1';
      settingsToggle.title = '切换界面，保留当前目录和传输进度';
    }
    var styleSeg = $('set-layout-style');
    if (styleSeg) {
      Array.prototype.forEach.call(styleSeg.querySelectorAll('.seg'), function (b) {
        var active = (b.dataset.layoutStyle === 'p1') === useP1;
        b.classList.toggle('active', active);
        b.setAttribute('aria-checked', active ? 'true' : 'false');
      });
    }
    $('p1-add').hidden = !useP1;
    $('nav-file-label').textContent = useP1 ? '我的文件' : '全部文件';
    $('p1-density').hidden = !useP1;
    $('p1-density').setAttribute('aria-pressed', String(compactQueue));
    var dirFilters = $('p1-tdir-filters');
    if (dirFilters) dirFilters.hidden = !useP1;
    var tlistHead = $('p1-tlist-head');
    if (tlistHead) tlistHead.hidden = !useP1 || !compactQueue;
    updateShortcuts();
  }

  function openLaunchPanel(create) {
    var keys = toolKeys();
    openOverlay(function (ui) {
      var title = create ? '新建与上传' : '云工具';
      ui.panel.classList.add('p1-launch');
      ui.panel.setAttribute('aria-label', title);
      var head = h('div', 'dlg-head');
      var close = h('button', 'btn btn-sm', '关闭');
      close.addEventListener('click', function () { ui.close(); });
      head.append(h('h3', 'dlg-title', title), close);
      var body = h('div', 'p1-launch-body');
      function item(label, symbol, fn, locked) {
        var b = h('button', 'p1-launch-item');
        b.type = 'button';
        b.append(icon(symbol), h('span', null, label));
        if (locked) b.appendChild(h('small', 'muted', '去开启'));
        b.addEventListener('click', function () { ui.close(); fn(); });
        body.appendChild(b);
      }
      if (create) {
        item('上传文件', 'upload', function () { if (state.view !== 'files') setView('files'); el.btnUpload.click(); });
        item('上传文件夹', 'folder-open', function () { if (state.view !== 'files') setView('files'); el.btnUploadDir.click(); });
        item('新建文件夹', 'folder-plus', function () { if (state.view !== 'files') setView('files'); el.btnMkdir.click(); });
        if (state.settings.shareLinksEnabled) item('导入外链', 'link', function () { el.btnShareImport.click(); });
      } else {
        var icons = {
          favoriteFolders: 'folder-open', myShares: 'link', recentFiles: 'history', recentSaved: 'download',
          contentSearch: 'search', duplicateFinder: 'copy', folderLayout: 'view-list', resumePlayback: 'resume',
          privacySpace: 'lock', offlineDownload: 'download', deepRecycle: 'restore', seriesView: 'file-video',
          deviceBackup: 'cloud', docConvert: 'file-doc'
        };
        Object.keys(icons).forEach(function (key) {
          var off = keys.indexOf(key) < 0;
          item(toolNames[key], icons[key], function () {
            if (!off) { openTools({ tab: key }); return; }
            moduleFilter = 'all';
            $('module-search').value = '';
            setView('features');
            var entry = document.querySelector('[data-feature="' + key + '"]');
            if (entry && entry.scrollIntoView) entry.scrollIntoView({ block: 'center' });
          }, off);
        });
      }
      ui.panel.append(head, body);
    });
  }

  function bindLayout() {
    displayLayout();
    function persist(key, value) {
      try { window.localStorage.setItem(key, value); }
      catch (_) { toast('info', '当前环境无法记住选择，本次切换仍然有效'); }
    }
    function setLayoutMode(nextP1) {
      if (useP1 === !!nextP1) return;
      useP1 = !!nextP1;
      persist(layoutKey, useP1 ? 'p1' : 'classic');
      if (!useP1) {
        if (_transfersMod && _transfersMod.setDirectionFilter) {
          _transfersMod.setDirectionFilter('all');
        }
        var df = $('p1-tdir-filters');
        if (df) {
          Array.prototype.forEach.call(df.querySelectorAll('[data-tdir]'), function (btn) {
            var active = btn.dataset.tdir === 'all';
            btn.classList.toggle('active', active);
            btn.setAttribute('aria-selected', active ? 'true' : 'false');
          });
        }
      }
      displayLayout();
      renderCrumbs();
      refreshCachedRowHeight();
      lastRenderKey = '';
      scheduleRows();
      updateCrumbScrollBtns();
    }
    $('p1-add').addEventListener('click', function () { openLaunchPanel(true); });
    $('p1-tools').addEventListener('click', function () { openLaunchPanel(false); });
    $('settings-layout-toggle').addEventListener('click', function () { setLayoutMode(!useP1); });
    var styleSeg = $('set-layout-style');
    if (styleSeg) {
      styleSeg.addEventListener('click', function (e) {
        var b = e.target.closest ? e.target.closest('.seg') : null;
        if (!b || !b.dataset.layoutStyle) return;
        setLayoutMode(b.dataset.layoutStyle === 'p1');
      });
    }
    $('p1-density').addEventListener('click', function () {
      compactQueue = !compactQueue;
      persist(denseKey, compactQueue ? 'yes' : 'no');
      document.documentElement.dataset.queueDensity = compactQueue ? 'compact' : 'regular';
      this.setAttribute('aria-pressed', String(compactQueue));
      var tlistHead = $('p1-tlist-head');
      if (tlistHead) tlistHead.hidden = !useP1 || !compactQueue;
    });
    var dirFilterBar = $('p1-tdir-filters');
    if (dirFilterBar) {
      dirFilterBar.addEventListener('click', function (e) {
        var b = e.target.closest ? e.target.closest('[data-tdir]') : null;
        if (!b || !b.dataset.tdir) return;
        Array.prototype.forEach.call(dirFilterBar.querySelectorAll('[data-tdir]'), function (btn) {
          var active = btn === b;
          btn.classList.toggle('active', active);
          btn.setAttribute('aria-selected', active ? 'true' : 'false');
        });
        if (_transfersMod && _transfersMod.setDirectionFilter) {
          _transfersMod.setDirectionFilter(b.dataset.tdir);
        }
      });
    }
  }

  function syncTools() {
    updateShortcuts();
    var settings = state.settings;
    if (!settings.expiryNotice) clearExpiry();
    var keys = toolKeys();
    var signature = keys.join('|');
    if (toolsSignature === signature) return;
    var old = toolsSignature.split('|');
    toolsSignature = signature;
    disposeOptional('library');
    var btn = $('library-tools');
    if (btn) {
      btn.hidden = !keys.length;
      btn.removeEventListener('click', onToolsClick);
      if (keys.length) btn.addEventListener('click', onToolsClick);
    }
    if (old.includes('folderLayout') && !settings.folderLayout) {
      layoutState = null;
      layoutSeq++;
      useLayout(null);
      if (!needsLoginState()) {
        if (state.view === 'files') reloadCurrent();
        else pendingFilesRefresh = true;
      }
    } else if (!old.includes('folderLayout') && settings.folderLayout && state.loadedOnce && !needsLoginState() && state.mode === 'browse') {
      navigate(state.fid, currentDirName(), null, { fromHistory: true, restoreScroll: true, crumbs: cloneCrumbs(state.crumbs) });
    }
  }

  var featureRows = [];
  var featurePending = new Map();
  var moduleFilter = 'all';
  var pendingPreset = '';
  var featureQueue = Promise.resolve();
  var hintStorage = 'qdl-preview-hints-v1';
  var mutedHints = new Set();
  var pendingHint = null;
  var sessionViewId = 0;
  var previewOffers = {
    mediaPlayback: ['在线播放', '无需下载完整文件，视频画质按当前账号权益提供。', '开启并播放'],
    imagePreview: ['图片查看', '直接查看或缩放图片，单张最多 16 MiB。', '开启并查看'],
    textPreview: ['文本阅读', '直接阅读 UTF-8 文本的前 256 KiB。', '开启并阅读'],
    documentPreview: ['文档预览', '通过夸克查看文档预览图，最多显示 50 页。', '开启并预览']
  };

  function rememberMutedHints() {
    try { localStorage.setItem(hintStorage, JSON.stringify(Array.from(mutedHints))); } catch (_) {}
    $('hint-restore').hidden = mutedHints.size === 0;
  }

  function offerPreview(item, key) {
    if (pendingHint || hasActiveOverlay()) return;
    var spec = previewOffers[key];
    var sessionId = sessionViewId;
    openOverlay(function (ui) {
      pendingHint = ui;
      var busy = false;
      ui.setResolve(function () { pendingHint = null; });
      var dlg = ui.panel;
      dlg.classList.add('preview-offer');
      dlg.setAttribute('aria-labelledby', 'offer-heading');
      var head = h('div', 'dlg-head');
      var heading = h('h3', 'dlg-title', '开启「' + spec[0] + '」？');
      heading.id = 'offer-heading';
      head.append(icon(key === 'mediaPlayback' ? 'file-video' : 'preview', 'dlg-ic'), heading);
      var body = h('div', 'dlg-body');
      var file = h('div', 'offer-file');
      var name = h('strong', null, item.name);
      name.title = item.name;
      file.append(name, h('span', 'muted', item.sizeKnown === false ? '' : fmtSize(item.size)));
      var note = h('p', 'dlg-msg', spec[1] + ' 开启后，双击同类文件会直接打开。');
      var mute = h('label', 'offer-mute');
      var check = h('input');
      check.type = 'checkbox';
      mute.append(check, h('span', null, '以后双击这类文件直接下载'));
      body.append(file, note, mute);
      var foot = h('div', 'dlg-foot');
      var cancel = h('button', 'btn btn-ghost', '取消');
      var download = h('button', 'btn', '下载原文件');
      if (item.secret) download.hidden = true;
      var enable = h('button', 'btn btn-primary', spec[2]);
      enable.dataset.autofocus = '1';
      check.onchange = function () { enable.disabled = busy || check.checked; };
      cancel.onclick = function () { ui.close(); };
      download.onclick = function () {
        if (busy || pendingHint !== ui || sessionId !== sessionViewId) return;
        if (check.checked) { mutedHints.add(key); rememberMutedHints(); }
        ui.close();
        downloadItems([item]);
      };
      enable.onclick = async function () {
        if (busy || pendingHint !== ui || sessionId !== sessionViewId) return;
        busy = true;
        check.disabled = download.disabled = enable.disabled = true;
        enable.textContent = '正在开启…';
        var ok = await changeFeature(key, true);
        if (pendingHint !== ui || sessionId !== sessionViewId) return;
        if (!ok || !state.settings[key]) {
          busy = false;
          check.disabled = download.disabled = enable.disabled = false;
          enable.textContent = '重试开启';
          note.textContent = '未能开启。可以重试，或选择下载原文件。';
          return;
        }
        ui.close();
        if (item.secret) {
          if (state.settings.privacySpace && previewType(item) === key) openItem(item, false);
          return;
        }
        if (state.view === 'files') {
          var current = state.itemMap[String(item.fid)];
          if (current && current.name === item.name && previewType(current) === key) openItem(current, false);
        }
      };
      foot.append(cancel, download, enable);
      dlg.append(head, body, foot);
    });
  }

  function selectedFeature(k) {
    if (k === 'downloadChannel') return (pendingChannel || state.settings.downloadChannel) === 'fast';
    return featurePending.has(k) ? featurePending.get(k).enabled : !!state.settings[k];
  }

  function renderModulePanel() {
    if (!featureRows.length) return;
    var query = $('module-search').value.toLowerCase().trim().replace(/^\./, '');
    var enabled = 0, shown = 0;
    featureRows.forEach(function (r) {
      var blocked = r.parent && !selectedFeature(r.parent);
      var on = !!(!blocked && selectedFeature(r.key));
      if (on) enabled++;
      r.input.checked = on;
      r.input.disabled = presetChanging || !API.has('settings', 'set');
      if (r.key === 'downloadChannel') {
        r.input.disabled = r.input.disabled || !canSelectFast();
        r.hint.textContent = fastHint();
      }
      r.row.setAttribute('aria-busy', String(featurePending.has(r.key) || (r.key === 'downloadChannel' && !!pendingChannel)));
      if (r.parent) {
        var help = blocked ? r.help + ' 同时开启「' + r.parentName + '」。' : r.help;
        if (r.hint.textContent !== help) r.hint.textContent = help;
      }
      r.row.hidden = (moduleFilter !== 'all' && (moduleFilter === 'enabled') !== on) || (query && !r.search.includes(query)) ? true : false;
      if (!r.row.hidden) shown++;
    });
    el.viewFeatures.querySelectorAll('.module-group').forEach(function (group) {
      group.hidden = !Array.from(group.querySelectorAll('.module-row')).some(function (r) { return !r.hidden; });
    });
    $('module-empty').hidden = shown > 0;
    $('module-count').textContent = (featurePending.size || presetChanging || pendingChannel ? '保存中…' : '已开启 ' + enabled + ' / ' + featureRows.length);
    var mode = pendingPreset || (featurePending.size ? 'custom' : state.settings.featurePreset);
    el.featurePreset.querySelectorAll('[data-preset]').forEach(function (b) {
      b.setAttribute('aria-pressed', String(b.dataset.preset === mode));
      b.disabled = presetChanging || !API.has('settings', 'applyPreset');
    });
    el.viewFeatures.querySelectorAll('[data-filter-enabled]').forEach(function (btn) {
      var selected = moduleFilter === btn.dataset.filterEnabled;
      btn.setAttribute('aria-pressed', String(selected));
      btn.classList.toggle('active', selected);
    });
  }

  function changeFeature(key, enabled, parent) {
    if (presetChanging) return Promise.resolve(false);
    var patch = { [key]: enabled };
    if (parent && enabled && (!selectedFeature(parent) || featurePending.has(parent))) patch[parent] = true;
    if (!state.settings.featuresConfigured) patch.featuresConfigured = true;
    var token = {};
    Object.keys(patch).forEach(function (k) { featurePending.set(k, { token: token, enabled: patch[k] }); });
    renderModulePanel();
    var job = featureQueue.then(async function () {
      try {
        var ok = await saveSettings(patch);
        if (ok && enabled && previewOffers[key] && mutedHints.delete(key)) rememberMutedHints();
        if (ok && key === 'aiBetaEnabled' && enabled && state.view === 'settings') showAiSection('settings');
        return ok;
      } finally {
        Object.keys(patch).forEach(function (k) {
          if (featurePending.get(k) && featurePending.get(k).token === token) featurePending.delete(k);
        });
        renderModulePanel();
      }
    });
    featureQueue = job.catch(function (e) { reportError(e, '开关更新失败'); return false; });
    return featureQueue;
  }

  function initModulePanel() {
    try {
      var savedHints = JSON.parse(localStorage.getItem(hintStorage) || '[]');
      if (Array.isArray(savedHints)) savedHints.filter(function (k) { return Object.hasOwn(previewOffers, k); }).forEach(function (k) { mutedHints.add(k); });
    } catch (_) {}
    $('hint-restore').hidden = !mutedHints.size;
    $('hint-restore').addEventListener('click', function () {
      mutedHints.clear();
      rememberMutedHints();
      toast('ok', '已恢复双击时的预览提示');
    });
    el.viewFeatures.querySelectorAll('.module-row').forEach(function (row) {
      if (isWebRuntime() && row.hasAttribute('data-desktop-feature')) { row.hidden = true; return; }
      var key = row.dataset.feature;
      var input = row.querySelector('input');
      var hint = row.querySelector('.sethint');
      var parent = row.dataset.parent;
      var related = featureRows.find(function (r) { return r.key === parent; });
      featureRows.push({ key: key, input: input, row: row, hint: hint, help: hint.textContent,
        search: (row.closest('.module-group').querySelector('h3').textContent + ' ' + row.textContent + ' ' + row.dataset.keywords).toLowerCase(),
        parent: parent, parentName: related ? related.input.getAttribute('aria-label') : '' });
      input.addEventListener('change', function () {
        if (key === 'downloadChannel') return selectDownloadChannel(input.checked ? 'fast' : 'standard');
        changeFeature(key, input.checked, parent);
      });
    });
    $('module-search').addEventListener('input', renderModulePanel);
    $('module-reset').addEventListener('click', function () { moduleFilter = 'all'; $('module-search').value = ''; renderModulePanel(); });
    el.viewFeatures.querySelectorAll('[data-filter-enabled]').forEach(function (btn) {
      btn.addEventListener('click', function () { moduleFilter = btn.dataset.filterEnabled; renderModulePanel(); });
    });
    el.featurePreset.querySelectorAll('[data-preset]').forEach(function (btn) {
      btn.addEventListener('click', function () { applyFeaturePreset(btn.dataset.preset); });
    });
  }

  var extraFields = [
    'resumePlayback', 'continuousPlay', 'externalSubtitles', 'imageGallery', 'documentPreview',
    'favoriteFolders', 'folderLayout', 'myShares', 'recentFiles', 'recentSaved', 'expiryNotice',
    'contentSearch', 'duplicateFinder', 'privacySpace', 'offlineDownload', 'deepRecycle',
    'seriesView', 'deviceBackup', 'docConvert'
  ];
  var previewFields = ['mediaPlayback', 'imagePreview', 'textPreview', 'documentPreview'];
  var lastArchiveEnabled = '';
  var presetChanging = false;

  function renderFeatureSettings() {
    if (el.filterPills) Array.prototype.forEach.call(el.filterPills.querySelectorAll('.pill'), function(b) {
      b.title = b.textContent;
      b.setAttribute('aria-label', b.textContent);
    });
    if (!state.settings.globalCategories) {
      globalScope = false;
      if (state.category) leaveSearch();
      if (state.history.some(function (entry) { return !!entry.category; })) {
        var prior = state.history.slice(0, state.historyIndex + 1);
        state.historyIndex -= prior.filter(function (entry) { return !!entry.category; }).length;
        state.history = state.history.filter(function (entry) { return !entry.category; });
        updateHistoryButtons();
      }
    }
    syncScope();
    if (!state.settings.shareLinksEnabled) disposeOptional('share');
    if (!state.settings.cloudArchiveEnabled) disposeOptional('archive');
    if (el.btnShareImport) el.btnShareImport.hidden = !state.settings.shareLinksEnabled || state.view !== 'files';
    syncClipboard();
    if (el.featureWelcome) el.featureWelcome.hidden = !API.injected || state.settings.featuresConfigured;
    syncTopBannerState();
    if (state.view === 'features') renderModulePanel();
    syncTools();
    var activePreview = optionalViews.get('preview');
    if (activePreview && activePreview.view) activePreview.view.sync(state.settings);
    if (!previewFields.some(function (k) { return state.settings[k]; })) disposeOptional('preview');
    var fileFeatures = [state.settings.cloudArchiveEnabled, state.settings.mediaPlayback, state.settings.imagePreview, state.settings.textPreview, state.settings.documentPreview].join('/');
    if (fileFeatures !== lastArchiveEnabled) {
      lastArchiveEnabled = fileFeatures;
      listVersion += 1;
      if (el.listwrap) scheduleRows();
      if (el.bulkbar) updateSelectAll();
      if (state.inspectorOpen) renderInspector();
    }
  }

  function acceptSettings(saved) {
    if (!saved || typeof saved !== 'object') return;
    if (Number(saved.featureRevision) < state.settings.featureRevision) return;
    var authorWasOn = state.settings.serverOptIn;
    var expiryWasOn = state.settings.expiryNotice;
    Object.assign(state.settings, saved);
    if (!expiryWasOn && saved.expiryNotice && state.view === 'recycle' && !needsLoginState()) checkExpiry();
    if (authorWasOn && !state.settings.serverOptIn) resetAuthorUi();
    else if (!authorWasOn && state.settings.serverOptIn && !state.hub.connectionChanging) initHubOnBoot();
    renderSettings();
  }

  function focusFeatures() {
    setView('features');
    el.viewFeatures.scrollTop = 0;
    var active = el.featurePreset.querySelector('[aria-pressed="true"]');
    if (active) active.focus({ preventScroll: true });
  }

  async function applyFeaturePreset(mode) {
    if (presetChanging) return;
    if (mode === 'skip') {
      await saveSettings({ featuresConfigured: true });
      return;
    }
    presetChanging = true;
    pendingPreset = mode;
    renderModulePanel();
    try {
      await featureQueue;
      acceptSettings(await API.settings.applyPreset(mode));
      $('module-search').value = '';
      moduleFilter = 'all';
      if (mode === 'custom') {
        setView('features');
      } else if (mode === 'advanced' && state.view === 'settings') {
        showAiSection('settings');
      }
    } catch (error) {
      reportError(error, '应用功能预设失败');
    } finally {
      presetChanging = false;
      pendingPreset = '';
      renderModulePanel();
      if (mode === 'custom' && state.view === 'features') focusFeatures();
    }
  }

  function applyTheme(theme) {
    var t = theme === 'dark' ? 'dark' : 'light';
    document.documentElement.setAttribute('data-theme', t);
    var csMeta = document.querySelector && document.querySelector('meta[name="color-scheme"]');
    if (csMeta) csMeta.setAttribute('content', t);
    try { if (typeof localStorage !== 'undefined') localStorage.setItem('qk-theme', t); } catch (_) {}
    if (el.themeSeg) {
      Array.prototype.forEach.call(el.themeSeg.querySelectorAll('.seg'), function (b) {
        var on = b.dataset.theme === t;
        b.classList.toggle('active', on);
        b.setAttribute('aria-checked', on ? 'true' : 'false');
      });
    }
  }

  function applyAiBeta(enabled) {
    var on = !!enabled;
    state.settings.aiBetaEnabled = on;
    if (el.navChat) el.navChat.hidden = !on;
    if (el.agentCard) el.agentCard.hidden = !on;
    if (!on) disposeOptional('ai');
    if (el.aiBetaHint) {
      el.aiBetaHint.textContent = on
        ? 'Beta 测试功能已开启，可在「设置」配置 Agent 接入。'
        : '默认关闭。开启后可在「设置」配置 Agent 接入。';
    }
    if (!on && state.view === 'chat') setView('features');
  }

  function renderAppVersion() {
    if (!el.appVersionText) return;
    var info = state.appInfo;
    if (info && info.version) {
      var plat = info.platform ? (' · ' + info.platform + (info.arch ? '/' + info.arch : '')) : '';
      el.appVersionText.textContent = '夸克网盘极简版 v' + info.version + ' · ' + (info.runtime || 'Tauri 2 + Rust') + plat;
      if (info.linuxRuntime) {
        var runtime = info.linuxRuntime;
        [runtime.distro, runtime.display, runtime.softwareRendering ? '兼容渲染' : ''].filter(Boolean).forEach(function (label) {
          el.appVersionText.textContent += ' · ' + label;
        });
      }
    } else {
      el.appVersionText.textContent = '夸克网盘极简版 · Tauri 2 + Rust';
    }
  }

  async function loadAppInfo() {
    if (!API.has('app', 'info')) { renderAppVersion(); return; }
    try {
      var info = await API.app.info();
      if (info && typeof info === 'object') {
        state.appInfo = info;
        if (typeof info.fullscreen === 'boolean') {
          document.documentElement.dataset.fullscreen = info.fullscreen ? '1' : '0';
        }
        renderDownloadChannel();
        renderModulePanel();
      }
      if (info && info.updateRestored) toast('warn', '新版未能启动，已恢复上一版本。');
      if (info && info.updateFailed) toast('warn', '上次更新未能完成，请重试或打开安装包检查。');
    } catch (_) { /* 静默 */ }
    renderAppVersion();
    renderLinuxGuide();
  }

  var LINUX_GUIDE_TABS = [
    {
      key: 'local',
      label: '本机建议',
      match: function () { return false; },
      intro: '根据当前检测到的 Linux 运行环境自动生成的专属建议；以下每条命令均可一键复制。',
      items: []
    },
    {
      key: 'debian_ubuntu',
      label: 'Ubuntu / Debian',
      match: function (f) { return f === 'debian_ubuntu'; },
      intro: 'Ubuntu 22.04+ / Debian 12+ / Mint 21+ / Pop!_OS 优先使用原生 .deb（支持应用内一键更新）；Ubuntu 20.04 / Debian 10–11 请使用通用双模式 AppImage。',
      items: [
        { title: '一条命令智能体检并安装（自动选 .deb 或 AppImage）', cmd: 'bash packaging/linux/install-linux-desktop.sh --doctor' },
        { title: '手动安装 .deb（Ubuntu 22.04+ / Debian 12+）', cmd: 'sudo apt install ./QuarkDriveLite-*-Linux-x64.deb' },
        { title: '补齐原生文件选择框与在线视频解码支持', cmd: 'sudo apt install -y xdg-desktop-portal-gtk gstreamer1.0-plugins-good gstreamer1.0-libav' },
        { title: 'NVIDIA / 虚拟机白屏或闪烁排障', cmd: 'quark-drive-lite-tauri --linux-software-rendering' }
      ]
    },
    {
      key: 'fedora_rhel',
      label: 'Fedora / Rocky',
      match: function (f) { return f === 'fedora_rhel' || f === 'opensuse'; },
      intro: 'Fedora 36+ / Nobara 推荐原生 .rpm；Rocky Linux / AlmaLinux / RHEL 8–9 缺少 webkit2gtk4.1，请改用通用双模式 AppImage 或静态 Web 版。',
      items: [
        { title: 'Fedora 安装 .rpm（x64 或 arm64）', cmd: 'sudo dnf install ./QuarkDriveLite-*-Linux-x64.rpm' },
        { title: 'Rocky / Alma 8–9 使用通用双模式 AppImage（自动切换隔离运行时）', cmd: 'chmod +x ./QuarkDriveLite-*-Linux-x64.AppImage && ./QuarkDriveLite-*-Linux-x64.AppImage --linux-install-desktop' },
        { title: '补齐文件选择门户（GNOME / KDE）', cmd: 'sudo dnf install -y xdg-desktop-portal-gtk xdg-desktop-portal-kde' },
        { title: 'Wayland 下输入法或窗口异常切 X11', cmd: 'quark-drive-lite-tauri --linux-x11' }
      ]
    },
    {
      key: 'arch',
      label: 'Arch / AUR',
      match: function (f) { return f === 'arch'; },
      intro: '官方提供 3 套 AUR 包：quark-drive-lite-bin（免编译桌面）、quark-drive-lite（源码编译）与 quark-drive-lite-web-bin（无头服务端 + systemd）。',
      items: [
        { title: '通过 AUR 助手或仓库目录本地安装桌面二进制版', cmd: 'cd packaging/aur/quark-drive-lite-bin && makepkg -si' },
        { title: '安装在线视频解码器与桌面门户（推荐 Hyprland / Sway / 极简桌面）', cmd: 'sudo pacman -S --needed gst-plugins-good gst-libav xdg-desktop-portal-gtk' },
        { title: 'Hyprland / Wayland 配置 Fcitx5 中文输入法', cmd: 'GTK_IM_MODULE=fcitx XMODIFIERS=@im=fcitx quark-drive-lite-tauri' },
        { title: '无头 Arch / 树莓派安装服务端包并开机自启', cmd: 'cd packaging/aur/quark-drive-lite-web-bin && makepkg -si && sudo systemctl enable --now quark-web' }
      ]
    },
    {
      key: 'kylin_uos',
      label: '麒麟 / 统信 / Deepin',
      match: function (f) { return f === 'kylin_uos'; },
      intro: '银河麒麟 V10 SP1 / 统信 UOS 20 / Deepin 20 推荐使用通用双模式 AppImage（自动切换内置 glibc/Mesa 隔离运行时）；飞腾/鲲鹏 ARM64 请选 Linux-arm64.AppImage。',
      items: [
        { title: '运行通用 AppImage 并一键写入开始菜单图标（缺 FUSE2 自动解压运行）', cmd: './QuarkDriveLite-*-Linux-x64.AppImage --appimage-extract-and-run --linux-install-desktop' },
        { title: '查看兼容模式诊断信息', cmd: './QuarkDriveLite-*-Linux-x64.AppImage --qdl-compat-info' },
        { title: '强制开启软件兼容渲染并写入菜单快捷方式', cmd: './QuarkDriveLite-*-Linux-x64.AppImage --appimage-extract-and-run --linux-install-desktop --linux-software-rendering' },
        { title: '旧版无桌面 / 兼容兜底方案（全静态零依赖 Web 版）', cmd: 'tar -xzf QuarkDriveLite-*-Linux-x64-Web.tar.gz && ./quark-web' }
      ]
    },
    {
      key: 'flatpak_nix',
      label: 'Flatpak / Nix / SteamOS',
      match: function (f) { return f === 'nixos' || f === 'steamos'; },
      intro: 'Steam Deck (SteamOS)、Fedora Silverblue 等不可变桌面与 NixOS 可直接使用 AppImage、Flatpak 清单或仓库根 flake.nix。',
      items: [
        { title: 'NixOS / Nix Flake 直接运行无头 Web 或构建 Linux 桌面', cmd: 'nix run .#quark-web' },
        { title: 'SteamOS / 不可变桌面一键安装 AppImage 到用户目录（无需 root）', cmd: 'bash packaging/linux/install-linux-desktop.sh --method appimage' },
        { title: '查看应用完整 CLI 环境体检报告', cmd: 'quark-drive-lite-tauri --linux-diagnostics' }
      ]
    },
    {
      key: 'server_docker',
      label: '树莓派 / Docker / 服务器',
      match: function (f) { return f === 'alpine'; },
      intro: '支持 x86_64 与 ARM64 静态 musl 零依赖服务端（100% 还原桌面版全部功能），支持 Docker / NAS / 反代与裸机 Systemd。',
      items: [
        { title: 'Docker Compose 一键启动（支持群晖 / 威联通 / 飞牛 / Unraid / 树莓派）', cmd: 'docker compose up -d && docker compose logs -f quark-drive-lite' },
        { title: '无 Docker 裸机 Linux 一键安装加固 Systemd 服务（自动校验 SHA-256）', cmd: 'sudo bash packaging/systemd/install-quark-web.sh --bind 0.0.0.0 --port 8787' },
        { title: 'SSH 安全加密转发访问远程服务器默认回环端口', cmd: 'ssh -N -L 8787:127.0.0.1:8787 user@your-linux-host' },
        { title: '查看静态 Web 全部部署参数与教程', cmd: './quark-web --help' }
      ]
    }
  ];

  function buildLinuxLocalHints(info) {
    var runtime = (info && info.linuxRuntime && typeof info.linuxRuntime === 'object') ? info.linuxRuntime : null;
    if (runtime && Array.isArray(runtime.hints) && runtime.hints.length) {
      return runtime.hints;
    }
    if (isWebRuntime()) {
      return [
        {
          level: 'info',
          title: '当前运行于 Linux 无头 Web / 容器模式',
          detail: '通过反向代理（Nginx/Caddy/Traefik）暴露时，请关闭请求缓冲并设置 QDL_WEB_ALLOWED_HOSTS 白名单，详见 docs/DOCKER_AND_NAS.md。',
          command: 'docker compose pull && docker compose up -d'
        },
        {
          level: 'info',
          title: 'SSH 加密隧道免暴露公网端口访问',
          detail: '在你的本地电脑终端建立回环转发后，直接访问 http://127.0.0.1:8787/ 即可获得完整剪贴板探测与 HTTPS 同级安全保护。',
          command: 'ssh -N -L 8787:127.0.0.1:8787 user@your-linux-host'
        }
      ];
    }
    return [
      {
        level: 'info',
        title: 'Linux 图形环境已就绪',
        detail: '如遇 NVIDIA/Wayland 白屏、输入法或 FUSE2 问题，可点击右侧「Linux 配置向导」按发行版一键复制排障命令。',
        command: 'quark-drive-lite-tauri --linux-diagnostics'
      }
    ];
  }

  function renderLinuxGuide() {
    var row = $('set-linux-guide-row');
    if (!row) return;
    var info = state.appInfo || {};
    var runtime = info.linuxRuntime && typeof info.linuxRuntime === 'object' ? info.linuxRuntime : null;
    var isLinux = info.platform === 'linux' || !!runtime;
    row.hidden = !isLinux;
    if (!isLinux) return;

    var badge = $('linux-env-badge');
    var summary = $('linux-env-summary');
    var list = $('linux-hints-list');
    var arch = info.arch || (runtime && runtime.arch) || '';
    var parts = [];
    if (runtime && runtime.distro) parts.push(runtime.distro);
    if (arch) parts.push(arch);
    if (runtime && runtime.installKind) parts.push(runtime.installKind.toUpperCase());
    else if (isWebRuntime()) parts.push('Web / Docker');
    if (runtime && runtime.display) parts.push(runtime.display);
    if (runtime && runtime.compatLoader) parts.push('AppImage 隔离兼容模式');
    if (runtime && runtime.softwareRendering) parts.push('软件兼容渲染');
    if (badge) {
      badge.textContent = (runtime && runtime.installKind)
        ? ('Linux · ' + runtime.installKind)
        : (isWebRuntime() ? 'Linux Web' : 'Linux');
    }
    if (summary) {
      summary.textContent = parts.length
        ? ('当前环境：' + parts.join(' · '))
        : 'Linux 运行环境已就绪，点击右侧向导查看各发行版安装、输入法与排障速查。';
    }
    if (list) {
      list.innerHTML = '';
      var hints = buildLinuxLocalHints(info).slice(0, 3);
      hints.forEach(function (item) {
        var card = h('div', 'linux-hint-item' + (item.level === 'warn' ? ' is-warn' : ''));
        var copyWrap = h('div', 'linux-hint-copy');
        copyWrap.appendChild(h('strong', null, item.title || '环境建议'));
        if (item.detail) copyWrap.appendChild(h('span', null, item.detail));
        card.appendChild(copyWrap);
        if (item.command) {
          var cmdBtn = h('button', 'btn btn-xs btn-ghost', '复制命令');
          cmdBtn.type = 'button';
          cmdBtn.title = item.command;
          cmdBtn.addEventListener('click', function () { copyText(item.command, '终端命令'); });
          card.appendChild(cmdBtn);
        }
        list.appendChild(card);
      });
    }
  }

  function openLinuxGuideWizard() {
    var info = state.appInfo || {};
    var runtime = info.linuxRuntime && typeof info.linuxRuntime === 'object' ? info.linuxRuntime : null;
    var family = (runtime && runtime.distroFamily) || '';
    var defaultTab = 'local';
    if (isWebRuntime()) {
      defaultTab = 'server_docker';
    } else if (family) {
      var matched = LINUX_GUIDE_TABS.find(function (t) { return t.match(family); });
      if (matched && (!runtime || !Array.isArray(runtime.hints) || !runtime.hints.length)) {
        defaultTab = matched.key;
      }
    }

    openOverlay(function (ui) {
      ui.panel.classList.add('dlg-linux-guide');
      var head = h('div', 'dlg-head');
      head.appendChild(h('h3', 'dlg-title', 'Linux 全系列配置与排障向导'));
      var closeX = h('button', 'btn btn-icon btn-ghost', '');
      closeX.type = 'button';
      closeX.setAttribute('aria-label', '关闭');
      closeX.appendChild(icon('close', 'ic'));
      closeX.addEventListener('click', function () { ui.close(); });
      head.appendChild(closeX);
      ui.panel.appendChild(head);

      var tabsBar = h('div', 'linux-guide-tabs');
      tabsBar.setAttribute('role', 'tablist');
      var body = h('div', 'dlg-body linux-guide-body');
      var activeKey = defaultTab;

      function renderTab(key) {
        activeKey = key;
        Array.prototype.forEach.call(tabsBar.querySelectorAll('button'), function (b) {
          var on = b.dataset.tab === key;
          b.classList.toggle('active', on);
          b.setAttribute('aria-selected', on ? 'true' : 'false');
        });
        body.innerHTML = '';
        var tab = LINUX_GUIDE_TABS.find(function (t) { return t.key === key; }) || LINUX_GUIDE_TABS[0];
        body.appendChild(h('p', 'linux-guide-intro', tab.intro));
        var rows = key === 'local'
          ? buildLinuxLocalHints(info).map(function (item) {
              return { title: item.title, detail: item.detail, cmd: item.command || '' };
            })
          : tab.items;
        rows.forEach(function (entry) {
          var block = h('div', 'linux-cmd-card');
          var top = h('div', 'linux-cmd-head');
          top.appendChild(h('strong', null, entry.title));
          if (entry.cmd) {
            var btn = h('button', 'btn btn-xs', '复制命令');
            btn.type = 'button';
            btn.addEventListener('click', function () { copyText(entry.cmd, '终端命令'); });
            top.appendChild(btn);
          }
          block.appendChild(top);
          if (entry.detail) block.appendChild(h('p', 'linux-cmd-detail', entry.detail));
          if (entry.cmd) block.appendChild(h('pre', 'linux-cmd-code', entry.cmd));
          body.appendChild(block);
        });
      }

      LINUX_GUIDE_TABS.forEach(function (t) {
        var b = h('button', 'pill', t.label);
        b.type = 'button';
        b.dataset.tab = t.key;
        b.setAttribute('role', 'tab');
        b.addEventListener('click', function () { renderTab(t.key); });
        tabsBar.appendChild(b);
      });

      ui.panel.appendChild(tabsBar);
      ui.panel.appendChild(body);
      var foot = h('div', 'dlg-foot');
      foot.appendChild(h('span', 'muted linux-guide-foot-note', '完整图文教程见仓库 docs/LINUX_GUIDE.md 与 docs/DOCKER_AND_NAS.md'));
      var okBtn = h('button', 'btn btn-primary', '完成');
      okBtn.type = 'button';
      okBtn.addEventListener('click', function () { ui.close(); });
      foot.appendChild(okBtn);
      ui.panel.appendChild(foot);
      renderTab(activeKey);
    });
  }

  var profileLocation = null;
  var profileActionPending = false;

  function renderProfileLocation() {
    var row = $('set-profile-location');
    if (!row) return;
    row.hidden = !profileLocation;
    if (!profileLocation) return;
    var activePath = profileLocation.active || profileLocation.path || '';
    var defaultPath = profileLocation.default || '';
    var canMove = API.has('app', 'scheduleProfileMove') && !!profileLocation.managed;
    $('profile-active').value = activePath;
    var defEl = $('profile-default');
    if (defEl) {
      defEl.hidden = !defaultPath;
      defEl.textContent = defaultPath ? ('系统默认：' + defaultPath) : '';
    }
    var pickBtn = $('btn-profile-pick');
    var enterBtn = $('btn-profile-enter');
    var cancelBtn = $('btn-profile-cancel');
    if (pickBtn) {
      pickBtn.hidden = !API.has('app', 'scheduleProfileMove');
      pickBtn.disabled = !canMove || profileActionPending;
    }
    if (enterBtn) {
      enterBtn.hidden = !API.has('app', 'scheduleProfileMove');
      enterBtn.disabled = !canMove || profileActionPending;
    }
    if (cancelBtn) {
      cancelBtn.hidden = !API.has('app', 'scheduleProfileMove') || !profileLocation.pending;
      cancelBtn.disabled = profileActionPending;
    }
    var status = $('profile-pending');
    var notes = [];
    if (profileLocation.warning) notes.push(profileLocation.warning);
    if (profileLocation.pending) notes.push('下次启动迁移至 ' + profileLocation.pending);
    if (!profileLocation.managed) notes.push(isWebRuntime() ? 'Web 端资料目录由启动参数指定' : '当前由启动环境指定');
    status.hidden = !notes.length;
    status.textContent = notes.join(' · ');
  }

  async function loadProfileLocation() {
    if (!API.has('app', 'profileInfo')) return;
    try {
      profileLocation = await API.app.profileInfo();
      renderProfileLocation();
    } catch (err) {
      reportError(err, '读取应用资料目录失败');
    }
  }

  async function changeProfileLocation(cancel, enteredPath) {
    if (!profileLocation || !profileLocation.managed || profileActionPending) return;
    profileActionPending = true;
    renderProfileLocation();
    try {
      var target = cancel ? null : (enteredPath === undefined ? await API.dialog.saveDir({ purpose: 'profile' }) : enteredPath);
      if (!cancel && !target) return;
      profileLocation = await API.app.scheduleProfileMove({ target: target });
      toast('ok', cancel ? '已取消迁移' : '已安排迁移。完全退出后重新打开应用即可生效，原目录会保留。');
    } catch (err) {
      reportError(err, '无法更改资料目录');
    } finally {
      profileActionPending = false;
      renderProfileLocation();
    }
  }

  function updatePerfWarning() {
    if (!el.setPerfWarn) return;
    var upC = parseInt(el.upConc ? el.upConc.value : state.settings.uploadConcurrency, 10) || state.settings.uploadConcurrency;
    var upP = parseInt(el.upPart ? el.upPart.value : state.settings.uploadPartConcurrency, 10) || state.settings.uploadPartConcurrency;
    var dnC = parseInt(el.downConc ? el.downConc.value : state.settings.downloadConcurrency, 10) || state.settings.downloadConcurrency;
    var dnP = parseInt(el.downParallel ? el.downParallel.value : state.settings.downloadParallel, 10) || state.settings.downloadParallel;
    var highs = [];
    if (upC > 6) highs.push('同时上传数 ' + upC + '（建议 ≤ 6）');
    if (upP > 12) highs.push('上传分片并发 ' + upP + '（建议 ≤ 12）');
    if (dnC > 6) highs.push('同时下载数 ' + dnC + '（建议 ≤ 6）');
    if (state.settings.downloadStrategy === 'parallel' && dnP > 32) highs.push('单文件下载连接 ' + dnP + '（建议 ≤ 32）');
    el.setPerfWarn.hidden = highs.length === 0;
    if (highs.length && el.setPerfWarnText) {
      el.setPerfWarnText.textContent = '已超过建议阈值：' + highs.join('、') + '。遇到网盘限速时，建议先用「自动」策略或从 4–8 路试起。高并发可能增加内存和磁盘开销。';
    }
  }

  function applyAllowHttpTransfer(allow) {
    var on = !!allow;
    state.settings.allowHttpTransfer = on;
    if (el.setAllowHttp) {
      Array.prototype.forEach.call(el.setAllowHttp.querySelectorAll('.seg'), function (b) {
        var active = (b.dataset.allowHttp === 'on') === on;
        b.classList.toggle('active', active);
        b.setAttribute('aria-checked', active ? 'true' : 'false');
      });
    }
  }

  function applyAskDownloadDir(ask) {
    var on = !!ask;
    state.settings.askDownloadDir = on;
    if (el.setAskDlDir) {
      Array.prototype.forEach.call(el.setAskDlDir.querySelectorAll('.seg'), function (b) {
        var active = (b.dataset.askDl === 'on') === on;
        b.classList.toggle('active', active);
        b.setAttribute('aria-checked', active ? 'true' : 'false');
      });
    }
  }

  async function loadSettings() {
    el.envHint.textContent = API.bridgeInfo().text;
    try {
      var s = await API.settings.get();
      if (s && typeof s === 'object') {
        state.settings = {
          downloadDir: s.downloadDir || '',
          askDownloadDir: s.askDownloadDir === true,
          uploadConcurrency: Math.max(1, Number(s.uploadConcurrency) || 3),
          downloadConcurrency: Math.max(1, Number(s.downloadConcurrency) || 2),
          downloadParallel: Math.max(1, Number(s.downloadParallel) || 16),
          backgroundMetadataTimeoutSeconds: s.backgroundMetadataTimeoutSeconds == null ? 10 : minInt(s.backgroundMetadataTimeoutSeconds, 0, 10),
          downloadStrategy: ['auto', 'sequential', 'parallel'].indexOf(s.downloadStrategy) >= 0 ? s.downloadStrategy : 'auto',
          downloadChannel: s.downloadChannel === 'fast' ? 'fast' : 'standard',
          uploadPartConcurrency: Math.max(1, Number(s.uploadPartConcurrency) || 4),
          allowHttpTransfer: s.allowHttpTransfer === true,
          theme: s.theme === 'dark' ? 'dark' : 'light',
          aiBetaEnabled: s.aiBetaEnabled === true,
          serverOptIn: s.serverOptIn === true,
          telemetryOptIn: s.telemetryOptIn === true,
          updateChannel: s.updateChannel === 'beta' ? 'beta' : 'stable',
          announcementTargeting: s.announcementTargeting === true,
          serverPrompted: s.serverPrompted === true,
          tutorialSeen: s.tutorialSeen === true,
          clipboardShareDetect: s.clipboardShareDetect !== false,
          shareLinksEnabled: s.shareLinksEnabled !== false,
          cloudArchiveEnabled: s.cloudArchiveEnabled !== false,
          globalCategories: s.globalCategories === true,
          mediaPlayback: s.mediaPlayback === true,
          imagePreview: s.imagePreview === true,
          textPreview: s.textPreview === true,
          sessionKeepalive: s.sessionKeepalive === true,

          featurePreset: s.featurePreset || 'custom',
          featuresConfigured: s.featuresConfigured !== false,
          featureRevision: Number(s.featureRevision) || 0,
          viewMode: s.viewMode === 'grid' ? 'grid' : 'list',
          sortBy: typeof s.sortBy === 'string' && s.sortBy ? s.sortBy : DEFAULT_SORT
        };
        extraFields.forEach(function (k) { state.settings[k] = s[k] === true; });
        state.sortBy = state.settings.sortBy;
        applyTheme(state.settings.theme);
        applyAiBeta(state.settings.aiBetaEnabled);
        applyAskDownloadDir(state.settings.askDownloadDir);
        applyAllowHttpTransfer(state.settings.allowHttpTransfer);
        applyViewMode(state.settings.viewMode, false);
        updateSortIndicators();
        renderSettings();
        return true;
      }
    } catch (err) {
      if (API.injected && !API.isMock) reportError(err, '读取设置失败');
    }
    applyTheme(state.settings.theme);
    applyAiBeta(state.settings.aiBetaEnabled);
    applyAskDownloadDir(state.settings.askDownloadDir);
    applyViewMode(state.settings.viewMode, false);
    updateSortIndicators();
    renderSettings();
  }

  var pendingChannel = null;
  function canSelectFast() {
    return !pendingChannel && !needsLoginState() && !(state.appInfo && state.appInfo.engineKind === 'public-stub');
  }
  function fastHint() {
    if (state.appInfo && state.appInfo.engineKind === 'public-stub') return '此构建未包含传输引擎。';
    if (needsLoginState()) return '登录网盘后可开启，无需单独登录快传。';
    var tier = String((state.account && state.account.memberTier) || '').toUpperCase();
    if (tier === 'SUPER_VIP' || tier === '88VIP' || tier === 'VIP') {
      return '新下载会先发给自己，留下快传记录（≤ 2 MiB 小文件自动直走普通通道）。会员普通通道通常更快且无记录，失败时自动转普通下载。';
    }
    return '新下载会先发给自己，留下快传记录（≤ 2 MiB 小文件自动直走普通通道）。失败时自动转普通下载。';
  }
  function renderDownloadChannel() {
    if (el.downChannel) {
      el.downChannel.value = pendingChannel || state.settings.downloadChannel || 'standard';
      el.downChannel.disabled = !canSelectFast();
      $('down-channel-hint').textContent = fastHint();
    }
    if (el.btnSwitchStandard) el.btnSwitchStandard.disabled = !!pendingChannel;
    renderFastChannelBanner();
  }
  async function selectDownloadChannel(channel) {
    if (!canSelectFast() || channel === state.settings.downloadChannel) {
      renderDownloadChannel();
      renderModulePanel();
      return;
    }
    pendingChannel = channel;
    renderDownloadChannel();
    renderModulePanel();
    var account = state.account;
    try {
      var patch = { downloadChannel: channel };
      if (account.sessionGeneration != null) patch.channelGeneration = account.sessionGeneration;
      var saved = await API.settings.set(patch);
      if (!sameAccountSession(account)) return;
      acceptSettings(saved);
      state.betaMetrics.channelSwitches += 1;
      toast('ok', channel === 'fast' ? '已开启快传优先，新下载会发给自己' : '已切换到普通下载');
    } catch (err) {
      reportError(err, '下载通道设置失败');
    } finally {
      pendingChannel = null;
      renderDownloadChannel();
      renderModulePanel();
    }
  }

  function renderSettings() {
    el.dlDir.value = state.settings.downloadDir || '';
    el.dlDir.placeholder = state.settings.downloadDir ? '' : '尚未设置（首次下载时会提示选择）';
    applyAskDownloadDir(state.settings.askDownloadDir);
    el.upConc.value = state.settings.uploadConcurrency;
    el.downConc.value = state.settings.downloadConcurrency;
    if (el.upPart) el.upPart.value = state.settings.uploadPartConcurrency;
    if (el.downParallel) el.downParallel.value = state.settings.downloadParallel;
    if (el.downStrategy) el.downStrategy.value = state.settings.downloadStrategy;
    renderDownloadChannel();
    var manualParallel = $('manual-download-parallel');
    if (manualParallel) manualParallel.hidden = state.settings.downloadStrategy !== 'parallel';
    if (el.metadataTimeout) el.metadataTimeout.value = state.settings.backgroundMetadataTimeoutSeconds;
    applyAllowHttpTransfer(state.settings.allowHttpTransfer);
    updatePerfWarning();
    applyTheme(state.settings.theme);
    applyAiBeta(state.settings.aiBetaEnabled);
    renderFeatureSettings();
    renderHubSettings();
    renderFeedbackView();
    renderAppVersion();
    renderSettingsAccountHint();
  }

  var SETTING_LIMITS = {
    uploadConcurrency: { min: 1, max: 16, dflt: 3, label: '同时上传的文件数' },
    uploadPartConcurrency: { min: 1, max: 32, dflt: 4, label: '上传分片并发' },
    downloadConcurrency: { min: 1, max: 16, dflt: 2, label: '同时下载的文件数' },
    downloadParallel: { min: 1, max: 64, dflt: 16, label: '单文件下载连接上限' },
    backgroundMetadataTimeoutSeconds: { min: 0, max: 600, dflt: 10, label: '后台刷新等待时间' }
  };

  async function saveSettings(patch) {
    try {
      var s = await API.settings.set(patch);
      acceptSettings(s);
      if (patch && typeof patch === 'object' && s && typeof s === 'object') {
        Object.keys(SETTING_LIMITS).forEach(function (key) {
          if (typeof patch[key] === 'number' && typeof s[key] === 'number' && s[key] !== patch[key]) {
            toast('info', SETTING_LIMITS[key].label + '已按系统范围调整为 ' + s[key]);
          }
        });
      }
      return true;
    } catch (err) {
      renderSettings();
      reportError(err, '保存设置失败');
      return false;
    }
  }

  async function pickDownloadDir() {
    try {
      var dir = await API.dialog.saveDir(state.settings.downloadDir || undefined);
      if (!dir) return;
      if (await saveSettings({ downloadDir: dir })) toast('info', '下载目录已更新');
    } catch (err) {
      reportError(err, '选择目录失败');
    }
  }

  /* ================================================================== *
   * 视图切换
   * ================================================================== */

  var _hubMod = window.QDLCoreModules.hub({
    $: $, API: API, HUB_POLL_MS: HUB_POLL_MS,
    state: state, el: el,
    hubUpdatePoll: hubUpdatePoll, hubFeedbackPoll: hubFeedbackPoll,
    optionalViews: optionalViews,
    h: h, icon: icon, fmtBytes: fmtBytes, fmtTime: fmtTime,
    trimMapLimit: trimMapLimit,
    toast: toast, recordDiag: recordDiag, reportError: reportError,
    banner: banner, clearBanner: clearBanner, hasActiveOverlay: hasActiveOverlay,
    openOverlay: openOverlay, applyRuntimeTuning: applyRuntimeTuning,
    startHubPollLoop: startHubPollLoop, finishHubPollAttempt: finishHubPollAttempt,
    stopHubPollLoop: stopHubPollLoop, getOptional: getOptional,
    disposeOptional: disposeOptional, pickDownloadDir: pickDownloadDir,
    setView: function () { return setView.apply(null, arguments); }
  });
  var hubBridgeReady = _hubMod.hubBridgeReady, renderHubSettings = _hubMod.renderHubSettings,
    renderFeedbackView = _hubMod.renderFeedbackView, authorView = _hubMod.authorView,
    checkHubUpdate = _hubMod.checkHubUpdate, loadMyFeedback = _hubMod.loadMyFeedback,
    downloadHubUpdate = _hubMod.downloadHubUpdate, installHubUpdate = _hubMod.installHubUpdate,
    flushPendingTelemetry = _hubMod.flushPendingTelemetry, submitFeedbackForm = _hubMod.submitFeedbackForm,
    currentHubCheck = _hubMod.currentHubCheck, resetAuthorUi = _hubMod.resetAuthorUi,
    setHubOptIn = _hubMod.setHubOptIn, renderHubUpdateResult = _hubMod.renderHubUpdateResult,
    canInstallHubUpdate = _hubMod.canInstallHubUpdate, openHubLogPreviewModal = _hubMod.openHubLogPreviewModal,
    showOnboardingTutorial = _hubMod.showOnboardingTutorial, openCurrentRelease = _hubMod.openCurrentRelease,
    showServerOptInModal = _hubMod.showServerOptInModal, initHubOnBoot = _hubMod.initHubOnBoot;

  function setView(view) {
    if (state.view === 'recycle' && view !== 'recycle') clearExpiry();
    if (state.view === 'files' && view !== 'files') _inspectorMod.clearDirPrefetchQueue();
    if (view === 'feedback' && !state.settings.serverOptIn) view = 'files';
    if (view === 'chat' && !state.settings.aiBetaEnabled) {
      toast('info', '请先在「功能管理」开启 AI 实验室');
      view = 'features';
    }
    state.view = view;
    Array.prototype.forEach.call(el.nav.querySelectorAll('.nav-item'), function (b) {
      b.classList.toggle('active', b.dataset.view === view);
      if (b.dataset.view === view) b.setAttribute('aria-current', 'page');
      else b.removeAttribute('aria-current');
    });
    el.viewFiles.hidden = view !== 'files';
    if (el.viewRecycle) el.viewRecycle.hidden = view !== 'recycle';
    el.viewTransfers.hidden = view !== 'transfers';
    el.viewSettings.hidden = view !== 'settings';
    el.viewFeatures.hidden = view !== 'features';
    if (view === 'features') renderModulePanel();
    if (el.viewChat) el.viewChat.hidden = view !== 'chat';
    if (el.viewFeedback) el.viewFeedback.hidden = view !== 'feedback';
    closeCrumbMenu();
    setTopbarForView();
    if (view === 'files') {
      lastRenderKey = '';
      refreshCachedRowHeight();
      if (el.crumbs) {
        el.crumbs.scrollLeft = el.crumbs.scrollWidth;
        updateCrumbScrollBtns();
      }
      scheduleRows();
      if (pendingFilesRefresh) {
        if (!state.items.length && !needsLoginState() && !state.loading) {
          pendingFilesRefresh = false;
          reloadCurrent();
        } else {
          silentRefreshFiles();
        }
      } else if (!state.loadedOnce && !state.loading && !needsLoginState()) {
        reloadCurrent();
      }
    }
    if (view === 'recycle') {
      var hadPendingRecycle = _recycleMod.takePendingRecycleRefresh();
      loadRecycle({ reset: true });
      if (hadPendingRecycle) {
        scheduleRecycleFollowUp(1500, state.account);
      }
    }
    if (view === 'transfers') {
      renderTransfers(true);
      refreshTransfers();
    }
    if (view === 'chat') showAiSection('chat');
    if (view === 'feedback') {
      var author = authorView();
      if (author) author.updateFeedbackUnreadBadge(state.hub.feedbackItems, { markRead: true });
      renderFeedbackView();
      if (state.settings.serverOptIn) loadMyFeedback({ silent: true });
    }
    if (view === 'settings') {
      renderSettings();
      if (state.settings.aiBetaEnabled) showAiSection('settings');
    }
  }

  /* ================================================================== *
   * 拖拽上传（兼容 DOM 拖拽与 Tauri 2 原生拖放事件）
   * ================================================================== */

  function showDropMask() {
    if (!el.dropmask || !canAcceptFileDrop()) return;
    el.dropmask.hidden = false;
    el.dropSub.textContent = state.mode === 'search'
      ? '搜索模式下请先返回浏览目录再拖拽上传'
      : ('文件将上传到「' + currentDirName() + '」');
  }

  function setupDragDrop() {
    var depth = 0;

    function hasFiles(e) {
      var dt = e.dataTransfer;
      if (!dt) return false;
      if (dt.types && Array.prototype.indexOf.call(dt.types, 'Files') >= 0) return true;
      return !!(dt.files && dt.files.length);
    }

    window.addEventListener('dragenter', function (e) {
      if (!hasFiles(e)) return;
      e.preventDefault();
      depth += 1;
      showDropMask();
    });

    window.addEventListener('dragover', function (e) {
      if (!hasFiles(e)) return;
      e.preventDefault();
      if (e.dataTransfer) e.dataTransfer.dropEffect = 'copy';
    });

    window.addEventListener('dragleave', function (e) {
      if (!hasFiles(e)) return;
      depth = Math.max(0, depth - 1);
      if (depth === 0) el.dropmask.hidden = true;
    });

    window.addEventListener('drop', async function (e) {
      if (!hasFiles(e)) return;
      e.preventDefault();
      depth = 0;
      el.dropmask.hidden = true;
      if (API.has('dialog', 'onFilesDropped')) return; // Tauri/Web bridges deliver paths separately.
      if (hasActiveOverlay()) {
        toast('info', '请先关闭当前弹窗再拖拽上传');
        return;
      }
      var files = Array.prototype.slice.call(e.dataTransfer.files || []);
      if (!files.length) return;
      if (state.view !== 'files') {
        toast('warn', '请先切换到「全部文件」再拖拽上传');
        setView('files');
        return;
      }
      await handleDroppedFiles(files);
    });
  }

  async function handleDroppedFiles(files) {
    if (!API.injected) { toast('warn', '未注入桥接层，无法上传文件'); return; }
    if (!API.has('dialog', 'getPathForFile')) {
      toast('warn', '当前桥接层未提供文件路径读取能力，拖拽上传不可用，请使用「上传」按钮选择文件。', 7000);
      return;
    }
    var paths = [];
    var failed = [];
    files.forEach(function (f) {
      var p = API.dialog.getPathForFile(f);
      if (p) paths.push(p); else failed.push(f.name);
    });
    if (!paths.length) {
      toast('warn', '无法获取拖入文件的真实路径，拖拽上传不可用，请使用「上传」按钮选择文件。', 7000);
      return;
    }
    if (failed.length) {
      toast('warn', failed.length + ' 个文件无法获取真实路径，已跳过；请使用「上传」按钮补充上传。', 6000);
    }
    await doUploadPaths(paths);
  }

  /* ================================================================== *
   * 事件绑定
   * ================================================================== */

  function moveKeyboardFocus(nextIndex, extend) {
    var items = displayItems();
    if (!items.length) return;
    var idx = Math.max(0, Math.min(items.length - 1, nextIndex));
    var item = items[idx];
    state.focusIndex = idx;
    var activeEl = document.activeElement;
    if (activeEl && activeEl !== document.body && typeof activeEl.blur === 'function' && (
      activeEl.tagName === 'BUTTON' || (activeEl.tagName === 'INPUT' && activeEl.type === 'checkbox')
    )) {
      activeEl.blur();
    }
    if (extend && state.lastIndex >= 0) {
      var clampedAnchor = Math.max(0, Math.min(items.length - 1, state.lastIndex));
      var a = Math.min(clampedAnchor, idx);
      var b = Math.max(clampedAnchor, idx);
      state.selected.clear();
      for (var i = a; i <= b; i++) {
        if (items[i]) state.selected.add(String(items[i].fid));
      }
    } else {
      state.selected.clear();
      state.selected.add(String(item.fid));
      state.lastIndex = idx;
    }
    if (el.listwrap) {
      var viewTop = el.listwrap.scrollTop;
      var viewH = el.listwrap.clientHeight || 600;
      if (state.viewMode === 'grid') {
        var gm = gridMetrics();
        var rowIdx = Math.floor(idx / gm.cols);
        var gridTop = gm.pad + rowIdx * gm.rowStride;
        var gridBottom = gridTop + gm.cardH;
        if (gridTop < viewTop) el.listwrap.scrollTop = Math.max(0, gridTop - gm.pad);
        else if (gridBottom > viewTop + viewH) el.listwrap.scrollTop = Math.max(0, gridBottom + gm.pad - viewH);
      } else {
        var rowTop = idx * cachedRowHeight;
        var rowBottom = rowTop + cachedRowHeight;
        if (rowTop < viewTop) el.listwrap.scrollTop = rowTop;
        else if (rowBottom > viewTop + viewH) el.listwrap.scrollTop = Math.max(0, rowBottom - viewH);
      }
    }
    listVersion += 1;
    renderRows(listSeq, true);
    updateSelectAll();
  }

  function bindEvents() {
    bindLayout();
    // 导航
    el.nav.addEventListener('click', function (e) {
      var btn = e.target.closest ? e.target.closest('.nav-item') : null;
      if (btn) setView(btn.dataset.view);
    });
    if (el.viewSettings) {
      el.viewSettings.querySelectorAll('[data-jump]').forEach(function (btn) {
        btn.addEventListener('click', function () {
          var section = $(btn.dataset.jump);
          if (!section) return;
          section.scrollIntoView({ block: 'start' });
          var heading = section.querySelector('h3');
          if (heading && typeof heading.focus === 'function') heading.focus({ preventScroll: true });
        });
      });
    }
    if ($('btn-diagnostics')) $('btn-diagnostics').addEventListener('click', openHubLogPreviewModal);
    if (el.sidebarTransferMini) {
      el.sidebarTransferMini.addEventListener('click', function () { setView('transfers'); });
    }
    if (el.subbarTransferLive) {
      el.subbarTransferLive.addEventListener('click', function () { setView('transfers'); });
    }
    if (el.sidebarQuota) {
      var openQuotaBreakdown = function () {
        if (!API.injected || needsLoginState()) return;
        openStorageDetailModal();
      };
      el.sidebarQuota.addEventListener('click', openQuotaBreakdown);
      el.sidebarQuota.addEventListener('keydown', function (e) {
        if (e.key === 'Enter' || e.key === ' ') { e.preventDefault(); openQuotaBreakdown(); }
      });
    }

    // 回收站工具栏与全选
    if (el.btnRecycleRefresh) {
      el.btnRecycleRefresh.addEventListener('click', function () { loadRecycle({ reset: true }); });
    }
    if (el.btnRecycleRecover) {
      el.btnRecycleRecover.addEventListener('click', function () {
        var picked = (state.recycle.items || []).filter(function (x) {
          return state.recycle.selected.has(String(x.recordId || x.fid));
        });
        if (picked.length) doRecycleRecover(picked);
      });
    }
    if (el.btnRecycleRemove) {
      el.btnRecycleRemove.addEventListener('click', function () {
        var picked = (state.recycle.items || []).filter(function (x) {
          return state.recycle.selected.has(String(x.recordId || x.fid));
        });
        if (picked.length) doRecycleRemove(picked);
      });
    }
    if (el.btnRecycleClear) {
      el.btnRecycleClear.addEventListener('click', doRecycleClearAll);
    }
    if (el.recycleCheckAll) {
      el.recycleCheckAll.addEventListener('change', function () {
        state.recycle.selected.clear();
        if (el.recycleCheckAll.checked) {
          (state.recycle.items || []).forEach(function (x) {
            state.recycle.selected.add(String(x.recordId || x.fid));
          });
        }
        renderRecycle();
      });
    }

    // 面包屑鼠标滚轮横向滚动 + 左右滚动按钮（兼顾 Windows 鼠标与 Mac 触控板）
    if (el.crumbs) {
      el.crumbs.addEventListener('wheel', function (e) {
        if (el.crumbs.scrollWidth <= el.crumbs.clientWidth + 2) return;
        if (Math.abs(e.deltaY) > Math.abs(e.deltaX)) {
          e.preventDefault();
          el.crumbs.scrollLeft += e.deltaY;
          updateCrumbScrollBtns();
        }
      }, { passive: false });
      el.crumbs.addEventListener('scroll', updateCrumbScrollBtns, { passive: true });
      if (typeof ResizeObserver === 'function') {
        var crumbRaf = 0;
        var crumbResizeObserver = new ResizeObserver(function () {
          if (crumbRaf) return;
          crumbRaf = requestAnimationFrame(function () {
            crumbRaf = 0;
            updateCrumbScrollBtns();
          });
        });
        crumbResizeObserver.observe(el.crumbs);
        unsubs.push(function () {
          if (crumbRaf) cancelAnimationFrame(crumbRaf);
          crumbResizeObserver.disconnect();
        });
      }
    }
    if (el.btnCrumbsPrev) {
      el.btnCrumbsPrev.addEventListener('click', function () {
        if (!el.crumbs) return;
        el.crumbs.scrollLeft = Math.max(0, el.crumbs.scrollLeft - 160);
        updateCrumbScrollBtns();
      });
    }
    if (el.btnCrumbsNext) {
      el.btnCrumbsNext.addEventListener('click', function () {
        if (!el.crumbs) return;
        el.crumbs.scrollLeft = Math.min(el.crumbs.scrollWidth, el.crumbs.scrollLeft + 160);
        updateCrumbScrollBtns();
      });
    }

    // 顶栏导航与搜索
    if (el.btnBack) el.btnBack.addEventListener('click', goBack);
    if (el.btnForward) el.btnForward.addEventListener('click', goForward);
    el.btnUp.addEventListener('click', goUp);
    el.searchInput.addEventListener('keydown', function (e) {
      if (e.key === 'Enter' && !e.isComposing) {
        e.preventDefault();
        runSearch(el.searchInput.value.trim());
      } else if (e.key === 'Escape') {
        if (e.isComposing || e.keyCode === 229) return;
        el.searchInput.value = '';
        el.searchClear.hidden = true;
        if (el.searchKbd) el.searchKbd.hidden = false;
        leaveSearch();
      }
    });
    el.searchInput.addEventListener('input', function () {
      var hasVal = !!el.searchInput.value;
      el.searchClear.hidden = !hasVal;
      if (el.searchKbd) el.searchKbd.hidden = hasVal;
    });
    el.searchClear.addEventListener('click', function () {
      el.searchInput.value = '';
      el.searchClear.hidden = true;
      if (el.searchKbd) el.searchKbd.hidden = false;
      leaveSearch();
      el.searchInput.focus();
    });

    // 顶部按钮
    if (el.btnShareImport) el.btnShareImport.addEventListener('click', function () { openShareImportModal(); });
    el.btnUpload.addEventListener('click', onUploadClick);
    if (el.btnUploadDir) el.btnUploadDir.addEventListener('click', onUploadDirClick);
    el.btnMkdir.addEventListener('click', onMkdirClick);
    el.btnRefresh.addEventListener('click', function () {
      if (state.mode === 'search') runSearch(state.keyword, { fromHistory: true, category: state.category }); else reloadCurrent();
      silentRefreshAccountAndQuota({ force: true, withAccount: true });
    });

    // 文件管理增强栏（分类筛选 / 排序 / 列表网格切换 / 详情侧栏）
    var scopeSwitcher = $('category-scope');
    if (scopeSwitcher) scopeSwitcher.addEventListener('click', function () {
      globalScope = !globalScope;
      if (!globalScope && state.category) {
        var selectedType = Object.keys(categoryNames).find(function (key) { return categoryNames[key] === state.category; });
        leaveSearch();
        setFilter(selectedType);
      } else if (globalScope && categoryNames[state.filter]) {
        var activeType = el.filterPills.querySelector('.pill.active');
        if (activeType) activeType.click();
      }
      syncScope();
    });
    if (el.filterPills) {
      el.filterPills.addEventListener('click', function (e) {
        var b = e.target.closest ? e.target.closest('.pill') : null;
        if (!b || !b.dataset.filter) return;
        var kind = categoryNames[b.dataset.filter];
        if (globalScope && state.settings.globalCategories && kind) {
          el.searchInput.value = '';
          runSearch(b.textContent.trim(), { category: kind });
          return;
        }
        if (state.category) leaveSearch();
        if (globalScope && !kind) { globalScope = false; syncScope(); }
        setFilter(b.dataset.filter);
      });
    }
    if (el.sortSelect) {
      el.sortSelect.addEventListener('change', function () { setSortBy(el.sortSelect.value, true); });
    }
    if (el.listhead) {
      el.listhead.addEventListener('click', function (e) {
        var b = e.target.closest ? e.target.closest('.sort-btn') : null;
        if (b && b.dataset.sortCol) toggleSortColumn(b.dataset.sortCol);
      });
    }
    if (el.viewModeSeg) {
      el.viewModeSeg.addEventListener('click', function (e) {
        var b = e.target.closest ? e.target.closest('.seg') : null;
        if (b && b.dataset.mode) applyViewMode(b.dataset.mode, true);
      });
    }
    if (el.btnInspector) {
      el.btnInspector.addEventListener('click', function () { setInspectorOpen(!state.inspectorOpen); });
    }
    if (el.btnInspectorClose) {
      el.btnInspectorClose.addEventListener('click', function () { setInspectorOpen(false); });
    }

    // 列表滚动：虚拟化 + 无限加载
    el.listwrap.addEventListener('scroll', function () {
      if (state.view !== 'files') return;
      scheduleRows();
      if (state.loading || !state.hasMore) return;
      if (el.listwrap.scrollTop + el.listwrap.clientHeight >= el.listwrap.scrollHeight - 240) {
        loadPage({});
      }
    }, { passive: true });
    window.addEventListener('resize', function () {
      refreshCachedRowHeight();
      scheduleRows();
    });
    if (typeof ResizeObserver === 'function') {
      var listResizeRaf = 0;
      var listResizeObserver = new ResizeObserver(function () {
        if (listResizeRaf) return;
        listResizeRaf = requestAnimationFrame(function () {
          listResizeRaf = 0;
          refreshCachedRowHeight();
          scheduleRows();
        });
      });
      listResizeObserver.observe(el.listwrap);
      unsubs.push(function () {
        if (listResizeRaf) cancelAnimationFrame(listResizeRaf);
        listResizeObserver.disconnect();
      });
    }

    // 列表交互（O(1) 索引查找 + 整行单击选中 + 复选框增量多选）
    el.list.addEventListener('click', function (e) {
      var t = e.target;
      var row = t.closest ? t.closest('.row') : null;
      if (!row) return;
      var fid = row.dataset.fid;
      var items = displayItems();
      var idx = Number(row.dataset.index);
      if (!isFinite(idx) || !items[idx] || String(items[idx].fid) !== String(fid)) {
        idx = items.findIndex(function (i) { return String(i.fid) === String(fid); });
      }
      if (idx < 0) return;
      state.focusIndex = idx;

      if (t.closest('.cb')) {
        if (t.type !== 'checkbox') return;
        toggleSelect(fid, idx, e);
        return;
      }
      var opBtn = t.closest('.op');
      if (opBtn) {
        e.stopPropagation();
        runRowOp(opBtn.dataset.op, items[idx]);
        return;
      }
      // 单击行任意位置选中（保留 Ctrl/Cmd/Shift 多选）；双击由 dblclick 处理进入/下载
      if (e.detail <= 1) {
        if (e.ctrlKey || e.metaKey || e.shiftKey) {
          toggleSelect(fid, idx, e);
        } else {
          var alreadySole = state.selected.size === 1 && state.selected.has(String(fid));
          state.inspectorFid = String(fid);
          if (!alreadySole) {
            var wasEmpty = state.selected.size === 0;
            clearSelection();
            if (wasEmpty) deferBulkDockOnce = true;
            setSelected(fid, true);
          } else if (state.inspectorOpen) {
            renderInspector();
          }
          state.lastIndex = idx;
        }
      }
    });

    // 点击文件列表空白区域取消选中（与 Finder / 资源管理器一致）
    el.listwrap.addEventListener('click', function (e) {
      if (!state.selected.size) return;
      var t = e.target;
      if (t.closest && (t.closest('.row') || t.closest('button') || t.closest('.listfoot') || t.closest('.empty'))) return;
      clearSelection();
    });

    el.list.addEventListener('dblclick', function (e) {
      var row = e.target.closest ? e.target.closest('.row') : null;
      if (!row) return;
      if (e.target.closest('.op') || e.target.closest('.cb')) return;
      var item = findItem(row.dataset.fid);
      if (item) openItem(item, true);
    });

    // 右键菜单（支持文件行多选上下文 + 列表空白区域上下文）
    el.listwrap.addEventListener('contextmenu', function (e) {
      var row = e.target.closest ? e.target.closest('.row') : null;
      e.preventDefault();
      if (!row) {
        var bgEntries = [];
        if (state.mode === 'search') {
          bgEntries.push({ label: '返回目录', icon: 'arrow-up', run: leaveSearch });
        } else if (state.fid !== ROOT_FID) {
          bgEntries.push({ label: '返回上一级', icon: 'arrow-up', run: goUp });
        }
        bgEntries.push({ label: '刷新当前目录', icon: 'refresh', run: reloadCurrent });
        if (state.mode === 'browse') {
          bgEntries.push({ sep: true });
          bgEntries.push({ label: '新建文件夹', icon: 'folder-plus', run: onMkdirClick });
          bgEntries.push({ label: '上传文件…', icon: 'upload', run: onUploadClick });
          bgEntries.push({ label: '上传文件夹…', icon: 'folder-plus', run: onUploadDirClick });
        }
        if (displayItems().length) {
          bgEntries.push({ sep: true });
          bgEntries.push({ label: '全选', icon: 'check', run: function () {
            el.checkAll.checked = true;
            el.checkAll.dispatchEvent(new Event('change'));
          } });
        }
        openCtx(e.clientX, e.clientY, bgEntries);
        return;
      }
      var item = findItem(row.dataset.fid);
      if (!item) return;
      if (!state.selected.has(String(item.fid))) {
        clearSelection();
        setSelected(item.fid, true);
      }
      var sel = selectedItems();
      var multi = sel.length > 1;
      var hasDirInSel = sel.some(function (x) { return !!x.dir; });
      var entries = [];
      if (!multi && item.dir && state.settings.favoriteFolders) entries.push({ label: '固定到常用文件夹', icon: 'folder-open', run: function () { openTools(item); } });
      if (!multi && !previewKey(item) && previewType(item) && API.has('settings', 'set') &&
          !(previewType(item) === 'imagePreview' && item.size > 16 * 1024 * 1024)) {
        entries.push({ label: '开启' + previewOffers[previewType(item)][0] + '…', icon: 'preview', run: function () { openItem(item, 'manual'); } });
      }
      if (!multi && previewKey(item)) entries.push({ label: previewLabel(item), icon: 'preview', run: function () { openItem(item); } });
      if (!multi && item.dir) entries.push({ label: '打开', icon: 'folder-open', run: function () { openItem(item); } });
      if (!multi && isArchiveItem(item) && API.has('archive', 'preview')) {
        entries.push({ label: '云解压 / 浏览内容…', icon: 'file-archive', run: function () { openArchiveModal(item); } });
      }
      if (!multi && state.settings.docConvert && !item.dir && /\.(pdf|docx?|xlsx?|pptx?)$/i.test(item.name || '')) {
        entries.push({ label: '云端格式转换…', icon: 'file-doc', run: function () { openTools({ tab: 'docConvert', item: item }); } });
      }
      if (state.settings.myShares && sel.length) {
        entries.push({ label: multi ? ('为这 ' + sel.length + ' 项创建分享…') : '创建分享链接…', icon: 'link', run: function () { openTools({ tab: 'myShares', createItems: sel }); } });
      }
      if (state.settings.favoriteFolders && sel.length) {
        entries.push({
          label: '加入云端星标',
          icon: 'check',
          run: function () {
            var writeAccount = state.account;
            if (!ensureLoggedInForWrite('星标')) return;
            API.fs.library({
              action: 'star',
              fids: sel.map(function (x) { return String(x.fid); }),
              _expectedSessionGeneration: writeAccount && writeAccount.sessionGeneration
            })
              .then(function (res) {
                if (!sameAccountSession(writeAccount)) return;
                if (isPartialBatchResult(res)) {
                  toast('warn', describePartialBatch('加入云端星标', res, sel.length));
                } else {
                  toast('ok', '已加入云端星标');
                }
              })
              .catch(function (err) {
                if (!sameAccountSession(writeAccount)) return;
                reportError(err, '星标失败');
              });
          }
        });
      }
      if (state.settings.privacySpace && sel.length && API.has('secret', 'move')) {
        entries.push({
          label: '移入隐私空间',
          icon: 'lock',
          run: async function () {
            var writeAccount = state.account;
            var originFid = state.fid;
            var fids = sel.map(function (x) { return String(x.fid); });
            if (!ensureLoggedInForWrite('移入隐私空间')) return;
            if (!await confirmDialog({ title: '移入隐私空间', message: '将选中的 ' + sel.length + ' 个项目移入隐私空间？移入后可在「工具 → 隐私空间」解锁查看。', confirmText: '移入' })) return;
            if (!sameAccountSession(writeAccount)) return;
            try {
              var res = await API.secret.move({
                _expectedSessionGeneration: writeAccount.sessionGeneration,
                fids: fids,
                direction: 'in'
              });
              if (!sameAccountSession(writeAccount)) return;
              invalidateDirCache(originFid);
              var partial = isPartialBatchResult(res);
              var effectiveFids = partial
                ? (Array.isArray(res.succeededIds) ? res.succeededIds.map(String) : [])
                : fids;
              if (partial) {
                toast('warn', describePartialBatch('移入隐私空间', res, fids.length));
              } else {
                clearSelection();
                toast('ok', res && res.done ? '已移入隐私空间' : '已提交移入隐私空间任务');
              }
              if (state.mode === 'browse' && String(originFid) === String(state.fid) && effectiveFids.length) {
                removeItemsLocally(effectiveFids);
              }
              await awaitTask(res, '移入隐私空间', originFid, undefined, { removedFids: effectiveFids, partial: partial });
            } catch (err) {
              if (!sameAccountSession(writeAccount)) return;
              reportError(err, '移入隐私空间失败');
            }
          }
        });
      }
      if (sel.length) {
        var dlLabel = multi
          ? ('下载选中的 ' + sel.length + (hasDirInSel ? ' 项（含文件夹）' : ' 个文件'))
          : (item.dir ? '下载文件夹' : '下载');
        var dlPickLabel = multi
          ? ('下载选中的 ' + sel.length + (hasDirInSel ? ' 项到指定位置…' : ' 个文件到指定位置…'))
          : (item.dir ? '下载文件夹到指定位置…' : '下载到指定位置…');
        entries.push({
          label: dlLabel,
          icon: 'download',
          run: function () { downloadItems(sel); }
        });
        entries.push({
          label: dlPickLabel,
          icon: 'folder-open',
          run: function () { downloadItems(sel, { pickDir: true }); }
        });
      }
      if (!multi && state.mode === 'search' && item.pdirFid) {
        entries.push({
          label: '打开所在目录',
          icon: 'folder',
          run: function () { navigate(item.pdirFid, item.pdirFid === ROOT_FID ? '全部文件' : '上级目录'); }
        });
      }
      if (!multi) {
        entries.push({ label: '重命名', icon: 'rename', run: function () { onRename(item); } });
        entries.push({ label: '复制名称', icon: 'copy', run: function () { copyText(item.name, '文件名'); } });
        entries.push({ label: item.dir ? '查看大小与详情' : '查看详情', icon: 'info', run: function () { state.inspectorFid = String(item.fid); setInspectorOpen(true); } });
      }
      entries.push({ sep: true });
      entries.push({ label: '移动到…', icon: 'move', run: function () { doTransferOp('move', sel); } });
      entries.push({ label: '复制到…', icon: 'copy', run: function () { doTransferOp('copy', sel); } });
      entries.push({ sep: true });
      entries.push({ label: multi ? ('删除这 ' + sel.length + ' 项') : '删除', icon: 'trash', danger: true, run: function () { doRemove(sel, { bulk: multi }); } });
      openCtx(e.clientX, e.clientY, entries);
    });

    el.checkAll.addEventListener('change', async function () {
      if (!el.checkAll.checked) {
        selectAllCanceled = true;
        clearSelection();
        listVersion += 1;
        updateSelectAll();
        return;
      }
      selectAllCanceled = false;
      var seq = listSeq;
      function markVisibleSelected() {
        var curItems = displayItems();
        curItems.forEach(function (i) { state.selected.add(String(i.fid)); });
        rowMap.forEach(function (row) {
          row.classList.add('selected');
          var cb = row._refs ? row._refs.cb : row.querySelector('input[type=checkbox]');
          if (cb) cb.checked = true;
        });
        listVersion += 1;
        updateSelectAll();
      }
      markVisibleSelected();
      // 若当前目录还有未加载分页（例如包含大量小文件），自动分批加载并全量选中
      if (state.hasMore && !state.selectingAll) {
        state.selectingAll = true;
        var maxPages = 100;
        var loadedExtra = 0;
        var failed = false;
        if (state.total > state.items.length || state.hasMore) {
          toast('info', '正在加载目录内全部项目以便完整全选…', 2400);
        }
        try {
          while (state.hasMore && seq === listSeq && !selectAllCanceled && loadedExtra < maxPages && state.items.length < 10000) {
            if (state.loading) {
              await new Promise(function (r) { setTimeout(r, 80); });
              continue;
            }
            var beforeLen = state.items.length;
            var ok = await loadPage({ preserveSelection: true, selectNewItems: true });
            if (seq !== listSeq || selectAllCanceled) break;
            if (!ok) { failed = true; break; }
            loadedExtra += 1;
            markVisibleSelected();
            if (state.items.length <= beforeLen) break;
          }
          if (seq === listSeq && !selectAllCanceled) {
            var visibleCount = visibleSelectedItems().length;
            if (failed) {
              toast('warn', '部分分页加载失败，当前仅选中已加载的 ' + visibleCount + ' 项');
            } else if (state.hasMore) {
              toast('warn', '已选中前 ' + visibleCount + ' 项（目录项目过多，请滚动继续加载）');
            } else if (loadedExtra > 0) {
              toast('ok', '已全选当前目录全部 ' + visibleCount + ' 项');
            }
          }
        } finally {
          state.selectingAll = false;
        }
      }
    });

    // 批量操作条
    el.bulkbar.addEventListener('click', function (e) {
      var b = e.target.closest ? e.target.closest('[data-bulk]') : null;
      if (b) onBulk(b.dataset.bulk);
    });

    // 传输列表（筛选 / 批量 / 单项）
    if (el.transferQuery) el.transferQuery.addEventListener('input', function () { changeTransferFilter(state.transferFilter); });
    if (el.transferFilters) {
      el.transferFilters.addEventListener('click', function (e) {
        var b = e.target.closest ? e.target.closest('.pill') : null;
        if (!b || !b.dataset.tfilter) return;
        changeTransferFilter(b.dataset.tfilter);
      });
    }
    if (el.btnPauseAll) el.btnPauseAll.addEventListener('click', function () { onTransferBatch('pauseAll'); });
    if (el.btnResumeAll) el.btnResumeAll.addEventListener('click', function () { onTransferBatch('resumeAll'); });
    if (el.btnRetryFailed) el.btnRetryFailed.addEventListener('click', function () { onTransferBatch('retryFailed'); });
    el.tlist.addEventListener('click', function (e) {
      var b = e.target.closest ? e.target.closest('.op') : null;
      if (!b) return;
      var row = b.closest('.trow');
      if (row) onTransferAction(row.dataset.id, b.dataset.tact);
    });
    el.btnClearFinished.addEventListener('click', clearFinished);
    el.tlist.addEventListener('change', function (e) {
      if (!e.target.matches('.tselect')) return;
      var id = e.target.closest('.trow').dataset.id;
      _transfersMod.setRowSelected(id, e.target.checked);
      syncTransferSelection(state.transfers.filter(matchTransferFilter));
    });
    if (el.transferSelectAll) el.transferSelectAll.addEventListener('change', function () {
      var select = el.transferSelectAll.checked;
      _transfersMod.setManySelected(state.transfers.filter(matchTransferFilter).filter(canRemoveTransfer), select);
      renderTransfers(true);
    });
    if (el.btnTransferRemove) el.btnTransferRemove.addEventListener('click', removeSelectedTransfers);
    [el.btnTransferPrev, el.btnTransferNext].forEach(function (button, index) {
      if (!button) return;
      button.addEventListener('click', function () {
        _transfersMod.bumpPage(index ? 1 : -1);
        el.tlist.scrollTop = 0;
        renderTransfers(true);
      });
    });

    // 设置
    el.btnPickDir.addEventListener('click', pickDownloadDir);
    el.btnOpenDir.addEventListener('click', async function () {
      if (!state.settings.downloadDir) { toast('warn', '尚未设置下载目录'); return; }
      try { await API.dialog.openPath(state.settings.downloadDir); }
      catch (err) { reportError(err, '打开目录失败'); }
    });
    if (el.setAskDlDir) {
      el.setAskDlDir.addEventListener('click', function (e) {
        var b = e.target.closest ? e.target.closest('.seg') : null;
        if (!b || !b.dataset.askDl) return;
        saveSettings({ askDownloadDir: b.dataset.askDl === 'on' });
      });
    }
    if (el.setAllowHttp) {
      el.setAllowHttp.addEventListener('click', function (e) {
        var b = e.target.closest ? e.target.closest('.seg') : null;
        if (!b || !b.dataset.allowHttp) return;
        saveSettings({ allowHttpTransfer: b.dataset.allowHttp === 'on' });
      });
    }
    el.upConc.addEventListener('input', updatePerfWarning);
    el.upConc.addEventListener('change', function () {
      var v = clampInt(el.upConc.value, SETTING_LIMITS.uploadConcurrency.min, SETTING_LIMITS.uploadConcurrency.max, SETTING_LIMITS.uploadConcurrency.dflt);
      el.upConc.value = v;
      updatePerfWarning();
      saveSettings({ uploadConcurrency: v });
    });
    if (el.upPart) {
      el.upPart.addEventListener('input', updatePerfWarning);
      el.upPart.addEventListener('change', function () {
        var v = clampInt(el.upPart.value, SETTING_LIMITS.uploadPartConcurrency.min, SETTING_LIMITS.uploadPartConcurrency.max, SETTING_LIMITS.uploadPartConcurrency.dflt);
        el.upPart.value = v;
        updatePerfWarning();
        saveSettings({ uploadPartConcurrency: v });
      });
    }
    el.downConc.addEventListener('input', updatePerfWarning);
    el.downConc.addEventListener('change', function () {
      var v = clampInt(el.downConc.value, SETTING_LIMITS.downloadConcurrency.min, SETTING_LIMITS.downloadConcurrency.max, SETTING_LIMITS.downloadConcurrency.dflt);
      el.downConc.value = v;
      updatePerfWarning();
      saveSettings({ downloadConcurrency: v });
    });
    if (el.downParallel) {
      el.downParallel.addEventListener('input', updatePerfWarning);
      el.downParallel.addEventListener('change', function () {
        var v = clampInt(el.downParallel.value, SETTING_LIMITS.downloadParallel.min, SETTING_LIMITS.downloadParallel.max, SETTING_LIMITS.downloadParallel.dflt);
        el.downParallel.value = v;
        updatePerfWarning();
        saveSettings({ downloadParallel: v });
      });
    }
    if (el.metadataTimeout) el.metadataTimeout.addEventListener('change', function () {
      var v = clampInt(el.metadataTimeout.value, SETTING_LIMITS.backgroundMetadataTimeoutSeconds.min, SETTING_LIMITS.backgroundMetadataTimeoutSeconds.max, SETTING_LIMITS.backgroundMetadataTimeoutSeconds.dflt);
      el.metadataTimeout.value = v;
      saveSettings({ backgroundMetadataTimeoutSeconds: v });
    });
    if (el.downStrategy) el.downStrategy.addEventListener('change', function () {
      saveSettings({ downloadStrategy: el.downStrategy.value });
    });
    if (el.downChannel) el.downChannel.addEventListener('change', function () { selectDownloadChannel(el.downChannel.value); });
    if (el.btnSwitchStandard) el.btnSwitchStandard.addEventListener('click', function () { selectDownloadChannel('standard'); });
    if (el.btnOpenFastFeature) el.btnOpenFastFeature.addEventListener('click', function () {
      setView('features');
      moduleFilter = 'all';
      var searchEl = $('module-search');
      if (searchEl) searchEl.value = '快传';
      renderModulePanel();
      var fastSwitch = $('set-fast-self');
      if (fastSwitch && !fastSwitch.disabled) fastSwitch.focus();
    });
    if (el.btnDismissFastTip) el.btnDismissFastTip.addEventListener('click', function () {
      try { localStorage.setItem(FAST_TIP_DISMISSED_KEY, '1'); } catch (_) {}
      renderFastChannelBanner();
    });
    if (el.btnQrLogin2) el.btnQrLogin2.addEventListener('click', doQrLogin);
    if (el.setHubOptIn) {
      el.setHubOptIn.addEventListener('click', function (e) {
        var b = e.target.closest ? e.target.closest('.seg') : null;
        if (!b || b.disabled || !b.dataset.hubOptin) return;
        setHubOptIn(b.dataset.hubOptin === 'on');
      });
    }
    var channel = $('hub-update-channel');
    if (channel) channel.addEventListener('change', async function () {
      var selected = channel.value;
      var pendingCheck = currentHubCheck();
      if (pendingCheck) await pendingCheck;
      if (!await saveSettings({ updateChannel: selected })) return;
      state.hub.latest = null;
      state.hub.downloadedPath = '';
      state.hub.downloadedVersion = '';
      clearBanner('hub-update');
      renderHubUpdateResult(null);
      if (state.settings.serverOptIn) await checkHubUpdate({ silent: false });
    });
    var targeted = $('hub-ann-targeting');
    if (targeted) targeted.addEventListener('change', async function () {
      if (!await saveSettings({ announcementTargeting: targeted.checked })) return;
      await initHubOnBoot();
    });
    var openProfile = $('btn-profile-open');
    if (openProfile) openProfile.addEventListener('click', function () {
      var activePath = profileLocation && (profileLocation.active || profileLocation.path);
      if (activePath) API.dialog.openPath(activePath).catch(function (err) { reportError(err, '打开资料目录失败'); });
    });
    var pickProfile = $('btn-profile-pick');
    if (pickProfile) pickProfile.addEventListener('click', function () { changeProfileLocation(false); });
    var enterProfile = $('btn-profile-enter');
    if (enterProfile) enterProfile.addEventListener('click', async function () {
      var path = await promptDialog({ title: '资料目录路径', message: '输入一个现有空目录的绝对路径。', confirmText: '安排迁移' });
      if (path) await changeProfileLocation(false, path);
    });
    var cancelProfile = $('btn-profile-cancel');
    if (cancelProfile) cancelProfile.addEventListener('click', function () { changeProfileLocation(true); });
    if (el.btnHubCheck) el.btnHubCheck.addEventListener('click', function () { checkHubUpdate({ silent: false }); });
    if (el.btnHubLogs) el.btnHubLogs.addEventListener('click', openHubLogPreviewModal);
    if (el.btnHubDownload) el.btnHubDownload.addEventListener('click', function () { downloadHubUpdate(false); });
    if (el.btnHubUpdateAll) el.btnHubUpdateAll.addEventListener('click', function () { downloadHubUpdate(true); });
    if (el.btnHubOpenPkg) el.btnHubOpenPkg.addEventListener('click', function () {
      installHubUpdate(canInstallHubUpdate(state.hub.latest), !!state.hub.downloadedManaged);
    });
    if (el.btnHubReveal) {
      el.btnHubReveal.addEventListener('click', function () {
        if (!state.hub.downloadedPath) return;
        API.dialog.showInFolder(state.hub.downloadedPath).catch(function (err) { reportError(err, '定位安装包失败'); });
      });
    }
    if (el.btnHubGithub) el.btnHubGithub.addEventListener('click', openCurrentRelease);
    if (el.fbBtnEnable) el.fbBtnEnable.addEventListener('click', function () { setHubOptIn(true); });
    if (el.fbBtnPreview) el.fbBtnPreview.addEventListener('click', openHubLogPreviewModal);
    if (el.fbBtnSubmit) el.fbBtnSubmit.addEventListener('click', submitFeedbackForm);
    if (el.fbBtnRefreshHistory) el.fbBtnRefreshHistory.addEventListener('click', function () { loadMyFeedback({ silent: false }); });
    el.themeSeg.addEventListener('click', function (e) {
      var b = e.target.closest ? e.target.closest('.seg') : null;
      if (!b) return;
      saveSettings({ theme: b.dataset.theme });
    });
    Array.prototype.forEach.call(el.nav.querySelectorAll('.nav-item'), function (button) {
      var label = button.querySelector('span');
      if (label) {
        button.setAttribute('aria-label', label.textContent);
        button.title = label.textContent;
      }
    });
    var featureButton = $('btn-manage-features');
    if (featureButton) featureButton.addEventListener('click', focusFeatures);
    initModulePanel();
    el.featureWelcome.addEventListener('click', function (event) {
      var button = event.target.closest('[data-feature-welcome]');
      if (button) applyFeaturePreset(button.dataset.featureWelcome);
    });
    if (el.btnCopyQq) {
      el.btnCopyQq.addEventListener('click', function () {
        copyText('1054152586', 'QQ 群号（1054152586）');
      });
    }
    el.btnVerify.addEventListener('click', async function () {
      try {
        var s = await API.auth.verify();
        applyAccount(s);
        if (s && s.expired) toast('warn', '登录状态已失效');
        else if (s && s.loggedIn) toast('ok', '登录状态有效');
        else toast('warn', '当前未登录，请先登录');
      } catch (err) { reportError(err, '校验登录状态失败'); }
    });
    el.btnLogin2.textContent = isWebRuntime() ? 'Cookie 登录' : '网页 / 短信登录';
    el.btnLogin2.addEventListener('click', function () { doLogin(); });
    el.btnLogout2.addEventListener('click', doLogout);
    if (el.btnOpenTutorial) el.btnOpenTutorial.addEventListener('click', function () { showOnboardingTutorial({ manual: true }); });
    var btnLinuxWizard = $('btn-linux-wizard');
    if (btnLinuxWizard) btnLinuxWizard.addEventListener('click', function () { openLinuxGuideWizard(); });
    el.btnEnvCheck.addEventListener('click', function () { location.reload(); });

    // 全局点击 & 鼠标侧键（后退 / 前进）
    document.addEventListener('click', function (e) {
      if (e.target && e.target.closest && e.target.closest('.toasts')) return;
      if (!el.ctx.hidden && (!e.target.closest || !e.target.closest('.ctxmenu'))) closeCtx();
      if (el.crumbMenu && !el.crumbMenu.hidden && (!e.target.closest || (!e.target.closest('#crumb-menu') && !e.target.closest('.crumb-ellipsis')))) {
        closeCrumbMenu();
      }
    });
    window.addEventListener('mouseup', function (e) {
      if (state.view !== 'files' || hasActiveOverlay()) return;
      if (e.button === 3) { e.preventDefault(); goBack(); }
      else if (e.button === 4) { e.preventDefault(); goForward(); }
    });
    window.addEventListener('online', function () {
      refreshGates = Object.create(null);
      _inspectorMod.resetDetailFailures();
      // Only transient failures become eligible again. Keep valid sizes and
      // permanent per-folder errors cached. Let the visible rows drive requests.
      dirDetailCache.forEach(function (entry) {
        if (entry.failed && entry.retryOnReconnect) entry.ts = 0;
      });
      if (needsLoginState()) return;
      if (document.hidden) { pendingFilesRefresh = true; return; }
      if (state.view === 'files') { lastRenderKey = ''; scheduleRows(); }
      silentRefreshFiles();
      silentRefreshAccountAndQuota({ withAccount: true });
    });
    window.addEventListener('resize', function () { closeCtx(); closeCrumbMenu(); updateCrumbScrollBtns(); });
    window.addEventListener('blur', function () { closeCtx(); closeCrumbMenu(); });
    document.addEventListener('visibilitychange', function () {
      if (document.hidden) {
        stopAutoRefreshLoop(true);
        _inspectorMod.clearDirPrefetchQueue();
        flushPendingTelemetry(60 * 1000);
        return;
      }
      startAutoRefreshLoop();
      if (state.view === 'files') { lastRenderKey = ''; scheduleRows(); }
      if (pendingFilesRefresh) {
        if (!state.items.length && !needsLoginState() && !state.loading) {
          pendingFilesRefresh = false;
          reloadCurrent();
        } else {
          silentRefreshFiles();
        }
      }
      if (uploadQuotaDue || Date.now() - lastQuotaAttemptAt >= QUOTA_REFRESH_MS) {
        silentRefreshAccountAndQuota({ force: true });
      }
      if (hubPollTimer) pollHubInBackground();
    });

    // 全局未捕获异常自动记录到脱敏诊断缓冲（含脚本基名与行号，不含本机路径或文件名），便于定位程序本身的问题
    window.addEventListener('error', function (ev) {
      var msg = (ev && ev.message) ? String(ev.message) : 'window error';
      // Chromium/WebView2 良性 ResizeObserver 帧末通知，不属于运行错误
      if (/^ResizeObserver loop/i.test(msg)) return;
      var src = ev && ev.filename ? String(ev.filename).split(/[\\/]/).pop().split('?')[0] : '';
      var loc = src ? (src + ':' + (ev.lineno || 0) + ':' + (ev.colno || 0)) : '';
      recordDiag('error', 'window', 'JS_ERROR', loc ? (msg + ' @ ' + loc) : msg, {
        meta: { view: state.view, loc: loc || undefined }
      });
    });
    window.addEventListener('unhandledrejection', function (ev) {
      var r = ev && ev.reason;
      var msg = r && r.message ? String(r.message) : String(r || 'unhandled rejection');
      var topFrame = '';
      if (r && typeof r.stack === 'string') {
        var m = r.stack.match(/([A-Za-z0-9_.-]+\.js:\d+:\d+)/);
        if (m) topFrame = m[1];
      }
      recordDiag('error', 'window', (r && r.code) ? String(r.code) : 'UNHANDLED_REJECTION', topFrame ? (msg + ' @ ' + topFrame) : msg, {
        httpStatus: r && r.httpStatus ? r.httpStatus : undefined,
        bizCode: r && r.bizCode !== undefined ? r.bizCode : undefined,
        meta: { view: state.view, frame: topFrame || undefined }
      });
    });

    // 轻量主线程卡顿监控：仅在前台且窗口获焦时记录 >= 2.5s 的真实主线程阻塞（过滤后台/失焦定时节流与系统休眠唤醒）
    (function startStallMonitor() {
      var hasFocusFn = typeof document.hasFocus === 'function';
      var lastWall = Date.now();
      var lastMono = (typeof performance !== 'undefined' && typeof performance.now === 'function') ? performance.now() : lastWall;
      var wasInactive = !!document.hidden || (hasFocusFn && !document.hasFocus());
      function resetStallBaseline() {
        lastWall = Date.now();
        lastMono = (typeof performance !== 'undefined' && typeof performance.now === 'function') ? performance.now() : lastWall;
        wasInactive = !!document.hidden || (hasFocusFn && !document.hasFocus());
      }
      document.addEventListener('visibilitychange', resetStallBaseline);
      window.addEventListener('focus', resetStallBaseline);
      window.addEventListener('blur', resetStallBaseline);
      var timer = setInterval(function () {
        var nowWall = Date.now();
        var nowMono = (typeof performance !== 'undefined' && typeof performance.now === 'function') ? performance.now() : nowWall;
        var wallDelta = nowWall - lastWall;
        var monoDelta = nowMono - lastMono;
        lastWall = nowWall;
        lastMono = nowMono;
        var inactive = !!document.hidden || (hasFocusFn && !document.hasFocus());
        if (inactive || wasInactive) {
          wasInactive = inactive;
          return;
        }
        // OS sleep / clock jump causes wall clock to diverge from monotonic clock.
        if (Math.abs(wallDelta - monoDelta) > 1500) return;
        var drift = Math.round(monoDelta - 2000);
        if (drift >= 2500 && drift < 120000) {
          recordDiag('warn', 'ui_perf', 'MAIN_THREAD_STALL', 'renderer main thread stalled ' + drift + 'ms', {
            durationMs: drift,
            meta: { view: state.view, rows: rowMap.size, transfers: (state.transfers || []).length }
          });
        }
      }, 2000);
      unsubs.push(function () {
        clearInterval(timer);
        document.removeEventListener('visibilitychange', resetStallBaseline);
        window.removeEventListener('focus', resetStallBaseline);
        window.removeEventListener('blur', resetStallBaseline);
      });
    })();

    // 完整桌面端快捷键工作流（严格守卫模态框与输入框）
    document.addEventListener('keydown', function (e) {
      var tag = (e.target && e.target.tagName) || '';
      var inputType = tag === 'INPUT' ? String(e.target.type || 'text').toLowerCase() : '';
      var nonTypingInput = inputType === 'checkbox' || inputType === 'radio' || inputType === 'button' || inputType === 'submit' || inputType === 'reset' || inputType === 'range' || inputType === 'color' || inputType === 'file';
      var typing = (tag === 'INPUT' && !nonTypingInput) || tag === 'TEXTAREA' || tag === 'SELECT' || (e.target && e.target.isContentEditable);
      if (hasActiveOverlay()) return;
      var activeMenu = (!el.ctx.hidden) ? el.ctx : ((el.crumbMenu && !el.crumbMenu.hidden) ? el.crumbMenu : null);
      if (activeMenu) {
        if (e.key === 'Escape') {
          e.preventDefault();
          closeCtx();
          closeCrumbMenu();
          return;
        }
        var menuItems = Array.prototype.slice.call(activeMenu.querySelectorAll('.ctx-item:not([disabled])'));
        if (menuItems.length && (e.key === 'ArrowDown' || e.key === 'ArrowUp' || e.key === 'Home' || e.key === 'End' || e.key === 'Tab')) {
          e.preventDefault();
          var curIdx = menuItems.indexOf(document.activeElement);
          var nextIdx = 0;
          if (e.key === 'Home') nextIdx = 0;
          else if (e.key === 'End') nextIdx = menuItems.length - 1;
          else if (e.key === 'ArrowDown' || (e.key === 'Tab' && !e.shiftKey)) nextIdx = curIdx < 0 ? 0 : (curIdx + 1) % menuItems.length;
          else nextIdx = curIdx <= 0 ? menuItems.length - 1 : curIdx - 1;
          menuItems[nextIdx].focus();
          return;
        }
        if ((e.key === 'Enter' || e.key === ' ') && activeMenu.contains(document.activeElement)) {
          return;
        }
        closeCtx();
        closeCrumbMenu();
      }

      if (e.key === 'Escape' && !typing) {
        if (!el.ctx.hidden) { closeCtx(); return; }
        if (el.crumbMenu && !el.crumbMenu.hidden) { closeCrumbMenu(); return; }
        if (state.view === 'files') {
          if (state.selected.size) { clearSelection(); return; }
          if (state.mode === 'search') { leaveSearch(); return; }
        } else if (state.view === 'recycle' && state.recycle.selected.size) {
          state.recycle.selected.clear();
          renderRecycle();
          return;
        } else if (state.view === 'transfers' && _transfersMod.hasSelection()) {
          _transfersMod.clearSelection();
          renderTransfers(true);
          return;
        }
      }

      if ((e.ctrlKey || e.metaKey) && (e.key === 'f' || e.key === 'F')) {
        if (state.view === 'features') {
          e.preventDefault();
          $('module-search').focus();
          $('module-search').select();
          return;
        }
        if (state.view === 'files' && el.searchInput) {
          e.preventDefault();
          el.searchInput.focus();
          if (typeof el.searchInput.select === 'function') el.searchInput.select();
          return;
        }
      }
      if ((e.ctrlKey || e.metaKey) && !e.shiftKey && (e.key === 'i' || e.key === 'I')) {
        if (state.view === 'files' && !typing) {
          e.preventDefault();
          setInspectorOpen(!state.inspectorOpen);
          return;
        }
      }
      if ((e.ctrlKey || e.metaKey) && e.shiftKey && (e.key === 'n' || e.key === 'N')) {
        if (state.view === 'files' && !typing && state.mode !== 'search') {
          e.preventDefault();
          onMkdirClick();
          return;
        }
      }
      if ((e.ctrlKey || e.metaKey) && e.shiftKey && (e.key === 'v' || e.key === 'V')) {
        if (!typing) {
          e.preventDefault();
          if (state.settings.shareLinksEnabled) openShareImportModal();
          return;
        }
      }

      if (typing || e.isComposing) return;
      if (e.key === 'F5' || ((e.ctrlKey || e.metaKey) && (e.key === 'r' || e.key === 'R'))) {
        if (state.view === 'files') { e.preventDefault(); reloadCurrent(); return; }
        if (state.view === 'recycle') { e.preventDefault(); loadRecycle({ reset: true }); return; }
        if (state.view === 'transfers') { e.preventDefault(); refreshTransfers(); return; }
      }
      if (state.view !== 'files') return;
      if (!e.ctrlKey && !e.metaKey && !e.altKey && e.key === '/' && el.searchInput) {
        e.preventDefault();
        el.searchInput.focus();
        el.searchInput.select();
        return;
      }

      if ((e.altKey || e.metaKey) && e.key === 'ArrowUp') {
        e.preventDefault();
        goUp();
        return;
      }
      if ((e.altKey && e.key === 'ArrowLeft') || (e.metaKey && e.key === '[')) {
        e.preventDefault();
        goBack();
        return;
      }
      if ((e.altKey && e.key === 'ArrowRight') || (e.metaKey && e.key === ']')) {
        e.preventDefault();
        goForward();
        return;
      }
      if (e.key === 'Backspace' && !e.ctrlKey && !e.metaKey && !e.altKey) {
        e.preventDefault();
        goUp();
        return;
      }
      if ((e.ctrlKey || e.metaKey) && (e.key === 'a' || e.key === 'A')) {
        e.preventDefault();
        el.checkAll.checked = true;
        el.checkAll.dispatchEvent(new Event('change'));
        return;
      }
      if (e.key === 'F2' && state.selected.size === 1) {
        var one = selectedItems()[0];
        if (one) { e.preventDefault(); onRename(one); }
        return;
      }
      if (e.key === 'Delete' || (e.metaKey && e.key === 'Backspace')) {
        if (state.selected.size) {
          e.preventDefault();
          doRemove(selectedItems(), { bulk: state.selected.size > 1 });
        }
        return;
      }
      if (state.viewMode === 'grid' && (e.key === 'ArrowLeft' || e.key === 'ArrowRight')) {
        e.preventDefault();
        moveKeyboardFocus(state.focusIndex < 0 ? 0 : state.focusIndex + (e.key === 'ArrowLeft' ? -1 : 1), e.shiftKey);
        return;
      }
      if (e.key === 'ArrowDown') {
        e.preventDefault();
        moveKeyboardFocus(state.focusIndex < 0 ? 0 : state.focusIndex + (state.viewMode === 'grid' ? gridMetrics().cols : 1), e.shiftKey);
        return;
      }
      if (e.key === 'ArrowUp') {
        e.preventDefault();
        moveKeyboardFocus(state.focusIndex < 0 ? 0 : state.focusIndex - (state.viewMode === 'grid' ? gridMetrics().cols : 1), e.shiftKey);
        return;
      }
      if (e.key === 'Home') {
        e.preventDefault();
        moveKeyboardFocus(0, e.shiftKey);
        return;
      }
      if (e.key === 'End') {
        e.preventDefault();
        moveKeyboardFocus(displayItems().length - 1, e.shiftKey);
        return;
      }
      if (e.key === 'Enter' && tag !== 'BUTTON' && state.selected.size === 1) {
        var picked = selectedItems()[0];
        if (picked) { e.preventDefault(); openItem(picked, true); }
      }
    });

    window.addEventListener('beforeunload', function () {
      optionalViews.forEach(function (_, name) { disposeOptional(name); });
      unsubs.forEach(function (f) { try { f(); } catch (e) {} });
      unsubs = [];
      stopAutoRefreshLoop();
      stopHubPollLoop();
    });
  }

  function minInt(v, min, dflt) {
    var n = parseInt(v, 10);
    if (!isFinite(n)) return dflt;
    return Math.max(min, n);
  }

  function clampInt(v, min, max, dflt) {
    var n = parseInt(v, 10);
    if (!isFinite(n)) return dflt;
    return Math.max(min, Math.min(max, n));
  }

  function runRowOp(op, item) {
    if (!item) return;
    if (op === 'preview') return openItem(item);
    if (op === 'unarchive') return openArchiveModal(item);
    if (op === 'download') return downloadItems([item]);
    if (op === 'rename') return onRename(item);
    if (op === 'move') return doTransferOp('move', [item]);
    if (op === 'copy') return doTransferOp('copy', [item]);
    if (op === 'remove') return doRemove([item]);
  }

  function runSearch(keyword, opts) {
    if (!API.injected) { toast('warn', '未注入桥接层，无法搜索'); return; }
    if (needsLoginState()) { toast('warn', '请先登录夸克账号后再搜索'); return; }
    var o = opts || {};
    var kw = String(keyword || '').trim();
    if (!kw) { leaveSearch(); return; }
    if (!o.fromHistory && state.mode !== 'search') {
      state.searchOrigin = { fid: state.fid, crumbs: cloneCrumbs(state.crumbs) };
    }
    state.mode = 'search';
    state.keyword = kw;
    state.category = o.category || '';
    globalScope = !!state.category;
    state.filter = 'all';
    state.selected.clear();
    el.searchClear.hidden = false;
    if (el.searchKbd) el.searchKbd.hidden = true;
    updateFilterPills();
    if (!o.fromHistory) {
      var origin = state.searchOrigin || { fid: state.fid, crumbs: cloneCrumbs(state.crumbs) };
      pushHistoryEntry({ mode: 'search', keyword: kw, category: state.category, originFid: origin.fid, originCrumbs: cloneCrumbs(origin.crumbs) });
    }
    layoutState = null;
    layoutSeq += 1;
    resetList();
    renderCrumbs();
    return loadPage({ reset: true });
  }

  function leaveSearch() {
    if (state.mode !== 'search') return;
    var origin = state.searchOrigin;
    state.searchOrigin = null;
    state.mode = 'browse';
    state.keyword = '';
    state.category = '';
    globalScope = false;
    state.filter = 'all';
    layoutState = null;
    layoutSeq += 1;
    if (origin && origin.fid) {
      state.fid = origin.fid;
      state.crumbs = cloneCrumbs(origin.crumbs && origin.crumbs.length ? origin.crumbs : [{ fid: origin.fid, name: '全部文件' }]);
    }
    el.searchInput.value = '';
    el.searchClear.hidden = true;
    if (el.searchKbd) el.searchKbd.hidden = false;
    updateFilterPills();
    resetList();
    renderCrumbs();
    loadCrumbs(state.fid);
    loadPage({ reset: true });
  }

  /* ================================================================== *
   * 启动
   * ================================================================== */

  function cacheEls() {
    el.banners = $('banners');
    el.nav = $('nav');
    el.navChat = $('nav-chat');
    el.agentCard = $('agent-card');
    el.viewChat = $('view-chat');
    el.featureWelcome = $('feature-welcome');
    syncTopBannerState();
    if (typeof MutationObserver === 'function') {
      var bannerObs = new MutationObserver(syncTopBannerState);
      if (el.banners) bannerObs.observe(el.banners, { childList: true });
      if (el.featureWelcome) bannerObs.observe(el.featureWelcome, { attributes: true, attributeFilter: ['hidden'] });
    }
    el.featurePreset = $('feature-preset');
    el.navFeedback = $('nav-feedback');
    el.feedbackBadge = $('feedback-badge');
    el.transferBadge = $('transfer-badge');
    el.sidebarTransferMini = $('sidebar-transfer-mini');
    el.sidebarTransferText = $('sidebar-transfer-text');
    el.sidebarQuota = $('sidebar-quota');
    el.sidebarQuotaFree = $('sidebar-quota-free');
    el.sidebarQuotaPct = $('sidebar-quota-pct');
    el.sidebarQuotaFill = $('sidebar-quota-fill');
    el.sidebarQuotaText = $('sidebar-quota-text');
    el.sidebarFoot = $('sidebar-foot');
    el.btnQuit = $('btn-quit');
    el.crumbsShell = $('crumbs-shell');
    el.btnCrumbsPrev = $('btn-crumbs-prev');
    el.btnCrumbsNext = $('btn-crumbs-next');
    el.crumbs = $('crumbs');
    el.crumbMenu = $('crumb-menu');
    el.directoryNav = $('directory-nav');
    el.btnBack = $('btn-back');
    el.btnForward = $('btn-forward');
    el.btnUp = $('btn-up');
    el.btnUpLabel = $('btn-up-label');
    el.searchBox = $('search-box');
    el.searchInput = $('search-input');
    el.searchKbd = $('search-kbd');
    el.searchClear = $('search-clear');
    el.btnRefresh = $('btn-refresh');
    el.btnShareImport = $('btn-share-import');
    el.btnMkdir = $('btn-mkdir');
    el.btnUpload = $('btn-upload');
    el.btnUploadDir = $('btn-upload-dir');
    el.account = $('account');
    el.viewFiles = $('view-files');
    el.viewRecycle = $('view-recycle');
    el.navRecycle = $('nav-recycle');
    el.recycleSummary = $('recycle-summary');
    el.btnRecycleRefresh = $('btn-recycle-refresh');
    el.btnRecycleRecover = $('btn-recycle-recover');
    el.btnRecycleRemove = $('btn-recycle-remove');
    el.btnRecycleClear = $('btn-recycle-clear');
    el.recycleCheckAll = $('recycle-check-all');
    el.recycleListwrap = $('recycle-listwrap');
    el.recycleList = $('recycle-list');
    el.recycleFoot = $('recycle-foot');
    el.viewTransfers = $('view-transfers');
    el.viewSettings = $('view-settings');
    el.viewFeatures = $('view-features');
    el.viewFeedback = $('view-feedback');
    el.fileSubbar = $('file-subbar');
    el.filterPills = $('filter-pills');
    el.subbarTransferLive = $('subbar-transfer-live');
    el.stlKind = $('stl-kind');
    el.stlName = $('stl-name');
    el.stlFill = $('stl-fill');
    el.stlMeta = $('stl-meta');
    el.sortSelect = $('sort-select');
    el.viewModeSeg = $('view-mode-seg');
    el.btnInspector = $('btn-inspector');
    el.fileInspector = $('file-inspector');
    el.btnInspectorClose = $('btn-inspector-close');
    el.inspectorBody = $('inspector-body');
    el.fileStatusbar = $('file-statusbar');
    el.statusbarSummary = $('statusbar-summary');
    el.statusbarHint = $('statusbar-hint');
    el.bulkbar = $('bulkbar');
    el.bulkUnarchive = $('bulk-unarchive');
    el.bulkCount = $('bulk-count');
    el.fileCard = $('file-card');
    el.listhead = $('listhead');
    el.checkAll = $('check-all');
    el.listwrap = $('listwrap');
    el.list = $('list');
    el.listfoot = $('listfoot');
    el.tlist = $('tlist');
    el.transferBar = $('transfer-bar');
    el.transferQuery = $('transfer-query');
    el.transferFilters = $('transfer-filters');
    el.transferSpeedStrip = $('transfer-speed-strip');
    el.transferSpeedText = $('transfer-speed-text');
    el.btnPauseAll = $('btn-pause-all');
    el.btnResumeAll = $('btn-resume-all');
    el.btnRetryFailed = $('btn-retry-failed');
    el.transfersSummary = $('transfers-summary');
    el.btnClearFinished = $('btn-clear-finished');
    el.transferSelection = $('transfer-selection');
    el.transferSelectAll = $('transfer-select-all');
    el.btnTransferRemove = $('btn-transfer-remove');
    el.transferPages = $('transfer-pages');
    el.transferPageNumber = $('transfer-page-number');
    el.btnTransferPrev = $('btn-transfer-prev');
    el.btnTransferNext = $('btn-transfer-next');
    el.dlDir = $('set-download-dir');
    el.setAskDlDir = $('set-ask-dl-dir');
    el.upConc = $('set-up-conc');
    el.downConc = $('set-down-conc');
    el.upPart = $('set-up-part');
    el.downParallel = $('set-down-parallel');
    el.metadataTimeout = $('set-metadata-timeout');
    el.setAllowHttp = $('set-allow-http');
    el.downStrategy = $('set-down-strategy');
    el.downChannel = $('set-down-channel');
    el.transferFastBanner = $('transfer-fast-banner');
    el.transferFastBannerBadge = $('transfer-fast-banner-badge');
    el.transferFastBannerText = $('transfer-fast-banner-text');
    el.btnSwitchStandard = $('btn-switch-standard');
    el.btnOpenFastFeature = $('btn-open-fast-feature');
    el.btnDismissFastTip = $('btn-dismiss-fast-tip');
    el.btnQrLogin2 = $('btn-qr-login-2');
    el.setPerfWarn = $('set-perf-warn');
    el.setPerfWarnText = $('set-perf-warn-text');
    el.themeSeg = $('set-theme');
    el.btnCopyQq = $('btn-copy-qq');
    el.aiBetaHint = $('ai-beta-hint');
    // 作者服务器与反馈
    el.hubCard = $('hub-card');
    el.hubStatusBadge = $('hub-status-badge');
    el.hubConsentNote = $('hub-consent-note');
    el.hubCryptoText = $('hub-crypto-text');
    el.setHubOptIn = $('set-hub-optin');
    el.hubUpdateSummary = $('hub-update-summary');
    el.btnHubCheck = $('btn-hub-check');
    el.btnHubLogs = $('btn-hub-logs');
    el.hubUpdatePanel = $('hub-update-panel');
    el.hubUpdateTitle = $('hub-update-title');
    el.hubUpdateMeta = $('hub-update-meta');
    el.hubUpdateNotice = $('hub-update-notice');
    el.hubUpdateChangelog = $('hub-update-changelog');
    el.btnHubUpdateAll = $('btn-hub-update-all');
    el.btnHubDownload = $('btn-hub-download');
    el.btnHubOpenPkg = $('btn-hub-open-pkg');
    el.btnHubReveal = $('btn-hub-reveal');
    el.btnHubGithub = $('btn-hub-github');
    el.hubUpdateFallbackHint = $('hub-update-fallback-hint');
    el.hubDlProgress = $('hub-dl-progress');
    el.hubDlFill = $('hub-dl-fill');
    el.hubDlLabel = $('hub-dl-label');
    el.fbGateCard = $('fb-gate-card');
    el.fbBtnEnable = $('fb-btn-enable');
    el.fbCard = $('fb-card');
    el.fbCategory = $('fb-category');
    el.fbContact = $('fb-contact');
    el.fbMessage = $('fb-message');
    el.fbIncludeLogs = $('fb-include-logs');
    el.fbBtnPreview = $('fb-btn-preview');
    el.fbBtnSubmit = $('fb-btn-submit');
    el.fbStatus = $('fb-status');
    el.fbHistoryCard = $('fb-history-card');
    el.fbHistorySummary = $('fb-history-summary');
    el.fbBtnRefreshHistory = $('fb-btn-refresh-history');
    el.fbHistoryList = $('fb-history-list');
    el.appVersionText = $('app-version-text');
    el.btnPickDir = $('btn-pick-dir');
    el.btnOpenDir = $('btn-open-dir');
    el.btnVerify = $('btn-verify');
    el.btnLogin2 = $('btn-login-2');
    el.btnLogout2 = $('btn-logout-2');
    el.envHint = $('set-env');
    el.btnOpenTutorial = $('btn-open-tutorial');
    el.btnEnvCheck = $('btn-env-check');
    el.setAccountHint = $('set-account-hint');
    el.dropmask = $('dropmask');
    el.dropSub = $('dropmask-sub');
    el.toasts = $('toasts');
    el.overlayRoot = $('overlay-root');
    el.ctx = $('ctxmenu');
    // Agent 接入面板

  }

  function subscribeChannels() {
    unsubs.push(API.auth.onChange(function (s) {
      var previous = state.account;
      applyAccount(s);
      if (s && s.loggedIn && !s.expired && (!previous || previous.expired || !sameAccountSession(previous))) {
        if (state.view === 'files') reloadCurrent();
        else pendingFilesRefresh = true;
        if (state.view === 'recycle') loadRecycle({ reset: true });
      }
    }));
    if (API.app && typeof API.app.onOpenView === 'function') {
      unsubs.push(API.app.onOpenView(function (payload) {
        var view = payload && payload.view ? String(payload.view) : 'files';
        if (view === 'transfers' || view === 'files' || view === 'features' || view === 'settings') setView(view);
        if (payload && payload.fid) navigate(String(payload.fid), '');
      }));
    }
    if (API.app && typeof API.app.onSettingsSync === 'function') {
      unsubs.push(API.app.onSettingsSync(function (saved) {
        acceptSettings(saved);
      }));
    }
    if (API.app && typeof API.app.onFullscreenChange === 'function') {
      unsubs.push(API.app.onFullscreenChange(function (isFull) {
        document.documentElement.dataset.fullscreen = isFull ? '1' : '0';
      }));
    }

    unsubs.push(API.transfer.onUpdate(function (tasks) {
      if (!Array.isArray(tasks)) return;
      _transfersMod.acceptExternalPush(tasks);
    }));
    if (API.has('transfer', 'onRevision')) {
      var pendingHiddenTransferSync = false;
      var bgSyncTimer = null;
      var lastBgSyncAt = 0;
      function flushRevisionSync() {
        if (bgSyncTimer) { clearTimeout(bgSyncTimer); bgSyncTimer = null; }
        lastBgSyncAt = Date.now();
        pendingHiddenTransferSync = false;
        refreshTransfers();
      }
      function onVisibleTransferSync() {
        if (!document.hidden && pendingHiddenTransferSync) flushRevisionSync();
      }
      document.addEventListener('visibilitychange', onVisibleTransferSync);
      unsubs.push(function () {
        document.removeEventListener('visibilitychange', onVisibleTransferSync);
        if (bgSyncTimer) { clearTimeout(bgSyncTimer); bgSyncTimer = null; }
      });
      unsubs.push(API.transfer.onRevision(function (revision) {
        if (_transfersMod.isSameRevision(revision)) return;
        if (document.hidden) {
          pendingHiddenTransferSync = true;
          return;
        }
        if (state.view === 'transfers') {
          flushRevisionSync();
          return;
        }
        var wait = 1000 - (Date.now() - lastBgSyncAt);
        if (wait <= 0) {
          flushRevisionSync();
        } else if (!bgSyncTimer) {
          bgSyncTimer = setTimeout(flushRevisionSync, wait);
        }
      }));
    }
    if (API.has('transfer', 'onAccessReset')) {
      unsubs.push(API.transfer.onAccessReset(resetTransferView));
    }

    unsubs.push(API.onToast(function (payload) {
      if (!payload || typeof payload !== 'object') return;
      var level = (payload.level === 'warn' || payload.level === 'error' || payload.level === 'ok') ? payload.level : 'info';
      if (payload.message) toast(level, payload.message);
    }));

    unsubs.push(API.onNeedLogin(function () { showExpiredBanner(); }));
  }

  async function boot() {
    var bootStartedAt = performance.now();
    cacheEls();
    // 优先应用本地缓存主题，避免深色模式首帧白屏闪烁
    try {
      if (typeof localStorage !== 'undefined') {
        var cachedTheme = localStorage.getItem('qk-theme');
        if (cachedTheme === 'dark' || cachedTheme === 'light') {
          state.settings.theme = cachedTheme;
          applyTheme(cachedTheme);
        }
      }
    } catch (_) {}
    var isMac = typeof navigator !== 'undefined' && /Mac|iPhone|iPad/i.test(navigator.platform || '');
    if (el.searchKbd) el.searchKbd.textContent = isMac ? '⌘F' : 'Ctrl+F';
    if (el.statusbarHint) {
      el.statusbarHint.textContent = isMac
        ? 'Alt+↑ 上一级 · Backspace 返回 · ⌘F 搜索 · F2 重命名'
        : 'Alt+↑ 上一级 · Backspace 返回 · Ctrl+F 搜索 · F2 重命名';
    }
    if (el.btnQuit) {
      el.btnQuit.hidden = !API.has('app', 'quit');
      el.btnQuit.addEventListener('click', async function () {
        try { await API.app.quit(); }
        catch (err) { reportError(err, '退出客户端失败'); }
      });
    }
    bindEvents();
    setupDragDrop();
    if (typeof API.dialog.onDragEnter === 'function') {
      unsubs.push(API.dialog.onDragEnter(function () { showDropMask(); }));
    }
    if (typeof API.dialog.onDragLeave === 'function') {
      unsubs.push(API.dialog.onDragLeave(function () { el.dropmask.hidden = true; }));
    }
    unsubs.push(API.dialog.onFilesDropped(function (paths, meta) {
      el.dropmask.hidden = true;
      var hasCapturedTarget = meta && meta.targetFid != null;
      if (!hasCapturedTarget) {
        if (hasActiveOverlay() || state.view !== 'files') discardStagedUpload(paths);
        if (hasActiveOverlay()) {
          toast('info', '请先关闭当前弹窗再拖拽上传');
          return;
        }
        if (state.view !== 'files') {
          toast('warn', '请先切换到「全部文件」再拖拽上传');
          setView('files');
          return;
        }
      }
      doUploadPaths(paths, {
        targetGeneration: meta && meta.targetGeneration,
        targetFid: meta && meta.targetFid,
        targetName: meta && meta.targetName
      }).catch(function (err) { reportError(err, '拖拽上传失败'); });
    }));

    var info = API.bridgeInfo();
    el.envHint.textContent = info.text;
    el.sidebarFoot.textContent = API.isMock ? '开发假数据模式' : (API.injected ? '' : '未连接后端');
    renderAppVersion();

    if (!API.injected) {
      showNoBridgeBanner(info);
      applyAiBeta(false);
      renderCrumbs();
      renderEmpty('未注入桥接层，无法读取文件列表', true);
      el.checkAll.disabled = true;
      setTopbarForView();
      renderAccount();
      renderTransfers(true);
      renderSettings();
      renderStatusBar();
      return;
    }

    if (info.mock) {
      banner('mock', 'info', '开发假数据模式（?mock=1）：列表与传输任务均为本地假数据，未连接真实后端。', []);
    } else if (info.missing && info.missing.length) {
      banner('bridge', 'warn', '桥接层缺少以下方法：' + info.missing.join('、') + '，相关功能将不可用。', []);
    }

    subscribeChannels();
    applyTheme(state.settings.theme);
    applyAiBeta(state.settings.aiBetaEnabled);
    updateSortIndicators();
    updateFilterPills();
    pushHistoryEntry({ mode: 'browse', fid: ROOT_FID, name: '全部文件', crumbs: cloneCrumbs(state.crumbs) });
    setView('files');
    renderCrumbs();
    renderAccount();
    refreshCachedRowHeight();

    // 并发初始化：设置、版本信息、登录状态同时拉取，显著缩短冷启动首屏时间
    var bootPhases = { navigationToBootMs: Math.round(bootStartedAt), uiInitMs: Math.round(performance.now() - bootStartedAt) };
    var settingsStartedAt = performance.now();
    var hubStarted = false;
    function startHub() {
      if (hubStarted) return;
      hubStarted = true;
      initHubOnBoot();
    }
    var settingsTask = loadSettings().then(function (loaded) {
      bootPhases.settingsMs = Math.round(performance.now() - settingsStartedAt);
      bootPhases.settingsReady = loaded === true;
      if (state.settings.tutorialSeen || API.isMock) startHub();
    });
    loadAppInfo();
    loadProfileLocation();
    refreshTransfers();

    var authStartedAt = performance.now();
    var acct = null;
    try {
      acct = await API.auth.status();
      applyAccount(acct);
      if (acct && acct.expired) showExpiredBanner();
    } catch (err) {
      if (API.isNeedLogin(err)) showExpiredBanner();
      else reportError(err, '读取登录状态失败');
    }

    bootPhases.authStatusMs = Math.round(performance.now() - authStartedAt);
    var loggedIn = !!(acct && acct.loggedIn && !acct.expired);
    if (!loggedIn) {
      state.loadedOnce = true;
      renderEmpty(
        acct && acct.expired ? '登录状态已失效，请重新登录' : '登录夸克账号后即可浏览、上传和下载你的网盘文件',
        false,
        { login: true }
      );
      renderStatusBar();
      bootPhases.firstUsableMs = Math.round(performance.now());
    }
    await settingsTask;
    // Confirm an installed replacement after the local account and settings have
    // loaded. First cloud-folder access and onboarding run after this handshake.
    if (API.has('hub', 'uiReady')) {
      API.hub.uiReady().then(function (st) {
        if (st && st.tuning) applyRuntimeTuning(st.tuning);
      }).catch(function () {});
    }
    startAutoRefreshLoop();

    if (loggedIn) {
      refreshQuota();
      var listStartedAt = performance.now();
      bootPhases.firstListOk = (await loadPage({ reset: true })) === true;
      bootPhases.firstListMs = Math.round(performance.now() - listStartedAt);
      bootPhases.firstUsableMs = Math.round(performance.now());
    }
    performance.mark('qdl-ui-ready');
    var bootMs = Math.round(performance.now() - bootStartedAt);
    var interactiveWaitMs = Math.round(Number(window.__qdlInteractiveWaitMs) || 0);
    var effectiveBootMs = Math.max(0, bootMs - interactiveWaitMs);
    recordDiag(effectiveBootMs >= 4000 ? 'warn' : 'info', 'performance', 'BOOT_TIMING', '', {
      durationMs: effectiveBootMs,
      meta: Object.assign(bootPhases, {
        loggedIn: loggedIn, view: state.view, items: state.items.length,
        surface: isWebRuntime() ? 'web' : 'desktop'
      })
    });
    if (!API.isMock && !state.settings.tutorialSeen) {
      await showOnboardingTutorial();
    }
    startHub();
    if (loggedIn && clipboardAvailable()) checkClipboardForShareLink(true);
  }

  if (document.readyState === 'loading') {
    document.addEventListener('DOMContentLoaded', boot);
  } else {
    boot();
  }

  // 便于在浏览器控制台做自检（例如 QKUI.state）
  window.QKUI = {
    state: state,
    toast: toast,
    setView: setView,
    reload: reloadCurrent,
    silentRefreshFiles: silentRefreshFiles,
    silentRefreshAccountAndQuota: silentRefreshAccountAndQuota,
    showOnboardingTutorial: showOnboardingTutorial,
    showServerOptInModal: showServerOptInModal,
    navigate: navigate,
    goUp: goUp,
    goBack: goBack,
    goForward: goForward,
    loadPage: loadPage,
    setFilter: setFilter,
    setSortBy: setSortBy,
    applyViewMode: applyViewMode,
    setInspectorOpen: setInspectorOpen,
    openArchiveModal: openArchiveModal,
    openStorageDetailModal: openStorageDetailModal,
    openShareImportModal: openShareImportModal,
    renderLinuxGuide: renderLinuxGuide,
    openLinuxGuideWizard: openLinuxGuideWizard,
    extractQuarkShareLinks: extractQuarkShareLinks,
    checkClipboardForShareLink: checkClipboardForShareLink,
    loadRecycle: loadRecycle,
    getRowCount: function () { return rowMap.size; },
    version: (state.appInfo && state.appInfo.version) || ''
  };
})();
