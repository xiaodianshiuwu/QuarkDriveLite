mod cli;
mod io_routes;

use http_body_util::{combinators::UnsyncBoxBody, BodyExt, Full, Limited};
use hyper::header::HeaderValue;
use hyper::{
    body::{Bytes, Incoming},
    header,
    server::conn::http1,
    service::service_fn,
    Method, Request, Response, StatusCode,
};
use hyper_util::rt::{TokioIo, TokioTimer};
use quark_app::{agent::AgentModule, settings::FeatureSettings};
use quark_core::{
    hub::{HubClient, HubConfig},
    Core, Error,
};
use quark_transfer::TransferManager;
use serde_json::{json, Value};
use std::{
    collections::{HashMap, HashSet, VecDeque},
    convert::Infallible,
    io,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
    time::Duration,
};
use subtle::ConstantTimeEq;

pub(crate) const VERSION: &str = env!("CARGO_PKG_VERSION");
const INDEX: &str = include_str!("../../../src/renderer/index.html");
const COOKIE: &str = "qdl_web";
const SESSION_HEADER: &str = "x-qdl-session";
const COOKIE_MAX_AGE_SECS: u64 = 7 * 24 * 3600;
const ACCESS_RATE_LIMIT_MAX_FAILURES: usize = 10;
const ACCESS_RATE_LIMIT_WINDOW: Duration = Duration::from_secs(60);
const DEFAULT_MAX_UPLOAD_BYTES: u64 = 64 * 1024 * 1024 * 1024;
const MAX_CONCURRENT_CONNECTIONS: usize = 256;
type Body = UnsyncBoxBody<Bytes, io::Error>;
pub(crate) type Reply = Response<Body>;
pub(crate) type HostResult<T> = Result<T, Box<dyn std::error::Error>>;

pub(crate) struct State {
    pub(crate) core: Core,
    pub(crate) transfers: TransferManager,
    hub: HubClient,
    agent: Arc<AgentModule>,
    features: Arc<FeatureSettings>,
    key: String,
    session: String,
    host_policy: HostPolicy,
    pub(crate) uploads: PathBuf,
    pub(crate) max_upload_bytes: u64,
    access_failures: Mutex<VecDeque<std::time::Instant>>,
    events: Mutex<(u64, VecDeque<(u64, Value)>)>,
    pub(crate) account: tokio::sync::RwLock<()>,
    pub(crate) active_upload_batches: Mutex<HashMap<String, usize>>,
    pub(crate) aborted_upload_batches: Mutex<VecDeque<String>>,
    shutting_down: AtomicBool,
    _lock: std::fs::File,
}

#[derive(Clone, Debug)]
pub(crate) enum HostPolicy {
    /// Strict loopback-only mode (default when bound to 127.0.0.1 / ::1 and no allowlist set).
    LoopbackOnly,
    /// Explicit host allowlist (plus loopback hosts for healthchecks).
    AllowList(Vec<String>),
    /// Allow any syntactically valid Host header (used when bound to 0.0.0.0 / LAN or `QDL_WEB_ALLOWED_HOSTS=*`).
    /// All POST requests still enforce strict `Origin == http(s)://{Host}` same-origin verification
    /// and constant-time access-key / HttpOnly SameSite=Strict session authentication.
    AnyValidHost,
}

fn normalize_allowed_host_entry(raw: &str) -> Option<String> {
    let s = raw.trim();
    if s.is_empty() {
        return None;
    }
    if s == "*" {
        return Some("*".to_string());
    }
    if !s.contains('@') {
        let parsed = s
            .parse::<hyper::http::uri::Authority>()
            .ok()
            .filter(|a| a.as_str() == s);
        if let Some(auth) = parsed {
            return Some(
                auth.host()
                    .trim_start_matches('[')
                    .trim_end_matches(']')
                    .to_ascii_lowercase(),
            );
        }
    }
    let unbracketed = s.trim_start_matches('[').trim_end_matches(']');
    if unbracketed.parse::<std::net::Ipv6Addr>().is_ok() {
        return Some(unbracketed.to_ascii_lowercase());
    }
    None
}

impl HostPolicy {
    pub(crate) fn from_bind_and_env(bind_ip: std::net::IpAddr, allowed_hosts_env: Option<&str>) -> Self {
        if let Some(raw) = allowed_hosts_env.map(str::trim).filter(|s| !s.is_empty()) {
            let has_non_empty_token = raw.split(',').any(|s| !s.trim().is_empty());
            if has_non_empty_token {
                let entries: Vec<String> = raw
                    .split(',')
                    .filter_map(normalize_allowed_host_entry)
                    .collect();
                if entries.iter().any(|s| s == "*") {
                    return Self::AnyValidHost;
                }
                return Self::AllowList(entries);
            }
        }
        if bind_ip.is_loopback() {
            Self::LoopbackOnly
        } else {
            Self::AnyValidHost
        }
    }

    pub(crate) fn accepts_host(&self, host: &str) -> bool {
        let normalized = host
            .trim_start_matches('[')
            .trim_end_matches(']')
            .to_ascii_lowercase();
        if normalized == "127.0.0.1" || normalized == "localhost" || normalized == "::1" {
            return true;
        }
        match self {
            Self::LoopbackOnly => false,
            Self::AllowList(list) => list.iter().any(|allowed| allowed == &normalized),
            Self::AnyValidHost => !normalized.is_empty(),
        }
    }
}

pub(crate) fn validate_custom_access_key(raw: &str) -> HostResult<String> {
    let trimmed = raw.trim();
    if trimmed.len() < 16 || trimmed.len() > 128 {
        return Err("环境变量 QDL_WEB_ACCESS_KEY 长度须在 16 到 128 个字符之间".into());
    }
    if !trimmed.bytes().all(|b| b.is_ascii_graphic()) {
        return Err("环境变量 QDL_WEB_ACCESS_KEY 仅允许可见 ASCII 字符（不能包含空格或控制字符）".into());
    }
    Ok(trimmed.to_owned())
}

fn env_flag_enabled(name: &str) -> bool {
    std::env::var(name)
        .ok()
        .is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes" | "on"))
}

pub(crate) fn looks_like_windows_drive_path(raw: &str) -> bool {
    let bytes = raw.as_bytes();
    bytes.len() >= 2
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && (bytes.len() == 2 || matches!(bytes[2], b'\\' | b'/'))
}

pub(crate) fn parse_max_upload_bytes(raw: Option<&str>) -> u64 {
    raw.and_then(|s| s.trim().parse::<u64>().ok())
        .filter(|&v| v > 0)
        .unwrap_or(DEFAULT_MAX_UPLOAD_BYTES)
}

fn normalize_lexical_path(path: &Path) -> PathBuf {
    let mut lex = PathBuf::new();
    for comp in path.components() {
        match comp {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                lex.pop();
            }
            other => lex.push(other.as_os_str()),
        }
    }
    lex
}

fn resolve_path_for_policy(path: &Path) -> PathBuf {
    let lex = normalize_lexical_path(path);
    let mut cur = lex.as_path();
    let mut suffix: Vec<std::ffi::OsString> = Vec::new();
    loop {
        if let Ok(canon) = std::fs::canonicalize(cur) {
            let mut resolved = canon;
            for seg in suffix.into_iter().rev() {
                resolved.push(seg);
            }
            return resolved;
        }
        match (cur.parent(), cur.file_name()) {
            (Some(parent), Some(name)) => {
                suffix.push(name.to_os_string());
                cur = parent;
            }
            _ => return lex,
        }
    }
}

fn is_sensitive_system_dir(path: &Path) -> bool {
    #[cfg(unix)]
    {
        if path == Path::new("/") {
            return true;
        }
        const SENSITIVE_UNIX: [&str; 11] = [
            "/etc",
            "/private/etc",
            "/proc",
            "/sys",
            "/dev",
            "/bin",
            "/sbin",
            "/usr",
            "/boot",
            "/System",
            "/Library",
        ];
        SENSITIVE_UNIX
            .iter()
            .any(|dir| path.starts_with(Path::new(dir)))
    }
    #[cfg(windows)]
    {
        let raw = path.to_string_lossy();
        let trimmed = raw
            .strip_prefix(r"\\?\")
            .unwrap_or(&raw)
            .replace('/', "\\")
            .to_ascii_lowercase();
        let win_root = std::env::var("SystemRoot")
            .unwrap_or_else(|_| "C:\\Windows".to_string())
            .replace('/', "\\")
            .to_ascii_lowercase();
        let matches_root = |root: &str| {
            trimmed == root || trimmed.starts_with(&format!("{root}\\"))
        };
        matches_root("c:\\windows") || matches_root(&win_root)
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = path;
        false
    }
}

/// 校验 Web 端 `settings.set` 提交的 `downloadDir` 是否安全：
/// 禁止指向资料目录内部（官方默认回退 `<profile>/downloads` 除外）或受保护系统目录。
pub(crate) fn is_allowed_web_download_dir(raw: &str, profile_dir: &Path) -> bool {
    if !is_valid_host_download_dir(raw) {
        return false;
    }
    let raw_path = Path::new(raw.trim());
    let lex_target = normalize_lexical_path(raw_path);
    let resolved_target = resolve_path_for_policy(raw_path);
    if is_sensitive_system_dir(&lex_target) || is_sensitive_system_dir(&resolved_target) {
        return false;
    }
    let lex_profile = normalize_lexical_path(profile_dir);
    let resolved_profile = resolve_path_for_policy(profile_dir);
    for (target, profile) in [(&lex_target, &lex_profile), (&resolved_target, &resolved_profile)] {
        let allowed_fallback = profile.join("downloads");
        if target == profile
            || (target.starts_with(profile) && !target.starts_with(&allowed_fallback))
        {
            return false;
        }
    }
    true
}

pub(crate) fn is_valid_host_download_dir(raw: &str) -> bool {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.contains('\0') {
        return false;
    }
    #[cfg(unix)]
    {
        if looks_like_windows_drive_path(trimmed) {
            return false;
        }
        trimmed.starts_with('/') && Path::new(trimmed).is_absolute()
    }
    #[cfg(not(unix))]
    {
        Path::new(trimmed).is_absolute()
    }
}

fn has_explicit_persisted_download_dir(profile: &Path) -> bool {
    let Ok(bytes) = std::fs::read(profile.join("settings.json")) else {
        return false;
    };
    let Ok(val) = serde_json::from_slice::<Value>(&bytes) else {
        return false;
    };
    val.get("downloadDir")
        .and_then(Value::as_str)
        .is_some_and(is_valid_host_download_dir)
}

fn is_system_temp_dir_path(raw: &str) -> bool {
    let p = Path::new(raw.trim());
    let tmp = std::env::temp_dir();
    if p == tmp {
        return true;
    }
    if let (Ok(pc), Ok(tc)) = (p.canonicalize(), tmp.canonicalize()) {
        if pc == tc {
            return true;
        }
    }
    false
}

#[cfg(test)]
pub(crate) fn ensure_web_default_download_dir(profile: &Path, core: &Core) -> quark_core::Result<()> {
    ensure_web_default_download_dir_inner(profile, core, false)
}

fn ensure_web_default_download_dir_inner(
    profile: &Path,
    core: &Core,
    is_fresh_profile: bool,
) -> quark_core::Result<()> {
    let explicit = has_explicit_persisted_download_dir(profile);
    let has_env_download_dir = non_empty_env_os("QDL_WEB_DOWNLOAD_DIR").is_some();
    let current_dl = core
        .settings()
        .get("downloadDir")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .unwrap_or("")
        .to_string();
    let needs_default = (is_fresh_profile && has_env_download_dir)
        || !is_valid_host_download_dir(&current_dl)
        || (!explicit && is_system_temp_dir_path(&current_dl));
    if needs_default {
        let explicit_env_dl = non_empty_env_os("QDL_WEB_DOWNLOAD_DIR").map(PathBuf::from);
        let preferred = if let Some(dir) = explicit_env_dl {
            if dir.is_absolute() && dir.to_str().is_some_and(|s| !is_system_temp_dir_path(s)) {
                let _ = std::fs::create_dir_all(&dir);
                dir.is_dir().then_some(dir)
            } else {
                None
            }
        } else {
            non_empty_env_os("XDG_DOWNLOAD_DIR")
                .map(PathBuf::from)
                .or_else(|| non_empty_env_os("HOME").map(|h| PathBuf::from(h).join("Downloads")))
                .filter(|dir| {
                    dir.is_absolute()
                        && dir.is_dir()
                        && dir.to_str().is_some_and(|s| !is_system_temp_dir_path(s))
                })
        };
        let fallback_dl = match preferred {
            Some(dir) => dir,
            None => ensure_private_dir_all(profile, &[String::from("downloads")])?,
        };
        let _ = core.set_settings(json!({ "downloadDir": fallback_dl }));
    }
    Ok(())
}

fn non_empty_env_os(name: &str) -> Option<std::ffi::OsString> {
    std::env::var_os(name).filter(|value| !value.is_empty())
}

use cli::{parse_web_cli, print_web_help, print_web_startup_banner, web_abi_label, StartupBannerInfo};
#[cfg(unix)]
use io_routes::enforce_dir_0700;
use io_routes::{
    cleanup_orphan_web_uploads_sync, derive_web_session, download, ensure_private_dir_all,
    private_options, read_or_create_key, upload, upload_mkdir,
};

fn collect_active_transfer_hints(transfers: &TransferManager) -> Vec<Value> {
    transfers
        .snapshot()
        .as_array()
        .into_iter()
        .flatten()
        .filter(|t| matches!(t["status"].as_str(), Some("running" | "pending")))
        .take(6)
        .map(|t| {
            json!({
                "kind": t["kind"],
                "sizeBytes": t["size"],
                "transferredBytes": t["transferred"],
                "speedBps": t["speed"],
            })
        })
        .collect()
}

#[tokio::main]
async fn main() -> HostResult<()> {
    let mut cli = parse_web_cli()?;
    if env_flag_enabled("QDL_WEB_PRINT_KEY") {
        cli.print_key = true;
    }
    if cli.show_help {
        print_web_help();
        return Ok(());
    }
    if cli.show_version {
        println!(
            "quark-web v{VERSION} ({}/{} · {})",
            std::env::consts::OS,
            std::env::consts::ARCH,
            web_abi_label()
        );
        return Ok(());
    }
    let begun = std::time::Instant::now();
    let profile = cli
        .profile_override
        .clone()
        .or_else(|| non_empty_env_os("QK_PROFILE_DIR").map(PathBuf::from))
        .or_else(|| {
            non_empty_env_os("XDG_DATA_HOME").map(|p| PathBuf::from(p).join("quark-drive-lite-web"))
        })
        .or_else(|| {
            non_empty_env_os("HOME")
                .map(|p| PathBuf::from(p).join(".local/share/quark-drive-lite-web"))
        })
        .filter(|path| path.is_absolute())
        .ok_or("请通过 --profile 或 QK_PROFILE_DIR 指定绝对资料目录")?;
    let bind_ip = match cli.bind_override {
        Some(ip) => ip,
        None => match std::env::var("QDL_WEB_BIND") {
            Ok(value) if !value.trim().is_empty() => value
                .trim()
                .parse::<std::net::IpAddr>()
                .map_err(|_| format!("无效的 QDL_WEB_BIND 地址: {}", value.trim()))?,
            _ => std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST),
        },
    };
    let host_policy = HostPolicy::from_bind_and_env(
        bind_ip,
        std::env::var("QDL_WEB_ALLOWED_HOSTS").ok().as_deref(),
    );
    let port = match cli.port_override {
        Some(p) => p,
        None => match std::env::var("QDL_WEB_PORT") {
            Ok(value) if !value.trim().is_empty() => value.trim().parse::<u16>()?,
            _ => 8787,
        },
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        if let Ok(meta) = std::fs::symlink_metadata(&profile) {
            if meta.file_type().is_symlink() || !meta.is_dir() {
                return Err("资料目录路径无效".into());
            }
        } else {
            std::fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(&profile)?;
        }
        enforce_dir_0700(&profile)?;
    }
    #[cfg(not(unix))]
    std::fs::create_dir_all(&profile)?;
    let uploads = profile.join("web-uploads");
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        if let Ok(meta) = std::fs::symlink_metadata(&uploads) {
            if meta.file_type().is_symlink() || !meta.is_dir() {
                return Err("上传暂存目录路径无效".into());
            }
        } else {
            std::fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(&uploads)?;
        }
        enforce_dir_0700(&uploads)?;
    }
    #[cfg(not(unix))]
    std::fs::create_dir_all(&uploads)?;
    let lock = private_options()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(profile.join("app.lock"))?;
    fs2::FileExt::try_lock_exclusive(&lock).map_err(|_| "资料目录正在使用")?;
    quark_core::diagnostics::install_panic_breadcrumb(profile.clone());
    let key_path = profile.join("web-access.key");
    let key = match std::env::var("QDL_WEB_ACCESS_KEY") {
        Ok(raw) if !raw.trim().is_empty() => validate_custom_access_key(&raw)?,
        _ => read_or_create_key(&key_path)?,
    };
    let is_fresh_profile =
        !profile.join("session.bin").exists() && !profile.join("settings.json").exists();
    let core = Core::open(&profile)?;
    // On headless Linux servers/containers without ~/Downloads, settings.downloadDir may
    // start empty or fall back to /tmp; seed `QDL_WEB_DOWNLOAD_DIR` (on fresh profiles) or
    // a persistent `<profile>/downloads` folder unless the user explicitly persisted a valid path.
    ensure_web_default_download_dir_inner(&profile, &core, is_fresh_profile)?;
    let transfers = TransferManager::open(core.clone())?;
    let hub = HubClient::new_for_surface(
        core.clone(), HubConfig::from_env_or_default(), quark_core::diagnostics::Surface::Web,
    )?;
    let observer = hub.clone();
    transfers.set_observer(Arc::new(move |sample| {
        observer.record_transfer_sample(sample)
    }));
    tokio::spawn(hub.clone().run_telemetry_flusher_loop(VERSION));
    transfers.call("transfer.list", Value::Null).await?;
    let active_upload_batches: Mutex<HashMap<String, usize>> = Mutex::new(HashMap::new());
    {
        let uploads_gc = uploads.clone();
        let referenced = transfers.referenced_upload_paths();
        let active_snapshot = HashSet::new();
        let _ = tokio::task::spawn_blocking(move || {
            cleanup_orphan_web_uploads_sync(&uploads_gc, &referenced, &active_snapshot, Duration::from_secs(0));
        })
        .await;
    }
    let agent = AgentModule::new(core.clone(), transfers.clone());
    let features = FeatureSettings::new(core.clone(), agent.clone(), quark_core::diagnostics::Surface::Web);
    features.restore().await;
    let _ = agent.restore().await;
    let max_upload_bytes =
        parse_max_upload_bytes(std::env::var("QDL_WEB_MAX_UPLOAD_BYTES").ok().as_deref());
    let state = Arc::new(State {
        core,
        transfers,
        hub,
        agent, features,
        session: derive_web_session(&profile, &key)?,
        key,
        host_policy,
        uploads,
        max_upload_bytes,
        access_failures: Mutex::new(VecDeque::new()),
        events: Mutex::new((0, VecDeque::new())),
        account: tokio::sync::RwLock::new(()),
        active_upload_batches,
        aborted_upload_batches: Mutex::new(VecDeque::new()),
        shutting_down: AtomicBool::new(false),
        _lock: lock,
    });
    {
        let state_gc = state.clone();
        tokio::spawn(async move {
            let mut interval = tokio::time::interval(Duration::from_secs(30 * 60));
            interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            interval.tick().await;
            loop {
                interval.tick().await;
                let dir = state_gc.uploads.clone();
                let referenced = state_gc.transfers.referenced_upload_paths();
                let active_snapshot = state_gc.active_batch_snapshot();
                let _ = tokio::task::spawn_blocking(move || {
                    cleanup_orphan_web_uploads_sync(&dir, &referenced, &active_snapshot, Duration::from_secs(6 * 3600));
                })
                .await;
            }
        });
    }
    let socket = tokio::net::TcpListener::bind((bind_ip, port)).await?;
    let addr = socket.local_addr()?;
    let init_ms = begun.elapsed().as_millis() as u64;
    state.hub.record_event_rich(if init_ms >= 4000 { "warn" } else { "info" },
        "startup", Some("NATIVE_INIT"), "", None, None, Some(init_ms),
        Some(json!({"surface":"web","nativeInitMs":init_ms})));
    let download_dir = state
        .core
        .settings()
        .get("downloadDir")
        .and_then(|v| v.as_str())
        .unwrap_or("(未配置)")
        .to_string();
    print_web_startup_banner(&StartupBannerInfo {
        addr,
        key_path: &key_path,
        profile: &profile,
        download_dir: &download_dir,
        engine_kind: state.transfers.engine_kind(),
        init_ms,
        key: &state.key,
        cli: &cli,
    });
    let stop = async {
        #[cfg(unix)]
        {
            if let Ok(mut terminate) =
                tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
            {
                tokio::select! { _ = tokio::signal::ctrl_c() => (), _ = terminate.recv() => () }
                return;
            }
        }
        let _ = tokio::signal::ctrl_c().await;
    };
    let conn_limit = Arc::new(tokio::sync::Semaphore::new(MAX_CONCURRENT_CONNECTIONS));
    tokio::pin!(stop);
    loop {
        let permit = tokio::select! {
            _ = &mut stop => break,
            res = conn_limit.clone().acquire_owned() => match res {
                Ok(p) => p,
                Err(_) => break,
            }
        };
        let stream = tokio::select! {
            _ = &mut stop => break,
            result = socket.accept() => match result {
                Ok((stream, _)) => stream,
                Err(err) => {
                    drop(permit);
                    if !cli.quiet {
                        eprintln!("[quark-web] 接受连接暂时失败，将自动重试: {err}");
                    }
                    tokio::time::sleep(Duration::from_millis(50)).await;
                    continue;
                }
            }
        };
        let state = state.clone();
        tokio::spawn(async move {
            let _permit = permit;
            let service = service_fn(move |request| {
                let state = state.clone();
                async move { Ok::<_, Infallible>(route(state, request).await) }
            });
            let _ = http1::Builder::new()
                .timer(TokioTimer::new())
                .header_read_timeout(Duration::from_secs(10))
                .serve_connection(TokioIo::new(stream), service)
                .await;
        });
    }
    state.shutting_down.store(true, Ordering::Release);
    drop(socket);
    if !cli.quiet {
        eprintln!("[quark-web] 收到退出信号，正在暂停传输并保存断点状态...");
    }
    let _shutdown_guard =
        tokio::time::timeout(Duration::from_secs(3), state.account.write()).await.ok();
    let _ = tokio::time::timeout(Duration::from_secs(8), state.transfers.pause_all()).await;
    let _ = tokio::time::timeout(Duration::from_secs(2), state.transfers.flush_pending()).await;
    if state.hub.is_opted_in() && state.hub.has_pending_telemetry() {
        let _ = tokio::time::timeout(
            Duration::from_secs(2),
            state.hub.flush_transfer_telemetry(VERSION),
        )
        .await;
    }
    let _ = tokio::join!(
        tokio::time::timeout(Duration::from_secs(2), state.features.shutdown()),
        tokio::time::timeout(Duration::from_secs(2), state.agent.stop()),
    );
    if !cli.quiet {
        eprintln!("[quark-web] 已安全退出。");
    }
    Ok(())
}

pub(crate) fn response(status: StatusCode, content_type: &'static str, body: Body) -> Reply {
    Response::builder().status(status)
        .header(header::CONTENT_TYPE, content_type)
        .header(header::CACHE_CONTROL, "no-store")
        .header("x-content-type-options", "nosniff")
        .header("referrer-policy", "no-referrer")
        .header("content-security-policy", "default-src 'none'; script-src 'self'; style-src 'self' 'unsafe-inline'; img-src 'self' data:; media-src 'self' blob:; font-src 'self'; connect-src 'self'; frame-ancestors 'none'; base-uri 'none'; form-action 'none'")
        .body(body)
        .unwrap_or_else(|_| {
            let mut fallback = Response::new(bytes("内部错误"));
            *fallback.status_mut() = StatusCode::INTERNAL_SERVER_ERROR;
            fallback
        })
}

pub(crate) fn bytes(body: impl Into<Bytes>) -> Body {
    Full::new(body.into())
        .map_err(|e| match e {})
        .boxed_unsync()
}

fn reply(status: StatusCode, body: Value) -> Reply {
    response(
        status,
        "application/json; charset=utf-8",
        bytes(body.to_string()),
    )
}

pub(crate) fn failure(status: StatusCode, code: &str, message: &str) -> Reply {
    reply(
        status,
        json!({ "error": { "code": code, "message": message } }),
    )
}

async fn input(request: Request<Incoming>, max_bytes: usize) -> Result<Value, StatusCode> {
    let collected = Limited::new(request.into_body(), max_bytes)
        .collect()
        .await
        .map_err(|err| {
            if err.downcast_ref::<http_body_util::LengthLimitError>().is_some() {
                StatusCode::PAYLOAD_TOO_LARGE
            } else {
                StatusCode::BAD_REQUEST
            }
        })?;
    serde_json::from_slice(&collected.to_bytes()).map_err(|_| StatusCode::BAD_REQUEST)
}

fn allowed_host(request: &Request<Incoming>, policy: &HostPolicy) -> Option<String> {
    let host = request.headers().get(header::HOST)?.to_str().ok()?.trim();
    if host.is_empty() || host.bytes().any(|b| b.is_ascii_whitespace() || b.is_ascii_control()) {
        return None;
    }
    let parsed = host.parse::<hyper::http::uri::Authority>().ok()?;
    if parsed.as_str() != host || host.contains('@') {
        return None;
    }
    if !policy.accepts_host(parsed.host()) {
        return None;
    }
    Some(host.to_owned())
}

fn origin_matches_host(origin_header: Option<&str>, host: &str) -> bool {
    let Some(origin) = origin_header.map(str::trim) else {
        return false;
    };
    let (default_port, origin_authority_str) = if let Some(rest) = origin.strip_prefix("http://") {
        (80u16, rest)
    } else if let Some(rest) = origin.strip_prefix("https://") {
        (443u16, rest)
    } else {
        return false;
    };
    if origin_authority_str.is_empty()
        || origin_authority_str.contains(['/', '?', '#', '@'])
        || host.contains('@')
    {
        return false;
    }
    let Ok(origin_auth) = origin_authority_str.parse::<hyper::http::uri::Authority>() else {
        return false;
    };
    if origin_auth.as_str() != origin_authority_str {
        return false;
    }
    let host_trimmed = host.trim();
    let Ok(host_auth) = host_trimmed.parse::<hyper::http::uri::Authority>() else {
        return false;
    };
    if host_auth.as_str() != host_trimmed {
        return false;
    }
    let origin_host = origin_auth
        .host()
        .trim_start_matches('[')
        .trim_end_matches(']');
    let target_host = host_auth
        .host()
        .trim_start_matches('[')
        .trim_end_matches(']');
    if !origin_host.eq_ignore_ascii_case(target_host) {
        return false;
    }
    let origin_port = origin_auth.port_u16().unwrap_or(default_port);
    let host_port = host_auth.port_u16().unwrap_or(default_port);
    origin_port == host_port
}

fn origin_matches_request(
    request: &Request<Incoming>,
    origin_header: Option<&str>,
    host: &str,
    policy: &HostPolicy,
) -> bool {
    if origin_matches_host(origin_header, host) {
        return true;
    }
    // Reverse proxies on non-standard ports (common on home NAS setups where 80/443
    // are blocked) often strip the external port in `Host` while forwarding the
    // external authority via `X-Forwarded-Host` or `X-Forwarded-Port`.
    if let Some(xfh_raw) = request
        .headers()
        .get("x-forwarded-host")
        .and_then(|v| v.to_str().ok())
    {
        if let Some(first) = xfh_raw.split(',').next().map(str::trim).filter(|s| !s.is_empty()) {
            if !first.contains('@') {
                if let Ok(parsed) = first.parse::<hyper::http::uri::Authority>() {
                    if parsed.as_str() == first
                        && policy.accepts_host(parsed.host())
                        && origin_matches_host(origin_header, first)
                    {
                        return true;
                    }
                }
            }
        }
    }
    if let Some(xfp_raw) = request
        .headers()
        .get("x-forwarded-port")
        .and_then(|v| v.to_str().ok())
    {
        if let Some(port) = xfp_raw
            .split(',')
            .next()
            .map(str::trim)
            .and_then(|s| s.parse::<u16>().ok())
        {
            if let Ok(host_auth) = host.trim().parse::<hyper::http::uri::Authority>() {
                if host_auth.port_u16().is_none() {
                    let combined = format!("{}:{}", host_auth.host(), port);
                    if origin_matches_host(origin_header, &combined) {
                        return true;
                    }
                }
            }
        }
    }
    false
}

fn authorized(request: &Request<Incoming>, session: &str) -> bool {
    let cookie_ok = request
        .headers()
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .any(|v| {
            v.split(';').any(|part| {
                part.trim().split_once('=').is_some_and(|(name, token)| {
                    name == COOKIE && bool::from(token.as_bytes().ct_eq(session.as_bytes()))
                })
            })
        });
    if cookie_ok {
        return true;
    }
    request
        .headers()
        .get(SESSION_HEADER)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .is_some_and(|token| bool::from(token.as_bytes().ct_eq(session.as_bytes())))
}

async fn route(state: Arc<State>, request: Request<Incoming>) -> Reply {
    if state.shutting_down.load(Ordering::Acquire) {
        return failure(
            StatusCode::SERVICE_UNAVAILABLE,
            "SHUTTING_DOWN",
            "服务正在安全退出",
        );
    }
    let path = request.uri().path();
    let method = request.method();
    if (method == Method::GET || method == Method::HEAD) && path == "/healthz" {
        return reply(StatusCode::OK, json!({ "ok": true, "version": VERSION }));
    }
    let Some(host) = allowed_host(&request, &state.host_policy) else {
        return failure(
            StatusCode::FORBIDDEN,
            "FORBIDDEN",
            "请使用允许的主机地址访问（或在容器/反代场景配置 QDL_WEB_ALLOWED_HOSTS）",
        );
    };
    if method == Method::GET {
        let asset = match path {
            "/" | "/index.html" => return response(
                StatusCode::OK,
                "text/html; charset=utf-8",
                bytes(INDEX.lines()
                    .filter(|line| !line.starts_with("<meta http-equiv=\"Content-Security-Policy\""))
                    .collect::<Vec<_>>()
                    .join("\n")
                    .replace(
                    "<script src=\"tauri-bridge.js\"",
                    "<script src=\"web-bridge.js\" defer></script><script src=\"tauri-bridge.js\"",
                )),
            ),
            "/styles.css" => Some((
                "text/css; charset=utf-8",
                include_str!("../../../src/renderer/styles.css"),
            )),
            "/web-bridge.js" => Some((
                "text/javascript; charset=utf-8",
                include_str!("../../../src/renderer/web-bridge.js"),
            )),
            "/tauri-bridge.js" => Some((
                "text/javascript; charset=utf-8",
                include_str!("../../../src/renderer/tauri-bridge.js"),
            )),
            "/api.js" => Some((
                "text/javascript; charset=utf-8",
                include_str!("../../../src/renderer/api.js"),
            )),
            "/virtual-list.js" => Some((
                "text/javascript; charset=utf-8",
                include_str!("../../../src/renderer/virtual-list.js"),
            )),
            "/app-utils.js" => Some((
                "text/javascript; charset=utf-8",
                include_str!("../../../src/renderer/app-utils.js"),
            )),
            "/app-dialogs.js" => Some((
                "text/javascript; charset=utf-8",
                include_str!("../../../src/renderer/app-dialogs.js"),
            )),
            "/app-inspector.js" => Some((
                "text/javascript; charset=utf-8",
                include_str!("../../../src/renderer/app-inspector.js"),
            )),
            "/app-recycle.js" => Some((
                "text/javascript; charset=utf-8",
                include_str!("../../../src/renderer/app-recycle.js"),
            )),
            "/app-file-ops.js" => Some((
                "text/javascript; charset=utf-8",
                include_str!("../../../src/renderer/app-file-ops.js"),
            )),
            "/app-transfers.js" => Some((
                "text/javascript; charset=utf-8",
                include_str!("../../../src/renderer/app-transfers.js"),
            )),
            "/app-hub.js" => Some((
                "text/javascript; charset=utf-8",
                include_str!("../../../src/renderer/app-hub.js"),
            )),
            "/feature-ai.js" => Some(("text/javascript; charset=utf-8", include_str!("../../../src/renderer/feature-ai.js"))),
            "/feature-archive.js" => Some(("text/javascript; charset=utf-8", include_str!("../../../src/renderer/feature-archive.js"))),
            "/feature-author.js" => Some(("text/javascript; charset=utf-8", include_str!("../../../src/renderer/feature-author.js"))),
            "/feature-share.js" => Some(("text/javascript; charset=utf-8", include_str!("../../../src/renderer/feature-share.js"))),
            "/feature-preview.js" => Some(("text/javascript; charset=utf-8", include_str!("../../../src/renderer/feature-preview.js"))),
            "/feature-library.js" => Some(("text/javascript; charset=utf-8", include_str!("../../../src/renderer/feature-library.js"))),
            "/hls.light.min.js" => Some(("text/javascript; charset=utf-8", include_str!("../../../src/renderer/hls.light.min.js"))),
            "/app.js" => Some((
                "text/javascript; charset=utf-8",
                include_str!("../../../src/renderer/app.js"),
            )),
            _ => None,
        };
        if let Some((kind, contents)) = asset {
            return response(StatusCode::OK, kind, bytes(contents));
        }
    }
    let request_origin = request
        .headers()
        .get(header::ORIGIN)
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    if method == Method::POST
        && !origin_matches_request(&request, request_origin.as_deref(), &host, &state.host_policy)
    {
        return failure(StatusCode::FORBIDDEN, "FORBIDDEN", "仅接受同源请求");
    }
    if method == Method::POST && path == "/api/access" {
        let now = std::time::Instant::now();
        if !state.check_access_rate_limit(now) {
            return failure(
                StatusCode::TOO_MANY_REQUESTS,
                "RATE_LIMIT",
                "访问密钥尝试过于频繁，请稍后再试",
            );
        }
        let key = input(request, 64 * 1024)
            .await
            .ok()
            .and_then(|v| v["key"].as_str().map(ToOwned::to_owned));
        if !key.is_some_and(|key| bool::from(key.as_bytes().ct_eq(state.key.as_bytes()))) {
            state.record_access_failure(std::time::Instant::now());
            return failure(StatusCode::UNAUTHORIZED, "WEB_ACCESS", "访问密钥无效");
        }
        state.clear_access_failures();
        let mut reply = reply(StatusCode::OK, json!({"ok":true,"session":state.session}));
        let secure_attr = if request_origin
            .as_deref()
            .is_some_and(|o| o.starts_with("https://"))
        {
            "; Secure"
        } else {
            ""
        };
        reply.headers_mut().insert(
            header::SET_COOKIE,
            format!(
                "{COOKIE}={}; Path=/; HttpOnly; SameSite=Lax; Max-Age={COOKIE_MAX_AGE_SECS}{secure_attr}",
                state.session
            )
            .parse()
            .unwrap_or_else(|_| HeaderValue::from_static(""))
        );
        return reply;
    }
    if !authorized(&request, &state.session) {
        return failure(
            StatusCode::UNAUTHORIZED,
            "WEB_ACCESS",
            "请输入 Web 访问密钥",
        );
    }
    if method == Method::GET || method == Method::HEAD {
        if let Some(id) = path.strip_prefix("/api/preview/") {
            let range = request.headers().get(header::RANGE).and_then(|h| h.to_str().ok());
            let part = state.core.preview_part(id, range, method == Method::HEAD).await;
            let mut reply = response(StatusCode::from_u16(part.status).unwrap_or(StatusCode::BAD_REQUEST),part.mime,bytes(part.bytes));
            let headers = reply.headers_mut();
            if part.accept_ranges {
                headers.insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
            }
            headers.insert(header::CONTENT_LENGTH, part.length.into());
            if let Some(v)=part.content_range.and_then(|r|r.parse().ok()) { headers.insert(header::CONTENT_RANGE,v); }
            return reply;
        }
    }
    match (method, path) {
        (&Method::POST, "/api/rpc") => {
            let body = match input(request, 4 * 1024 * 1024).await {
                Ok(v) => v,
                Err(StatusCode::PAYLOAD_TOO_LARGE) => {
                    return failure(StatusCode::PAYLOAD_TOO_LARGE, "PAYLOAD_TOO_LARGE", "请求体超出上限");
                }
                Err(_) => return failure(StatusCode::BAD_REQUEST, "INVALID_ARG", "请求格式无效"),
            };
            let method = body["method"].as_str().unwrap_or("");
            match state.clone().call(method, body["params"].clone()).await {
                Ok(result) => reply(StatusCode::OK, json!({ "result": result })),
                Err(error) => reply(StatusCode::OK, json!({ "error": error })),
            }
        }
        (&Method::POST, "/api/upload") => match upload(&state, request).await {
            Ok((path, root_dir)) => reply(
                StatusCode::OK,
                if let Some(root_dir) = root_dir {
                    json!({ "path": path, "rootDir": root_dir })
                } else {
                    json!({ "path": path })
                },
            ),
            Err(error) => {
                let status = if error.code == "PAYLOAD_TOO_LARGE" {
                    StatusCode::PAYLOAD_TOO_LARGE
                } else {
                    StatusCode::BAD_REQUEST
                };
                reply(status, json!({"error":error}))
            }
        },
        (&Method::POST, "/api/upload/mkdir") => match upload_mkdir(&state, request).await {
            Ok((path, root_dir)) => reply(StatusCode::OK, json!({ "path": path, "rootDir": root_dir })),
            Err(error) => reply(StatusCode::BAD_REQUEST, json!({ "error": error })),
        },
        (&Method::POST, "/api/upload/abort") => {
            let Ok(body) = input(request, 64 * 1024).await else {
                return failure(StatusCode::BAD_REQUEST, "INVALID_ARG", "请求格式无效");
            };
            let Some(batch_id) = body["batchId"]
                .as_str()
                .map(str::trim)
                .filter(|s| uuid::Uuid::parse_str(s).is_ok())
            else {
                return failure(StatusCode::BAD_REQUEST, "INVALID_ARG", "上传批次标识无效");
            };
            state.mark_batch_aborted(batch_id);
            let mut removed = false;
            if !state.is_batch_active(batch_id) {
                let batch_dir = state.uploads.join(batch_id);
                if tokio::fs::symlink_metadata(&batch_dir)
                    .await
                    .is_ok_and(|meta| !meta.file_type().is_symlink() && meta.is_dir())
                {
                    let referenced = state.transfers.referenced_upload_paths();
                    if !referenced.iter().any(|p| p.starts_with(&batch_dir)) {
                        removed = tokio::fs::remove_dir_all(&batch_dir).await.is_ok();
                    }
                }
            }
            reply(StatusCode::OK, json!({ "ok": true, "removed": removed }))
        }
        (&Method::GET, "/api/events") => {
            let query = request.uri().query().unwrap_or("");
            let is_init = query.split('&').any(|part| part == "init=1");
            let after_opt = query.split('&').find_map(|part| part.strip_prefix("after="))
                .and_then(|value| value.parse::<u64>().ok());
            let mut result = {
                let events = state.events.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                let chat = if is_init || after_opt.is_none() {
                    Vec::new()
                } else {
                    let after = after_opt.unwrap_or(0);
                    events.1.iter().filter(|(index, _)| *index > after)
                        .map(|(_, event)| event.clone())
                        .collect::<Vec<_>>()
                };
                json!({
                    "after": events.0,
                    "chat": chat,
                })
            };
            result["sessionGeneration"] = json!(state.core.session_generation());
            result["featureRevision"] = json!(state.core.feature_revision());
            if query.split('&').any(|part| part == "transfers=revision") {
                result["transferRevision"] = json!(state.transfers.revision());
            } else {
                result["transfers"] = state.transfers.snapshot();
            }
            reply(StatusCode::OK, result)
        }
        (&Method::GET | &Method::HEAD, "/api/file")
            if request
                .headers()
                .get("sec-fetch-site")
                .is_none_or(|value| value == "same-origin") =>
        {
            let range = request.headers().get(header::RANGE).and_then(|v| v.to_str().ok());
            download(&state, request.uri().query().unwrap_or(""), *method == Method::HEAD, range).await
        }
        _ => failure(StatusCode::NOT_FOUND, "NOT_FOUND", "没有这个页面"),
    }
}

impl State {
    fn check_access_rate_limit(&self, now: std::time::Instant) -> bool {
        let mut failures = self
            .access_failures
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        while failures
            .front()
            .is_some_and(|&ts| now.saturating_duration_since(ts) >= ACCESS_RATE_LIMIT_WINDOW)
        {
            failures.pop_front();
        }
        failures.len() < ACCESS_RATE_LIMIT_MAX_FAILURES
    }

    fn record_access_failure(&self, now: std::time::Instant) {
        let mut failures = self
            .access_failures
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        while failures
            .front()
            .is_some_and(|&ts| now.saturating_duration_since(ts) >= ACCESS_RATE_LIMIT_WINDOW)
        {
            failures.pop_front();
        }
        failures.push_back(now);
    }

    fn clear_access_failures(&self) {
        self.access_failures
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clear();
    }

    pub(crate) fn register_active_batch(&self, batch_id: &str) {
        let mut active = self
            .active_upload_batches
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *active.entry(batch_id.to_owned()).or_insert(0) += 1;
    }

    pub(crate) fn unregister_active_batch(&self, batch_id: &str) -> usize {
        let mut active = self
            .active_upload_batches
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(count) = active.get_mut(batch_id) {
            if *count > 1 {
                *count -= 1;
                return *count;
            }
            active.remove(batch_id);
        }
        0
    }

    pub(crate) fn is_batch_active(&self, batch_id: &str) -> bool {
        let active = self
            .active_upload_batches
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        active.get(batch_id).is_some_and(|&c| c > 0)
    }

    pub(crate) fn active_batch_snapshot(&self) -> HashSet<String> {
        let active = self
            .active_upload_batches
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        active.keys().cloned().collect()
    }

    pub(crate) fn mark_batch_aborted(&self, batch_id: &str) {
        let mut aborted = self
            .aborted_upload_batches
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !aborted.iter().any(|b| b == batch_id) {
            aborted.push_back(batch_id.to_owned());
            if aborted.len() > 1024 {
                aborted.pop_front();
            }
        }
    }

    pub(crate) fn is_batch_aborted(&self, batch_id: &str) -> bool {
        let aborted = self
            .aborted_upload_batches
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        aborted.iter().any(|b| b == batch_id)
    }

    fn clear_chat_events(&self) {
        let mut events = self.events.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        events.1.clear();
    }

    async fn call(self: Arc<Self>, method: &str, params: Value) -> quark_core::Result<Value> {
        let started = std::time::Instant::now();
        let background = params["background"] == true;
        let result = self.clone().call_inner(method, params).await;
        quark_core::diagnostics::record_rpc(&self.hub, method, background, started.elapsed(), &result);
        result
    }

    async fn call_inner(self: Arc<Self>, method: &str, params: Value) -> quark_core::Result<Value> {
        match method {
            "app.info" => Ok(json!({
                "version": VERSION, "runtime": "Web + Rust", "platform": std::env::consts::OS,
                "arch": std::env::consts::ARCH, "engineKind": self.transfers.engine_kind(),
            })),
            "app.profileInfo" => {
                let active = self.core.profile_dir();
                let default_dir = non_empty_env_os("XDG_DATA_HOME")
                    .map(|p| PathBuf::from(p).join("quark-drive-lite-web"))
                    .or_else(|| {
                        non_empty_env_os("HOME")
                            .map(|p| PathBuf::from(p).join(".local/share/quark-drive-lite-web"))
                    })
                    .unwrap_or_else(|| active.clone());
                Ok(json!({
                    "active": active,
                    "default": default_dir,
                    "path": active,
                    "managed": false,
                    "pending": Value::Null,
                    "warning": Value::Null,
                }))
            }
            "auth.qrPoll" => {
                let generation = self.core.session_generation();
                match self.core.qr_poll_verified(&params).await? {
                    quark_core::QrPollOutcome::State(state) => Ok(state),
                    quark_core::QrPollOutcome::Ready(verified) => {
                        let _guard = self.account.write().await;
                        self.core.ensure_session(generation)?;
                        let paused_ids = self.transfers.pause_all_returning_ids().await?;
                        let mut committed = match self.core.commit_qr_login(verified) {
                            Ok(val) => val,
                            Err(e) => {
                                if self.core.ensure_session(generation).is_ok() {
                                    let _ = self.transfers.resume_ids(&paused_ids).await;
                                }
                                self.transfers.notify_change();
                                return Err(e);
                            }
                        };
                        if committed["state"].as_str() != Some("ok") {
                            if self.core.ensure_session(generation).is_ok() {
                                let _ = self.transfers.resume_ids(&paused_ids).await;
                            }
                            self.transfers.notify_change();
                            return Ok(committed);
                        }
                        self.agent.reset_for_account_change().await;
                        let _ = self.core.call("auth.getUserInfo", Value::Null).await;
                        if let Ok(auth) = self.core.call("auth.status", Value::Null).await {
                            committed["fastCredReady"] = auth["fastCredReady"].clone();
                            committed["account"] = auth;
                        }
                        self.clear_chat_events();
                        self.transfers.notify_change();
                        Ok(committed)
                    }
                }
            }
            "auth.login" | "auth.logout" => {
                if method == "auth.logout" {
                    let _guard = self.account.write().await;
                    let _ = self.core.call("auth.qrCancel", json!({"force": true})).await;
                    self.transfers.pause_all().await?;
                    let _ = self.core.call(method, params).await?;
                    self.agent.reset_for_account_change().await;
                    self.clear_chat_events();
                    self.transfers.notify_change();
                    return Ok(json!({
                        "ok": true,
                        "sessionGeneration": self.core.session_generation(),
                    }));
                }
                let raw = params["cookie"].as_str().unwrap_or("").trim();
                let cookies = if raw.starts_with('[') {
                    serde_json::from_str(raw)
                        .map_err(|_| Error::new("INVALID_ARG", "无法读取 Cookie JSON 数组"))?
                } else {
                    Value::Array(
                        raw.split(';')
                            .filter_map(|pair| {
                                let (name, value) = pair.trim().split_once('=')?;
                                let name = name.trim();
                                let value = value.trim();
                                if name.is_empty() {
                                    return None;
                                }
                                Some(json!({
                                    "name": name,
                                    "value": value,
                                    "domain": "quark.cn",
                                    "path": "/",
                                    "secure": true
                                }))
                            })
                            .collect(),
                    )
                };
                // Verify before pausing the queue. A rejected manual login must
                // not interrupt uploads or block other tabs during network I/O.
                let generation = self.core.session_generation();
                let candidate = self.core.verify_login(cookies).await?;
                let _guard = self.account.write().await;
                self.core.ensure_session(generation)?;
                let paused_ids = self.transfers.pause_all_returning_ids().await?;
                if let Err(e) = self.core.commit_login(candidate) {
                    if self.core.ensure_session(generation).is_ok() {
                        let _ = self.transfers.resume_ids(&paused_ids).await;
                    }
                    self.transfers.notify_change();
                    return Err(e);
                }
                let _ = self.core.call("auth.qrCancel", json!({"force": true})).await;
                self.agent.reset_for_account_change().await;
                self.clear_chat_events();
                self.transfers.notify_change();
                self.core.call("auth.status", Value::Null).await
            }
            "settings.set" | "features.applyPreset" => {
                if method == "settings.set" {
                    if let Some(dl_val) = params.get("downloadDir").filter(|v| !v.is_null()) {
                        let Some(raw_dir) = dl_val.as_str() else {
                            return Err(Error::new(
                                "INVALID_ARG",
                                "下载目录必须是当前服务器系统的有效绝对路径",
                            ));
                        };
                        if !is_valid_host_download_dir(raw_dir) {
                            return Err(Error::new(
                                "INVALID_ARG",
                                "下载目录必须是当前服务器系统的有效绝对路径",
                            ));
                        }
                        if !is_allowed_web_download_dir(raw_dir, &self.core.profile_dir()) {
                            return Err(Error::new(
                                "INVALID_ARG",
                                "下载目录不能指向资料目录内部或受保护的系统目录",
                            ));
                        }
                    }
                }
                let saved = self.features.apply(method, params).await?;
                self.transfers.notify_scheduler();
                if saved["aiBetaEnabled"] != true { self.clear_chat_events(); }
                Ok(saved)
            }
            "transfer.upload"
            | "transfer.download"
            | "transfer.saveShare"
            | "transfer.resume"
            | "transfer.retry"
            | "transfer.resumeAll"
            | "transfer.retryFailed" => {
                let _guard = self.account.read().await;
                quark_app::transfer_call(&self.core, &self.transfers, method, params).await
            }
            "transfer.list" | "transfer.sync" | "transfer.activity" | "transfer.pause" | "transfer.pauseAll" | "transfer.cancel" => {
                quark_app::transfer_call(&self.core, &self.transfers, method, params).await
            }
            "transfer.clear" | "transfer.remove" => {
                let _guard = self.account.read().await;
                let mut result = self.transfers.remove_records(&params, method == "transfer.remove").await?;
                for source in std::mem::take(&mut result.unreferenced_uploads) {
                    let path = Path::new(&source);
                    let Ok(rel) = path.strip_prefix(&self.uploads) else {
                        continue;
                    };
                    let mut comps = rel.components();
                    let Some(std::path::Component::Normal(batch_os)) = comps.next() else {
                        continue;
                    };
                    let Some(batch_name) = batch_os.to_str() else {
                        continue;
                    };
                    if uuid::Uuid::parse_str(batch_name).is_err() || comps.clone().next().is_none() {
                        continue;
                    }
                    if self.is_batch_active(batch_name) {
                        continue;
                    }
                    if !comps.all(|c| matches!(c, std::path::Component::Normal(_))) {
                        continue;
                    }
                    let batch_dir = self.uploads.join(batch_name);
                    if !tokio::fs::symlink_metadata(&batch_dir)
                        .await
                        .is_ok_and(|meta| meta.is_dir())
                    {
                        continue;
                    }
                    match tokio::fs::remove_file(path).await {
                        Ok(()) => {
                            let mut cur = path.parent();
                            while let Some(dir) = cur {
                                if !dir.starts_with(&batch_dir) {
                                    break;
                                }
                                if tokio::fs::remove_dir(dir).await.is_err() {
                                    break;
                                }
                                if dir == batch_dir {
                                    break;
                                }
                                cur = dir.parent();
                            }
                        }
                        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                        Err(_) => result.cleanup_failed += 1,
                    }
                }
                Ok(if method == "transfer.remove" { result.report() } else { Value::Null })
            }
            "hub.config" => Ok(self.hub.config_info(VERSION)),
            "hub.setOptIn" => self
                .hub
                .set_opt_in(
                    params["optIn"].as_bool().unwrap_or(false),
                    params["includeTelemetry"] == true,
                    VERSION,
                ),
            "hub.checkUpdate" => {
                let mut result = self.hub.check_update(VERSION).await?;
                result["recommendedAsset"] = Value::Null;
                result["recommendedAssetKey"] = Value::Null;
                result["installType"] = json!(if env_flag_enabled("QDL_WEB_CONTAINER")
                    || Path::new("/.dockerenv").exists()
                {
                    "docker"
                } else {
                    "web"
                });
                result["hasUiHotfix"] = Value::Bool(false); // The Web UI is embedded in the server binary.
                Ok(result)
            }
            "hub.uiReady" => Ok(json!({"ok":true, "tuning":self.core.tuning().to_value()})),
            "hub.sendTelemetry" => self.hub.send_telemetry(VERSION, params).await,
            "hub.submitFeedback" => {
                let mut payload = params;
                if payload["includeLogs"].as_bool() == Some(true) {
                    if let Some(obj) = payload.as_object_mut() {
                        let active = collect_active_transfer_hints(&self.transfers);
                        if !active.is_empty() {
                            obj.insert("activeTransfers".into(), Value::Array(active));
                        }
                    }
                }
                self.hub.submit_feedback(VERSION, payload).await
            }
            "hub.listFeedback" => self.hub.list_feedback_paged(params).await,
            "hub.replyFeedback" => self.hub.reply_feedback(params).await,
            "hub.logPreview" => {
                let active = collect_active_transfer_hints(&self.transfers);
                let slice = (!active.is_empty()).then_some(active.as_slice());
                Ok(json!({ "logs": self.hub.feedback_log_preview(slice), "calls": self.hub.call_summary() }))
            }
            "hub.recordEvent" => {
                quark_core::diagnostics::record_renderer_event(&self.hub, &params);
                Ok(json!({"ok":true}))
            }
            _ if method.starts_with("agent.") || method.starts_with("chat.") => {
                let _guard = match method {
                    "chat.cancel" => None,
                    "chat.send" | "chat.test" | "chat.models" => {
                        // Synchronize with in-flight account switches without holding the read lock
                        // across long-running LLM or network calls (prevents RwLock starvation).
                        let _ = self.account.read().await;
                        None
                    }
                    _ => Some(self.account.read().await),
                };
                if method == "agent.enable" && self.core.settings()["aiBetaEnabled"].as_bool() != Some(true) {
                    return Err(Error::new("FORBIDDEN", "请先在设置中开启「AI 实验室（Beta）」"));
                }
                let state = self.clone();
                let record = Arc::new(move |event| {
                    let mut events = state.events.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                    events.0 += 1;
                    let index = events.0;
                    events.1.push_back((index, event));
                    if events.1.len() > 256 {
                        events.1.pop_front();
                    }
                });
                let out = self.agent.call(method, params, Some(record)).await?;
                if method == "chat.clear" {
                    self.clear_chat_events();
                }
                Ok(out)
            }
            _ if matches!(
                method,
                "preview.open" | "preview.close" | "auth.status"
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
                let _guard = self.account.read().await;
                let res = self.core.call(method, params).await?;
                if method == "coupon.consume" && res["effective"] == true {
                    let ratio = res["accelRatio"].as_f64().filter(|r| *r > 0.0).unwrap_or(2.0);
                    self.transfers.mark_active_downloads_coupon(res["taskId"].as_str(), ratio);
                }
                Ok(res)
            }
            _ => Err(Error::new("UNAVAILABLE", "这个操作需要桌面客户端")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TempDir(PathBuf);
    impl TempDir {
        fn new() -> Self {
            let p = std::env::temp_dir().join(format!("qdl-web-test-{}", uuid::Uuid::new_v4()));
            std::fs::create_dir_all(&p).unwrap();
            Self(p)
        }
        fn path(&self) -> &Path {
            &self.0
        }
    }
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn test_state(dir: &Path) -> Arc<State> {
        let core = Core::open_no_proxy(dir).unwrap();
        let transfers = TransferManager::open(core.clone()).unwrap();
        #[allow(clippy::default_constructed_unit_structs)]
        let hub = HubClient::new(core.clone(), HubConfig::from_env_or_default()).unwrap();
        let agent = AgentModule::new(core.clone(), transfers.clone());
        let features = FeatureSettings::new(core.clone(), agent.clone(), quark_core::diagnostics::Surface::Web);
        let lock_path = dir.join("test.lock");
        let lock = std::fs::File::create(lock_path).unwrap();
        Arc::new(State {
            core,
            transfers,
            hub,
            agent, features,
            key: "0".repeat(64),
            session: "1".repeat(64),
            host_policy: HostPolicy::LoopbackOnly,
            uploads: dir.join("uploads"),
            max_upload_bytes: DEFAULT_MAX_UPLOAD_BYTES,
            access_failures: Mutex::new(VecDeque::new()),
            events: Mutex::new((0, VecDeque::new())),
            account: tokio::sync::RwLock::new(()),
            active_upload_batches: Mutex::new(HashMap::new()),
            aborted_upload_batches: Mutex::new(VecDeque::new()),
            shutting_down: AtomicBool::new(false),
            _lock: lock,
        })
    }

    #[tokio::test]
    async fn web_rpc_routes_transfer_save_share() {
        let dir = TempDir::new();
        let state = test_state(dir.path());
        let err = state
            .call("transfer.saveShare", json!({ "id": "missing" }))
            .await
            .unwrap_err();
        assert_ne!(err.code, "UNAVAILABLE");
    }

    #[tokio::test]
    async fn web_rpc_exposes_dec13_settings_defaults() {
        let dir = TempDir::new();
        let state = test_state(dir.path());
        let s = state.call("settings.get", Value::Null).await.unwrap();
        assert_eq!(s["downloadChannel"], "standard");
        assert_eq!(s["uploadConcurrency"], 3);
        assert_eq!(s["uploadPartConcurrency"], 4);
    }

    #[tokio::test]
    async fn web_rpc_keepalive_reports_not_refreshed_when_logged_out() {
        let dir = TempDir::new();
        let state = test_state(dir.path());
        let out = state.call("auth.keepalive", Value::Null).await.unwrap();
        assert_eq!(out["ok"], false);
        assert_eq!(out["refreshed"], false);
    }

    #[tokio::test]
    async fn web_rpc_qr_poll_rejects_missing_token() {
        let dir = TempDir::new();
        let state = test_state(dir.path());
        let err = state.call("auth.qrPoll", json!({})).await.unwrap_err();
        assert_eq!(err.code, "INVALID_ARG");
    }

    #[tokio::test]
    async fn web_profile_info_ai_lifecycle_and_error_hints_work() {
        let dir = TempDir::new();
        let state = test_state(dir.path());
        let info = state.clone().call("app.profileInfo", Value::Null).await.unwrap();
        assert_eq!(info["active"], dir.path().to_string_lossy().as_ref());
        assert_eq!(info["path"], dir.path().to_string_lossy().as_ref());
        assert_eq!(info["managed"], false);

        let blocked = state.clone().call("agent.enable", Value::Null).await.unwrap_err();
        assert_eq!(blocked.code, "FORBIDDEN");
        let inactive = state.clone().call("chat.send", json!({"text":"hi"})).await.unwrap_err();
        assert_eq!(inactive.code,"FEATURE_DISABLED");
        state.clone().call("settings.set", json!({"aiBetaEnabled": true})).await.unwrap();

        let err = state
            .clone()
            .call("chat.send", json!({ "text": "hi" }))
            .await
            .unwrap_err();
        assert!(err.message.contains("提示："), "S11: Web 端不得丢失 hint: {}", err.message);

        let orphan = state.uploads.join(uuid::Uuid::new_v4().to_string());
        std::fs::create_dir_all(&orphan).unwrap();
        std::fs::write(orphan.join("stale.bin"), b"123").unwrap();
        cleanup_orphan_web_uploads_sync(
            &state.uploads,
            &state.transfers.referenced_upload_paths(),
            &HashSet::new(),
            Duration::from_secs(0),
        );
        assert!(!orphan.exists());
    }

    #[test]
    fn web_host_download_dir_validation_and_default_fallback_l01_l02() {
        let dir = TempDir::new();
        let profile = dir.path().join("资料 空格");
        std::fs::create_dir_all(&profile).unwrap();

        #[cfg(unix)]
        {
            assert!(!is_valid_host_download_dir("C:\\Downloads"));
            assert!(!is_valid_host_download_dir("D:/Downloads"));
            assert!(!is_valid_host_download_dir("relative/downloads"));
            assert!(!is_valid_host_download_dir(""));
            assert!(is_valid_host_download_dir("/home/user/中文 目录"));
        }

        // Simulate headless startup where core initially falls back to /tmp without an explicit settings.json downloadDir
        let core = Core::open_no_proxy(&profile).unwrap();
        let tmp_str = std::env::temp_dir().to_string_lossy().into_owned();
        // Force settings.json to NOT exist (fresh profile) while testing ensure_web_default_download_dir
        let _ = std::fs::remove_file(profile.join("settings.json"));
        ensure_web_default_download_dir(&profile, &core).unwrap();
        let chosen = core.settings()["downloadDir"].as_str().unwrap().to_string();
        assert!(is_valid_host_download_dir(&chosen));
        assert_ne!(
            Path::new(&chosen),
            Path::new(&tmp_str),
            "L01: fresh headless web profile must not fall back to system temp dir"
        );
    }

    #[tokio::test]
    async fn web_settings_set_rejects_windows_drive_on_unix_l02() {
        let dir = TempDir::new();
        let dl_root = TempDir::new();
        let state = test_state(dir.path());
        let valid_dir = dl_root.path().join("下载 目录");
        std::fs::create_dir_all(&valid_dir).unwrap();
        let saved = state
            .clone()
            .call("settings.set", json!({ "downloadDir": valid_dir }))
            .await
            .unwrap();
        assert_eq!(saved["downloadDir"].as_str(), Some(valid_dir.to_string_lossy().as_ref()));

        #[cfg(unix)]
        {
            let err = state
                .clone()
                .call("settings.set", json!({ "downloadDir": "C:\\Downloads" }))
                .await
                .unwrap_err();
            assert_eq!(err.code, "INVALID_ARG");
            let rel_err = state
                .clone()
                .call("settings.set", json!({ "downloadDir": "downloads/sub" }))
                .await
                .unwrap_err();
            assert_eq!(rel_err.code, "INVALID_ARG");
            // Previously saved valid downloadDir must remain intact
            let current = state.clone().call("settings.get", Value::Null).await.unwrap();
            assert_eq!(current["downloadDir"].as_str(), Some(valid_dir.to_string_lossy().as_ref()));
        }
    }

    #[tokio::test]
    async fn web_download_rejects_truncated_and_modified_completed_file_w02() {
        let dir = TempDir::new();
        let dl_file = dir.path().join("intact.bin");
        std::fs::write(&dl_file, b"intact").unwrap();
        let zero_file = dir.path().join("empty.bin");
        std::fs::write(&zero_file, b"").unwrap();
        let task_id = uuid::Uuid::new_v4().to_string();
        let zero_id = uuid::Uuid::new_v4().to_string();
        let seed_core = Core::open_no_proxy(dir.path()).unwrap();
        seed_core
            .replace_cookies(json!([{"name": "__pus", "value": "tok-w02", "domain": "quark.cn", "path": "/"}]))
            .unwrap();
        let account = seed_core.account_key().unwrap();
        drop(seed_core);
        std::fs::write(
            dir.path().join("transfer-tasks.json"),
            serde_json::to_vec(&json!([
                {
                    "id": task_id,
                    "kind": "download",
                    "name": "intact.bin",
                    "size": 6,
                    "sizeKnown": true,
                    "transferred": 6,
                    "status": "done",
                    "attempts": 1,
                    "createdAt": 1,
                    "updatedAt": 2,
                    "accountKey": account,
                    "localDir": dir.path(),
                    "localPath": dl_file,
                    "checkpoint": {}
                },
                {
                    "id": zero_id,
                    "kind": "download",
                    "name": "empty.bin",
                    "size": 0,
                    "sizeKnown": true,
                    "transferred": 0,
                    "status": "done",
                    "attempts": 1,
                    "createdAt": 1,
                    "updatedAt": 2,
                    "accountKey": account,
                    "localDir": dir.path(),
                    "localPath": zero_file,
                    "checkpoint": {}
                }
            ]))
            .unwrap(),
        )
        .unwrap();

        let state = test_state(dir.path());
        let query = format!("task={task_id}");

        // Intact 6-byte file -> 200 OK + Accept-Ranges: bytes
        let ok_head = download(&state, &query, true, None).await;
        assert_eq!(ok_head.status(), StatusCode::OK);
        assert_eq!(
            ok_head.headers().get(header::ACCEPT_RANGES).and_then(|v| v.to_str().ok()),
            Some("bytes")
        );
        let ok_get = download(&state, &query, false, None).await;
        assert_eq!(ok_get.status(), StatusCode::OK);
        assert_eq!(ok_get.into_body().collect().await.unwrap().to_bytes().as_ref(), b"intact");

        // AUD-25: Range requests (206 Partial Content, suffix, open-ended, HEAD, 416)
        let part = download(&state, &query, false, Some("bytes=1-3")).await;
        assert_eq!(part.status(), StatusCode::PARTIAL_CONTENT);
        assert_eq!(
            part.headers().get(header::CONTENT_RANGE).and_then(|v| v.to_str().ok()),
            Some("bytes 1-3/6")
        );
        assert_eq!(
            part.headers().get(header::CONTENT_LENGTH).and_then(|v| v.to_str().ok()),
            Some("3")
        );
        assert_eq!(part.into_body().collect().await.unwrap().to_bytes().as_ref(), b"nta");

        let open_end = download(&state, &query, false, Some("bytes=4-")).await;
        assert_eq!(open_end.status(), StatusCode::PARTIAL_CONTENT);
        assert_eq!(
            open_end.headers().get(header::CONTENT_RANGE).and_then(|v| v.to_str().ok()),
            Some("bytes 4-5/6")
        );
        assert_eq!(open_end.into_body().collect().await.unwrap().to_bytes().as_ref(), b"ct");

        let suffix = download(&state, &query, false, Some("bytes=-2")).await;
        assert_eq!(suffix.status(), StatusCode::PARTIAL_CONTENT);
        assert_eq!(suffix.into_body().collect().await.unwrap().to_bytes().as_ref(), b"ct");

        let head_part = download(&state, &query, true, Some("bytes=0-2")).await;
        assert_eq!(head_part.status(), StatusCode::PARTIAL_CONTENT);
        assert_eq!(
            head_part.headers().get(header::CONTENT_LENGTH).and_then(|v| v.to_str().ok()),
            Some("3")
        );
        assert!(head_part.into_body().collect().await.unwrap().to_bytes().is_empty());

        let oob = download(&state, &query, false, Some("bytes=10-20")).await;
        assert_eq!(oob.status(), StatusCode::RANGE_NOT_SATISFIABLE);
        assert_eq!(
            oob.headers().get(header::CONTENT_RANGE).and_then(|v| v.to_str().ok()),
            Some("bytes */6")
        );

        // Valid 0-byte completed file -> 200 OK (and 416 on byte range)
        let zero_resp = download(&state, &format!("task={zero_id}"), false, None).await;
        assert_eq!(zero_resp.status(), StatusCode::OK);
        assert!(zero_resp.into_body().collect().await.unwrap().to_bytes().is_empty());
        let zero_oob = download(&state, &format!("task={zero_id}"), false, Some("bytes=0-0")).await;
        assert_eq!(zero_oob.status(), StatusCode::RANGE_NOT_SATISFIABLE);

        // Truncated 6 -> 2 bytes -> 409 CONFLICT on both HEAD and GET
        std::fs::write(&dl_file, b"in").unwrap();
        assert_eq!(download(&state, &query, true, None).await.status(), StatusCode::CONFLICT);
        assert_eq!(download(&state, &query, false, None).await.status(), StatusCode::CONFLICT);

        // Truncated 6 -> 0 bytes -> 409 CONFLICT
        std::fs::write(&dl_file, b"").unwrap();
        assert_eq!(download(&state, &query, true, None).await.status(), StatusCode::CONFLICT);
        assert_eq!(download(&state, &query, false, None).await.status(), StatusCode::CONFLICT);

        // Grown 6 -> 10 bytes -> 409 CONFLICT
        std::fs::write(&dl_file, b"0123456789").unwrap();
        assert_eq!(download(&state, &query, false, None).await.status(), StatusCode::CONFLICT);

        // Deleted file -> 404 NOT_FOUND
        std::fs::remove_file(&dl_file).unwrap();
        assert_eq!(download(&state, &query, false, None).await.status(), StatusCode::NOT_FOUND);
    }

    #[test]
    fn web_active_upload_batch_tracking_protects_from_gc_and_tracks_abort_g02_w01() {
        let dir = TempDir::new();
        let state = test_state(dir.path());
        let batch_id = uuid::Uuid::new_v4().to_string();
        let batch_dir = state.uploads.join(&batch_id);
        std::fs::create_dir_all(&batch_dir).unwrap();
        let existing = batch_dir.join("列表.txt");
        std::fs::write(&existing, b"original-content").unwrap();

        // Active batch is protected from orphan GC even with min_age = 0
        state.register_active_batch(&batch_id);
        cleanup_orphan_web_uploads_sync(
            &state.uploads,
            &HashSet::new(),
            &state.active_batch_snapshot(),
            Duration::from_secs(0),
        );
        assert!(existing.is_file(), "active batch must survive GC");

        // W01: create_new(true) fails with AlreadyExists and never removes existing staged file
        let dup = private_options().write(true).create_new(true).open(&existing);
        assert!(dup.is_err());
        assert_eq!(std::fs::read(&existing).unwrap(), b"original-content");

        // Marking aborted while active doesn't panic; unregistering drops count to 0
        state.mark_batch_aborted(&batch_id);
        assert!(state.is_batch_aborted(&batch_id));
        assert_eq!(state.unregister_active_batch(&batch_id), 0);
        assert!(!state.is_batch_active(&batch_id));
    }

    #[test]
    fn docker_host_policy_origin_matching_and_custom_access_key_validation() {
        use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

        let loopback = HostPolicy::from_bind_and_env(IpAddr::V4(Ipv4Addr::LOCALHOST), None);
        assert!(loopback.accepts_host("127.0.0.1"));
        assert!(loopback.accepts_host("localhost"));
        assert!(loopback.accepts_host("[::1]"));
        assert!(!loopback.accepts_host("192.168.1.50"));
        assert!(!loopback.accepts_host("nas.local"));

        let allow = HostPolicy::from_bind_and_env(
            IpAddr::V4(Ipv4Addr::UNSPECIFIED),
            Some("nas.local, 192.168.1.50"),
        );
        assert!(allow.accepts_host("nas.local"));
        assert!(allow.accepts_host("NAS.LOCAL"));
        assert!(allow.accepts_host("192.168.1.50"));
        assert!(allow.accepts_host("127.0.0.1"));
        assert!(!allow.accepts_host("evil.example"));

        let any_v4 = HostPolicy::from_bind_and_env(IpAddr::V4(Ipv4Addr::UNSPECIFIED), None);
        let any_v6 = HostPolicy::from_bind_and_env(IpAddr::V6(Ipv6Addr::UNSPECIFIED), None);
        assert!(any_v4.accepts_host("192.168.1.50"));
        assert!(any_v6.accepts_host("quark.my-nas.com"));

        assert!(origin_matches_host(Some("http://127.0.0.1:8787"), "127.0.0.1:8787"));
        assert!(origin_matches_host(Some("https://quark.my-nas.com"), "quark.my-nas.com"));
        assert!(origin_matches_host(Some("http://192.168.1.50:8787"), "192.168.1.50:8787"));
        assert!(!origin_matches_host(Some("http://localhost:1234"), "127.0.0.1:8787"));
        assert!(!origin_matches_host(Some("https://evil.com"), "quark.my-nas.com"));
        assert!(!origin_matches_host(None, "127.0.0.1:8787"));

        assert!(validate_custom_access_key("short").is_err());
        assert!(validate_custom_access_key("has space in access key 1234").is_err());
        assert_eq!(
            validate_custom_access_key("  MyStrongDockerKey_2026!  ").unwrap(),
            "MyStrongDockerKey_2026!"
        );

        // AUD-23: Host allowlist entries with explicit ports & IPv6 brackets
        let allow_ports = HostPolicy::from_bind_and_env(
            IpAddr::V4(Ipv4Addr::UNSPECIFIED),
            Some("nas.local:8787, example.com:8443, [::1]:8787, [fd00::1]:9000"),
        );
        assert!(allow_ports.accepts_host("nas.local"));
        assert!(allow_ports.accepts_host("EXAMPLE.COM"));
        assert!(allow_ports.accepts_host("[::1]"));
        assert!(allow_ports.accepts_host("fd00::1"));
        assert!(!allow_ports.accepts_host("other.example.com"));

        // AUD-23: origin_matches_host default ports (:443 for https, :80 for http)
        assert!(origin_matches_host(Some("https://pan.example.com"), "pan.example.com:443"));
        assert!(origin_matches_host(Some("https://pan.example.com:443"), "pan.example.com"));
        assert!(origin_matches_host(Some("http://pan.example.com"), "pan.example.com:80"));
        assert!(origin_matches_host(Some("http://pan.example.com:80"), "pan.example.com"));
        assert!(origin_matches_host(Some("https://PAN.EXAMPLE.COM"), "pan.example.com:443"));
        assert!(origin_matches_host(Some("http://[::1]:8787"), "[::1]:8787"));
        assert!(!origin_matches_host(Some("https://pan.example.com"), "pan.example.com:80"));
        assert!(!origin_matches_host(Some("http://pan.example.com"), "pan.example.com:443"));
        assert!(!origin_matches_host(Some("https://pan.example.com/path"), "pan.example.com"));
    }

    #[tokio::test]
    async fn web_logout_returns_session_generation_and_rate_limit_and_download_dir_bounds() {
        let dir = TempDir::new();
        let state = test_state(dir.path());

        // AUD-14: auth.logout returns ok + sessionGeneration
        let logout = state.clone().call("auth.logout", Value::Null).await.unwrap();
        assert_eq!(logout["ok"], true);
        assert_eq!(logout["sessionGeneration"], state.core.session_generation());

        // AUD-15: /api/access sliding-window rate limiter
        let t0 = std::time::Instant::now();
        for _ in 0..ACCESS_RATE_LIMIT_MAX_FAILURES {
            assert!(state.check_access_rate_limit(t0));
            state.record_access_failure(t0);
        }
        assert!(!state.check_access_rate_limit(t0));
        // Window expiry allows attempts again
        assert!(state.check_access_rate_limit(t0 + ACCESS_RATE_LIMIT_WINDOW));
        // Clear on success resets immediately
        state.record_access_failure(t0);
        state.clear_access_failures();
        assert!(state.check_access_rate_limit(t0));

        // AUD-15: settings.set downloadDir rejects profile internals & system dirs, allows <profile>/downloads
        let err_profile = state
            .clone()
            .call("settings.set", json!({ "downloadDir": dir.path() }))
            .await
            .unwrap_err();
        assert_eq!(err_profile.code, "INVALID_ARG");

        let err_uploads = state
            .clone()
            .call("settings.set", json!({ "downloadDir": dir.path().join("web-uploads") }))
            .await
            .unwrap_err();
        assert_eq!(err_uploads.code, "INVALID_ARG");

        let ok_default_dl = dir.path().join("downloads");
        std::fs::create_dir_all(&ok_default_dl).unwrap();
        let saved = state
            .clone()
            .call("settings.set", json!({ "downloadDir": ok_default_dl }))
            .await
            .unwrap();
        assert_eq!(saved["downloadDir"].as_str(), Some(ok_default_dl.to_string_lossy().as_ref()));

        #[cfg(unix)]
        for forbidden in ["/", "/etc", "/etc/nginx", "/usr", "/usr/bin", "/proc", "/sys", "/dev"] {
            let err = state
                .clone()
                .call("settings.set", json!({ "downloadDir": forbidden }))
                .await
                .unwrap_err();
            assert_eq!(err.code, "INVALID_ARG", "must reject system dir: {forbidden}");
        }

        // AUD-15: QDL_WEB_MAX_UPLOAD_BYTES parser
        assert_eq!(parse_max_upload_bytes(None), DEFAULT_MAX_UPLOAD_BYTES);
        assert_eq!(parse_max_upload_bytes(Some("0")), DEFAULT_MAX_UPLOAD_BYTES);
        assert_eq!(parse_max_upload_bytes(Some("1048576")), 1_048_576);
    }

    #[test]
    fn web_session_persistence_and_key_rotation_invalidation() {
        let dir = TempDir::new();
        let s1 = derive_web_session(dir.path(), "AccessKey_One_123456").unwrap();
        let s2 = derive_web_session(dir.path(), "AccessKey_One_123456").unwrap();
        let s3 = derive_web_session(dir.path(), "AccessKey_Two_654321").unwrap();
        assert_eq!(s1.len(), 64);
        assert_eq!(s1, s2, "same profile and access key must keep session stable across restarts");
        assert_ne!(s1, s3, "rotating access key must immediately invalidate previous session");
    }
}
