use crate::{bytes, failure, response, HostResult, Reply, State};
use futures_util::TryStreamExt;
use http_body_util::{BodyExt, StreamBody};
use hyper::header::HeaderValue;
use hyper::{body::{Frame, Incoming}, header, Request, StatusCode};
use quark_core::Error;
use std::{
    io,
    path::{Path, PathBuf},
    time::Duration,
};
use tokio::io::AsyncWriteExt;
use tokio_util::io::ReaderStream;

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

pub(crate) async fn upload(
    state: &State,
    request: Request<Incoming>,
) -> quark_core::Result<(PathBuf, Option<PathBuf>)> {
    let _account_guard = state.account.read().await;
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
    if state.core.account_key().is_none() {
        return Err(Error::new("NEED_LOGIN", "请先登录夸克"));
    }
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
    // `AlreadyExists` never deletes an existing staged or actively uploading file.
    let output = private_options()
        .write(true)
        .create_new(true)
        .open(&path)
        .map_err(error)?;
    let mut output = tokio::fs::File::from_std(output);
    let result = async {
        let mut upload = request.into_body();
        while let Some(frame) = upload.frame().await {
            let frame = frame.map_err(|_| Error::new("NETWORK", "浏览器上传已中断"))?;
            if let Ok(data) = frame.into_data() {
                output.write_all(&data).await.map_err(error)?;
            }
        }
        output.flush().await.map_err(error)
    }
    .await;
    if let Err(e) = result {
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
    let _account_guard = state.account.read().await;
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
    if state.core.account_key().is_none() {
        return Err(Error::new("NEED_LOGIN", "请先登录夸克"));
    }
    let batch_dir = ensure_private_dir_all(&state.uploads, std::slice::from_ref(&batch_id))?;
    let root_dir = batch_dir.join(&parts[0]);
    let target = ensure_private_dir_all(&batch_dir, &parts)?;
    Ok((target, root_dir))
}

pub(crate) async fn download(state: &State, query: &str, head_only: bool) -> Reply {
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
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("download");
    let name = percent_encoding::utf8_percent_encode(name, percent_encoding::NON_ALPHANUMERIC);
    let body = if head_only {
        drop(file);
        bytes(Vec::new())
    } else {
        StreamBody::new(ReaderStream::new(file).map_ok(Frame::data)).boxed_unsync()
    };
    let mut response = response(StatusCode::OK, "application/octet-stream", body);
    response
        .headers_mut()
        .insert(header::CONTENT_LENGTH, meta.len().into());
    response.headers_mut().insert(
        header::CONTENT_DISPOSITION,
        // A crafted file name can make the header value invalid; fall back to a plain
        // ASCII attachment disposition instead of panicking the response path.
        format!("attachment; filename*=UTF-8''{name}")
            .parse()
            .unwrap_or_else(|_| HeaderValue::from_static("attachment")),
    );
    response
}

