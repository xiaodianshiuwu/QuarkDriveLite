use crate::{bytes, failure, response, HostResult, Reply, State};
use futures_util::TryStreamExt;
use http_body_util::{BodyExt, StreamBody};
use hyper::header::HeaderValue;
use hyper::{body::{Frame, Incoming}, header, Request, StatusCode};
use quark_core::Error;
use std::{
    collections::HashSet,
    io,
    path::{Path, PathBuf},
    time::Duration,
};
use serde_json::Value;
use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt};
use tokio_util::io::ReaderStream;

const UPLOAD_FRAME_IDLE_TIMEOUT: Duration = Duration::from_secs(60);

pub(crate) fn private_options() -> std::fs::OpenOptions {
    #[cfg_attr(not(unix), allow(unused_mut))]
    let mut options = std::fs::OpenOptions::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options
}

#[cfg(unix)]
pub(crate) fn enforce_dir_0700(path: &Path) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700))
}

#[cfg(not(unix))]
pub(crate) fn enforce_dir_0700(_path: &Path) -> io::Result<()> {
    Ok(())
}

pub(crate) fn ensure_private_dir_all(base: &Path, parts: &[String]) -> quark_core::Result<PathBuf> {
    let mut cur = base.to_path_buf();
    for seg in parts {
        cur.push(seg);
        if let Ok(meta) = std::fs::symlink_metadata(&cur) {
            if meta.file_type().is_symlink() || !meta.is_dir() {
                return Err(Error::new("FORBIDDEN", "上传目录包含无效路径或符号链接"));
            }
            enforce_dir_0700(&cur).map_err(|e| Error::new("LOCAL_IO", e.to_string()))?;
        } else {
            #[cfg_attr(not(unix), allow(unused_mut))]
            let mut builder = std::fs::DirBuilder::new();
            #[cfg(unix)]
            {
                use std::os::unix::fs::DirBuilderExt;
                builder.mode(0o700);
            }
            match builder.create(&cur) {
                Ok(()) => {}
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                    let meta = std::fs::symlink_metadata(&cur)
                        .map_err(|err| Error::new("LOCAL_IO", err.to_string()))?;
                    if meta.file_type().is_symlink() || !meta.is_dir() {
                        return Err(Error::new("FORBIDDEN", "上传目录包含无效路径或符号链接"));
                    }
                }
                Err(e) => return Err(Error::new("LOCAL_IO", e.to_string())),
            }
            enforce_dir_0700(&cur).map_err(|e| Error::new("LOCAL_IO", e.to_string()))?;
        }
    }
    Ok(cur)
}

pub(crate) fn read_or_create_key(path: &Path) -> HostResult<String> {
    use std::io::{Read, Write};
    match private_options().write(true).create_new(true).open(path) {
        Ok(mut file) => {
            let key = new_secret()?;
            writeln!(file, "{key}")?;
            Ok(key)
        }
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
            let mut open = std::fs::OpenOptions::new();
            open.read(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                open.custom_flags(libc::O_NOFOLLOW);
            }
            let mut file = open.open(path)?;
            let meta = file.metadata()?;
            if !meta.is_file() {
                return Err("访问密钥文件必须是普通文件".into());
            }
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                if meta.permissions().mode() & 0o077 != 0 {
                    return Err("请将 Web 密钥文件权限设为 0600".into());
                }
            }
            let mut raw = String::new();
            file.read_to_string(&mut raw)?;
            let key = raw.trim().to_owned();
            if key.len() != 64 || !key.bytes().all(|c| c.is_ascii_hexdigit()) {
                return Err("访问密钥文件格式无效".into());
            }
            Ok(key)
        }
        Err(e) => Err(e.into()),
    }
}

pub(crate) fn new_secret() -> HostResult<String> {
    let mut bytes = [0; 32];
    getrandom::fill(&mut bytes).map_err(io::Error::other)?;
    Ok(hex::encode(bytes))
}

/// Derive a stable session token bound to both the profile's 0600 secret salt and
/// the active access key so Docker restarts keep valid browser sessions alive while
/// rotating `web-access.key` or `QDL_WEB_ACCESS_KEY` immediately invalidates old sessions.
pub(crate) fn derive_web_session(profile: &Path, access_key: &str) -> HostResult<String> {
    let salt = read_or_create_key(&profile.join("web-session.secret"))?;
    Ok(quark_core::sha256_hex(
        format!("qdl-web-session-v1:{salt}:{access_key}").as_bytes(),
    ))
}


fn dir_newest_mtime(dir: &Path) -> Option<std::time::SystemTime> {
    let mut newest = std::fs::symlink_metadata(dir).ok()?.modified().ok();
    let entries = std::fs::read_dir(dir).ok()?;
    for entry in entries.flatten() {
        let Ok(meta) = std::fs::symlink_metadata(entry.path()) else {
            continue;
        };
        if meta.file_type().is_symlink() {
            continue;
        }
        let child_time = if meta.is_dir() {
            dir_newest_mtime(&entry.path())
        } else {
            meta.modified().ok()
        };
        if let Some(t) = child_time {
            newest = Some(match newest {
                Some(cur) if cur >= t => cur,
                _ => t,
            });
        }
    }
    newest
}

pub(crate) fn cleanup_orphan_web_uploads_sync(
    uploads: &Path,
    referenced: &std::collections::HashSet<PathBuf>,
    active_batches: &HashSet<String>,
    min_age: Duration,
) {
    let Ok(entries) = std::fs::read_dir(uploads) else {
        return;
    };
    for entry in entries.flatten() {
        let batch_dir = entry.path();
        let Ok(meta) = std::fs::symlink_metadata(&batch_dir) else {
            continue;
        };
        if meta.file_type().is_symlink() || !meta.is_dir() {
            continue;
        }
        let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        if uuid::Uuid::parse_str(&name).is_err() {
            continue;
        }
        if active_batches.contains(&name) {
            continue;
        }
        if referenced.iter().any(|p| p.starts_with(&batch_dir)) {
            continue;
        }
        if !min_age.is_zero() {
            if let Some(newest) = dir_newest_mtime(&batch_dir) {
                if newest.elapsed().unwrap_or_default() < min_age {
                    continue;
                }
            }
        }
        let _ = std::fs::remove_dir_all(&batch_dir);
    }
}


fn valid_upload_segment(segment: &str) -> bool {
    !segment.is_empty()
        && segment != "."
        && segment != ".."
        && !segment
            .chars()
            .any(|c| c.is_control() || matches!(c, '/' | '\\'))
}

struct ActiveBatchGuard<'a> {
    state: &'a State,
    batch_id: String,
}

impl<'a> ActiveBatchGuard<'a> {
    fn acquire(state: &'a State, batch_id: String) -> quark_core::Result<Self> {
        if state.is_batch_aborted(&batch_id) {
            return Err(Error::new("ABORTED", "上传批次已取消"));
        }
        state.register_active_batch(&batch_id);
        // Re-check after registering so a concurrent abort cannot slip in unseen.
        if state.is_batch_aborted(&batch_id) {
            state.unregister_active_batch(&batch_id);
            return Err(Error::new("ABORTED", "上传批次已取消"));
        }
        Ok(Self { state, batch_id })
    }
}

impl Drop for ActiveBatchGuard<'_> {
    fn drop(&mut self) {
        let remaining = self.state.unregister_active_batch(&self.batch_id);
        if remaining == 0 && self.state.is_batch_aborted(&self.batch_id) {
            let batch_dir = self.state.uploads.join(&self.batch_id);
            let referenced = self.state.transfers.referenced_upload_paths();
            let cleanup = move || {
                if std::fs::symlink_metadata(&batch_dir)
                    .is_ok_and(|meta| !meta.file_type().is_symlink() && meta.is_dir())
                    && !referenced.iter().any(|p| p.starts_with(&batch_dir))
                {
                    let _ = std::fs::remove_dir_all(&batch_dir);
                }
            };
            if let Ok(handle) = tokio::runtime::Handle::try_current() {
                handle.spawn_blocking(cleanup);
            } else {
                cleanup();
            }
        }
    }
}

pub(crate) async fn upload(
    state: &State,
    request: Request<Incoming>,
) -> quark_core::Result<(PathBuf, Option<PathBuf>)> {
    let error = |e: io::Error| Error::new("LOCAL_IO", e.to_string());
    let batch_id = match request.headers().get("x-qdl-batch") {
        Some(raw) => {
            let text = raw
                .to_str()
                .ok()
                .map(str::trim)
                .filter(|s| uuid::Uuid::parse_str(s).is_ok())
                .ok_or_else(|| Error::new("INVALID_ARG", "上传批次标识无效"))?;
            text.to_owned()
        }
        None => uuid::Uuid::new_v4().to_string(),
    };
    let rel_segments: Option<Vec<String>> = match request.headers().get("x-qdl-relpath") {
        Some(raw) => {
            let decoded = raw
                .to_str()
                .ok()
                .and_then(|v| percent_encoding::percent_decode_str(v).decode_utf8().ok())
                .ok_or_else(|| Error::new("INVALID_ARG", "相对路径无效"))?;
            if decoded.contains('\\') || decoded.starts_with('/') || decoded.ends_with('/') {
                return Err(Error::new("INVALID_ARG", "相对路径无效"));
            }
            let parts: Vec<String> = decoded.split('/').map(|s| s.to_owned()).collect();
            if parts.len() < 2
                || parts.len() > 64
                || parts.iter().any(|part| !valid_upload_segment(part))
            {
                return Err(Error::new("INVALID_ARG", "相对路径无效"));
            }
            Some(parts)
        }
        None => None,
    };
    let fallback_name = request
        .headers()
        .get("x-qdl-filename")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| percent_encoding::percent_decode_str(v).decode_utf8().ok())
        .map(|v| v.into_owned())
        .filter(|v| valid_upload_segment(v));
    if rel_segments.is_none() && fallback_name.is_none() {
        return Err(Error::new("INVALID_ARG", "文件名无效"));
    }
    if request
        .headers()
        .get(header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.trim().parse::<u64>().ok())
        .is_some_and(|content_len| content_len > state.max_upload_bytes)
    {
        return Err(Error::new("PAYLOAD_TOO_LARGE", "上传文件大小超出服务端上限"));
    }
    // Never hold `state.account.read().await` across HTTP body streaming (G02):
    // capture the session generation and register the active upload batch under a brief lock.
    let session_gen = {
        let _account_guard = state.account.read().await;
        if state.core.account_key().is_none() {
            return Err(Error::new("NEED_LOGIN", "请先登录夸克"));
        }
        state.core.session_generation()
    };
    let _batch_guard = ActiveBatchGuard::acquire(state, batch_id.clone())?;
    let dir = ensure_private_dir_all(&state.uploads, std::slice::from_ref(&batch_id))?;
    let (path, root_dir) = if let Some(parts) = rel_segments {
        let root_dir = dir.join(&parts[0]);
        let target = ensure_private_dir_all(&dir, &parts[..parts.len() - 1])?;
        (target.join(&parts[parts.len() - 1]), Some(root_dir))
    } else {
        (
            dir.join(fallback_name.as_deref().expect("checked above")),
            None,
        )
    };
    // Open with `create_new(true)` BEFORE entering the cleanup-on-error block so
    // `AlreadyExists` never deletes an existing staged or actively uploading file (W01).
    let output = private_options()
        .write(true)
        .create_new(true)
        .open(&path)
        .map_err(error)?;
    let mut output = tokio::fs::File::from_std(output);
    let result = async {
        let mut upload = request.into_body();
        let mut written: u64 = 0;
        loop {
            let frame_opt = tokio::time::timeout(UPLOAD_FRAME_IDLE_TIMEOUT, upload.frame())
                .await
                .map_err(|_| Error::new("TIMEOUT", "上传数据接收超时，已中止传输"))?;
            let Some(frame) = frame_opt else {
                break;
            };
            if state.is_batch_aborted(&batch_id) {
                return Err(Error::new("ABORTED", "上传批次已取消"));
            }
            if state.core.ensure_session(session_gen).is_err() {
                return Err(Error::new("ABORTED", "账号会话已变更，上传已中止"));
            }
            let frame = frame.map_err(|_| Error::new("NETWORK", "浏览器上传已中断"))?;
            if let Ok(data) = frame.into_data() {
                written = written.saturating_add(data.len() as u64);
                if written > state.max_upload_bytes {
                    return Err(Error::new("PAYLOAD_TOO_LARGE", "上传文件大小超出服务端上限"));
                }
                output.write_all(&data).await.map_err(error)?;
            }
        }
        output.flush().await.map_err(error)?;
        if state.is_batch_aborted(&batch_id) {
            return Err(Error::new("ABORTED", "上传批次已取消"));
        }
        if state.core.ensure_session(session_gen).is_err() {
            return Err(Error::new("ABORTED", "账号会话已变更，上传已中止"));
        }
        Ok(())
    }
    .await;
    if let Err(e) = result {
        drop(output);
        let _ = tokio::fs::remove_file(&path).await;
        let mut cur = path.parent();
        while let Some(parent) = cur {
            if !parent.starts_with(&dir) || tokio::fs::remove_dir(parent).await.is_err() {
                break;
            }
            if parent == dir {
                break;
            }
            cur = parent.parent();
        }
        return Err(e);
    }
    Ok((path, root_dir))
}

pub(crate) async fn upload_mkdir(state: &State, request: Request<Incoming>) -> quark_core::Result<(PathBuf, PathBuf)> {
    let batch_id = match request.headers().get("x-qdl-batch") {
        Some(raw) => raw
            .to_str()
            .ok()
            .map(str::trim)
            .filter(|s| uuid::Uuid::parse_str(s).is_ok())
            .ok_or_else(|| Error::new("INVALID_ARG", "上传批次标识无效"))?
            .to_owned(),
        None => return Err(Error::new("INVALID_ARG", "缺少上传批次标识")),
    };
    let rel = request
        .headers()
        .get("x-qdl-relpath")
        .and_then(|raw| raw.to_str().ok())
        .and_then(|v| percent_encoding::percent_decode_str(v).decode_utf8().ok())
        .ok_or_else(|| Error::new("INVALID_ARG", "目录相对路径无效"))?;
    let trimmed = rel.trim_end_matches('/');
    if trimmed.is_empty() || trimmed.contains('\\') || trimmed.starts_with('/') {
        return Err(Error::new("INVALID_ARG", "目录相对路径无效"));
    }
    let parts: Vec<String> = trimmed.split('/').map(|s| s.to_owned()).collect();
    if parts.is_empty() || parts.len() > 64 || parts.iter().any(|p| !valid_upload_segment(p)) {
        return Err(Error::new("INVALID_ARG", "目录相对路径无效"));
    }
    let session_gen = {
        let _account_guard = state.account.read().await;
        if state.core.account_key().is_none() {
            return Err(Error::new("NEED_LOGIN", "请先登录夸克"));
        }
        state.core.session_generation()
    };
    let _batch_guard = ActiveBatchGuard::acquire(state, batch_id.clone())?;
    let batch_dir = ensure_private_dir_all(&state.uploads, std::slice::from_ref(&batch_id))?;
    let root_dir = batch_dir.join(&parts[0]);
    let target = ensure_private_dir_all(&batch_dir, &parts)?;
    if state.is_batch_aborted(&batch_id) || state.core.ensure_session(session_gen).is_err() {
        return Err(Error::new("ABORTED", "上传批次已取消"));
    }
    Ok((target, root_dir))
}

fn expected_completed_download_size(task: &Value) -> Option<u64> {
    let size = task["size"].as_u64().unwrap_or(0);
    let transferred = task["transferred"].as_u64().unwrap_or(0);
    let size_known = task.get("sizeKnown").and_then(Value::as_bool);
    if size > 0 {
        Some(size)
    } else if transferred > 0 {
        Some(transferred)
    } else if size_known == Some(true) || (size_known.is_none() && size == 0 && transferred == 0) {
        Some(0)
    } else {
        None
    }
}

enum ParsedRange {
    Satisfiable(u64, u64),
    Unsatisfiable,
    Ignore,
}

fn parse_single_byte_range(raw: &str, total: u64) -> ParsedRange {
    let trimmed = raw.trim();
    let Some(spec) = trimmed
        .strip_prefix("bytes=")
        .or_else(|| trimmed.strip_prefix("BYTES="))
    else {
        return ParsedRange::Ignore;
    };
    let spec = spec.trim();
    if spec.is_empty() || spec.contains(',') {
        return ParsedRange::Ignore;
    }
    let Some((start_s, end_s)) = spec.split_once('-') else {
        return ParsedRange::Ignore;
    };
    let start_s = start_s.trim();
    let end_s = end_s.trim();
    if start_s.is_empty() {
        let Ok(suffix_len) = end_s.parse::<u64>() else {
            return ParsedRange::Ignore;
        };
        if suffix_len == 0 || total == 0 {
            return ParsedRange::Unsatisfiable;
        }
        let start = total.saturating_sub(suffix_len);
        ParsedRange::Satisfiable(start, total - 1)
    } else {
        let Ok(start) = start_s.parse::<u64>() else {
            return ParsedRange::Ignore;
        };
        if total == 0 || start >= total {
            return ParsedRange::Unsatisfiable;
        }
        if end_s.is_empty() {
            ParsedRange::Satisfiable(start, total - 1)
        } else {
            let Ok(end_req) = end_s.parse::<u64>() else {
                return ParsedRange::Ignore;
            };
            if end_req < start {
                return ParsedRange::Ignore;
            }
            ParsedRange::Satisfiable(start, end_req.min(total - 1))
        }
    }
}

pub(crate) async fn download(
    state: &State,
    query: &str,
    head_only: bool,
    range_header: Option<&str>,
) -> Reply {
    let not_found = || failure(StatusCode::NOT_FOUND, "NOT_FOUND", "下载文件不可用");
    let Some(id) = query
        .strip_prefix("task=")
        .filter(|v| uuid::Uuid::parse_str(v).is_ok())
    else {
        return not_found();
    };
    let path = match state.transfers.completed_download_path(id) {
        Ok(p) => p,
        Err(_) => {
            if let Ok(task) = state.transfers.task_status(id) {
                if task["kind"] == "download" && task["status"] == "done" && task["accountMatch"] == false {
                    return failure(
                        StatusCode::FORBIDDEN,
                        "ACCOUNT_MISMATCH",
                        "该文件属于之前的登录会话，无法在当前会话导出",
                    );
                }
            }
            return not_found();
        }
    };
    let expected_size = state
        .transfers
        .task_status(id)
        .ok()
        .and_then(|task| expected_completed_download_size(&task));
    let mut open = tokio::fs::OpenOptions::new();
    open.read(true);
    #[cfg(unix)]
    open.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    let Ok(file) = open.open(&path).await else {
        return not_found();
    };
    let Ok(meta) = file.metadata().await else {
        return not_found();
    };
    if !meta.is_file() {
        return not_found();
    }
    let total = meta.len();
    if let Some(expected) = expected_size {
        if total != expected {
            return failure(
                StatusCode::CONFLICT,
                "FILE_MODIFIED",
                "本地下载文件不完整或已被修改，请重新下载",
            );
        }
    }
    let parsed_range = range_header
        .map(|raw| parse_single_byte_range(raw, total))
        .unwrap_or(ParsedRange::Ignore);
    if matches!(parsed_range, ParsedRange::Unsatisfiable) {
        let mut resp = failure(
            StatusCode::RANGE_NOT_SATISFIABLE,
            "RANGE_NOT_SATISFIABLE",
            "请求的字节范围超出文件长度",
        );
        let headers = resp.headers_mut();
        headers.insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
        if let Ok(cr) = format!("bytes */{total}").parse() {
            headers.insert(header::CONTENT_RANGE, cr);
        }
        return resp;
    }
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("download");
    let name = percent_encoding::utf8_percent_encode(name, percent_encoding::NON_ALPHANUMERIC);
    // A crafted file name can make the header value invalid; fall back to a plain
    // ASCII attachment disposition instead of panicking the response path.
    let disposition = format!("attachment; filename*=UTF-8''{name}")
        .parse()
        .unwrap_or_else(|_| HeaderValue::from_static("attachment"));
    if let ParsedRange::Satisfiable(start, end) = parsed_range {
        let len = end - start + 1;
        let body = if head_only {
            drop(file);
            bytes(Vec::new())
        } else {
            let mut file = file;
            if file.seek(io::SeekFrom::Start(start)).await.is_err() {
                return not_found();
            }
            StreamBody::new(ReaderStream::new(file.take(len)).map_ok(Frame::data)).boxed_unsync()
        };
        let mut response = response(StatusCode::PARTIAL_CONTENT, "application/octet-stream", body);
        let headers = response.headers_mut();
        headers.insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
        headers.insert(header::CONTENT_LENGTH, len.into());
        if let Ok(cr) = format!("bytes {start}-{end}/{total}").parse() {
            headers.insert(header::CONTENT_RANGE, cr);
        }
        headers.insert(header::CONTENT_DISPOSITION, disposition);
        return response;
    }
    let body = if head_only {
        drop(file);
        bytes(Vec::new())
    } else {
        StreamBody::new(ReaderStream::new(file).map_ok(Frame::data)).boxed_unsync()
    };
    let mut response = response(StatusCode::OK, "application/octet-stream", body);
    let headers = response.headers_mut();
    headers.insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
    headers.insert(header::CONTENT_LENGTH, total.into());
    headers.insert(header::CONTENT_DISPOSITION, disposition);
    response
}

