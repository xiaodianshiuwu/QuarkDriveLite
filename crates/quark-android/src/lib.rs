//! Native Android JNI bridge, unified RPC dispatcher, and authenticated loopback media proxy
//! sharing 100% of QuarkDriveLite's Rust core (`quark-core`, `quark-app`, `quark-transfer`).

use http_body_util::{combinators::UnsyncBoxBody, BodyExt, Full};
use hyper::{
    body::{Body as HttpBody, Bytes, Frame, Incoming},
    header::{self, HeaderValue},
    server::conn::http1,
    service::service_fn,
    Method, Request, Response, StatusCode,
};
use hyper_util::rt::{TokioIo, TokioTimer};
use jni::{
    objects::{JClass, JString},
    sys::jstring,
    JNIEnv,
};
use quark_app::{agent::AgentModule, settings::FeatureSettings};
use quark_core::{
    diagnostics::Surface,
    hub::{HubClient, HubConfig},
    Core, Error, Result,
};
use quark_transfer::TransferManager;
use serde_json::{json, Value};
use std::{
    convert::Infallible,
    io,
    net::Ipv4Addr,
    path::{Path, PathBuf},
    pin::Pin,
    sync::{Arc, Mutex, OnceLock},
    task::{Context, Poll},
    time::Duration,
};
use subtle::ConstantTimeEq;
use tokio::sync::{mpsc, oneshot, RwLock};

const VERSION: &str = env!("CARGO_PKG_VERSION");
const MEDIA_STREAM_CHUNK: u64 = 2 * 1024 * 1024;

type Body = UnsyncBoxBody<Bytes, io::Error>;
type Reply = Response<Body>;

pub struct AndroidBridge {
    runtime: tokio::runtime::Runtime,
    state: Arc<BridgeState>,
    proxy_shutdown: Mutex<Option<oneshot::Sender<()>>>,
}

struct BridgeState {
    core: Core,
    transfers: TransferManager,
    hub: HubClient,
    agent: Arc<AgentModule>,
    features: Arc<FeatureSettings>,
    account: RwLock<()>,
    profile_dir: PathBuf,
    download_dir: PathBuf,
    cache_dir: PathBuf,
    staging_dir: PathBuf,
    media_port: u16,
    media_token: String,
    update_progress: Arc<Mutex<Value>>,
    _lock: std::fs::File,
}

static GLOBAL_BRIDGE: OnceLock<Mutex<Option<Arc<AndroidBridge>>>> = OnceLock::new();

fn global_slot() -> &'static Mutex<Option<Arc<AndroidBridge>>> {
    GLOBAL_BRIDGE.get_or_init(|| Mutex::new(None))
}

fn new_random_token() -> io::Result<String> {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).map_err(io::Error::other)?;
    Ok(hex::encode(bytes))
}

#[cfg(unix)]
fn enforce_dir_0700(path: &Path) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700))
}

#[cfg(not(unix))]
fn enforce_dir_0700(_path: &Path) -> io::Result<()> {
    Ok(())
}

fn ensure_private_dir(path: &Path) -> io::Result<()> {
    if let Ok(meta) = std::fs::symlink_metadata(path) {
        if meta.file_type().is_symlink() || !meta.is_dir() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "directory path is invalid or symlink",
            ));
        }
    } else {
        std::fs::create_dir_all(path)?;
    }
    enforce_dir_0700(path)
}

fn android_recommended_asset_key() -> &'static str {
    match std::env::consts::ARCH {
        "aarch64" => "android-arm64-apk",
        "arm" => "android-arm32-apk",
        "x86_64" => "android-x86_64-apk",
        _ => "android-arm64-apk",
    }
}

fn ok_envelope(result: Value) -> String {
    json!({ "ok": true, "result": result }).to_string()
}

fn err_envelope(error: &Error) -> String {
    json!({ "ok": false, "error": error }).to_string()
}

fn bytes_body(body: impl Into<Bytes>) -> Body {
    Full::new(body.into())
        .map_err(|never| match never {})
        .boxed_unsync()
}

fn media_response(status: StatusCode, content_type: &'static str, body: Body) -> Reply {
    Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, content_type)
        .header(header::CACHE_CONTROL, "no-store")
        .header("x-content-type-options", "nosniff")
        .body(body)
        .unwrap_or_else(|_| {
            let mut resp = Response::new(bytes_body("internal error"));
            *resp.status_mut() = StatusCode::INTERNAL_SERVER_ERROR;
            resp
        })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HttpRangeSpec {
    FromTo(u64, u64),
    From(u64),
    Suffix(u64),
}

fn parse_http_range_spec(header: &str) -> Option<HttpRangeSpec> {
    let trimmed = header.trim();
    let prefix = trimmed.get(..6)?;
    if !prefix.eq_ignore_ascii_case("bytes=") {
        return None;
    }
    let spec = trimmed[6..].trim();
    if spec.is_empty() || spec.contains(',') {
        return None;
    }
    let (a, b) = spec.split_once('-')?;
    let a = a.trim();
    let b = b.trim();
    if a.is_empty() {
        let n = b.parse::<u64>().ok()?;
        (n > 0).then_some(HttpRangeSpec::Suffix(n))
    } else if b.is_empty() {
        Some(HttpRangeSpec::From(a.parse::<u64>().ok()?))
    } else {
        let start = a.parse::<u64>().ok()?;
        let end = b.parse::<u64>().ok()?;
        (start <= end).then_some(HttpRangeSpec::FromTo(start, end))
    }
}

fn parse_content_range_total(header: &str) -> Option<u64> {
    let (_, total) = header.trim().rsplit_once('/')?;
    total.trim().parse::<u64>().ok()
}

struct ChannelBody {
    rx: mpsc::Receiver<io::Result<Bytes>>,
}

impl HttpBody for ChannelBody {
    type Data = Bytes;
    type Error = io::Error;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<std::result::Result<Frame<Self::Data>, Self::Error>>> {
        match self.rx.poll_recv(cx) {
            Poll::Ready(Some(Ok(chunk))) => Poll::Ready(Some(Ok(Frame::data(chunk)))),
            Poll::Ready(Some(Err(err))) => Poll::Ready(Some(Err(err))),
            Poll::Ready(None) => Poll::Ready(None),
            Poll::Pending => Poll::Pending,
        }
    }
}

fn single_part_response(part: quark_core::preview::Part) -> Reply {
    let status = StatusCode::from_u16(part.status).unwrap_or(StatusCode::BAD_REQUEST);
    let mut reply = media_response(status, part.mime, bytes_body(part.bytes));
    let headers = reply.headers_mut();
    if part.accept_ranges {
        headers.insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
    }
    headers.insert(header::CONTENT_LENGTH, part.length.into());
    if let Some(cr) = part.content_range.and_then(|v| v.parse().ok()) {
        headers.insert(header::CONTENT_RANGE, cr);
    }
    reply
}

fn range_not_satisfiable_reply(total: u64) -> Reply {
    let mut reply = media_response(
        StatusCode::RANGE_NOT_SATISFIABLE,
        "text/plain; charset=utf-8",
        bytes_body(""),
    );
    if let Ok(cr) = HeaderValue::from_str(&format!("bytes */{total}")) {
        reply.headers_mut().insert(header::CONTENT_RANGE, cr);
    }
    reply
        .headers_mut()
        .insert(header::CONTENT_LENGTH, HeaderValue::from_static("0"));
    reply
}

/// Streams direct (non-HLS, non-document) media across 2 MiB `preview_part` chunks so
/// ExoPlayer's `DefaultHttpDataSource` never truncates open-ended or full GET streams.
async fn stream_direct_media(
    state: Arc<BridgeState>,
    preview_id: &str,
    range: Option<&str>,
) -> Reply {
    let (is_range_request, req_start, explicit_end) = match range {
        None => (false, 0u64, None),
        Some(raw) => match parse_http_range_spec(raw) {
            Some(HttpRangeSpec::FromTo(start, end))
                if end.saturating_sub(start).saturating_add(1) <= MEDIA_STREAM_CHUNK =>
            {
                let part = state.core.preview_part(preview_id, Some(raw), false).await;
                return single_part_response(part);
            }
            Some(HttpRangeSpec::FromTo(start, end)) => (true, start, Some(end)),
            Some(HttpRangeSpec::From(start)) => (true, start, None),
            Some(HttpRangeSpec::Suffix(suffix)) if suffix <= MEDIA_STREAM_CHUNK => {
                let part = state.core.preview_part(preview_id, Some(raw), false).await;
                return single_part_response(part);
            }
            Some(HttpRangeSpec::Suffix(suffix)) => {
                let head = state.core.preview_part(preview_id, None, true).await;
                if head.status != 200 {
                    return single_part_response(head);
                }
                let total = head.length;
                if total == 0 {
                    return range_not_satisfiable_reply(0);
                }
                (true, total.saturating_sub(suffix), Some(total - 1))
            }
            None => {
                let part = state.core.preview_part(preview_id, Some(raw), false).await;
                return single_part_response(part);
            }
        },
    };

    let first_end = match explicit_end {
        Some(end) => end.min(req_start.saturating_add(MEDIA_STREAM_CHUNK - 1)),
        None => req_start.saturating_add(MEDIA_STREAM_CHUNK - 1),
    };
    let first_range = format!("bytes={req_start}-{first_end}");
    let first = state
        .core
        .preview_part(preview_id, Some(&first_range), false)
        .await;

    if first.status == 416
        && !is_range_request
        && first.content_range.as_deref() == Some("bytes */0")
    {
        let mut reply = media_response(StatusCode::OK, first.mime, bytes_body(""));
        let headers = reply.headers_mut();
        if first.accept_ranges {
            headers.insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
        }
        headers.insert(header::CONTENT_LENGTH, HeaderValue::from_static("0"));
        return reply;
    }

    if first.status != 200 && first.status != 206 {
        return single_part_response(first);
    }

    let Some(total) = first
        .content_range
        .as_deref()
        .and_then(parse_content_range_total)
        .or_else(|| (first.status == 200 && req_start == 0).then_some(first.bytes.len() as u64))
    else {
        return single_part_response(first);
    };

    if total == 0 || req_start >= total {
        return range_not_satisfiable_reply(total);
    }

    let final_end = match explicit_end {
        Some(end) => end.min(total - 1),
        None => total - 1,
    };
    let total_len = final_end - req_start + 1;
    let first_got = first.bytes.len() as u64;
    if first_got == 0 {
        return media_response(
            StatusCode::BAD_GATEWAY,
            "text/plain; charset=utf-8",
            bytes_body("empty preview chunk"),
        );
    }

    let next_start = req_start.saturating_add(first_got);
    let body = if next_start > final_end {
        let slice = if first_got > total_len {
            Bytes::from(first.bytes).slice(0..total_len as usize)
        } else {
            Bytes::from(first.bytes)
        };
        bytes_body(slice)
    } else {
        let (tx, rx) = mpsc::channel::<io::Result<Bytes>>(2);
        let stream_state = state.clone();
        let stream_id = preview_id.to_owned();
        let first_bytes = Bytes::from(first.bytes);
        tokio::spawn(async move {
            if tx.send(Ok(first_bytes)).await.is_err() {
                return;
            }
            let mut offset = next_start;
            while offset <= final_end {
                let chunk_end = final_end.min(offset.saturating_add(MEDIA_STREAM_CHUNK - 1));
                let expected_len = (chunk_end - offset + 1) as usize;
                let range_hdr = format!("bytes={offset}-{chunk_end}");
                let part = stream_state
                    .core
                    .preview_part(&stream_id, Some(&range_hdr), false)
                    .await;
                if (part.status != 200 && part.status != 206) || part.bytes.is_empty() {
                    let _ = tx
                        .send(Err(io::Error::other(format!(
                            "preview chunk failed with HTTP {}",
                            part.status
                        ))))
                        .await;
                    return;
                }
                let raw = Bytes::from(part.bytes);
                let chunk = if raw.len() > expected_len {
                    raw.slice(0..expected_len)
                } else {
                    raw
                };
                let advanced = chunk.len() as u64;
                if tx.send(Ok(chunk)).await.is_err() {
                    return;
                }
                offset = offset.saturating_add(advanced);
            }
        });
        ChannelBody { rx }.boxed_unsync()
    };

    let status = if is_range_request {
        StatusCode::PARTIAL_CONTENT
    } else {
        StatusCode::OK
    };
    let mut reply = media_response(status, first.mime, body);
    let headers = reply.headers_mut();
    if first.accept_ranges {
        headers.insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
    }
    headers.insert(header::CONTENT_LENGTH, total_len.into());
    if is_range_request {
        if let Ok(cr) = HeaderValue::from_str(&format!("bytes {req_start}-{final_end}/{total}")) {
            headers.insert(header::CONTENT_RANGE, cr);
        }
    }
    reply
}

async fn handle_media_request(state: Arc<BridgeState>, request: Request<Incoming>) -> Reply {
    let method = request.method();
    if method != Method::GET && method != Method::HEAD {
        return media_response(
            StatusCode::METHOD_NOT_ALLOWED,
            "text/plain; charset=utf-8",
            bytes_body("method not allowed"),
        );
    }
    let path = request.uri().path();
    // Format: /preview/<64-hex-token>/<ticket>[/<resource>]
    let Some(rest) = path.strip_prefix("/preview/") else {
        return media_response(
            StatusCode::NOT_FOUND,
            "text/plain; charset=utf-8",
            bytes_body("not found"),
        );
    };
    let Some((provided_token, preview_id)) = rest.split_once('/') else {
        return media_response(
            StatusCode::UNAUTHORIZED,
            "text/plain; charset=utf-8",
            bytes_body("missing token"),
        );
    };
    if !bool::from(
        provided_token
            .as_bytes()
            .ct_eq(state.media_token.as_bytes()),
    ) {
        return media_response(
            StatusCode::UNAUTHORIZED,
            "text/plain; charset=utf-8",
            bytes_body("invalid token"),
        );
    }
    if preview_id.is_empty() {
        return media_response(
            StatusCode::BAD_REQUEST,
            "text/plain; charset=utf-8",
            bytes_body("missing preview id"),
        );
    }
    let range = request
        .headers()
        .get(header::RANGE)
        .and_then(|v| v.to_str().ok());
    if method == Method::GET && !preview_id.contains('/') {
        return Box::pin(stream_direct_media(state, preview_id, range)).await;
    }
    let part = state
        .core
        .preview_part(preview_id, range, method == Method::HEAD)
        .await;
    single_part_response(part)
}

fn dir_is_writable(dir: &Path) -> bool {
    if std::fs::create_dir_all(dir).is_err() {
        return false;
    }
    let probe = dir.join(format!(
        ".qdl_write_probe_{}_{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    match std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&probe)
    {
        Ok(_) => {
            let _ = std::fs::remove_file(&probe);
            true
        }
        Err(_) => false,
    }
}

impl AndroidBridge {
    pub fn open(profile_dir: PathBuf, download_dir: PathBuf, cache_dir: PathBuf) -> Result<Arc<Self>> {
        let begun = std::time::Instant::now();
        ensure_private_dir(&profile_dir)
            .map_err(|e| Error::new("LOCAL_IO", format!("无法初始化资料目录: {e}")))?;
        let download_dir = if dir_is_writable(&download_dir) {
            download_dir
        } else {
            let fallback = profile_dir
                .parent()
                .unwrap_or(&profile_dir)
                .join("downloads");
            std::fs::create_dir_all(&fallback)
                .map_err(|e| Error::new("LOCAL_IO", format!("无法初始化下载目录: {e}")))?;
            fallback
        };
        ensure_private_dir(&cache_dir)
            .map_err(|e| Error::new("LOCAL_IO", format!("无法初始化缓存目录: {e}")))?;
        let staging_dir = cache_dir.join("upload-staging");
        ensure_private_dir(&staging_dir)
            .map_err(|e| Error::new("LOCAL_IO", format!("无法初始化上传暂存目录: {e}")))?;

        let lock_file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(profile_dir.join("app.lock"))
            .map_err(|e| Error::new("LOCAL_IO", format!("无法打开应用锁文件: {e}")))?;
        fs2::FileExt::try_lock_exclusive(&lock_file)
            .map_err(|_| Error::new("PROFILE_IN_USE", "资料目录正在被另一个实例使用"))?;

        quark_core::diagnostics::install_panic_breadcrumb(profile_dir.clone());
        let media_token = new_random_token()
            .map_err(|e| Error::new("SYSTEM", format!("无法生成本地媒体代理密钥: {e}")))?;

        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(4)
            .thread_name("qdl-android-rust")
            .thread_stack_size(4 * 1024 * 1024)
            .enable_all()
            .build()
            .map_err(|e| Error::new("SYSTEM", format!("无法启动 Rust 异步运行时: {e}")))?;

        let (state, shutdown_tx) = runtime.block_on(async {
            let core = Core::open(&profile_dir)?;
            // Ensure default downloadDir on Android points to the app's valid writable download directory
            // rather than an unavailable desktop `$HOME/Downloads` fallback.
            let cur_dl = core
                .settings()
                .get("downloadDir")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let dl_str = download_dir.to_string_lossy().to_string();
            if cur_dl.is_empty() || !dir_is_writable(Path::new(&cur_dl)) {
                let _ = core.set_settings(json!({ "downloadDir": dl_str }));
            }

            let transfers = TransferManager::open(core.clone())?;
            let hub = HubClient::new_for_surface(
                core.clone(),
                HubConfig::from_env_or_default(),
                Surface::Desktop,
            )?;
            let obs = hub.clone();
            transfers.set_observer(Arc::new(move |sample| obs.record_transfer_sample(sample)));
            tokio::spawn(hub.clone().run_telemetry_flusher_loop(VERSION));

            let task_list = transfers
                .call("transfer.list", Value::Null)
                .await
                .unwrap_or(Value::Null);
            prune_unreferenced_staging_dir(&staging_dir, &task_list);
            let agent = AgentModule::new(core.clone(), transfers.clone());
            let features = FeatureSettings::new(core.clone(), agent.clone(), Surface::Desktop);
            features.restore().await;
            let _ = agent.restore().await;

            let listener = tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
                .await
                .map_err(|e| Error::new("SYSTEM", format!("无法启动本地媒体代理: {e}")))?;
            let media_port = listener
                .local_addr()
                .map_err(|e| Error::new("SYSTEM", format!("无法读取本地媒体代理端口: {e}")))?
                .port();

            let state = Arc::new(BridgeState {
                core,
                transfers,
                hub,
                agent,
                features,
                account: RwLock::new(()),
                profile_dir,
                download_dir,
                cache_dir,
                staging_dir,
                media_port,
                media_token,
                update_progress: Arc::new(Mutex::new(json!({ "phase": "idle", "percent": 0 }))),
                _lock: lock_file,
            });

            let (shutdown_tx, mut shutdown_rx) = oneshot::channel::<()>();
            let proxy_state = state.clone();
            tokio::spawn(async move {
                loop {
                    let accepted = tokio::select! {
                        _ = &mut shutdown_rx => break,
                        res = listener.accept() => res,
                    };
                    let Ok((stream, _)) = accepted else {
                        continue;
                    };
                    let st = proxy_state.clone();
                    tokio::spawn(async move {
                        let service = service_fn(move |req| {
                            let st = st.clone();
                            async move {
                                Ok::<_, Infallible>(Box::pin(handle_media_request(st, req)).await)
                            }
                        });
                        let _ = http1::Builder::new()
                            .timer(TokioTimer::new())
                            .header_read_timeout(Duration::from_secs(15))
                            .serve_connection(TokioIo::new(stream), service)
                            .await;
                    });
                }
            });

            let init_ms = begun.elapsed().as_millis() as u64;
            state.hub.record_event_rich(
                if init_ms >= 4000 { "warn" } else { "info" },
                "startup",
                Some("NATIVE_INIT"),
                "",
                None,
                None,
                Some(init_ms),
                Some(json!({ "surface": "android", "nativeInitMs": init_ms })),
            );

            Ok::<_, Error>((state, shutdown_tx))
        })?;

        Ok(Arc::new(Self {
            runtime,
            state,
            proxy_shutdown: Mutex::new(Some(shutdown_tx)),
        }))
    }

    pub fn info(&self) -> Value {
        json!({
            "version": VERSION,
            "runtime": "Android + Kotlin Compose + Rust",
            "platform": "android",
            "arch": std::env::consts::ARCH,
            "engineKind": self.state.transfers.engine_kind(),
            "mediaProxyPort": self.state.media_port,
            "mediaProxyBaseUrl": format!("http://127.0.0.1:{}/preview/{}", self.state.media_port, self.state.media_token),
            "profileDir": self.state.profile_dir,
            "downloadDir": self.state.download_dir,
            "cacheDir": self.state.cache_dir,
            "stagingDir": self.state.staging_dir,
            "recommendedAssetKey": android_recommended_asset_key(),
        })
    }

    pub fn call_sync(&self, method: &str, params: Value) -> Result<Value> {
        let state = self.state.clone();
        let method_owned = method.to_string();
        self.runtime.block_on(async move {
            let started = std::time::Instant::now();
            let background = params["background"] == true;
            let result = dispatch_rpc(state.clone(), &method_owned, params).await;
            quark_core::diagnostics::record_rpc(
                &state.hub,
                &method_owned,
                background,
                started.elapsed(),
                &result,
            );
            result
        })
    }

    pub fn shutdown(&self) {
        if let Ok(mut tx) = self.proxy_shutdown.lock() {
            if let Some(sender) = tx.take() {
                let _ = sender.send(());
            }
        }
        let state = self.state.clone();
        self.runtime.block_on(async move {
            let _ = tokio::time::timeout(Duration::from_secs(6), state.transfers.pause_all()).await;
            let _ = tokio::time::timeout(Duration::from_secs(2), state.transfers.flush_pending())
                .await;
            if state.hub.is_opted_in() && state.hub.has_pending_telemetry() {
                let _ = tokio::time::timeout(
                    Duration::from_secs(2),
                    state.hub.flush_transfer_telemetry(VERSION),
                )
                .await;
            }
            let _ = tokio::time::timeout(Duration::from_secs(2), async {
                state.features.shutdown().await;
                state.agent.stop().await;
            })
            .await;
        });
    }
}

fn enrich_preview_urls_with(media_port: u16, media_token: &str, result: &mut Value) {
    let Some(ticket) = result.get("ticket").and_then(|v| v.as_str()).map(str::to_owned) else {
        return;
    };
    let base = format!("http://127.0.0.1:{media_port}/preview/{media_token}/{ticket}");
    if let Some(obj) = result.as_object_mut() {
        obj.insert("mediaBaseUrl".into(), json!(base));
        let is_hls = obj.get("source").and_then(|v| v.as_str()) == Some("hls")
            || obj.get("hls").and_then(|v| v.as_bool()) == Some(true);
        if is_hls {
            obj.insert("hls".into(), json!(true));
            obj.insert("mediaUrl".into(), json!(format!("{base}/play.m3u8")));
        } else {
            obj.insert("mediaUrl".into(), json!(base));
        }
    }
}

fn enrich_preview_urls(state: &BridgeState, result: &mut Value) {
    enrich_preview_urls_with(state.media_port, &state.media_token, result);
}

fn remove_empty_parent_dirs(start: &Path, stop_root: &Path) {
    let mut cur = start;
    while cur != stop_root && cur.starts_with(stop_root) {
        if std::fs::remove_dir(cur).is_err() {
            break;
        }
        match cur.parent() {
            Some(parent) => cur = parent,
            None => break,
        }
    }
}

fn collect_referenced_staging_paths(staging_dir: &Path, task_list: &Value) -> std::collections::HashSet<PathBuf> {
    let mut refs = std::collections::HashSet::new();
    let canon_root = std::fs::canonicalize(staging_dir).ok();
    let Some(arr) = task_list.as_array() else {
        return refs;
    };
    for task in arr {
        if task.get("kind").and_then(|v| v.as_str()) != Some("upload") {
            continue;
        }
        // Completed uploads never need their staged copy again; exclude them so cache space is reclaimed.
        if task.get("status").and_then(|v| v.as_str()) == Some("done") {
            continue;
        }
        let Some(raw_path) = task.get("localPath").and_then(|v| v.as_str()) else {
            continue;
        };
        if raw_path.is_empty() {
            continue;
        }
        let p = PathBuf::from(raw_path);
        if p.starts_with(staging_dir) {
            refs.insert(p.clone());
        }
        if let Ok(canon) = std::fs::canonicalize(&p) {
            if canon_root.as_ref().is_some_and(|r| canon.starts_with(r)) {
                refs.insert(canon);
            }
        }
    }
    refs
}

async fn remove_staged_upload_file(staging_dir: &Path, raw_path: &str) {
    let path = Path::new(raw_path);
    let Ok(rel) = path.strip_prefix(staging_dir) else {
        return;
    };
    if rel
        .components()
        .all(|c| matches!(c, std::path::Component::Normal(_)))
        && tokio::fs::symlink_metadata(path)
            .await
            .is_ok_and(|m| m.is_file())
    {
        let _ = tokio::fs::remove_file(path).await;
        if let Some(parent) = path.parent() {
            remove_empty_parent_dirs(parent, staging_dir);
        }
    }
}

/// Reclaims staging copies of completed upload tasks without disturbing newly staged batches
/// that have not yet been submitted to `transfer.upload`.
async fn sweep_completed_staged_uploads(state: &BridgeState, method: &str, payload: &Value) {
    let task_rows = if method == "transfer.sync" {
        payload.get("tasks").and_then(|v| v.as_array())
    } else {
        payload.as_array()
    };
    let Some(rows) = task_rows else {
        return;
    };
    let mut existing_done_paths = Vec::new();
    for task in rows {
        if task.get("kind").and_then(|v| v.as_str()) != Some("upload")
            || task.get("status").and_then(|v| v.as_str()) != Some("done")
        {
            continue;
        }
        let Some(raw_path) = task.get("localPath").and_then(|v| v.as_str()) else {
            continue;
        };
        if raw_path.is_empty() || !Path::new(raw_path).starts_with(&state.staging_dir) {
            continue;
        }
        if tokio::fs::symlink_metadata(Path::new(raw_path))
            .await
            .is_ok_and(|m| m.is_file())
        {
            existing_done_paths.push(raw_path.to_owned());
        }
    }
    if existing_done_paths.is_empty() {
        return;
    }
    let full_list = if method == "transfer.list"
        || (method == "transfer.sync" && payload.get("full").and_then(|v| v.as_bool()) == Some(true))
    {
        Value::Array(rows.clone())
    } else {
        match state.transfers.call("transfer.list", Value::Null).await {
            Ok(v) => v,
            Err(_) => return,
        }
    };
    let active_refs = collect_referenced_staging_paths(&state.staging_dir, &full_list);
    for raw_path in existing_done_paths {
        let p = PathBuf::from(&raw_path);
        let still_referenced = active_refs.contains(&p)
            || std::fs::canonicalize(&p)
                .ok()
                .is_some_and(|c| active_refs.contains(&c));
        if !still_referenced {
            remove_staged_upload_file(&state.staging_dir, &raw_path).await;
        }
    }
}

fn prune_unreferenced_staging_dir(staging_dir: &Path, task_list: &Value) {
    if !staging_dir.is_dir() {
        return;
    }
    let referenced = collect_referenced_staging_paths(staging_dir, task_list);
    let mut stack = vec![staging_dir.to_path_buf()];
    let mut dirs_postorder = Vec::new();
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(meta) = std::fs::symlink_metadata(&path) else {
                continue;
            };
            if meta.file_type().is_symlink() {
                let _ = std::fs::remove_file(&path);
                continue;
            }
            if meta.is_dir() {
                dirs_postorder.push(path.clone());
                stack.push(path);
            } else if meta.is_file() {
                let keep = referenced.contains(&path)
                    || std::fs::canonicalize(&path)
                        .ok()
                        .is_some_and(|c| referenced.contains(&c));
                if !keep {
                    let _ = std::fs::remove_file(&path);
                }
            }
        }
    }
    for dir in dirs_postorder.into_iter().rev() {
        if dir != staging_dir && dir.starts_with(staging_dir) {
            let _ = std::fs::remove_dir(&dir);
        }
    }
}

fn sanitize_android_hub_payload(mut val: Value, core_settings: Option<&Value>) -> Value {
    if let Some(obj) = val.as_object_mut() {
        obj.insert("platform".into(), json!("android"));
        obj.insert("surface".into(), json!("android"));
        let key = android_recommended_asset_key();
        // Never allow desktop fallback keys like `windows-x64-portable` to surface on Android.
        let rec_is_android = obj
            .get("recommendedAssetKey")
            .and_then(|v| v.as_str())
            .is_some_and(|s| s.starts_with("android-"));
        if !rec_is_android {
            obj.insert("recommendedAssetKey".into(), json!(key));
            if let Some(assets) = obj.get("assets").and_then(|v| v.as_object()) {
                let found = assets.get(key).cloned().unwrap_or(Value::Null);
                obj.insert("recommendedAsset".into(), found);
            } else {
                obj.insert("recommendedAsset".into(), Value::Null);
            }
        }
        obj.insert("hasUiHotfix".into(), Value::Bool(false));

        // Normalize Hub config/update fields so Kotlin and Rust private overlay stay aligned.
        if let Some(avail) = obj.get("available").and_then(|v| v.as_bool()) {
            if !obj.contains_key("configured") {
                obj.insert("configured".into(), json!(avail));
            }
        }
        if let Some(tel) = obj.get("telemetryOptIn").and_then(|v| v.as_bool()) {
            if !obj.contains_key("includeTelemetry") {
                obj.insert("includeTelemetry".into(), json!(tel));
            }
        }
        if let Some(base_url) = obj.get("baseUrl").and_then(|v| v.as_str()).map(str::to_owned) {
            if obj.get("hubUrl").and_then(|v| v.as_str()).unwrap_or("").is_empty() {
                obj.insert("hubUrl".into(), json!(base_url));
            }
        }
        if let Some(release_page) = obj
            .get("releasePageUrl")
            .and_then(|v| v.as_str())
            .map(str::to_owned)
        {
            if obj
                .get("releaseUrl")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .is_empty()
            {
                obj.insert("releaseUrl".into(), json!(release_page));
            }
        }
        if obj
            .get("channel")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .is_empty()
        {
            let channel = core_settings
                .and_then(|s| s.get("updateChannel"))
                .and_then(|v| v.as_str())
                .filter(|s| matches!(*s, "stable" | "beta"))
                .unwrap_or(if VERSION.contains("beta") {
                    "beta"
                } else {
                    "stable"
                });
            obj.insert("channel".into(), json!(channel));
        }
    }
    val
}

fn parse_cookies_input(params: &Value) -> Result<Value> {
    if let Some(arr) = params.get("cookies").and_then(|v| v.as_array()) {
        return Ok(Value::Array(arr.clone()));
    }
    let raw = params["cookie"].as_str().unwrap_or("").trim();
    if raw.is_empty() {
        return Err(Error::new("INVALID_ARG", "Cookie 不能为空"));
    }
    if raw.starts_with('[') {
        serde_json::from_str(raw)
            .map_err(|_| Error::new("INVALID_ARG", "无法解析 Cookie JSON 数组"))
    } else {
        let domain = params["domain"]
            .as_str()
            .filter(|s| !s.is_empty())
            .unwrap_or("quark.cn");
        let list: Vec<Value> = raw
            .split(';')
            .filter_map(|pair| {
                let (name, value) = pair.trim().split_once('=')?;
                let n = name.trim();
                let v = value.trim();
                if n.is_empty() {
                    return None;
                }
                Some(json!({
                    "name": n,
                    "value": v,
                    "domain": domain,
                    "path": "/",
                    "secure": true
                }))
            })
            .collect();
        if list.is_empty() {
            return Err(Error::new("INVALID_ARG", "未识别到有效的 Cookie 键值对"));
        }
        Ok(Value::Array(list))
    }
}

async fn dispatch_rpc(state: Arc<BridgeState>, method: &str, params: Value) -> Result<Value> {
    match method {
        "app.info" => Ok(json!({
            "version": VERSION,
            "runtime": "Android + Kotlin Compose + Rust",
            "platform": "android",
            "arch": std::env::consts::ARCH,
            "engineKind": state.transfers.engine_kind(),
            "mediaProxyPort": state.media_port,
            "mediaProxyBaseUrl": format!("http://127.0.0.1:{}/preview/{}", state.media_port, state.media_token),
            "profileDir": state.profile_dir,
            "downloadDir": state.download_dir,
            "stagingDir": state.staging_dir,
            "recommendedAssetKey": android_recommended_asset_key(),
        })),
        "app.stateVersions" => Ok(json!({
            "transferRevision": state.transfers.revision(),
            "sessionGeneration": state.core.session_generation(),
            "featureRevision": state.core.feature_revision(),
        })),
        "auth.qrPoll" => {
            match state.core.qr_poll_verified(&params).await? {
                quark_core::QrPollOutcome::State(res) => Ok(res),
                quark_core::QrPollOutcome::Ready(verified) => {
                    let _guard = state.account.write().await;
                    let generation = state.core.session_generation();
                    let paused_ids = state.transfers.pause_all_returning_ids().await?;
                    let committed = match state.core.commit_qr_login(verified) {
                        Ok(val) => val,
                        Err(e) => {
                            if state.core.ensure_session(generation).is_ok() {
                                let _ = state.transfers.resume_ids(&paused_ids).await;
                            }
                            state.transfers.notify_change();
                            return Err(e);
                        }
                    };
                    if committed["state"].as_str() != Some("ok") {
                        if state.core.ensure_session(generation).is_ok() {
                            let _ = state.transfers.resume_ids(&paused_ids).await;
                        }
                        state.transfers.notify_change();
                        return Ok(committed);
                    }
                    state.agent.reset_for_account_change().await;
                    state.transfers.notify_change();
                    Ok(committed)
                }
            }
        }
        "auth.login" => {
            let cookies = parse_cookies_input(&params)?;
            let generation = state.core.session_generation();
            let candidate = state.core.verify_login(cookies).await?;
            let _guard = state.account.write().await;
            state.core.ensure_session(generation)?;
            let paused_ids = state.transfers.pause_all_returning_ids().await?;
            if let Err(e) = state.core.commit_login(candidate) {
                if state.core.ensure_session(generation).is_ok() {
                    let _ = state.transfers.resume_ids(&paused_ids).await;
                }
                state.transfers.notify_change();
                return Err(e);
            }
            state.agent.reset_for_account_change().await;
            state.transfers.notify_change();
            state.core.call("auth.status", Value::Null).await
        }
        "auth.logout" => {
            let _guard = state.account.write().await;
            state.transfers.pause_all().await?;
            let result = state.core.call(method, params).await?;
            state.agent.reset_for_account_change().await;
            state.transfers.notify_change();
            Ok(result)
        }
        "settings.set" | "features.applyPreset" => {
            let saved = state.features.apply(method, params).await?;
            state.transfers.notify_scheduler();
            Ok(saved)
        }
        "preview.open" => {
            let _guard = state.account.read().await;
            let mut result = state.core.call(method, params).await?;
            enrich_preview_urls(&state, &mut result);
            Ok(result)
        }
        "transfer.upload"
        | "transfer.download"
        | "transfer.saveShare"
        | "transfer.resume"
        | "transfer.retry"
        | "transfer.resumeAll"
        | "transfer.retryFailed" => {
            let _guard = state.account.read().await;
            quark_app::transfer_call(&state.core, &state.transfers, method, params).await
        }
        "transfer.list" | "transfer.sync" => {
            let res = quark_app::transfer_call(&state.core, &state.transfers, method, params).await?;
            sweep_completed_staged_uploads(&state, method, &res).await;
            Ok(res)
        }
        "transfer.activity" | "transfer.pause" | "transfer.pauseAll" | "transfer.cancel" => {
            quark_app::transfer_call(&state.core, &state.transfers, method, params).await
        }
        "transfer.clear" | "transfer.remove" => {
            let _guard = state.account.read().await;
            let mut result = state
                .transfers
                .remove_records(&params, method == "transfer.remove")
                .await?;
            for source in std::mem::take(&mut result.unreferenced_uploads) {
                remove_staged_upload_file(&state.staging_dir, &source).await;
            }
            Ok(if method == "transfer.remove" {
                result.report()
            } else {
                Value::Null
            })
        }
        "hub.config" => {
            let settings = state.core.settings();
            Ok(sanitize_android_hub_payload(
                state.hub.config_info(VERSION),
                Some(&settings),
            ))
        }
        "hub.setOptIn" => {
            let settings = state.core.settings();
            Ok(sanitize_android_hub_payload(
                state.hub.set_opt_in(
                    params["optIn"].as_bool().unwrap_or(false),
                    params["includeTelemetry"] == true,
                    VERSION,
                )?,
                Some(&settings),
            ))
        }
        "hub.checkUpdate" => {
            let settings = state.core.settings();
            Ok(sanitize_android_hub_payload(
                state.hub.check_update(VERSION).await?,
                Some(&settings),
            ))
        }
        "hub.downloadUpdate" => {
            let asset_key = params["assetKey"].as_str();
            let local_dir = params["localDir"].as_str();
            let progress_slot = state.update_progress.clone();
            if let Ok(mut guard) = progress_slot.lock() {
                *guard = json!({ "phase": "starting", "percent": 0, "downloaded": 0, "total": 0 });
            }
            let res = state
                .hub
                .download_update(VERSION, asset_key, local_dir, move |prog| {
                    if let Ok(mut guard) = progress_slot.lock() {
                        *guard = prog;
                    }
                })
                .await;
            if let Ok(ref ok) = res {
                if let Ok(mut guard) = state.update_progress.lock() {
                    *guard = json!({
                        "phase": "done",
                        "percent": 100,
                        "path": ok["path"],
                        "filename": ok["filename"],
                    });
                }
            } else if let Ok(mut guard) = state.update_progress.lock() {
                *guard = json!({ "phase": "error", "percent": 0 });
            }
            res
        }
        "hub.updateProgress" => {
            let snapshot = state
                .update_progress
                .lock()
                .map(|g| g.clone())
                .unwrap_or_else(|_| json!({ "phase": "idle", "percent": 0 }));
            Ok(snapshot)
        }
        "hub.sendTelemetry" => state.hub.send_telemetry(VERSION, params).await,
        "hub.submitFeedback" => state.hub.submit_feedback(VERSION, params).await,
        "hub.listFeedback" => state.hub.list_feedback_paged(params).await,
        "hub.replyFeedback" => state.hub.reply_feedback(params).await,
        "hub.logPreview" => Ok(json!({
            "logs": state.hub.feedback_log_preview(None),
            "calls": state.hub.call_summary(),
        })),
        "hub.recordEvent" => {
            quark_core::diagnostics::record_renderer_event(&state.hub, &params);
            Ok(json!({ "ok": true }))
        }
        // Do not hold the write-preferring account RwLock across long-running or cancellation calls
        // (`chat.send` / `chat.cancel` / `fs.waitTask`), which already guard session_generation internally.
        "chat.cancel" | "chat.send" => state.agent.call(method, params, None).await,
        "fs.waitTask" => state.core.call(method, params).await,
        _ if method.starts_with("agent.") || method.starts_with("chat.") => {
            let _guard = state.account.read().await;
            state.agent.call(method, params, None).await
        }
        _ if matches!(
            method,
            "preview.close"
                | "auth.status"
                | "auth.verify"
                | "auth.quota"
                | "auth.getUserInfo"
                | "auth.qrStart"
                | "auth.qrCancel"
                | "auth.keepalive"
                | "coupon.check"
                | "coupon.consume"
                | "settings.get"
        ) || method.starts_with("fs.")
            || method.starts_with("archive.")
            || method.starts_with("recycle.")
            || method.starts_with("share.")
            || method.starts_with("secret.")
            || method.starts_with("offline.") =>
        {
            let _guard = state.account.read().await;
            let res = state.core.call(method, params).await?;
            if method == "coupon.consume" && res["effective"] == true {
                let ratio = res["accelRatio"]
                    .as_f64()
                    .filter(|r| *r > 0.0)
                    .unwrap_or(2.0);
                state
                    .transfers
                    .mark_active_downloads_coupon(res["taskId"].as_str(), ratio);
            }
            Ok(res)
        }
        _ => Err(Error::new("UNAVAILABLE", format!("Android 端暂不支持该调用: {method}"))),
    }
}

fn jstring_to_string(env: &mut JNIEnv, input: &JString) -> Result<String> {
    env.get_string(input)
        .map(|s| s.into())
        .map_err(|e| Error::new("INVALID_ARG", format!("JNI 字符串解码失败: {e}")))
}

fn string_to_jstring(env: &mut JNIEnv, output: String) -> jstring {
    env.new_string(output)
        .map(|s| s.into_raw())
        .unwrap_or(std::ptr::null_mut())
}

#[no_mangle]
pub extern "system" fn Java_cn_quarkdrive_lite_bridge_QuarkNativeBridge_nativeInit(
    mut env: JNIEnv,
    _class: JClass,
    profile_dir: JString,
    download_dir: JString,
    cache_dir: JString,
) -> jstring {
    let profile = match jstring_to_string(&mut env, &profile_dir) {
        Ok(s) => s,
        Err(e) => return string_to_jstring(&mut env, err_envelope(&e)),
    };
    let download = match jstring_to_string(&mut env, &download_dir) {
        Ok(s) => s,
        Err(e) => return string_to_jstring(&mut env, err_envelope(&e)),
    };
    let cache = match jstring_to_string(&mut env, &cache_dir) {
        Ok(s) => s,
        Err(e) => return string_to_jstring(&mut env, err_envelope(&e)),
    };

    let response = std::panic::catch_unwind(|| {
        let mut slot = global_slot()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(existing) = slot.as_ref() {
            return ok_envelope(existing.info());
        }
        match AndroidBridge::open(
            PathBuf::from(profile),
            PathBuf::from(download),
            PathBuf::from(cache),
        ) {
            Ok(bridge) => {
                let info = bridge.info();
                *slot = Some(bridge);
                ok_envelope(info)
            }
            Err(err) => err_envelope(&err),
        }
    })
    .unwrap_or_else(|_| err_envelope(&Error::new("PANIC", "Rust 核心初始化发生异常")));

    string_to_jstring(&mut env, response)
}

#[no_mangle]
pub extern "system" fn Java_cn_quarkdrive_lite_bridge_QuarkNativeBridge_nativeCall(
    mut env: JNIEnv,
    _class: JClass,
    method: JString,
    params_json: JString,
) -> jstring {
    let method_str = match jstring_to_string(&mut env, &method) {
        Ok(s) => s,
        Err(e) => return string_to_jstring(&mut env, err_envelope(&e)),
    };
    let params_str = match jstring_to_string(&mut env, &params_json) {
        Ok(s) => s,
        Err(e) => return string_to_jstring(&mut env, err_envelope(&e)),
    };

    let response = std::panic::catch_unwind(|| {
        let bridge = {
            let slot = global_slot()
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            slot.clone()
        };
        let Some(bridge) = bridge else {
            return err_envelope(&Error::new("NOT_INITIALIZED", "Rust 核心尚未初始化"));
        };
        let params: Value = if params_str.trim().is_empty() {
            Value::Null
        } else {
            match serde_json::from_str(&params_str) {
                Ok(v) => v,
                Err(e) => {
                    return err_envelope(&Error::new(
                        "INVALID_ARG",
                        format!("请求 JSON 无效: {e}"),
                    ))
                }
            }
        };
        match bridge.call_sync(&method_str, params) {
            Ok(result) => ok_envelope(result),
            Err(err) => err_envelope(&err),
        }
    })
    .unwrap_or_else(|_| err_envelope(&Error::new("PANIC", "Rust 调用发生内部异常")));

    string_to_jstring(&mut env, response)
}

#[no_mangle]
pub extern "system" fn Java_cn_quarkdrive_lite_bridge_QuarkNativeBridge_nativeShutdown(
    mut env: JNIEnv,
    _class: JClass,
) -> jstring {
    let response = std::panic::catch_unwind(|| {
        let taken = {
            let mut slot = global_slot()
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            slot.take()
        };
        if let Some(bridge) = taken {
            bridge.shutdown();
        }
        ok_envelope(json!({ "shutdown": true }))
    })
    .unwrap_or_else(|_| err_envelope(&Error::new("PANIC", "Rust 关闭流程发生异常")));

    string_to_jstring(&mut env, response)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn android_bridge_lifecycle_rpc_and_hub_sanitization() {
        let dir = tempfile::tempdir().unwrap();
        let profile = dir.path().join("profile");
        let downloads = dir.path().join("downloads");
        let cache = dir.path().join("cache");

        let bridge = AndroidBridge::open(profile.clone(), downloads.clone(), cache).unwrap();
        let info = bridge.call_sync("app.info", Value::Null).unwrap();
        assert_eq!(info["platform"], "android");
        assert!(info["mediaProxyPort"].as_u64().unwrap_or(0) > 0);
        assert!(info["mediaProxyBaseUrl"]
            .as_str()
            .unwrap()
            .starts_with("http://127.0.0.1:"));

        let auth = bridge.call_sync("auth.status", Value::Null).unwrap();
        assert_eq!(auth["loggedIn"], false);

        let saved = bridge
            .call_sync("settings.set", json!({ "theme": "dark" }))
            .unwrap();
        assert_eq!(saved["theme"], "dark");

        let hub = bridge.call_sync("hub.config", Value::Null).unwrap();
        assert_eq!(hub["platform"], "android");
        assert_eq!(hub["surface"], "android");
        assert!(hub["recommendedAssetKey"]
            .as_str()
            .unwrap()
            .starts_with("android-"));
        assert_ne!(hub["recommendedAssetKey"], "windows-x64-portable");

        let tasks = bridge.call_sync("transfer.list", Value::Null).unwrap();
        assert_eq!(tasks, json!([]));

        let versions = bridge.call_sync("app.stateVersions", Value::Null).unwrap();
        assert!(versions["transferRevision"].is_u64());

        // transfer.saveShare must be routed on Android (not UNAVAILABLE).
        let save_err = bridge
            .call_sync("transfer.saveShare", json!({ "id": "missing" }))
            .unwrap_err();
        assert_ne!(save_err.code, "UNAVAILABLE");

        bridge.shutdown();
    }

    #[test]
    fn android_media_proxy_rejects_bad_token_and_missing_ticket() {
        let dir = tempfile::tempdir().unwrap();
        let bridge = AndroidBridge::open(
            dir.path().join("p"),
            dir.path().join("d"),
            dir.path().join("c"),
        )
        .unwrap();
        let info = bridge.info();
        let port = info["mediaProxyPort"].as_u64().unwrap();
        let base = info["mediaProxyBaseUrl"].as_str().unwrap().to_string();

        bridge.runtime.block_on(async move {
            use tokio::io::{AsyncReadExt, AsyncWriteExt};
            async fn http_status(port: u16, path: &str) -> u16 {
                let mut stream = tokio::net::TcpStream::connect((Ipv4Addr::LOCALHOST, port))
                    .await
                    .unwrap();
                let req = format!(
                    "GET {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n"
                );
                stream.write_all(req.as_bytes()).await.unwrap();
                let mut buf = Vec::new();
                stream.read_to_end(&mut buf).await.unwrap();
                let first_line = String::from_utf8_lossy(&buf)
                    .lines()
                    .next()
                    .unwrap_or("")
                    .to_string();
                first_line
                    .split_whitespace()
                    .nth(1)
                    .and_then(|s| s.parse::<u16>().ok())
                    .unwrap_or(0)
            }

            let port_u16 = port as u16;
            assert_eq!(http_status(port_u16, "/preview/wrongtoken/abc").await, 401);
            let token_path = base.strip_prefix(&format!("http://127.0.0.1:{port_u16}")).unwrap();
            assert_eq!(
                http_status(port_u16, &format!("{token_path}/nonexistent-ticket")).await,
                404
            );
        });

        bridge.shutdown();
    }

    #[test]
    fn parse_cookies_supports_header_string_and_json_array() {
        let a = parse_cookies_input(&json!({ "cookie": "__pus=abc; __puus=def" })).unwrap();
        assert_eq!(a.as_array().unwrap().len(), 2);
        let b = parse_cookies_input(&json!({
            "cookies": [{"name": "__pus", "value": "123", "domain": ".quark.cn", "path": "/", "secure": true}]
        }))
        .unwrap();
        assert_eq!(b.as_array().unwrap().len(), 1);
    }

    #[test]
    fn enrich_preview_urls_detects_source_hls_and_bool_hls() {
        let mut from_source = json!({ "ticket": "tk1", "source": "hls", "mime": "video/mp4" });
        enrich_preview_urls_with(8080, "tok", &mut from_source);
        assert_eq!(from_source["hls"], json!(true));
        assert_eq!(
            from_source["mediaUrl"],
            json!("http://127.0.0.1:8080/preview/tok/tk1/play.m3u8")
        );

        let mut from_flag = json!({ "ticket": "tk2", "hls": true });
        enrich_preview_urls_with(8080, "tok", &mut from_flag);
        assert_eq!(from_flag["hls"], json!(true));
        assert_eq!(
            from_flag["mediaUrl"],
            json!("http://127.0.0.1:8080/preview/tok/tk2/play.m3u8")
        );

        let mut direct_mp4 = json!({ "ticket": "tk3", "source": "mp4" });
        enrich_preview_urls_with(8080, "tok", &mut direct_mp4);
        assert_eq!(
            direct_mp4["mediaUrl"],
            json!("http://127.0.0.1:8080/preview/tok/tk3")
        );

        let mut unavailable = json!({ "unavailable": true, "qualities": [] });
        enrich_preview_urls_with(8080, "tok", &mut unavailable);
        assert!(unavailable.get("mediaUrl").is_none());
    }

    #[test]
    fn hub_payload_sanitization_bridges_overlay_fields_and_channel() {
        let raw = json!({
            "available": true,
            "optIn": true,
            "telemetryOptIn": true,
            "telemetryRequired": true,
            "baseUrl": "https://hub.example.invalid",
            "releasePageUrl": "https://github.com/xiaodianshiuwu/QuarkDriveLite/releases",
            "recommendedAssetKey": "windows-x64-portable"
        });
        let settings = json!({ "updateChannel": "beta" });
        let sanitized = sanitize_android_hub_payload(raw, Some(&settings));
        assert_eq!(sanitized["configured"], json!(true));
        assert_eq!(sanitized["includeTelemetry"], json!(true));
        assert_eq!(sanitized["hubUrl"], json!("https://hub.example.invalid"));
        assert_eq!(
            sanitized["releaseUrl"],
            json!("https://github.com/xiaodianshiuwu/QuarkDriveLite/releases")
        );
        assert_eq!(sanitized["channel"], json!("beta"));
        assert!(sanitized["recommendedAssetKey"]
            .as_str()
            .unwrap()
            .starts_with("android-"));
    }

    #[test]
    fn staging_cleanup_removes_nested_empty_dirs_and_prunes_unreferenced_on_startup() {
        let dir = tempfile::tempdir().unwrap();
        let staging = dir.path().join("upload-staging");
        let keep_file = staging.join("batch-keep/root/sub/keep.bin");
        let drop_file = staging.join("batch-drop/a/b/c/drop.bin");
        std::fs::create_dir_all(keep_file.parent().unwrap()).unwrap();
        std::fs::create_dir_all(drop_file.parent().unwrap()).unwrap();
        std::fs::write(&keep_file, b"keep").unwrap();
        std::fs::write(&drop_file, b"drop").unwrap();

        let tasks = json!([
            { "id": "u1", "kind": "upload", "localPath": keep_file.to_string_lossy() }
        ]);
        prune_unreferenced_staging_dir(&staging, &tasks);

        assert!(staging.is_dir());
        assert!(keep_file.is_file());
        assert!(!drop_file.exists());
        assert!(!staging.join("batch-drop").exists());

        // Now remove the kept file and verify empty ancestor directories up to staging_dir are cleaned.
        std::fs::remove_file(&keep_file).unwrap();
        remove_empty_parent_dirs(keep_file.parent().unwrap(), &staging);
        assert!(staging.is_dir());
        assert!(!staging.join("batch-keep").exists());
    }

    #[test]
    fn staging_cleanup_excludes_completed_uploads_from_active_references() {
        let dir = tempfile::tempdir().unwrap();
        let staging = dir.path().join("upload-staging");
        let done_file = staging.join("batch-done/done.bin");
        let active_file = staging.join("batch-active/active.bin");
        let paused_file = staging.join("batch-paused/paused.bin");
        for f in [&done_file, &active_file, &paused_file] {
            std::fs::create_dir_all(f.parent().unwrap()).unwrap();
            std::fs::write(f, b"data").unwrap();
        }
        let tasks = json!([
            { "id": "u1", "kind": "upload", "status": "done", "localPath": done_file.to_string_lossy() },
            { "id": "u2", "kind": "upload", "status": "running", "localPath": active_file.to_string_lossy() },
            { "id": "u3", "kind": "upload", "status": "paused", "localPath": paused_file.to_string_lossy() },
        ]);
        prune_unreferenced_staging_dir(&staging, &tasks);

        assert!(!done_file.exists());
        assert!(!staging.join("batch-done").exists());
        assert!(active_file.is_file());
        assert!(paused_file.is_file());
    }

    #[test]
    fn http_range_spec_and_content_range_total_parsing() {
        assert_eq!(
            parse_http_range_spec("bytes=0-1023"),
            Some(HttpRangeSpec::FromTo(0, 1023))
        );
        assert_eq!(
            parse_http_range_spec("BYTES=2097152-"),
            Some(HttpRangeSpec::From(2_097_152))
        );
        assert_eq!(
            parse_http_range_spec("bytes=-4096"),
            Some(HttpRangeSpec::Suffix(4096))
        );
        assert_eq!(parse_http_range_spec("bytes=500-100"), None);
        assert_eq!(parse_http_range_spec("bytes=-0"), None);
        assert_eq!(parse_http_range_spec("bytes=0-10, 20-30"), None);
        assert_eq!(parse_http_range_spec("items=0-10"), None);

        assert_eq!(
            parse_content_range_total("bytes 0-2097151/1782579200"),
            Some(1_782_579_200)
        );
        assert_eq!(parse_content_range_total("bytes */42"), Some(42));
        assert_eq!(parse_content_range_total("bytes 0-10/*"), None);
        assert_eq!(parse_content_range_total("invalid"), None);
    }
}
