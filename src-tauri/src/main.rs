#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use quark_app::{agent::AgentModule, settings::FeatureSettings};
use quark_core::{
    hub::{HubClient, HubConfig},
    Core, Error, Result,
};
use quark_transfer::TransferManager;
use serde_json::{json, Value};
use std::{
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
        Arc,
    },
    time::Duration,
};
use tauri::{Emitter, Manager};

mod desktop_locale;
mod clipboard;
mod linux_guide;
mod profile_location;
mod updater;
mod update_receipt;
pub(crate) use desktop_locale::text as native_text;

#[cfg(target_os = "linux")]
mod linux_desktop;

#[derive(Clone)]
pub(crate) struct State {
    pub(crate) core: Core,
    transfers: TransferManager,
    /// Agent 子系统（工具层 + 网关 + 内置对话）。
    agent: Arc<AgentModule>,
    features: Arc<FeatureSettings>,
    /// 可选作者服务器客户端（默认关闭，未开启时零外传）。
    pub(crate) hub: HubClient,
    /// L2 前端签名热更新状态与看门狗确认标记。
    hot_ui_confirmed: Arc<AtomicBool>,
    hot_ui_active: Arc<AtomicBool>,
    hot_ui_generation: Arc<AtomicU64>,
    pub(crate) shutting_down: Arc<AtomicBool>,
    login: Arc<WebLogin>,
    logging_out: Arc<AtomicUsize>,
    update_installing: Arc<AtomicBool>,
    account_control: Arc<tokio::sync::Mutex<()>>,
    profile_location: Arc<profile_location::ProfileLocation>,
    pub(crate) managed_update_package: Arc<tokio::sync::Mutex<Option<tempfile::TempDir>>>,
    #[cfg(target_os = "linux")]
    linux_runtime: Value,
    _profile_lock: Arc<std::fs::File>,
}

const HOT_UI_CSP: &str = "default-src 'self'; script-src 'self'; style-src 'self' 'unsafe-inline'; img-src 'self' qdl-media: http://qdl-media.localhost https://qdl-media.localhost data:; media-src 'self' blob: qdl-media: http://qdl-media.localhost https://qdl-media.localhost; connect-src ipc: http://ipc.localhost https://ipc.localhost; object-src 'none'; frame-src 'none'; base-uri 'none'; form-action 'none'";

fn hot_ui_entry_url() -> tauri::Url {
    #[cfg(target_os = "windows")]
    let raw = "http://qdl-ui.localhost/index.html";
    #[cfg(not(target_os = "windows"))]
    let raw = "qdl-ui://localhost/index.html";
    tauri::Url::parse(raw).expect("valid hot-ui url")
}

fn builtin_ui_entry_url() -> tauri::Url {
    #[cfg(target_os = "windows")]
    let raw = "http://tauri.localhost/index.html";
    #[cfg(not(target_os = "windows"))]
    let raw = "tauri://localhost/index.html";
    tauri::Url::parse(raw).expect("valid builtin url")
}

fn is_hot_ui_origin(window: &tauri::WebviewWindow) -> bool {
    window.url().is_ok_and(|u| {
        u.scheme() == "qdl-ui"
            || ((u.scheme() == "http" || u.scheme() == "https")
                && u.host_str() == Some("qdl-ui.localhost"))
    })
}

fn apply_main_window_theme(window: &tauri::WebviewWindow, theme: &str) {
    let resolved_theme = match theme {
        "dark" => Some(tauri::Theme::Dark),
        "light" => Some(tauri::Theme::Light),
        _ => None,
    };
    let _ = window.set_theme(resolved_theme);
    let dark = match resolved_theme {
        Some(tauri::Theme::Dark) => true,
        Some(tauri::Theme::Light) => false,
        None => matches!(window.theme(), Ok(tauri::Theme::Dark)),
        Some(_) => false,
    };
    let bg = if dark {
        tauri::window::Color(0x10, 0x14, 0x1e, 0xff)
    } else {
        tauri::window::Color(0xf3, 0xf5, 0xfa, 0xff)
    };
    let _ = window.set_background_color(Some(bg));
}

fn arm_hot_ui_watchdog(
    window: tauri::WebviewWindow,
    profile: PathBuf,
    confirmed: Arc<AtomicBool>,
    active: Arc<AtomicBool>,
    generation: Arc<AtomicU64>,
    hub: HubClient,
) {
    let expected_gen = generation.fetch_add(1, Ordering::SeqCst) + 1;
    confirmed.store(false, Ordering::SeqCst);
    active.store(true, Ordering::SeqCst);
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(Duration::from_secs(8)).await;
        if generation.load(Ordering::SeqCst) == expected_gen
            && active.load(Ordering::SeqCst)
            && !confirmed.load(Ordering::SeqCst)
        {
            quark_core::hot_ui::rollback(&profile, env!("CARGO_PKG_VERSION"), true);
            active.store(false, Ordering::SeqCst);
            hub.record_event(
                "warn",
                "hot_ui",
                Some("HOT_UI_ROLLBACK"),
                "hot UI boot watchdog timed out; rolled back to built-in UI",
            );
            let _ = window.navigate(builtin_ui_entry_url());
        }
    });
}

fn shell_error(e: impl std::fmt::Display) -> Error {
    Error::new("SYSTEM", e.to_string())
}

fn file_action_error(action: &str, error: &std::io::Error) -> Error {
    use std::io::ErrorKind;
    let reason = match error.kind() {
        ErrorKind::NotFound => native_text("not_found"),
        ErrorKind::PermissionDenied => native_text("denied"),
        ErrorKind::AlreadyExists => native_text("exists"),
        ErrorKind::InvalidInput => native_text("invalid"),
        _ => native_text("other"),
    };
    let message = match error.raw_os_error() {
        Some(code) => format!("{action}: {reason} ({code})"),
        None => format!("{action}: {reason}"),
    };
    Error::new("SYSTEM", message)
}

fn is_local_origin(window: &tauri::WebviewWindow) -> bool {
    window.url().is_ok_and(|u| {
        u.scheme() == "tauri"
            || u.scheme() == "qdl-ui"
            || ((u.scheme() == "http" || u.scheme() == "https")
                && matches!(u.host_str(), Some("tauri.localhost" | "qdl-ui.localhost")))
    })
}

fn trusted(window: &tauri::WebviewWindow) -> bool {
    window.label() == "main" && is_local_origin(window)
}

#[tauri::command]
async fn preview_bytes(window:tauri::WebviewWindow,state:tauri::State<'_,State>,id:String) -> Result<tauri::ipc::Response> {
    if !trusted(&window) { return Err(Error::new("FORBIDDEN","仅限主窗口使用")); }
    let part=state.core.preview_part(&id,None,false).await;
    if part.status!=200 { return Err(Error::new("PREVIEW","播放片段请求失败")); }
    Ok(tauri::ipc::Response::new(part.bytes))
}

#[tauri::command]
async fn qk_call(
    window: tauri::WebviewWindow,
    app: tauri::AppHandle,
    state: tauri::State<'_, State>,
    method: String,
    params: Value,
) -> Result<Value> {
    if !trusted(&window) {
        return Err(Error::new("FORBIDDEN", "只允许应用主界面调用"));
    }
    let started = std::time::Instant::now();
    let background = params["background"] == true;
    let result = qk_call_inner(&window, &app, &state, &method, params).await;
    quark_core::diagnostics::record_rpc(&state.hub, &method, background, started.elapsed(), &result);
    result
}

use clipboard::{read_clipboard_text_native, write_clipboard_text_native};
#[cfg(all(test, unix))]
use updater::create_private_update_stage;
#[cfg(target_os = "linux")]
use updater::{open_with_clean_env, strip_linux_compat_env};
use updater::{
    exit_for_update, install_verified_update, prune_all_package_dirs, prune_stale_package_dirs,
    record_update_phase, report_update_ready, take_update_status,
};

async fn qk_call_inner(
    window: &tauri::WebviewWindow,
    app: &tauri::AppHandle,
    state: &tauri::State<'_, State>,
    method: &str,
    params: Value,
) -> Result<Value> {
    if method == "app.quit" {
        app.exit(0);
        return Ok(Value::Null);
    }
    if method == "clipboard.readText" {
        if !state.core.feature_enabled(quark_core::features::Feature::Clipboard) {
            return Err(quark_core::features::disabled());
        }
        let text = tokio::time::timeout(
            Duration::from_millis(1600),
            tokio::task::spawn_blocking(read_clipboard_text_native),
        )
        .await
        .ok()
        .and_then(|res| res.ok())
        .unwrap_or_default();
        return Ok(json!({ "text": text }));
    }
    if method == "clipboard.writeText" {
        let text = params["text"].as_str().unwrap_or("");
        if text.len() > 256 * 1024 {
            return Err(Error::new("INVALID_ARG", "剪贴板文本过大"));
        }
        let owned = text.to_owned();
        let ok = tokio::time::timeout(
            Duration::from_millis(2000),
            tokio::task::spawn_blocking(move || write_clipboard_text_native(&owned)),
        )
        .await
        .ok()
        .and_then(|res| res.ok())
        .unwrap_or(false);
        return Ok(json!({ "ok": ok }));
    }
    if method == "app.openView" {
        if let Some(main_win) = app.get_webview_window("main") {
            let _ = main_win.unminimize();
            let _ = main_win.show();
            let _ = main_win.set_focus();
        }
        let _ = app.emit_to("main", "qk:open-view", params);
        return Ok(json!({ "ok": true }));
    }
    if method == "app.info" {
        #[cfg(target_os = "linux")]
        let linux_runtime = &state.linux_runtime;
        #[cfg(not(target_os = "linux"))]
        let linux_runtime = &Value::Null;
        let profile = state.core.profile_dir();
        let update_status = take_update_status(&profile);
        if let Some(status) = update_status {
            update_receipt::clear(&profile);
            record_update_phase(&state.hub, if status == "restored" { "rollback" } else { "failed" }, None);
        }
        return Ok(json!({
            "version": env!("CARGO_PKG_VERSION"),
            "updateRestored": update_status == Some("restored"),
            "updateFailed": update_status == Some("failed"),
            "runtime": "Tauri 2 + Rust",
            "platform": std::env::consts::OS,
            "arch": std::env::consts::ARCH,
            "engineKind": state.transfers.engine_kind(),
            "fullscreen": window.is_fullscreen().unwrap_or(false),
            "linuxRuntime": linux_runtime,
        }));
    }
    if method == "app.profileInfo" {
        return Ok(state.profile_location.info());
    }
    if method == "app.scheduleProfileMove" {
        let target = match params.get("target") {
            Some(Value::Null) => None,
            Some(Value::String(path)) => Some(PathBuf::from(path)),
            _ => return Err(Error::new("INVALID_ARG", "请选择资料目录或取消迁移")),
        };
        let profile = state.profile_location.clone();
        return tauri::async_runtime::spawn_blocking(move || {
            profile.schedule(target.as_deref())?;
            Ok(profile.info())
        })
        .await
        .map_err(shell_error)?;
    }
    if method == "settings.set" && (params.get("telemetryOptIn").is_some() || params.get("serverOptIn").is_some()) {
        return Err(Error::new("INVALID_ARG", "请使用「作者服务器连接」设置"));
    }
    if method == "auth.qrStart" {
        // Reserve under the same lock as web login. Release it before network I/O.
        let guard = state.account_control.lock().await;
        if state.logging_out.load(Ordering::SeqCst) > 0 {
            return Err(Error::new("ABORTED", "正在退出登录"));
        }
        cancel_web_login(app, state);
        let request = state.core.qr_start();
        drop(guard);
        return request.await;
    }
    if method == "auth.login" {
        let res = login(app.clone(), state.inner().clone()).await;
        if res.is_ok() {
            state.transfers.notify_change();
        }
        return res;
    }
    if (state.login.active() || state.logging_out.load(Ordering::SeqCst) > 0)
        && matches!(
            method,
            "transfer.upload"
                | "transfer.download"
                | "transfer.saveShare"
                | "transfer.resume"
                | "transfer.retry"
                | "transfer.resumeAll"
                | "transfer.retryFailed"
        )
    {
        return Err(Error::new("CONFLICT", "账号状态切换中，请稍后再启动传输"));
    }
    if method.starts_with("dialog.") {
        return dialog(app, window, method, params).await;
    }
    if method.starts_with("hub.") {
        let ver = env!("CARGO_PKG_VERSION");
        return match method {
            "hub.config" => Ok(state.hub.config_info(ver)),
            "hub.setOptIn" => {
                let opt_in = params["optIn"].as_bool().unwrap_or(false);
                state.hub.set_opt_in(opt_in, params["includeTelemetry"] == true, ver)
            }
            "hub.setTelemetryOptIn" => {
                let opt_in = params["optIn"].as_bool().ok_or_else(|| Error::new("INVALID_ARG", "请选择是否授权遥测"))?;
                state.hub.set_telemetry_opt_in(opt_in, ver)
            }
            "hub.checkUpdate" => {
                let started = std::time::Instant::now();
                let result = state.hub.check_update(ver).await;
                if result.is_ok() {
                    record_update_phase(&state.hub, "check", Some(started.elapsed()));
                }
                result
            }
            "hub.downloadUpdate" => {
                let asset_key = params["assetKey"].as_str();
                let mut managed_package = state.managed_update_package.lock().await;
                let cache = if params["managed"].as_bool() == Some(true) {
                    let mut builder = tempfile::Builder::new();
                    builder.prefix("qdl-package-");
                    #[cfg(unix)]
                    {
                        use std::os::unix::fs::PermissionsExt;
                        builder.permissions(std::fs::Permissions::from_mode(0o700));
                    }
                    let dir = builder.tempdir_in(state.core.profile_dir()).map_err(shell_error)?;
                    #[cfg(unix)]
                    {
                        use std::os::unix::fs::PermissionsExt;
                        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700))
                            .map_err(shell_error)?;
                    }
                    Some(dir)
                } else {
                    None
                };
                let local_dir = match &cache {
                    Some(dir) => Some(dir.path().to_str().ok_or_else(|| {
                        Error::new("INVALID_ARG", "更新暂存目录无法以 UTF-8 表示")
                    })?),
                    None => params["localDir"].as_str(),
                };
                let ev_handle = app.clone();
                let started = std::time::Instant::now();
                let result = state.hub.download_update(ver, asset_key, local_dir, move |prog| {
                    let _ = ev_handle.emit_to("main", "qk:update-progress", prog);
                }).await;
                if result.is_ok() {
                    *managed_package = cache;
                    record_update_phase(&state.hub, "verified", Some(started.elapsed()));
                }
                result
            }
            "hub.installUpdate" => {
                if state.shutting_down.load(Ordering::SeqCst)
                    || state.update_installing.swap(true, Ordering::SeqCst)
                {
                    return Err(Error::new("CONFLICT", "更新安装正在进行中，请稍候"));
                }
                struct InstallLatch(Arc<AtomicBool>, bool);
                impl Drop for InstallLatch {
                    fn drop(&mut self) {
                        if !self.1 {
                            self.0.store(false, Ordering::SeqCst);
                        }
                    }
                }
                let mut latch = InstallLatch(state.update_installing.clone(), false);
                let requested_path = params["path"].as_str().filter(|path| !path.is_empty());
                let update = state.hub.verified_update_for_install(requested_path)?;
                let target = update.version().to_owned();
                let started = std::time::Instant::now();
                let silent = params["silent"] == true;
                let cleanup_source = params["cleanupSource"] == true;
                let allow_rollback = params["allowRollback"] == true;
                let result =
                    install_verified_update(state, update, silent, cleanup_source, allow_rollback)
                        .await;
                if let Ok(status) = &result {
                    let restarting = status["restarting"] == true;
                    let installer_opened = status["mode"] == "installer_opened";
                    if restarting || installer_opened {
                        if !target.is_empty() && target != ver {
                            let _ = update_receipt::write(&state.core.profile_dir(), ver, &target);
                        }
                        record_update_phase(&state.hub, if restarting { "install_started" } else { "installer_opened" },
                            Some(started.elapsed()));
                    }
                    if restarting {
                        latch.1 = true;
                        exit_for_update(app);
                    }
                }
                result
            }
            "hub.openReleasePage" => {
                let url = quark_core::hub::GITHUB_RELEASES_URL.to_owned();
                let open_res = tauri::async_runtime::spawn_blocking(move || {
                    #[cfg(target_os = "linux")]
                    { open_with_clean_env(&url) }
                    #[cfg(not(target_os = "linux"))]
                    { open::that(&url) }
                })
                .await
                .map_err(shell_error)?;
                open_res.map_err(|e| file_action_error(native_text("browser"), &e))?;
                Ok(json!({ "ok": true, "url": quark_core::hub::GITHUB_RELEASES_URL }))
            }
            "hub.openExternalUrl" => {
                let raw = params["url"].as_str().unwrap_or("").trim();
                let parsed = tauri::Url::parse(raw)
                    .map_err(|_| Error::new("INVALID_ARG", "链接地址格式无效"))?;
                if parsed.scheme() != "https" || !parsed.username().is_empty() || parsed.password().is_some() {
                    return Err(Error::new("FORBIDDEN", "安全策略仅允许打开 HTTPS 外部链接"));
                }
                let url = parsed.to_string();
                let open_res = tauri::async_runtime::spawn_blocking(move || {
                    #[cfg(target_os = "linux")]
                    { open_with_clean_env(&url) }
                    #[cfg(not(target_os = "linux"))]
                    { open::that(&url) }
                })
                .await
                .map_err(shell_error)?;
                open_res.map_err(|e| file_action_error(native_text("browser"), &e))?;
                Ok(json!({ "ok": true }))
            }
            "hub.runtimeStatus" => Ok(state.hub.runtime_status(ver)),
            "hub.applyUiHotfix" => state.hub.apply_ui_hotfix(ver).await,
            "hub.reloadUi" => {
                let profile = state.core.profile_dir();
                if let Some(active_ver) = quark_core::hot_ui::prepare_boot(&profile, ver) {
                    arm_hot_ui_watchdog(
                        window.clone(),
                        profile,
                        state.hot_ui_confirmed.clone(),
                        state.hot_ui_active.clone(),
                        state.hot_ui_generation.clone(),
                        state.hub.clone(),
                    );
                    window.navigate(hot_ui_entry_url()).map_err(shell_error)?;
                    Ok(json!({ "ok": true, "mode": "hot-ui", "version": active_ver }))
                } else {
                    state.hot_ui_generation.fetch_add(1, Ordering::SeqCst);
                    state.hot_ui_active.store(false, Ordering::SeqCst);
                    window
                        .navigate(builtin_ui_entry_url())
                        .map_err(shell_error)?;
                    Ok(json!({ "ok": true, "mode": "builtin", "version": ver }))
                }
            }
            "hub.uiReady" => {
                if window.label() == "main" {
                    let helper_confirmed = report_update_ready();
                    let version_confirmed = update_receipt::confirm(&state.core.profile_dir(), ver);
                    if helper_confirmed || version_confirmed {
                        record_update_phase(&state.hub, "restart_ready", None);
                        prune_all_package_dirs(&state.core.profile_dir());
                        let _ = window.show();
                        let _ = window.unminimize();
                        let _ = window.set_focus();
                    }
                }
                // Only disarm the hot-UI watchdog when the signal comes from the actual qdl-ui origin;
                // otherwise built-in UI racing navigate(hot_ui_entry_url) could mask a broken hot-UI bundle.
                let hot_active = state.hot_ui_active.load(Ordering::SeqCst);
                let st = if !hot_active || is_hot_ui_origin(window) {
                    state.hot_ui_generation.fetch_add(1, Ordering::SeqCst);
                    state.hot_ui_confirmed.store(true, Ordering::SeqCst);
                    quark_core::hot_ui::mark_boot_ready(&state.core.profile_dir(), ver)
                } else {
                    quark_core::hot_ui::load_state(&state.core.profile_dir())
                };
                Ok(json!({
                    "ok": true,
                    "activeVersion": st.active_version,
                    "tuning": state.core.tuning().to_value()
                }))
            }
            "hub.rollbackUi" => {
                let blacklist = params["blacklist"].as_bool().unwrap_or(false);
                quark_core::hot_ui::rollback(&state.core.profile_dir(), ver, blacklist);
                state.hot_ui_generation.fetch_add(1, Ordering::SeqCst);
                state.hot_ui_active.store(false, Ordering::SeqCst);
                window
                    .navigate(builtin_ui_entry_url())
                    .map_err(shell_error)?;
                Ok(json!({ "ok": true, "rolledBack": true }))
            }
            "hub.sendTelemetry" => state.hub.send_telemetry(ver, params).await,
            "hub.flushTelemetry" => state.hub.flush_transfer_telemetry(ver).await,
            "hub.submitFeedback" => {
                let mut payload = params;
                if payload["includeLogs"].as_bool() == Some(true) {
                    if let Some(obj) = payload.as_object_mut() {
                        let active = collect_active_transfer_hints(&state.transfers);
                        if !active.is_empty() {
                            obj.insert("activeTransfers".into(), Value::Array(active));
                        }
                    }
                }
                state.hub.submit_feedback(ver, payload).await
            }
            "hub.listFeedback" => state.hub.list_feedback_paged(params).await,
            "hub.replyFeedback" => state.hub.reply_feedback(params).await,
            "hub.logPreview" => {
                let active = collect_active_transfer_hints(&state.transfers);
                let slice = (!active.is_empty()).then_some(active.as_slice());
                Ok(json!({ "logs": state.hub.feedback_log_preview(slice), "calls": state.hub.call_summary() }))
            }
            "hub.recordEvent" => {
                quark_core::diagnostics::record_renderer_event(&state.hub, &params);
                Ok(json!({ "ok": true }))
            }
            _ => Err(Error::new("INVALID_ARG", "未知服务接口")),
        };
    }
    if method == "transfer.openItem" {
        let id = params["id"].as_str().unwrap_or_default();
        let task = state.transfers.task_status(id)?;
        let local_path = task["localPath"]
            .as_str()
            .filter(|s| !s.is_empty())
            .map(PathBuf::from);
        let local_dir = task["localDir"]
            .as_str()
            .filter(|s| !s.is_empty())
            .map(PathBuf::from);
        let path = match (local_path, local_dir) {
            (Some(p), _) if p.exists() => p,
            (_, Some(d)) if d.exists() => d,
            (Some(p), _) => p,
            (None, Some(d)) => d,
            (None, None) => return Err(Error::new("NOT_FOUND", "本地路径不存在")),
        };
        return open_local(path, true).await;
    }
    struct LogoutGuard(Arc<AtomicUsize>);
    impl Drop for LogoutGuard {
        fn drop(&mut self) {
            self.0.fetch_sub(1, Ordering::SeqCst);
        }
    }
    let (_account_guard, _logout_guard) = if method == "auth.logout" {
        state.logging_out.fetch_add(1, Ordering::SeqCst);
        let guard = LogoutGuard(state.logging_out.clone());
        (Some(state.account_control.lock().await), Some(guard))
    } else {
        (None, None)
    };
    if method == "auth.logout" {
        cancel_web_login(app, state);
        state.core.call("auth.qrCancel", json!({"force":true})).await?;
        state.transfers.pause_all().await?;
    }
    let result = if method == "auth.qrPoll" {
        match state.core.qr_poll_verified(&params).await {
            Ok(quark_core::QrPollOutcome::State(res)) => Ok(res),
            Ok(quark_core::QrPollOutcome::Ready(verified)) => {
                let _account_guard = state.account_control.lock().await;
                if state.logging_out.load(Ordering::SeqCst) > 0 {
                    Err(Error::new("ABORTED", "正在退出登录"))
                } else {
                    let generation = state.core.session_generation();
                    match state.transfers.pause_all_returning_ids().await {
                        Err(e) => Err(e),
                        Ok(paused_ids) => match state.core.commit_qr_login(verified) {
                            Err(e) => {
                                if state.core.ensure_session(generation).is_ok() {
                                    let _ = state.transfers.resume_ids(&paused_ids).await;
                                }
                                state.transfers.notify_change();
                                Err(e)
                            }
                            Ok(mut committed) => {
                                if committed["state"].as_str() != Some("ok") {
                                    if state.core.ensure_session(generation).is_ok() {
                                        let _ = state.transfers.resume_ids(&paused_ids).await;
                                    }
                                    state.transfers.notify_change();
                                    Ok(committed)
                                } else {
                                    state.agent.reset_for_account_change().await;
                                    let _ = state.core.call("auth.getUserInfo", Value::Null).await;
                                    if let Ok(auth) =
                                        state.core.call("auth.status", Value::Null).await
                                    {
                                        committed["fastCredReady"] = auth["fastCredReady"].clone();
                                        committed["account"] = auth;
                                    }
                                    state.transfers.notify_change();
                                    Ok(committed)
                                }
                            }
                        },
                    }
                }
            }
            Err(e) => Err(e),
        }
    } else if method.starts_with("agent.") || method.starts_with("chat.") {
        // 事件回调：对话过程中的工具进度实时推送到界面（事件不含凭据）。
        let event_handle = app.clone();
        let event: quark_agent::chat::EventCallback = Arc::new(move |ev: Value| {
            let _ = event_handle.emit_to("main", "qk:chat-event", ev);
        });
        state.agent.call(method, params, Some(event)).await
    } else if matches!(method, "settings.set" | "features.applyPreset") {
        state.features.apply(method, params).await
    } else if method.starts_with("transfer.") {
        quark_app::transfer_call(&state.core, &state.transfers, method, params).await
    } else {
        state.core.call(method, params).await
    };
    if method == "auth.logout" && result.is_ok() {
        // 必须在 state.core.call("auth.logout") 递增 session_generation 之后再清空 Agent 内存态，
        // 消除在途 chat.send() 在登出窗口内回写旧账号消息的竞态。
        state.agent.reset_for_account_change().await;
        state.transfers.notify_change();
    }
    if method == "coupon.consume" {
        if let Ok(ref res) = result {
            if res["effective"] == true {
                let ratio = res["accelRatio"].as_f64().filter(|r| *r > 0.0).unwrap_or(2.0);
                let task_id = res["taskId"].as_str();
                state.transfers.mark_active_downloads_coupon(task_id, ratio);
            }
        }
    }
    if matches!(method, "settings.set" | "features.applyPreset") {
        if let Ok(ref saved) = result {
            state.transfers.notify_scheduler();
            if let Some(theme) = saved.get("theme").and_then(|v| v.as_str()) {
                if let Some(main_win) = app.get_webview_window("main") {
                    apply_main_window_theme(&main_win, theme);
                }
            }
        }
    }
    if method.starts_with("auth.")
        || result
            .as_ref()
            .err()
            .is_some_and(|e| e.code == "NEED_LOGIN")
    {
        if let Ok(auth) = state.core.call("auth.status", Value::Null).await {
            let _ = app.emit_to("main", "qk:auth-changed", auth);
        }
    }
    result
}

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

// Lifecycle changes are serialized by account_control. A delayed Drop may only release
// the generation that acquired the slot, even if QR and web login alternate quickly.
#[derive(Default)]
struct WebLogin {
    next: AtomicU64,
    owner: AtomicU64,
}

impl WebLogin {
    fn active(&self) -> bool { self.owner.load(Ordering::SeqCst) != 0 }
    fn acquire(&self) -> std::result::Result<LoginLease<'_>, u64> {
        let generation = self.next.fetch_add(1, Ordering::SeqCst).wrapping_add(1).max(1);
        self.owner.compare_exchange(0, generation, Ordering::SeqCst, Ordering::SeqCst)?;
        Ok(LoginLease { slot: self, generation })
    }
    fn cancel(&self) -> u64 { self.owner.swap(0, Ordering::SeqCst) }
}

struct LoginLease<'a> {
    slot: &'a WebLogin,
    generation: u64,
}
impl LoginLease<'_> {
    fn current(&self) -> bool { self.slot.owner.load(Ordering::SeqCst) == self.generation }
}
impl Drop for LoginLease<'_> {
    fn drop(&mut self) {
        let _ = self.slot.owner.compare_exchange(self.generation, 0, Ordering::SeqCst, Ordering::SeqCst);
    }
}

fn cancel_web_login(app: &tauri::AppHandle, state: &State) {
    let owner = state.login.cancel();
    if owner != 0 {
        if let Some(window) = app.get_webview_window(&format!("login-{owner}")) {
            let _ = window.close();
        }
    }
}

async fn login(app: tauri::AppHandle, state: State) -> Result<Value> {
    let guard = state.account_control.lock().await;
    if state.logging_out.load(Ordering::SeqCst) > 0 {
        return Err(Error::new("ABORTED", "正在退出登录"));
    }
    let lease = match state.login.acquire() {
        Ok(lease) => lease,
        Err(owner) => {
            if let Some(window) = app.get_webview_window(&format!("login-{owner}")) {
                let _ = window.unminimize();
                let _ = window.show();
                let _ = window.set_focus();
            }
            let mut auth = state.core.call("auth.status", Value::Null).await?;
            auth["loginPending"] = json!(true);
            return Ok(auth);
        }
    };
    state.core.call("auth.qrCancel", json!({"force":true})).await?;
    let session = state.core.session_generation();
    let label = format!("login-{}", lease.generation);
    let window = tauri::WebviewWindowBuilder::new(
        &app,
        label.clone(),
        tauri::WebviewUrl::External("https://pan.quark.cn/".parse().unwrap()),
    )
    .title(native_text("login"))
    .inner_size(1000., 760.)
    .incognito(true)
    .on_navigation(|url| {
        url.scheme() == "https"
            && url.host_str().is_some_and(|h| {
                h == "quark.cn" || h.ends_with(".quark.cn") || h == "uc.cn" || h.ends_with(".uc.cn")
            })
    })
    .build()
    .map_err(shell_error)?;
    let closed_notify = Arc::new(tokio::sync::Notify::new());
    let close_requested = Arc::new(AtomicBool::new(false));
    {
        let notify = closed_notify.clone();
        let closed_flag = close_requested.clone();
        let win_for_close = window.clone();
        window.on_window_event(move |event| match event {
            tauri::WindowEvent::CloseRequested { .. } => {
                closed_flag.store(true, Ordering::SeqCst);
                let _ = win_for_close.clear_all_browsing_data();
                notify.notify_waiters();
            }
            tauri::WindowEvent::Destroyed => {
                closed_flag.store(true, Ordering::SeqCst);
                notify.notify_waiters();
            }
            _ => {}
        });
    }
    drop(guard);
    let is_current_login = || lease.current()
        && !close_requested.load(Ordering::SeqCst)
        && state.logging_out.load(Ordering::SeqCst) == 0
        && !state.shutting_down.load(Ordering::SeqCst)
        && app.get_webview_window(&label).is_some();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(300);
    let result=async {
        let mut last=String::new();
        while tokio::time::Instant::now()<deadline {
            if !is_current_login() { return Err(Error::new("ABORTED", "登录已取消")); }
            tokio::select! {
                _ = tokio::time::sleep(Duration::from_millis(1500)) => {}
                _ = closed_notify.notified() => {}
            }
            if !is_current_login() { return Err(Error::new("ABORTED", "登录已取消")); }
            let w = window.clone();
            // Cookie APIs may block on WebView2; never call them on the UI thread.
            let cookies = tauri::async_runtime::spawn_blocking(move || w.cookies())
                .await
                .map_err(shell_error)?;
            if !is_current_login() { return Err(Error::new("ABORTED", "登录已取消")); }
            let cookies = cookies.map_err(shell_error)?;
            let items:Vec<Value>=cookies.iter().filter(|c|{
                let d=c.domain().unwrap_or("").trim_start_matches('.').to_ascii_lowercase();
                d=="quark.cn"||d.ends_with(".quark.cn")
            }).map(|c|json!({"name":c.name(),"value":c.value(),"domain":c.domain(),"path":c.path().unwrap_or("/"),"httpOnly":c.http_only().unwrap_or(false),"secure":c.secure().unwrap_or(false),"expires":c.expires_datetime().map(|t|t.unix_timestamp())})).collect();
            let header=Core::cookies_for_api(Value::Array(items.clone()))?;
            if header.is_empty()||header==last {continue;}
            let candidate = match state.core.verify_login(Value::Array(items)).await {
                Ok(login) => login,
                Err(e) if e.code == "NEED_LOGIN" || e.http_status == Some(401) => {
                    last = header;
                    continue;
                }
                Err(e) if e.code == "NETWORK" || e.http_status.is_some_and(|s| s >= 500) => continue,
                Err(e) => return Err(e),
            };
            let _account_guard = state.account_control.lock().await;
            state.core.ensure_session(session)?;
            if !is_current_login() { return Err(Error::new("ABORTED", "登录已取消")); }
            // Keep the previous account running until the candidate has been verified.
            let paused = state.transfers.pause_all_returning_ids().await?;
            let committed = if is_current_login() {
                state.core.commit_login(candidate)
            } else {
                Err(Error::new("ABORTED", "登录已取消"))
            };
            if let Err(err) = committed {
                if state.logging_out.load(Ordering::SeqCst) == 0 && state.core.ensure_session(session).is_ok() {
                    let _ = state.transfers.resume_ids(&paused).await;
                    state.transfers.notify_change();
                }
                return Err(err);
            }
            state.agent.reset_for_account_change().await;
            let _ = state.core.call("auth.getUserInfo", Value::Null).await;
            let auth = state.core.call("auth.status", Value::Null).await?;
            if !lease.current() {
                return Err(Error::new("ABORTED", "登录已取消"));
            }
            let _ = app.emit_to("main", "qk:auth-changed", &auth);
            #[cfg(debug_assertions)]
            if let Some(path) = std::env::var_os("QK_AUTH_REPORT") {
                let _ = std::fs::write(path, serde_json::to_vec(&json!({"loggedIn":auth["loggedIn"],"identified":state.core.account_key().is_some()})).unwrap_or_default());
            }
            return Ok(auth);
        }
        Err(Error::new("TIMEOUT","登录超时，请重新登录"))
    }.await;
    if !lease.current() {
        return Err(Error::new("ABORTED", "登录已取消"));
    }
    let _ = window.clear_all_browsing_data();
    let _ = window.close();
    result
}

#[cfg(any(target_os = "windows", test))]
fn windows_explorer_select_arg(path: &std::path::Path) -> Result<String> {
    let raw_cow = path.to_string_lossy();
    let normalized = if let Some(rest) = raw_cow.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{rest}")
    } else if let Some(rest) = raw_cow.strip_prefix(r"\\?\") {
        rest.to_string()
    } else {
        raw_cow.into_owned()
    };
    let normalized = normalized.replace('/', r"\");
    let raw = normalized.as_str();
    if raw.is_empty()
        || raw.contains('"')
        || raw.contains('\0')
        || raw.contains('\r')
        || raw.contains('\n')
    {
        return Err(Error::new(
            "INVALID_ARG",
            "路径包含非法字符，无法在资源管理器中定位",
        ));
    }
    // 剥离非根路径的尾随反斜杠/斜杠，避免 `...\"` 触发 Windows CommandLineToArgvW 引号转义。
    let trimmed = raw.trim_end_matches(['\\', '/']);
    let bytes = trimmed.as_bytes();
    if bytes.len() == 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        // 盘符根（如 C:\）不含空格/逗号，直接不加引号传 /select,C:\ 避免尾部裸 \" 转义。
        return Ok(format!("/select,{trimmed}\\"));
    }
    if trimmed.is_empty() {
        return Err(Error::new(
            "INVALID_ARG",
            "路径无效，无法在资源管理器中定位",
        ));
    }
    Ok(format!("/select,\"{trimmed}\""))
}

#[cfg(any(target_os = "windows", test))]
fn windows_explorer_exit_ok(code: Option<i32>) -> bool {
    // Windows explorer.exe 委派给已运行外壳进程时正常返回退出码 1。
    matches!(code, Some(0) | Some(1))
}

pub(crate) async fn open_local(path: PathBuf, reveal: bool) -> Result<Value> {
    let action = native_text(if reveal { "reveal" } else { "open" });
    if !path.is_absolute() || !path.try_exists().map_err(|e| file_action_error(action, &e))? {
        return Err(Error::new("NOT_FOUND", native_text("not_found")));
    }
    #[cfg(target_os = "linux")]
    if reveal && linux_desktop::show_item(&path).await.is_ok() {
        return Ok(Value::Null);
    }
    tauri::async_runtime::spawn_blocking(move || {
        if reveal {
            #[cfg(target_os = "macos")]
            {
                let status = std::process::Command::new("/usr/bin/open")
                    .arg("-R")
                    .arg(&path)
                    .status()
                    .map_err(|e| file_action_error(action, &e))?;
                if !status.success() {
                    return Err(Error::new(
                        "SYSTEM",
                        status.code().map_or_else(|| action.to_string(), |code| format!("{action} ({code})")),
                    ));
                }
                return Ok(());
            }
            #[cfg(target_os = "windows")]
            {
                use std::os::windows::process::CommandExt;
                // When the target itself is a directory (e.g. file moved/deleted and
                // transfer.openItem fell back to local_dir), open it directly instead
                // of asking explorer.exe to /select it inside its parent.
                if path.is_dir() {
                    return open::that(&path).map_err(|e| file_action_error(action, &e));
                }
                let explorer = std::env::var_os("SystemRoot")
                    .filter(|p| std::path::Path::new(p).is_absolute())
                    .map(|p| PathBuf::from(p).join("explorer.exe"))
                    .filter(|p| p.is_file())
                    .unwrap_or_else(|| PathBuf::from("explorer.exe"));
                let select_ok = windows_explorer_select_arg(&path).ok().is_some_and(|arg| {
                    std::process::Command::new(&explorer)
                        .raw_arg(&arg)
                        .status()
                        .is_ok_and(|status| {
                            status.success() || windows_explorer_exit_ok(status.code())
                        })
                });
                if select_ok {
                    return Ok(());
                }
                let fallback_dir = path.parent().unwrap_or(&path);
                return open::that(fallback_dir).map_err(|e| file_action_error(action, &e));
            }
            #[cfg(not(any(target_os = "macos", target_os = "windows")))]
            {
                let folder = if path.is_dir() {
                    path.as_path()
                } else {
                    path.parent().unwrap_or(&path)
                };
                #[cfg(target_os = "linux")]
                return open_with_clean_env(folder).map_err(|e| file_action_error(action, &e));
                #[cfg(not(target_os = "linux"))]
                return open::that(folder).map_err(|e| file_action_error(action, &e));
            }
        }
        #[cfg(target_os = "linux")]
        return open_with_clean_env(&path).map_err(|e| file_action_error(action, &e));
        #[cfg(not(target_os = "linux"))]
        open::that(path).map_err(|e| file_action_error(action, &e))
    })
    .await
    .map_err(|_| Error::new("SYSTEM", action))??;
    Ok(Value::Null)
}

async fn dialog(
    app: &tauri::AppHandle,
    window: &tauri::WebviewWindow,
    method: &str,
    params: Value,
) -> Result<Value> {
    if matches!(method, "dialog.openPath" | "dialog.showInFolder") {
        return open_local(
            PathBuf::from(params["path"].as_str().unwrap_or("")),
            method == "dialog.showInFolder",
        )
        .await;
    }
    #[cfg(target_os = "linux")]
    {
        let _ = window;
        return linux_desktop::dialog(app, method, params).await;
    }

    #[cfg(not(target_os = "linux"))]
    {
        let _ = app;
        platform_dialog(window, method, params).await
    }
}

#[cfg(not(target_os = "linux"))]
async fn platform_dialog(
    window: &tauri::WebviewWindow,
    method: &str,
    params: Value,
) -> Result<Value> {
    let picker = |title| {
        let mut picker = rfd::AsyncFileDialog::new().set_parent(window).set_title(title);
        if let Some(p) = params["defaultPath"].as_str().filter(|s| !s.is_empty()) {
            picker = picker.set_directory(p);
        }
        picker
    };
    match method {
        "dialog.pickFiles" => Ok(json!(picker(native_text("pick_files"))
            .pick_files()
            .await
            .unwrap_or_default()
            .iter()
            .map(|h| h.path().to_string_lossy().to_string())
            .collect::<Vec<_>>())),
        "dialog.pickDirs" => Ok(json!(picker(desktop_locale::pick_dirs_title(&params))
            .pick_folders()
            .await
            .unwrap_or_default()
            .iter()
            .map(|h| h.path().to_string_lossy().to_string())
            .collect::<Vec<_>>())),
        "dialog.saveDir" => Ok(json!(picker(desktop_locale::directory_picker_title(&params))
            .pick_folder()
            .await
            .map(|h| h.path().to_string_lossy().to_string()))),
        "dialog.confirm" => {
            let (title, message, detail) = desktop_locale::confirmation(&params);
            #[cfg(target_os = "macos")]
            let ok = desktop_locale::macos_text("Common", "OK", native_text("ok"));
            #[cfg(target_os = "macos")]
            let buttons = rfd::MessageButtons::OkCancelCustom(
                ok.clone(),
                desktop_locale::macos_text("Common", "Cancel", native_text("cancel")),
            );
            #[cfg(not(target_os = "macos"))]
            let buttons = rfd::MessageButtons::OkCancel;
            let result = rfd::AsyncMessageDialog::new()
                .set_parent(window)
                .set_title(title)
                .set_description(if detail.is_empty() { message.to_owned() } else { format!("{message}\n{detail}") })
                .set_buttons(buttons)
                .show()
                .await;
            #[cfg(target_os = "macos")]
            let confirmed = matches!(result, rfd::MessageDialogResult::Custom(label) if label == ok);
            #[cfg(not(target_os = "macos"))]
            let confirmed = result == rfd::MessageDialogResult::Ok;
            Ok(json!(confirmed))
        }
        _ => Err(Error::new("INVALID_ARG", "未知系统操作")),
    }
}

#[tauri::command]
async fn smoke_report(
    window: tauri::WebviewWindow,
    app: tauri::AppHandle,
    report: Value,
) -> Result<()> {
    if !cfg!(debug_assertions) || !trusted(&window) {
        return Err(Error::new("FORBIDDEN", "仅开发验收可用"));
    }
    if let Some(path) = std::env::var_os("QK_SMOKE_REPORT") {
        std::fs::write(
            path,
            serde_json::to_vec_pretty(&report).map_err(shell_error)?,
        )
        .map_err(shell_error)?;
        if std::env::var_os("QK_SMOKE_EXIT").is_some() {
            app.exit(0);
        }
    }
    Ok(())
}

fn show_startup_notice(title: &str, message: &str, is_error: bool) {
    eprintln!("[quark-drive-lite] {title}: {message}");
    if std::env::var_os("QK_SMOKE_REPORT").is_some() {
        return;
    }
    #[cfg(not(target_os = "linux"))]
    {
        #[cfg(target_os = "macos")]
        let buttons = rfd::MessageButtons::OkCustom(desktop_locale::macos_text(
            "Common", "OK", native_text("ok"),
        ));
        #[cfg(not(target_os = "macos"))]
        let buttons = rfd::MessageButtons::Ok;
        rfd::MessageDialog::new()
            .set_title(title)
            .set_description(message)
            .set_level(if is_error {
                rfd::MessageLevel::Error
            } else {
                rfd::MessageLevel::Info
            })
            .set_buttons(buttons)
            .show();
    }
    #[cfg(target_os = "linux")]
    {
        let _ = is_error;
        let mut cmd = std::process::Command::new("notify-send");
        strip_linux_compat_env(&mut cmd);
        let _ = cmd
            .args(["--app-name", "Quark Drive Lite"])
            .arg(title)
            .arg(message)
            .status();
    }
}

fn exit_startup_gracefully(app: &tauri::App, already_running: bool, message: &str) -> ! {
    if let Some(main_win) = app.get_webview_window("main") {
        let _ = main_win.hide();
    }
    show_startup_notice(
        native_text(if already_running { "running_title" } else { "error_title" }),
        message,
        !already_running,
    );
    std::process::exit(if already_running { 0 } else { 1 });
}

// This marker distinguishes an interrupted session from a confirmed panic.
// Only a fixed byte sequence is stored, and the exclusive profile lock is held.
fn mark_session(profile: &std::path::Path) -> bool {
    let path = profile.join(".desktop-running");
    let previous = std::fs::symlink_metadata(&path).is_ok_and(|m| m.is_file() && m.len() == 3)
        && std::fs::read(&path).is_ok_and(|b| b == b"v1\n");
    if let Ok(mut f) = tempfile::NamedTempFile::new_in(profile) {
        use std::io::Write;
        if f.write_all(b"v1\n").is_ok() { let _ = f.persist(path); }
    }
    previous
}

fn finish_session(profile: &std::path::Path) {
    let _ = std::fs::remove_file(profile.join(".desktop-running"));
}

fn main() {
    let begun = std::time::Instant::now();
    #[cfg(target_os = "linux")]
    {
        linux_desktop::handle_cli_flags_and_exit_if_requested();
        linux_desktop::configure_rendering();
    }
    let context=tauri::generate_context!();
    #[cfg(debug_assertions)]
    let context = {
        let mut context = context;
        if std::env::var_os("QK_SMOKE_REPORT").is_some()
            && std::env::var_os("QK_SMOKE_DESKTOP").is_none()
            && std::env::var_os("QK_SMOKE_VISIBLE").is_none()
        {
            for window in &mut context.config_mut().app.windows {
                window.visible = false;
                window.focus = false;
            }
        }
        context
    };
    let app = tauri::Builder::default()
        .register_asynchronous_uri_scheme_protocol("qdl-media", |ctx, request, responder| {
            let core = ctx.app_handle().try_state::<State>().map(|s| s.core.clone());
            let trusted_view = ctx.webview_label() == "main";
            tauri::async_runtime::spawn(async move {
                let part = match core {
                    Some(core) if trusted_view && matches!(request.method().as_str(), "GET" | "HEAD") => {
                        let range = request.headers().get("range").and_then(|v| v.to_str().ok());
                        core.preview_part(request.uri().path().trim_start_matches('/'),range,request.method()=="HEAD").await
                    }
                    _ => quark_core::preview::Part::error(403),
                };
                let mut response = tauri::http::Response::builder()
                    .status(part.status).header("Content-Type",part.mime)
                    .header("Content-Length",part.length)
                    .header("Cache-Control","no-store").header("X-Content-Type-Options","nosniff");
                if part.accept_ranges { response=response.header("Accept-Ranges","bytes"); }
                if let Some(range)=part.content_range { response=response.header("Content-Range",range); }
                responder.respond(response.body(part.bytes).unwrap_or_default());
            });
        })
        .register_uri_scheme_protocol("qdl-ui", |ctx, request| {
            let trusted_view = ctx.webview_label() == "main";
            let profile = if trusted_view {
                ctx.app_handle()
                    .try_state::<State>()
                    .map(|s| s.core.profile_dir())
            } else {
                None
            };
            if let Some(dir) = profile {
                if let Some((bytes, mime)) =
                    quark_core::hot_ui::read_verified_asset(&dir, request.uri().path())
                {
                    if let Ok(resp) = tauri::http::Response::builder()
                        .status(200)
                        .header("Content-Type", mime)
                        .header("Cache-Control", "no-store")
                        .header("X-Content-Type-Options", "nosniff")
                        .header("Content-Security-Policy", HOT_UI_CSP)
                        .body(bytes)
                    {
                        return resp;
                    }
                }
            }
            tauri::http::Response::builder()
                .status(404)
                .header("Content-Type", "text/plain; charset=utf-8")
                .body(b"hot-ui asset not found".to_vec())
                .unwrap()
        })
        .invoke_handler(tauri::generate_handler![qk_call, preview_bytes, smoke_report])
        .on_menu_event(|app, event| {
            if event.id() == "app.quit" {
                app.exit(0);
            }
        })
        .setup(move |app| {
            let setup_started = std::time::Instant::now();
            #[cfg(target_os = "macos")]
            {
                let install_menu = || -> tauri::Result<()> {
                    let menu_text = |key, fallback| desktop_locale::macos_text("MenuCommands", key, native_text(fallback));
                    let quit_item = tauri::menu::MenuItemBuilder::with_id("app.quit", native_text("quit"))
                        .accelerator("CmdOrCtrl+Q")
                        .build(app)?;
                    let app_submenu = tauri::menu::SubmenuBuilder::new(app, app.package_info().name.clone())
                        .hide()
                        .hide_others()
                        .show_all()
                        .separator()
                        .item(&quit_item)
                        .build()?;
                    let edit_menu = tauri::menu::SubmenuBuilder::new(app, native_text("edit"))
                        .undo_with_text(native_text("undo"))
                        .redo_with_text(native_text("redo"))
                        .separator()
                        .cut_with_text(menu_text("Cut", "cut"))
                        .copy_with_text(menu_text("Copy", "copy"))
                        .paste_with_text(menu_text("Paste", "paste"))
                        .select_all_with_text(menu_text("Select All", "select_all"))
                        .build()?;
                    let window_menu = tauri::menu::SubmenuBuilder::new(app, "Window")
                        .minimize()
                        .close_window()
                        .fullscreen()
                        .build()?;
                    let app_menu = tauri::menu::MenuBuilder::new(app)
                        .item(&app_submenu)
                        .item(&edit_menu)
                        .item(&window_menu)
                        .build()?;
                    app.set_menu(app_menu).map(|_| ())
                };
                if install_menu().is_err() {
                    exit_startup_gracefully(app, false, native_text("desktop_init"));
                }
            }
            let profile_start = std::time::Instant::now();
            let override_path = std::env::var_os("QK_PROFILE_DIR").map(PathBuf::from);
            let default = app.path().app_data_dir().unwrap_or_else(|_| {
                exit_startup_gracefully(app, false, native_text("profile_path"));
            });
            let config = app.path().app_config_dir().unwrap_or_else(|_| {
                exit_startup_gracefully(app, false, native_text("profile_path"));
            });
            let mut profile_location = profile_location::ProfileLocation::open(default, config, override_path)
                .unwrap_or_else(|err| {
                    if err.code == "PROFILE_IN_USE" {
                        exit_startup_gracefully(app, true, native_text("running_body"));
                    }
                    exit_startup_gracefully(app, false, &err.message);
                });
            let profile = profile_location.path().to_owned();
            if let Ok(meta) = std::fs::symlink_metadata(&profile) {
                if !meta.file_type().is_dir() {
                    exit_startup_gracefully(app, false, native_text("profile_type"));
                }
            }
            if let Err(e) = std::fs::create_dir_all(&profile) {
                exit_startup_gracefully(app, false, &file_action_error(native_text("profile_create"), &e).message);
            }
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                if let Err(e) =
                    std::fs::set_permissions(&profile, std::fs::Permissions::from_mode(0o700))
                {
                    exit_startup_gracefully(app, false, &file_action_error(native_text("profile_permissions"), &e).message);
                }
            }
            let profile_lock = profile_location::lock(&profile.join("app.lock")).unwrap_or_else(|err| {
                if err.code == "PROFILE_IN_USE" {
                    exit_startup_gracefully(app, true, native_text("running_body"));
                }
                exit_startup_gracefully(app, false, &err.message);
            });
            let is_replacement_boot = std::env::var_os("QDL_REPLACEMENT_STAGE").is_some()
                || std::env::var_os("QDL_MAC_UPDATE_STAGE").is_some();
            let profile_lock = if is_replacement_boot && profile_location.has_pending() {
                profile_location.defer_pending("系统更新完成后的下次重启将执行资料目录迁移");
                profile_lock
            } else {
                profile_location.apply_pending(profile_lock)
            };
            let profile = profile_location.path().to_owned();
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                if let Err(e) =
                    std::fs::set_permissions(&profile, std::fs::Permissions::from_mode(0o700))
                {
                    exit_startup_gracefully(app, false, &file_action_error(native_text("profile_permissions"), &e).message);
                }
            }
            quark_core::diagnostics::install_panic_breadcrumb(profile.clone());
            prune_stale_package_dirs(&profile);
            let core_start = std::time::Instant::now();
            let core = match Core::open(profile.clone()) {
                Ok(c) => c,
                Err(e) => exit_startup_gracefully(app, false, &format!("{} ({})", native_text("core_init"), e.code)),
            };
            let queue_start = std::time::Instant::now();
            let transfers = match TransferManager::open(core.clone()) {
                Ok(t) => t,
                Err(e) => exit_startup_gracefully(app, false, &format!("{} ({})", native_text("transfer_init"), e.code)),
            };
            let hub_start = std::time::Instant::now();
            let hub = match HubClient::new(core.clone(), HubConfig::from_env_or_default()) {
                Ok(h) => h,
                Err(e) => exit_startup_gracefully(app, false, &format!("{} ({})", native_text("hub_init"), e.code)),
            };
            {
                let hub_obs = hub.clone();
                transfers.set_observer(Arc::new(move |sample| {
                    hub_obs.record_transfer_sample(sample);
                }));
                let hub_flusher = hub.clone();
                tauri::async_runtime::spawn(async move {
                    hub_flusher
                        .run_telemetry_flusher_loop(env!("CARGO_PKG_VERSION"))
                        .await;
                });
            }
            if mark_session(&profile) {
                hub.record_event_rich("warn", "lifecycle", Some("PREVIOUS_EXIT_UNCLEAN"), "",
                    None, None, None, None);
            }
            let agent_start = std::time::Instant::now();
            let agent = AgentModule::new(core.clone(), transfers.clone());
            let features = FeatureSettings::new(core.clone(), agent.clone(), quark_core::diagnostics::Surface::Desktop);
            let init_ms = begun.elapsed().as_millis() as u64;
            hub.record_event_rich(if init_ms >= 4000 { "warn" } else { "info" },
                "startup", Some("NATIVE_INIT"), "", None, None, Some(init_ms), Some(json!({
                    "surface": "desktop",
                    "nativeInitMs": init_ms,
                    "runtimeInitMs": setup_started.duration_since(begun).as_millis() as u64,
                    "windowSetupMs": profile_start.duration_since(setup_started).as_millis() as u64,
                    "profileMs": core_start.duration_since(profile_start).as_millis() as u64,
                    "coreMs": queue_start.duration_since(core_start).as_millis() as u64,
                    "queueOpenMs": hub_start.duration_since(queue_start).as_millis() as u64,
                    "hubInitMs": agent_start.duration_since(hub_start).as_millis() as u64,
                    "agentInitMs": agent_start.elapsed().as_millis() as u64,
                })));
            let state = State {
                core,
                transfers: transfers.clone(),
                agent: agent.clone(),
                features: features.clone(),
                hub,
                hot_ui_confirmed: Arc::new(AtomicBool::new(false)),
                hot_ui_active: Arc::new(AtomicBool::new(false)),
                hot_ui_generation: Arc::new(AtomicU64::new(0)),
                shutting_down: Arc::new(AtomicBool::new(false)),
                login: Arc::new(WebLogin::default()),
                logging_out: Arc::new(AtomicUsize::new(0)),
                update_installing: Arc::new(AtomicBool::new(false)),
                account_control: Arc::new(tokio::sync::Mutex::new(())),
                profile_location: Arc::new(profile_location),
                managed_update_package: Arc::new(tokio::sync::Mutex::new(None)),
                #[cfg(target_os = "linux")]
                linux_runtime: linux_desktop::runtime_info(),
                _profile_lock: Arc::new(profile_lock),
            };
            #[cfg(target_os = "linux")]
            linux_desktop::print_terminal_startup_hint(&profile, &state.linux_runtime);
            let main_window = app
                .get_webview_window("main")
                .unwrap_or_else(|| exit_startup_gracefully(app, false, native_text("desktop_init")));
            let close_handle = app.handle().clone();
            #[cfg(target_os = "macos")]
            let fs_window = main_window.clone();
            #[cfg(target_os = "macos")]
            let last_fullscreen = Arc::new(AtomicBool::new(
                main_window.is_fullscreen().unwrap_or(false),
            ));
            main_window.on_window_event(move |event| match event {
                tauri::WindowEvent::CloseRequested { api, .. } => {
                    api.prevent_close();
                    close_handle.exit(0);
                }
                #[cfg(target_os = "macos")]
                tauri::WindowEvent::Resized(_) => {
                    if let Ok(is_full) = fs_window.is_fullscreen() {
                        if last_fullscreen.swap(is_full, Ordering::SeqCst) != is_full {
                            let _ = close_handle.emit_to("main", "qk:fullscreen-changed", is_full);
                        }
                    }
                }
                _ => {}
            });
            let init_settings = state.core.settings();
            if let Some(theme) = init_settings["theme"].as_str() {
                apply_main_window_theme(&main_window, theme);
            }
            app.manage(state.clone());
            // L2: activate Ed25519+SHA-256 verified hot-UI bundle if staged & compatible, guarded by 8s watchdog.
            if std::env::var_os("QK_SMOKE_REPORT").is_none() {
                if let Some(hot_ver) =
                    quark_core::hot_ui::prepare_boot(&profile, env!("CARGO_PKG_VERSION"))
                {
                    state.hub.record_event(
                        "info",
                        "hot_ui",
                        Some("HOT_UI_BOOT"),
                        &format!("activating verified UI hotfix {hot_ver}"),
                    );
                    arm_hot_ui_watchdog(
                        main_window.clone(),
                        profile.clone(),
                        state.hot_ui_confirmed.clone(),
                        state.hot_ui_active.clone(),
                        state.hot_ui_generation.clone(),
                        state.hub.clone(),
                    );
                    let _ = main_window.navigate(hot_ui_entry_url());
                }
            }
            let hidden_smoke = cfg!(debug_assertions)
                && std::env::var_os("QK_SMOKE_REPORT").is_some()
                && std::env::var_os("QK_SMOKE_DESKTOP").is_none()
                && std::env::var_os("QK_SMOKE_VISIBLE").is_none();
            if !hidden_smoke {
                let _ = main_window.show();
                let _ = main_window.set_focus();
            }
            tauri::async_runtime::spawn(async move {
                features.restore().await;
                let _ = agent.restore().await;
            });
            let hot_ui_active = state.hot_ui_active.clone();
            #[cfg(debug_assertions)]
            if std::env::var_os("QK_LOGIN_ON_START").is_some() {
                let login_handle = app.handle().clone();
                tauri::async_runtime::spawn(async move {
                    tokio::time::sleep(Duration::from_secs(2)).await;
                    if let Err(e) = login(login_handle.clone(), state).await {
                        let _ = login_handle.emit_to(
                            "main",
                            "qk:toast",
                            json!({"level":"error","message":e.message}),
                        );
                    }
                });
            }
            let handle = app.handle().clone();
            tauri::async_runtime::spawn(async move {
                let mut last_rev = transfers.revision();
                let mut last_emit = tokio::time::Instant::now()
                    .checked_sub(Duration::from_secs(1))
                    .unwrap_or_else(tokio::time::Instant::now);
                loop {
                    let next_rev = transfers.wait_change(last_rev).await;
                    let elapsed = last_emit.elapsed();
                    if elapsed < Duration::from_millis(150) {
                        tokio::time::sleep(Duration::from_millis(150) - elapsed).await;
                    }
                    last_rev = transfers.revision().max(next_rev);
                    let _ = handle.emit_to("main", "qk:transfer-revision", last_rev);
                    if hot_ui_active.load(Ordering::SeqCst) {
                        // Previously signed UI bundles may still consume the legacy array.
                        let _ = handle.emit_to("main", "qk:transfer-update", transfers.snapshot());
                    }
                    last_emit = tokio::time::Instant::now();
                }
            });
            #[cfg(debug_assertions)]
            if std::env::var_os("QK_SMOKE_REPORT").is_some() {
                if let Some(w) = app.get_webview_window("main") {
                    tauri::async_runtime::spawn(async move {
                        tokio::time::sleep(Duration::from_secs(3)).await;
                        let source = std::env::var("QK_SMOKE_SOURCE").unwrap_or_default();
                        let desktop = std::env::var_os("QK_SMOKE_DESKTOP").is_some();
                        let _ = w.eval(format!(
                            "window.__qkSmokeRoot={}; window.__qkSmokeDesktop={desktop};\n{}",
                            json!(source),
                            include_str!("smoke.js")
                        ));
                    });
                }
            }
            Ok(())
        })
        .build(context);
    let app = match app {
        Ok(app) => app,
        Err(_) => {
            show_startup_notice(native_text("error_title"), native_text("desktop_init"), true);
            std::process::exit(1);
        }
    };
    app.run({
            let shutting_down = Arc::new(AtomicBool::new(false));
            let shutdown_done = Arc::new(AtomicBool::new(false));
            move |app, event| {
                #[cfg(target_os = "macos")]
                if let tauri::RunEvent::Reopen {
                    has_visible_windows: false,
                    ..
                } = event
                {
                    if !shutting_down.load(Ordering::SeqCst) {
                        if let Some(main_win) = app.get_webview_window("main") {
                            let _ = main_win.unminimize();
                            let _ = main_win.show();
                            let _ = main_win.set_focus();
                        }
                    }
                }
                if let tauri::RunEvent::Exit = event {
                    if let Some(st) = app.try_state::<State>() {
                        finish_session(&st.core.profile_dir());
                    }
                }
                if let tauri::RunEvent::ExitRequested { api, .. } = event {
                    // 清理未完成前持续拦截重复退出请求（例如连续 Cmd+Q / 关窗），防止绕过优雅关闭。
                    if !shutdown_done.load(Ordering::SeqCst) {
                        api.prevent_exit();
                        if !shutting_down.swap(true, Ordering::SeqCst) {
                            if let Some(st) = app.try_state::<State>() {
                                st.shutting_down.store(true, Ordering::SeqCst);
                                cancel_web_login(app, &st);
                            }
                            if let Some(main_win) = app.get_webview_window("main") {
                                #[cfg(target_os = "macos")]
                                let skip_hide = main_win.is_fullscreen().unwrap_or(false);
                                #[cfg(not(target_os = "macos"))]
                                let skip_hide = false;
                                if !skip_hide {
                                    let _ = main_win.hide();
                                }
                            }
                            let handle = app.clone();
                            let profile_dir = app.state::<State>().core.profile_dir();
                            let manager = app.state::<State>().transfers.clone();
                            let agent = app.state::<State>().agent.clone();
                            let features = app.state::<State>().features.clone();
                            let hub = app.state::<State>().hub.clone();
                            let done = shutdown_done.clone();
                            tauri::async_runtime::spawn(async move {
                                let _ = tokio::time::timeout(
                                    Duration::from_secs(8),
                                    manager.pause_all(),
                                )
                                .await;
                                let _ = tokio::time::timeout(
                                    Duration::from_secs(2),
                                    manager.flush_pending(),
                                )
                                .await;
                                if hub.is_opted_in() && hub.has_pending_telemetry() {
                                    let _ = tokio::time::timeout(
                                        Duration::from_secs(2),
                                        hub.flush_transfer_telemetry(env!("CARGO_PKG_VERSION")),
                                    )
                                    .await;
                                }
                                let _ = tokio::time::timeout(
                                    Duration::from_secs(2),
                                    async { features.shutdown().await; agent.stop().await; },
                                )
                                .await;
                                // Clear the clean-exit marker BEFORE handle.exit(0) too, because
                                // RunEvent::Exit may be skipped on Linux GTK or OS shutdown paths.
                                finish_session(&profile_dir);
                                done.store(true, Ordering::SeqCst);
                                handle.exit(0);
                            });
                        }
                    }
                }
            }
        });
}

#[cfg(test)]
mod tests {
    use super::{windows_explorer_exit_ok, windows_explorer_select_arg};

    #[test]
    fn qr_supersedes_web_and_a_stale_web_close_cannot_release_its_successor() {
        let slot = super::WebLogin::default();
        let old = slot.acquire().unwrap();
        assert_eq!(slot.acquire().err(), Some(old.generation));
        assert_eq!(slot.cancel(), old.generation);
        assert!(!slot.active() && !old.current());
        let next = slot.acquire().unwrap();
        drop(old);
        assert!(slot.active() && next.current());
        drop(next);
        assert!(!slot.active());
    }

    #[test]
    fn interrupted_desktop_session_is_recorded_only_until_clean_exit() {
        let root = tempfile::tempdir().unwrap();
        assert!(!super::mark_session(root.path()));
        assert!(super::mark_session(root.path()));
        super::finish_session(root.path());
        assert!(!super::mark_session(root.path()));
    }
    use std::path::Path;

    #[test]
    fn explorer_select_arg_handles_spaces_commas_trailing_slashes_roots_and_rejects_bad_chars() {
        let with_space_comma = Path::new(r"C:\Users\Alice Smith\Docs,2026\report 1.pdf");
        assert_eq!(
            windows_explorer_select_arg(with_space_comma).unwrap(),
            r#"/select,"C:\Users\Alice Smith\Docs,2026\report 1.pdf""#
        );
        // 尾随反斜杠应被剥离，避免触发 CommandLineToArgvW 引号转义
        assert_eq!(
            windows_explorer_select_arg(Path::new(r"C:\Users\")).unwrap(),
            r#"/select,"C:\Users""#
        );
        assert_eq!(
            windows_explorer_select_arg(Path::new(r"C:\Users\Alice Smith\\\")).unwrap(),
            r#"/select,"C:\Users\Alice Smith""#
        );
        // 盘符根目录不使用尾部裸 \"
        assert_eq!(
            windows_explorer_select_arg(Path::new(r"C:\")).unwrap(),
            r"/select,C:\"
        );
        assert_eq!(
            windows_explorer_select_arg(Path::new(r"C:\Downloads/sub dir/video.mp4")).unwrap(),
            r#"/select,"C:\Downloads\sub dir\video.mp4""#
        );
        // 拒绝内嵌引号、换行、回车与 NUL
        for bad in [
            r#"C:\Users\bad"name.txt"#,
            "C:\\Users\\bad\nname.txt",
            "C:\\Users\\bad\rname.txt",
            "C:\\Users\\bad\0name.txt",
        ] {
            assert!(
                windows_explorer_select_arg(Path::new(bad)).is_err(),
                "must reject {bad:?}"
            );
        }
        // Windows explorer.exe 退出码 0 与 1 均视为成功，其余失败
        assert!(windows_explorer_exit_ok(Some(0)));
        assert!(windows_explorer_exit_ok(Some(1)));
        assert!(!windows_explorer_exit_ok(Some(2)));
        assert!(!windows_explorer_exit_ok(None));
    }

    #[cfg(unix)]
    #[test]
    fn x01_stage_dir_is_0700_under_umask_022_and_report_update_ready_succeeds() {
        use std::os::unix::fs::PermissionsExt;
        struct UmaskGuard(libc::mode_t);
        impl Drop for UmaskGuard {
            fn drop(&mut self) {
                unsafe { libc::umask(self.0); }
            }
        }
        let prev = unsafe { libc::umask(0o022) };
        let _umask_guard = UmaskGuard(prev);
        let parent = tempfile::tempdir().unwrap();
        let stage = super::create_private_update_stage(parent.path()).unwrap();
        let mode = std::fs::metadata(stage.path()).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o700, "暂存目录在 umask 022 下仍必须是 0700");

        let prev_env = std::env::var_os("QDL_REPLACEMENT_STAGE");
        unsafe { std::env::set_var("QDL_REPLACEMENT_STAGE", stage.path()); }
        let ok = super::report_update_ready();
        match prev_env {
            Some(v) => unsafe { std::env::set_var("QDL_REPLACEMENT_STAGE", v); }
            None => unsafe { std::env::remove_var("QDL_REPLACEMENT_STAGE"); }
        }
        assert!(ok, "0700 暂存目录必须能写入 ready 标记");
        let pid_str = std::fs::read_to_string(stage.path().join("ready")).unwrap();
        assert_eq!(pid_str.trim(), std::process::id().to_string());
    }
}
