'use strict';

(function () {
  function sanitizeDownloadSize(item) {
    if (!item || item.sizeKnown === false) return null;
    if (typeof item.size !== 'number' || !isFinite(item.size) || item.size < 0) return null;
    return Math.floor(item.size);
  }

  function trimMapLimit(map, limit) {
    while (map.size > limit) {
      var oldestKey = map.keys().next().value;
      if (oldestKey === undefined) break;
      map.delete(oldestKey);
    }
  }


  function h(tag, cls, text) {
    var n = document.createElement(tag);
    if (cls) n.className = cls;
    if (text !== undefined && text !== null) n.textContent = text;
    return n;
  }

  function icon(name, cls) {
    var svg = document.createElementNS('http://www.w3.org/2000/svg', 'svg');
    svg.setAttribute('viewBox', '0 0 24 24');
    svg.setAttribute('class', 'ic' + (cls ? ' ' + cls : ''));
    svg.setAttribute('aria-hidden', 'true');
    var use = document.createElementNS('http://www.w3.org/2000/svg', 'use');
    use.setAttribute('href', '#i-' + name);
    svg.appendChild(use);
    return svg;
  }

  function pad2(n) { return String(n).length < 2 ? '0' + n : String(n); }

  function fmtSize(bytes) {
    if (bytes === null || bytes === undefined || bytes === '') return '—';
    var b = Number(bytes);
    if (!isFinite(b) || b < 0) return '—';
    if (b === 0) return '0 B';
    var units = ['B', 'KB', 'MB', 'GB', 'TB', 'PB'];
    var i = 0;
    while (b >= 1024 && i < units.length - 1) { b /= 1024; i += 1; }
    var v = i === 0 ? b : b.toFixed(b >= 100 ? 0 : (b >= 10 ? 1 : 2));
    return v + ' ' + units[i];
  }

  function fmtTime(ts) {
    var t = Number(ts);
    if (!isFinite(t) || t <= 0) return '—';
    var d = new Date(t);
    return d.getFullYear() + '-' + pad2(d.getMonth() + 1) + '-' + pad2(d.getDate()) +
      ' ' + pad2(d.getHours()) + ':' + pad2(d.getMinutes());
  }

  function fmtSpeed(bps) {
    var v = Number(bps);
    if (!isFinite(v) || v <= 0) return '';
    return fmtSize(v) + '/s';
  }

  function fmtEta(sec) {
    var s = Number(sec);
    if (!isFinite(s) || s < 0) return '';
    if (s < 60) return '剩余 ' + Math.max(1, Math.round(s)) + ' 秒';
    if (s < 3600) return '剩余 ' + Math.round(s / 60) + ' 分钟';
    return '剩余 ' + (s / 3600).toFixed(1) + ' 小时';
  }

  /** 根据扩展名/分类选择图标。分类见契约：1 视频 2 图片 3 文档 4 音频 5 压缩包。 */
  function iconFor(item) {
    if (item.dir) return 'folder';
    var ext = String(item.ext || (String(item.name || '').includes('.') && String(item.name).split('.').pop()) || '').toLowerCase();
    if (['jpg', 'jpeg', 'png', 'gif', 'webp', 'bmp', 'svg', 'heic', 'tiff', 'avif'].indexOf(ext) >= 0) return 'file-image';
    if (['mp4', 'mkv', 'avi', 'mov', 'wmv', 'flv', 'webm', 'm4v'].indexOf(ext) >= 0) return 'file-video';
    if (ext === 'ts' && item.category === 1) return 'file-video';
    if (['mp3', 'flac', 'wav', 'aac', 'ogg', 'm4a', 'wma', 'oga'].indexOf(ext) >= 0) return 'file-audio';
    if (['zip', 'rar', '7z', 'tar', 'gz', 'bz2', 'xz', 'iso'].indexOf(ext) >= 0) return 'file-archive';
    if (['js', 'ts', 'json', 'html', 'css', 'py', 'java', 'go', 'c', 'cpp', 'cs', 'sh', 'xml', 'yml', 'yaml', 'sql'].indexOf(ext) >= 0) return 'file-code';
    if (['txt', 'md', 'doc', 'docx', 'pdf', 'xls', 'xlsx', 'ppt', 'pptx', 'csv', 'rtf'].indexOf(ext) >= 0) return 'file-doc';
    if (item.category === 1) return 'file-video';
    if (item.category === 2) return 'file-image';
    if (item.category === 3) return 'file-doc';
    if (item.category === 4) return 'file-audio';
    if (item.category === 5) return 'file-archive';
    return 'file';
  }

  function catClass(item) {
    if (item.dir) return 'cat-dir';
    var ic = iconFor(item);
    return 'cat-' + ic.replace('file-', '') || 'cat-other';
  }

  function itemFilterKey(item) {
    if (!item) return 'other';
    if (item.dir) return 'dir';
    var ic = iconFor(item);
    if (ic === 'file-image') return 'image';
    if (ic === 'file-video') return 'video';
    if (ic === 'file-audio') return 'audio';
    if (ic === 'file-archive') return 'archive';
    if (ic === 'file-doc' || ic === 'file-code') return 'doc';
    return 'other';
  }


  function fmtDuration(sec) {
    var s = Math.round(Number(sec) || 0);
    if (!isFinite(s) || s <= 0) return '';
    var hPart = Math.floor(s / 3600);
    var mPart = Math.floor((s % 3600) / 60);
    var sPart = s % 60;
    return hPart > 0
      ? (hPart + ':' + pad2(mPart) + ':' + pad2(sPart))
      : (pad2(mPart) + ':' + pad2(sPart));
  }

  function fmtSource(src) {
    var raw = String(src || '').trim();
    if (!raw) return '';
    var map = {
      UPLOAD: '手动上传',
      SAVE_AS: '分享转存',
      SAVE_AS_ALL: '分享转存',
      UNARCHIVE: '云端解压',
      BACKUP: '自动备份',
      BACKUP_ALL: '自动备份',
      SAVE_TO: '网盘收藏',
      AUTO: '自动归档',
      PC: '桌面端上传',
      WEB: '网页端上传',
      ANDROID: 'Android 上传',
      IOS: 'iOS 上传'
    };
    return map[raw.toUpperCase()] || raw;
  }

  var STORAGE_SRC_META = {
    UPLOAD: { label: '手动上传', color: '#336DF4' },
    SAVE_AS_ALL: { label: '分享转存', color: '#199E63' },
    BACKUP_ALL: { label: '设备备份', color: '#E08B19' },
    UNARCHIVE: { label: '云端解压', color: '#7B61FF' },
    SAVE_TO: { label: '收藏与保存', color: '#0EA5E9' },
    AUTO: { label: '自动保存', color: '#14B8A6' },
    SECRET_SPACE: { label: '私密空间', color: '#EC4899' },
    SHARED_ALBUM: { label: '共享相册', color: '#F97316' },
    OTHER: { label: '其他文件', color: '#64748B' }
  };


  var FAST_FALLBACK_LABELS = {
    cdn_412: '快传节点限流',
    fast_cdn_412: '快传节点限流',
    aux_expired: '快传服务拒绝授权',
    aux_relogin_31004: '旧版快传请求被拒绝（31004）',
    aux_reauth_pending: '旧版快传未启用',
    session_scope: '当前网盘会话不适用于快传',
    fast_not_selected: '当前任务未启用快传',
    fast_link_err: '快传链接获取失败',
    fast_state_err: '无法保存快传进度，已停止发送',
    send_unconfirmed: '未能确认发送结果，已避免重复发送',
    fast_delivery_unknown: '未确认快传通道',
    fast_delivery_other: '当前直链非快传中继',
    small_file_direct: '小文件直连更快',
    fast_rejected: '快传服务未接受请求',
    token_err: '未获得快传下载许可',
    ft_disabled: '快传暂不可用',
    json_err: '快传返回数据异常',
    http_err: '快传服务暂不可用',
    fast_unauthorized: '快传服务拒绝了本次请求',
    net_err: '快传网络连接失败',
    fast_limited: '快传服务限流',
    conv_err: '快传会话暂不可用',
    no_aux_cred: '缺少快传授权',
    user_standard: '已选择普通通道',
    no_fast_cred: '快传授权暂不可用',
    fast_link_failed: '快传链接获取失败',
    fast_probe_failed: '快传节点探测失败'
  };

  function fmtInt(n) {
    var v = Number(n);
    if (!isFinite(v)) return '0';
    return v.toLocaleString('zh-CN');
  }

  function fmtBytes(n) {
    var v = Number(n);
    if (!isFinite(v) || v <= 0) return '0 B';
    var units = ['B', 'KB', 'MB', 'GB', 'TB'];
    var i = 0;
    while (v >= 1024 && i < units.length - 1) { v /= 1024; i += 1; }
    // 去掉无意义的 ".0"（2.0 KB → 2 KB），保留非整形的 1 位小数
    var s = i === 0 ? String(v) : (Number.isInteger(v) ? String(v) : v.toFixed(1));
    return s + ' ' + units[i];
  }

  function friendlyFallbackReason(reason) {
    var key = String(reason || '').trim().toLowerCase();
    return FAST_FALLBACK_LABELS[key] || String(reason || '');
  }

  window.QDLCoreUtils = {
    sanitizeDownloadSize: sanitizeDownloadSize,
    trimMapLimit: trimMapLimit,
    h: h,
    icon: icon,
    pad2: pad2,
    fmtInt: fmtInt,
    fmtBytes: fmtBytes,
    fmtSize: fmtSize,
    fmtTime: fmtTime,
    fmtSpeed: fmtSpeed,
    fmtEta: fmtEta,
    iconFor: iconFor,
    catClass: catClass,
    itemFilterKey: itemFilterKey,
    fmtDuration: fmtDuration,
    fmtSource: fmtSource,
    STORAGE_SRC_META: STORAGE_SRC_META,
    FAST_FALLBACK_LABELS: FAST_FALLBACK_LABELS,
    friendlyFallbackReason: friendlyFallbackReason
  };
  window.QDLCoreModules = window.QDLCoreModules || {};
})();
