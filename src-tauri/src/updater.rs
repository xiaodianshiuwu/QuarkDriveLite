use crate::{open_local, State};
#[allow(unused_imports)]
use crate::{native_text, shell_error};
use quark_core::{hub::HubClient, Error, Result};
use serde_json::{json, Value};
#[allow(unused_imports)]
use std::path::PathBuf;
use std::time::Duration;
#[allow(unused_imports)]
use tauri::Emitter;

pub(crate) fn create_private_update_stage(parent: &std::path::Path) -> Result<tempfile::TempDir> {
    let mut builder = tempfile::Builder::new();
    builder.prefix("qdl-update-");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        builder.permissions(std::fs::Permissions::from_mode(0o700));
    }
    let staging = builder
        .tempdir_in(parent)
        .map_err(|e| Error::new("IO", format!("无法创建安装暂存目录：{e}")))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(staging.path(), std::fs::Permissions::from_mode(0o700))
            .map_err(|e| Error::new("IO", format!("无法设置安装暂存目录权限：{e}")))?;
    }
    Ok(staging)
}

pub(crate) async fn stage_verified_update(
    update: &quark_core::hub::VerifiedUpdate,
    parent: &std::path::Path,
) -> Result<(tempfile::TempDir, PathBuf)> {
    let staging = create_private_update_stage(parent)?;
    let filename = update
        .path()
        .file_name()
        .ok_or_else(|| Error::new("FORBIDDEN", "更新包缺少有效文件名"))?;
    let staged_path = staging.path().join(filename);
    let output = std::fs::File::create_new(&staged_path)
        .map_err(|e| Error::new("IO", format!("无法创建安装暂存文件：{e}")))?;
    update.copy_verified_to(output).await?;
    Ok((staging, staged_path))
}

pub(crate) fn prune_stale_package_dirs(profile: &std::path::Path) {
    prune_package_dirs_older_than(profile, Duration::from_secs(2 * 3600));
}

pub(crate) fn prune_all_package_dirs(profile: &std::path::Path) {
    prune_package_dirs_older_than(profile, Duration::ZERO);
}

fn prune_package_dirs_older_than(profile: &std::path::Path, min_age: Duration) {
    let Ok(entries) = std::fs::read_dir(profile) else {
        return;
    };
    for entry in entries.flatten() {
        if !entry
            .file_name()
            .to_string_lossy()
            .starts_with("qdl-package-")
            || !entry.file_type().is_ok_and(|kind| kind.is_dir())
        {
            continue;
        }
        let stale = min_age.is_zero()
            || entry
                .metadata()
                .and_then(|m| m.modified())
                .ok()
                .and_then(|time| time.elapsed().ok())
                .is_some_and(|age| age >= min_age);
        if stale {
            let _ = std::fs::remove_dir_all(entry.path());
        }
    }
}

#[cfg(target_os = "windows")]
pub(crate) fn prune_windows_update_stages(profile: &std::path::Path) {
    let Ok(entries) = std::fs::read_dir(profile) else {
        return;
    };
    for entry in entries.flatten() {
        if !entry
            .file_name()
            .to_string_lossy()
            .starts_with("qdl-update-")
            || !entry.file_type().is_ok_and(|kind| kind.is_dir())
        {
            continue;
        }
        let stale = entry
            .metadata()
            .and_then(|m| m.modified())
            .ok()
            .and_then(|time| time.elapsed().ok())
            .is_some_and(|age| age >= Duration::from_secs(7 * 24 * 3600));
        if stale {
            let _ = std::fs::remove_dir_all(entry.path());
        }
    }
}

pub(crate) fn take_update_status(profile: &std::path::Path) -> Option<&'static str> {
    let path = profile.join("update-result.txt");
    if !std::fs::symlink_metadata(&path).is_ok_and(|meta| meta.is_file() && meta.len() <= 16) {
        return None;
    }
    let status = match std::fs::read_to_string(&path).ok()?.trim() {
        "restored" => "restored",
        "failed" => "failed",
        _ => return None,
    };
    let _ = std::fs::remove_file(path);
    Some(status)
}

pub(crate) fn report_update_ready() -> bool {
    use std::io::Write;
    let Some(stage) = std::env::var_os("QDL_REPLACEMENT_STAGE")
        .or_else(|| std::env::var_os("QDL_MAC_UPDATE_STAGE"))
        .map(PathBuf::from)
    else {
        return false;
    };
    if !stage.is_absolute()
        || !stage
            .file_name()
            .is_some_and(|name| name.to_string_lossy().starts_with("qdl-update-"))
    {
        return false;
    }
    let Ok(meta) = std::fs::symlink_metadata(&stage) else {
        return false;
    };
    if !meta.is_dir() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if meta.uid() != unsafe { libc::geteuid() } || meta.mode() & 0o077 != 0 {
            return false;
        }
    }
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::fs::MetadataExt;
        if meta.file_attributes() & 0x400 != 0 {
            return false;
        }
    }
    let tmp = stage.join("ready.tmp");
    let dst = stage.join("ready");
    let written = (|| -> std::io::Result<()> {
        let mut marker = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .open(&tmp)?;
        writeln!(marker, "{}", std::process::id())?;
        marker.sync_all()?;
        std::fs::rename(&tmp, &dst)?;
        Ok(())
    })();
    if written.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    written.is_ok()
}

#[cfg(target_os = "macos")]
fn is_readonly_mount(path: &std::path::Path) -> bool {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    let Ok(cpath) = CString::new(path.as_os_str().as_bytes()) else {
        return false;
    };
    unsafe {
        let mut st: libc::statfs = std::mem::zeroed();
        if libc::statfs(cpath.as_ptr(), &mut st) != 0 {
            return false;
        }
        (st.f_flags & libc::MNT_RDONLY as u32) != 0
    }
}

#[cfg(target_os = "linux")]
const LINUX_COMPAT_ENV_VARS: &[&str] = &[
    "APPIMAGE",
    "APPDIR",
    "ARGV0",
    "OWD",
    "LD_LIBRARY_PATH",
    "GIO_EXTRA_MODULES",
    "GIO_MODULE_DIR",
    "GTK_PATH",
    "GTK_EXE_PREFIX",
    "GTK_DATA_PREFIX",
    "GTK_THEME",
    "GTK_IM_MODULE_FILE",
    "WEBKIT_EXEC_PATH",
    "GSETTINGS_SCHEMA_DIR",
    "GDK_PIXBUF_MODULE_FILE",
    "QDL_COMPAT_LOADER",
    "WEBKIT_DISABLE_DMABUF_RENDERER",
    "WEBKIT_DISABLE_COMPOSITING_MODE",
    "WEBKIT_SKIA_ENABLE_CPU_RENDERING",
    "GDK_GL",
    "__EGL_VENDOR_LIBRARY_FILENAMES",
    "LIBGL_DRIVERS_PATH",
    "LIBGL_ALWAYS_SOFTWARE",
    "GALLIUM_DRIVER",
    "GCONV_PATH",
];

#[cfg(target_os = "linux")]
pub(crate) fn strip_linux_compat_env(cmd: &mut std::process::Command) {
    for key in LINUX_COMPAT_ENV_VARS {
        cmd.env_remove(key);
    }
    cmd.env_remove("GDK_BACKEND");
    if let Some(orig) = std::env::var_os("QDL_ORIG_XDG_DATA_DIRS") {
        if orig.is_empty() {
            cmd.env_remove("XDG_DATA_DIRS");
        } else {
            cmd.env("XDG_DATA_DIRS", orig);
        }
    }
    cmd.env_remove("QDL_ORIG_XDG_DATA_DIRS");
}

#[cfg(target_os = "linux")]
pub(crate) fn open_with_clean_env(target: impl AsRef<std::ffi::OsStr>) -> std::io::Result<()> {
    use std::process::Stdio;
    let mut last_err = None;
    for mut cmd in open::commands(target.as_ref()) {
        strip_linux_compat_env(&mut cmd);
        cmd.stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        match cmd.spawn() {
            Ok(mut child) => {
                // Poll briefly to catch immediate command failure without blocking on long-lived GUI apps.
                let deadline = std::time::Instant::now() + Duration::from_millis(200);
                let exited_err;
                loop {
                    match child.try_wait() {
                        Ok(Some(status)) => {
                            if status.success() {
                                return Ok(());
                            }
                            exited_err = Some(std::io::Error::other(format!(
                                "open command exited with status {status}"
                            )));
                            break;
                        }
                        Ok(None) => {
                            if std::time::Instant::now() >= deadline {
                                std::thread::spawn(move || {
                                    let _ = child.wait();
                                });
                                return Ok(());
                            }
                            std::thread::sleep(Duration::from_millis(20));
                        }
                        Err(err) => {
                            exited_err = Some(err);
                            break;
                        }
                    }
                }
                if let Some(err) = exited_err {
                    last_err = Some(err);
                }
            }
            Err(err) => last_err = Some(err),
        }
    }
    Err(last_err.unwrap_or_else(|| std::io::Error::other("no opener command available")))
}

#[cfg(target_os = "linux")]
fn linux_relaunch_flags() -> (bool, Vec<String>) {
    let mut extract_and_run = std::env::var_os("APPIMAGE_EXTRACT_AND_RUN")
        .is_some_and(|v| v == "1")
        || std::env::var_os("APPDIR")
            .and_then(|v| v.into_string().ok())
            .is_some_and(|s| s.contains("appimage_extracted_"));
    let mut flags = Vec::new();
    for arg in std::env::args_os().skip(1) {
        if let Some(s) = arg.to_str() {
            match s {
                "--appimage-extract-and-run" => extract_and_run = true,
                "--linux-x11" | "--linux-software-rendering" if !flags.iter().any(|x| x == s) => {
                    flags.push(s.to_string());
                }
                _ => {}
            }
        }
    }
    (extract_and_run, flags)
}

pub(crate) fn record_update_phase(hub: &HubClient, phase: &str, elapsed: Option<Duration>) {
    let level = if matches!(phase, "rollback" | "failed") { "warn" } else { "info" };
    hub.record_event_rich(level, "hub", Some("UPDATE_FLOW"), "", None, None,
        elapsed.map(|duration| duration.as_millis() as u64), Some(json!({"phase":phase})));
}

pub(crate) fn exit_for_update(app: &tauri::AppHandle) {
    let exit_handle = app.clone();
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(Duration::from_millis(350)).await;
        exit_handle.exit(0);
    });
}

pub(crate) async fn discard_managed_update(state: &State, path: &std::path::Path) {
    let mut package = state.managed_update_package.lock().await;
    if package
        .as_ref()
        .is_some_and(|dir| Some(dir.path()) == path.parent())
    {
        *package = None;
    }
}

pub(crate) async fn install_verified_update(
    state: &tauri::State<'_, State>,
    update: quark_core::hub::VerifiedUpdate,
    silent_install: bool,
    cleanup_source: bool,
) -> Result<Value> {
    #[cfg(target_os = "macos")]
    let _ = silent_install;
    let source_cleanup_path = cleanup_source.then(|| update.path().to_path_buf());
    let filename = update
        .path()
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();

    #[cfg(target_os = "windows")]
    {
        use base64::{engine::general_purpose::STANDARD, Engine};
        use std::os::windows::{fs::MetadataExt, process::CommandExt};

        const CREATE_NO_WINDOW: u32 = 0x08000000;
        let profile = state.core.profile_dir();
        let target = std::env::current_exe().map_err(shell_error)?;
        let silent = silent_install;
        let rec_key = state.hub.config_info(env!("CARGO_PKG_VERSION"))["recommendedAssetKey"]
            .as_str()
            .unwrap_or("")
            .to_owned();
        let portable = filename.ends_with("-portable.zip")
            && matches!(rec_key.as_str(), "windows-x64-portable" | "windows-arm64-portable")
            && std::fs::symlink_metadata(&target)
                .is_ok_and(|meta| meta.is_file() && meta.file_attributes() & 0x400 == 0);
        let is_msi = filename.ends_with(".msi");
        if filename.ends_with(".exe") || is_msi || portable {
            let parent = if portable {
                target
                    .parent()
                    .ok_or_else(|| Error::new("SYSTEM", "无法定位便携版所在目录"))?
            } else {
                prune_windows_update_stages(&profile);
                &profile
            };
            let (staging, staged_path) = stage_verified_update(&update, parent).await?;
            let paused_ids = state.transfers.pause_all_returning_ids().await?;
            let use_helper = silent || portable || is_msi;
            let mut cmd;
            if use_helper {
                let system_root = std::env::var_os("SystemRoot")
                    .filter(|path| std::path::Path::new(path).is_absolute())
                    .ok_or_else(|| Error::new("SYSTEM", "无法定位 Windows 系统目录"))?;
                let powershell = PathBuf::from(system_root)
                    .join("System32")
                    .join("WindowsPowerShell")
                    .join("v1.0")
                    .join("powershell.exe");
                let script = include_str!("windows_update.ps1")
                    .encode_utf16()
                    .flat_map(u16::to_le_bytes)
                    .collect::<Vec<_>>();
                cmd = std::process::Command::new(powershell);
                cmd.args(["-NoProfile", "-NonInteractive", "-EncodedCommand", &STANDARD.encode(script)])
                    .creation_flags(CREATE_NO_WINDOW)
                    .env(
                        "QDL_UPDATE_KIND",
                        if portable { "portable" } else if is_msi { "msi" } else { "setup" },
                    )
                    .env("QDL_UPDATE_STAGE", staging.path())
                    .env("QDL_UPDATE_SETUP", &staged_path)
                    .env("QDL_UPDATE_APP", &target)
                    .env("QDL_UPDATE_PARENT", std::process::id().to_string())
                    .env("QDL_UPDATE_STATUS", profile.join("update-result.txt"));
                if let Some(ref src) = source_cleanup_path {
                    cmd.env("QDL_UPDATE_CLEANUP_SOURCE", src);
                }
            } else {
                cmd = std::process::Command::new(&staged_path);
                cmd.current_dir(staging.path());
            }
            if let Err(e) = cmd.spawn() {
                let _ = state.transfers.resume_ids(&paused_ids).await;
                state.transfers.notify_change();
                return Err(Error::new("SYSTEM", format!("无法启动 Windows 更新：{e}")));
            }
            let _ = staging.keep();
            discard_managed_update(state, update.path()).await;
            return Ok(json!({
                "ok": true,
                "mode": if portable { "inplace_swap" } else { "installer_launched" },
                "restarting": true,
                "message": if use_helper { "正在自动退出当前版本、替换旧版并打开新版本…" } else { "已启动安装程序并正在退出当前版本，请按提示完成升级" }
            }));
        }
    }

    #[cfg(target_os = "macos")]
    if filename.ends_with(".zip") || filename.ends_with(".dmg") {
        let app_bundle = std::env::current_exe().ok().and_then(|exe| {
            exe.ancestors()
                .find(|p| p.extension().and_then(|e| e.to_str()) == Some("app"))
                .map(PathBuf::from)
        });
        if let Some(app_bundle) = app_bundle {
            let bundle_str = app_bundle.to_string_lossy();
            if bundle_str.contains("/AppTranslocation/") || is_readonly_mount(&app_bundle) {
                let revealed = open_local(update.path().to_path_buf(), true).await.is_ok();
                return Ok(json!({
                    "ok": true,
                    "mode": "reveal_translocated",
                    "restarting": false,
                    "revealed": revealed,
                    "message": if revealed {
                        "当前应用位于只读磁盘映像或临时隔离路径，无法原地覆盖升级。已打开下载目录，请先将新版拖入「应用程序」文件夹后再运行。"
                    } else {
                        "当前应用位于只读磁盘映像或临时隔离路径，无法原地覆盖升级；且自动打开下载目录失败，请手动查看更新包后拖入「应用程序」文件夹。"
                    }
                }));
            }
            if let Some(parent) = app_bundle.parent() {
                match stage_verified_update(&update, parent).await {
                    Ok((staging, staged_path)) => {
                        let paused_ids = state.transfers.pause_all_returning_ids().await?;
                        let mut cmd = std::process::Command::new("/bin/sh");
                        cmd.arg("-c")
                            .arg(include_str!("macos_update.sh"))
                            .arg("qdl-updater")
                            .arg(std::process::id().to_string())
                            .arg(staged_path)
                            .arg(staging.path())
                            .arg(&app_bundle)
                            .arg(state.core.profile_dir().join("update-result.txt"));
                        if let Some(ref src) = source_cleanup_path {
                            cmd.arg(src);
                        }
                        if let Err(e) = cmd.spawn() {
                            let _ = state.transfers.resume_ids(&paused_ids).await;
                            state.transfers.notify_change();
                            return Err(Error::new("SYSTEM", format!("无法启动应用原位升级：{e}")));
                        }
                        let _ = staging.keep();
                        discard_managed_update(state, update.path()).await;
                        return Ok(json!({
                            "ok": true,
                            "mode": "inplace_swap",
                            "restarting": true,
                            "message": "正在自动退出、替换旧版并打开新版本…"
                        }));
                    }
                    Err(error) if error.code != "IO" => return Err(error),
                    Err(_) => {
                        // Parent dir (e.g. root-owned /Applications) is not directly writable:
                        // stage in profile dir and elevate via macOS native admin authorization prompt.
                        if let Ok((staging, staged_path)) =
                            stage_verified_update(&update, &state.core.profile_dir()).await
                        {
                            let paused_ids = state.transfers.pause_all_returning_ids().await?;
                            if spawn_macos_privileged_update(
                                std::process::id(),
                                &staged_path,
                                staging.path(),
                                &app_bundle,
                                source_cleanup_path.as_deref(),
                            )
                            .is_ok()
                            {
                                let _ = staging.keep();
                                discard_managed_update(state, update.path()).await;
                                return Ok(json!({
                                    "ok": true,
                                    "mode": "inplace_swap",
                                    "restarting": true,
                                    "message": "正在请求系统授权以替换旧版并自动打开新版本…"
                                }));
                            }
                            let _ = state.transfers.resume_ids(&paused_ids).await;
                            state.transfers.notify_change();
                        }
                    }
                }
            }
        }
    }

    #[cfg(target_os = "linux")]
    if filename.ends_with(".appimage") {
        if let Some(target) = std::env::var_os("APPIMAGE")
            .map(PathBuf::from)
            .filter(|p| p.is_absolute() && std::fs::symlink_metadata(p).is_ok_and(|m| m.is_file()))
        {
            let parent = target
                .parent()
                .ok_or_else(|| Error::new("SYSTEM", "无法定位 AppImage 所在目录"))?;
            match stage_verified_update(&update, parent).await {
                Ok((staging, staged_path)) => {
                    let paused_ids = state.transfers.pause_all_returning_ids().await?;
                    use std::os::unix::process::CommandExt;
                    let (extract_and_run, extra_flags) = linux_relaunch_flags();
                    let mut cmd = std::process::Command::new("/bin/sh");
                    cmd.arg("-c")
                        .arg(include_str!("linux_appimage_update.sh"))
                        .arg("qdl-appimage-update")
                        .arg(std::process::id().to_string())
                        .arg(staged_path)
                        .arg(staging.path())
                        .arg(&target)
                        .arg(state.core.profile_dir().join("update-result.txt"))
                        .args(&extra_flags)
                        .current_dir(parent)
                        .process_group(0);
                    strip_linux_compat_env(&mut cmd);
                    if extract_and_run {
                        cmd.env("APPIMAGE_EXTRACT_AND_RUN", "1");
                    }
                    if let Some(ref src) = source_cleanup_path {
                        cmd.env("QDL_UPDATE_CLEANUP_SOURCE", src);
                    }
                    if let Err(e) = cmd.spawn() {
                        let _ = state.transfers.resume_ids(&paused_ids).await;
                        state.transfers.notify_change();
                        return Err(Error::new("SYSTEM", format!("无法启动 AppImage 更新：{e}")));
                    }
                    let _ = staging.keep();
                    discard_managed_update(state, update.path()).await;
                    return Ok(json!({
                        "ok": true,
                        "mode": "inplace_swap",
                        "restarting": true,
                        "message": "正在自动退出、替换旧版 AppImage 并打开新版本…"
                    }));
                }
                Err(error) if error.code != "IO" => return Err(error),
                Err(_) => {}
            }
        }
    }

    #[cfg(target_os = "linux")]
    if filename.ends_with(".deb") {
        let target = std::env::current_exe().map_err(shell_error)?;
        let can_auto_deb = silent_install
            && target == std::path::Path::new("/usr/bin/quark-drive-lite-tauri")
            && (std::path::Path::new("/usr/bin/pkcon").is_file()
                || (std::path::Path::new("/usr/bin/pkexec").is_file()
                    && (std::path::Path::new("/usr/bin/apt-get").is_file()
                        || std::path::Path::new("/usr/bin/dpkg").is_file())));
        if can_auto_deb {
            let (staging, staged_path) =
                stage_verified_update(&update, &state.core.profile_dir()).await?;
            let paused_ids = state.transfers.pause_all_returning_ids().await?;
            let joined = tauri::async_runtime::spawn_blocking(move || {
                let result = install_deb_package(&staged_path);
                drop(staging);
                result
            })
            .await
            .map_err(shell_error);
            let installed = match joined {
                Ok(Ok(ok)) => ok,
                Ok(Err(e)) | Err(e) => {
                    let _ = state.transfers.resume_ids(&paused_ids).await;
                    state.transfers.notify_change();
                    return Err(e);
                }
            };
            if !installed {
                let _ = state.transfers.resume_ids(&paused_ids).await;
                state.transfers.notify_change();
                return Err(Error::new(
                    "INSTALL_FAILED",
                    "系统未完成安装，当前应用仍可使用。可重试或选择「打开安装包」。",
                ));
            }
            if let Some(ref src) = source_cleanup_path {
                if std::fs::symlink_metadata(src).is_ok_and(|m| m.file_type().is_file()) {
                    let _ = std::fs::remove_file(src);
                }
            }
            discard_managed_update(state, update.path()).await;
            spawn_linux_package_relaunch(&target, "qdl-deb-relaunch")?;
            return Ok(json!({
                "ok": true, "mode": "installer_launched", "restarting": true,
                "message": "系统已完成升级并清理旧版，正在自动打开新版本…"
            }));
        }

        update.verify().await?;
        if open_local(update.path().to_path_buf(), false).await.is_ok() {
            return Ok(json!({
                "ok": true, "mode": "installer_opened", "restarting": false,
                "message": "已将安装包交给系统，请完成系统确认后重新打开应用"
            }));
        }
    }

    #[cfg(target_os = "linux")]
    if filename.ends_with(".rpm") {
        let target = std::env::current_exe().map_err(shell_error)?;
        let can_auto_rpm = silent_install
            && target == std::path::Path::new("/usr/bin/quark-drive-lite-tauri")
            && std::path::Path::new("/usr/bin/rpm").is_file()
            && (std::path::Path::new("/usr/bin/pkcon").is_file()
                || std::path::Path::new("/usr/bin/pkexec").is_file());
        if can_auto_rpm {
            let (staging, staged_path) =
                stage_verified_update(&update, &state.core.profile_dir()).await?;
            let paused_ids = state.transfers.pause_all_returning_ids().await?;
            let joined = tauri::async_runtime::spawn_blocking(move || {
                let result = install_rpm_package(&staged_path);
                drop(staging);
                result
            })
            .await
            .map_err(shell_error);
            let installed = match joined {
                Ok(Ok(ok)) => ok,
                Ok(Err(e)) | Err(e) => {
                    let _ = state.transfers.resume_ids(&paused_ids).await;
                    state.transfers.notify_change();
                    return Err(e);
                }
            };
            if !installed {
                let _ = state.transfers.resume_ids(&paused_ids).await;
                state.transfers.notify_change();
                return Err(Error::new(
                    "INSTALL_FAILED",
                    "系统未完成安装，当前应用仍可使用。可重试或选择「打开安装包」。",
                ));
            }
            if let Some(ref src) = source_cleanup_path {
                if std::fs::symlink_metadata(src).is_ok_and(|m| m.file_type().is_file()) {
                    let _ = std::fs::remove_file(src);
                }
            }
            discard_managed_update(state, update.path()).await;
            spawn_linux_package_relaunch(&target, "qdl-rpm-relaunch")?;
            return Ok(json!({
                "ok": true, "mode": "installer_launched", "restarting": true,
                "message": "系统已完成升级并清理旧版，正在自动打开新版本…"
            }));
        }

        update.verify().await?;
        if open_local(update.path().to_path_buf(), false).await.is_ok() {
            return Ok(json!({
                "ok": true, "mode": "installer_opened", "restarting": false,
                "message": "已将安装包交给系统，请完成系统确认后重新打开应用"
            }));
        }
    }

    update.verify().await?;
    open_local(update.path().to_path_buf(), true).await?;
    #[cfg(target_os = "windows")]
    let message = "已在资源管理器中定位便携版压缩包，解压覆盖即可完成升级";
    #[cfg(target_os = "macos")]
    let message = "已在访达中定位更新包，解压替换即可升级";
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    let message = "已在文件管理器中定位更新包，请安装升级";
    Ok(json!({
        "ok": true,
        "mode": "revealed",
        "restarting": false,
        "message": message
    }))
}

#[cfg(target_os = "macos")]
fn spawn_macos_privileged_update(
    pid: u32,
    pkg_path: &std::path::Path,
    stage: &std::path::Path,
    app_dest: &std::path::Path,
    cleanup_source: Option<&std::path::Path>,
) -> std::io::Result<()> {
    use std::io::Write;
    use std::os::unix::fs::PermissionsExt;
    let helper = stage.join("elevated_swap.sh");
    let script = r#"#!/bin/sh
set -e
pid=$1
pkg_path=$2
stage=$3
app_dest=$4
cleanup_source=${5:-}
mnt_dir="$stage/mnt"
dmg_mounted=0
cleanup_elevated() {
  if [ "$dmg_mounted" = 1 ]; then
    /usr/bin/hdiutil detach "$mnt_dir" -quiet 2>/dev/null || /usr/bin/hdiutil detach "$mnt_dir" -force -quiet 2>/dev/null || true
  fi
}
trap cleanup_elevated EXIT
for _ in $(/usr/bin/seq 1 160); do
  kill -0 "$pid" 2>/dev/null || break
  /bin/sleep 0.25
done
if kill -0 "$pid" 2>/dev/null; then exit 1; fi
unpacked="$stage/unpacked"
plist=/usr/libexec/PlistBuddy
bundle_id=$("$plist" -c 'Print CFBundleIdentifier' "$app_dest/Contents/Info.plist")
/bin/mkdir -p "$unpacked"
case "$pkg_path" in
  *.dmg|*.DMG)
    /bin/mkdir -p "$mnt_dir"
    /usr/bin/hdiutil attach -nobrowse -readonly -noverify -mountpoint "$mnt_dir" "$pkg_path" >/dev/null 2>&1
    dmg_mounted=1
    dmg_app=$(/usr/bin/find "$mnt_dir" -maxdepth 2 -name '*.app' -type d -print -quit)
    [ -n "$dmg_app" ]
    src_app="$unpacked/$(basename "$dmg_app")"
    /usr/bin/ditto "$dmg_app" "$src_app"
    /usr/bin/hdiutil detach "$mnt_dir" -quiet 2>/dev/null || true
    dmg_mounted=0
    ;;
  *)
    /usr/bin/ditto -x -k "$pkg_path" "$unpacked"
    src_app=$(/usr/bin/find "$unpacked" -maxdepth 2 -name '*.app' -type d -print -quit)
    ;;
esac
[ -n "$src_app" ]
/usr/bin/xattr -dr com.apple.quarantine "$src_app" >/dev/null 2>&1 || true
/usr/bin/codesign --verify --deep --strict "$src_app" >/dev/null 2>&1
[ "$("$plist" -c 'Print CFBundleIdentifier' "$src_app/Contents/Info.plist")" = "$bundle_id" ]
previous="$stage/previous.app"
/bin/mv "$app_dest" "$previous"
if ! /bin/mv "$src_app" "$app_dest"; then
  /bin/mv "$previous" "$app_dest"
  exit 1
fi
/bin/rm -rf -- "$previous" "$unpacked" "$pkg_path"
if [ -n "$cleanup_source" ] && [ -f "$cleanup_source" ] && [ ! -L "$cleanup_source" ]; then
  /bin/rm -f -- "$cleanup_source" 2>/dev/null || true
fi
"#;
    {
        let mut f = std::fs::File::create_new(&helper)?;
        f.write_all(script.as_bytes())?;
        f.sync_all()?;
        std::fs::set_permissions(&helper, std::fs::Permissions::from_mode(0o700))?;
    }
    let wrapper = r#"
stage=$1; helper=$2; pid=$3; pkg=$4; app=$5; cleanup=${6:-}
trap '/bin/rm -rf -- "$stage"' EXIT
/usr/bin/osascript \
  -e 'on run argv' \
  -e 'set cmd to "/bin/sh " & quoted form of (item 1 of argv) & " " & quoted form of (item 2 of argv) & " " & quoted form of (item 3 of argv) & " " & quoted form of (item 4 of argv) & " " & quoted form of (item 5 of argv) & " " & quoted form of (item 6 of argv)' \
  -e 'do shell script cmd with administrator privileges' \
  -e 'end run' \
  -- "$helper" "$pid" "$pkg" "$stage" "$app" "$cleanup" >/dev/null 2>&1
/usr/bin/open "$app" >/dev/null 2>&1 || true
"#;
    let mut cmd = std::process::Command::new("/bin/sh");
    cmd.arg("-c")
        .arg(wrapper)
        .arg("qdl-elevated-updater")
        .arg(stage)
        .arg(&helper)
        .arg(pid.to_string())
        .arg(pkg_path)
        .arg(app_dest)
        .arg(cleanup_source.map(|p| p.as_os_str()).unwrap_or_default());
    cmd.spawn().map(|_| ())
}

#[cfg(target_os = "linux")]
fn spawn_linux_package_relaunch(target: &std::path::Path, label: &str) -> Result<()> {
    use std::os::unix::process::CommandExt;
    let (_extract_and_run, extra_flags) = linux_relaunch_flags();
    let mut cmd = std::process::Command::new("/bin/sh");
    cmd.args([
        "-c",
        r#"pid=$1; target=$2; shift 2
for _ in $(/usr/bin/seq 1 160); do
    if ! kill -0 "$pid" 2>/dev/null; then
        exec /usr/bin/setsid -- "$target" "$@" </dev/null >/dev/null 2>&1
    fi
    /bin/sleep 0.25
done"#,
        label,
    ])
    .arg(std::process::id().to_string())
    .arg(target)
    .args(&extra_flags)
    .process_group(0);
    strip_linux_compat_env(&mut cmd);
    cmd.spawn()
        .map_err(|e| Error::new("SYSTEM", format!("系统安装已完成，请重新打开应用：{e}")))?;
    Ok(())
}

#[cfg(target_os = "linux")]
fn install_deb_package(path: &std::path::Path) -> Result<bool> {
    const PACKAGE: &str = "quark-drive-lite";
    let control = |field: &str| {
        std::process::Command::new("/usr/bin/dpkg-deb")
            .arg("-f")
            .arg(path)
            .arg(field)
            .output()
            .ok()
            .filter(|output| output.status.success())
            .and_then(|output| String::from_utf8(output.stdout).ok())
            .map(|value| value.trim().to_owned())
    };
    let version = control("Version")
        .filter(|version| quark_core::hub::version_is_newer(version, env!("CARGO_PKG_VERSION")))
        .ok_or_else(|| Error::new("INVALID_MANIFEST", "更新包版本与当前版本不匹配"))?;
    if control("Package").as_deref() != Some(PACKAGE) {
        return Err(Error::new(
            "INVALID_MANIFEST",
            "更新包与系统已安装的软件不一致",
        ));
    }
    let is_downgrade = !version.contains('-')
        && env!("CARGO_PKG_VERSION").starts_with(&format!("{version}-"));
    let mut succeeded = false;
    if std::path::Path::new("/usr/bin/pkcon").is_file() {
        let mut command = std::process::Command::new("/usr/bin/pkcon");
        command.args(["--noninteractive", "--allow-untrusted"]);
        if is_downgrade {
            command.arg("--allow-downgrade");
        }
        if command
            .arg("install-local")
            .arg(path)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
        {
            succeeded = true;
        }
    }
    if !succeeded && std::path::Path::new("/usr/bin/pkexec").is_file() {
        if std::path::Path::new("/usr/bin/apt-get").is_file() {
            let mut command = std::process::Command::new("/usr/bin/pkexec");
            command.args(["/usr/bin/apt-get", "install", "-y"]);
            if is_downgrade {
                command.arg("--allow-downgrades");
            }
            if command
                .arg(path)
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status()
                .is_ok_and(|s| s.success())
            {
                succeeded = true;
            }
        }
        if !succeeded && std::path::Path::new("/usr/bin/dpkg").is_file() {
            if std::process::Command::new("/usr/bin/pkexec")
                .args(["/usr/bin/dpkg", "-i"])
                .arg(path)
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status()
                .is_ok_and(|s| s.success())
            {
                succeeded = true;
            }
        }
    }
    if !succeeded {
        return Ok(false);
    }
    let installed = std::process::Command::new("/usr/bin/dpkg-query")
        .args(["-W", "-f=${Status}\n${Version}\n", PACKAGE])
        .output()
        .map_err(shell_error)?;
    let expected = format!("install ok installed\n{version}");
    Ok(installed.status.success()
        && String::from_utf8_lossy(&installed.stdout).trim_end() == expected)
}

#[cfg(target_os = "linux")]
fn install_rpm_package(path: &std::path::Path) -> Result<bool> {
    const PACKAGE: &str = "quark-drive-lite";
    let query = |fmt: &str| {
        std::process::Command::new("/usr/bin/rpm")
            .args(["-qp", "--qf", fmt])
            .arg(path)
            .output()
            .ok()
            .filter(|output| output.status.success())
            .and_then(|output| String::from_utf8(output.stdout).ok())
            .map(|value| value.trim().to_owned())
    };
    let raw_version = query("%{VERSION}")
        .filter(|v| !v.is_empty())
        .ok_or_else(|| Error::new("INVALID_MANIFEST", "更新包版本与当前版本不匹配"))?;
    let normalized = raw_version.replace('~', "-");
    if !quark_core::hub::version_is_newer(&normalized, env!("CARGO_PKG_VERSION")) {
        return Err(Error::new("INVALID_MANIFEST", "更新包版本与当前版本不匹配"));
    }
    if query("%{NAME}").as_deref() != Some(PACKAGE) {
        return Err(Error::new(
            "INVALID_MANIFEST",
            "更新包与系统已安装的软件不一致",
        ));
    }
    let is_downgrade = !normalized.contains('-')
        && env!("CARGO_PKG_VERSION").starts_with(&format!("{normalized}-"));
    let mut succeeded = false;
    if std::path::Path::new("/usr/bin/pkcon").is_file() {
        let mut command = std::process::Command::new("/usr/bin/pkcon");
        command.args(["--noninteractive", "--allow-untrusted"]);
        if is_downgrade {
            command.arg("--allow-downgrade");
        }
        if command
            .arg("install-local")
            .arg(path)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
        {
            succeeded = true;
        }
    }
    if !succeeded && std::path::Path::new("/usr/bin/pkexec").is_file() {
        if std::path::Path::new("/usr/bin/dnf").is_file() {
            let mut command = std::process::Command::new("/usr/bin/pkexec");
            command.args(["/usr/bin/dnf", "install", "-y"]);
            if command
                .arg(path)
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status()
                .is_ok_and(|s| s.success())
            {
                succeeded = true;
            }
        }
        if !succeeded && std::path::Path::new("/usr/bin/zypper").is_file() {
            if std::process::Command::new("/usr/bin/pkexec")
                .args([
                    "/usr/bin/zypper",
                    "--non-interactive",
                    "install",
                    "--allow-unsigned-rpm",
                    "--oldpackage",
                ])
                .arg(path)
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status()
                .is_ok_and(|s| s.success())
            {
                succeeded = true;
            }
        }
        if !succeeded {
            let mut command = std::process::Command::new("/usr/bin/pkexec");
            command.args(["/usr/bin/rpm", "-Uvh", "--oldpackage"]);
            if command
                .arg(path)
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status()
                .is_ok_and(|s| s.success())
            {
                succeeded = true;
            }
        }
    }
    if !succeeded {
        return Ok(false);
    }
    let installed = std::process::Command::new("/usr/bin/rpm")
        .args(["-q", "--qf", "%{VERSION}\n", PACKAGE])
        .output()
        .map_err(shell_error)?;
    Ok(installed.status.success()
        && String::from_utf8_lossy(&installed.stdout).trim() == raw_version)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prune_all_package_dirs_removes_only_managed_packages() {
        let dir = tempfile::tempdir().unwrap();
        let pkg = dir.path().join("qdl-package-12345");
        let other = dir.path().join("keep-me");
        let file = dir.path().join("qdl-package-file");
        std::fs::create_dir_all(&pkg).unwrap();
        std::fs::write(pkg.join("QuarkDriveLite.zip"), b"dummy").unwrap();
        std::fs::create_dir_all(&other).unwrap();
        std::fs::write(&file, b"keep").unwrap();

        prune_all_package_dirs(dir.path());

        assert!(!pkg.exists(), "managed package dir must be pruned immediately");
        assert!(other.is_dir(), "unrelated dirs must be preserved");
        assert!(file.is_file(), "non-directory entries must be preserved");
    }

    #[test]
    fn bundled_update_scripts_contain_full_platform_cleanup_and_pass_syntax_check() {
        let macos = include_str!("macos_update.sh");
        assert!(macos.contains("hdiutil attach"));
        assert!(macos.contains("com.apple.quarantine"));
        assert!(macos.contains("cleanup_source"));

        let linux = include_str!("linux_appimage_update.sh");
        assert!(linux.contains("QDL_UPDATE_CLEANUP_SOURCE"));

        let windows = include_str!("windows_update.ps1");
        assert!(windows.contains("msiexec.exe"));
        assert!(windows.contains("-Verb RunAs"));
        assert!(windows.contains("Move-WithRetry"));
        assert!(windows.contains("QDL_UPDATE_CLEANUP_SOURCE"));

        #[cfg(unix)]
        {
            for (name, script) in [
                ("macos_update.sh", macos),
                ("linux_appimage_update.sh", linux),
            ] {
                let mut child = std::process::Command::new("/bin/sh")
                    .arg("-n")
                    .stdin(std::process::Stdio::piped())
                    .stderr(std::process::Stdio::piped())
                    .spawn()
                    .unwrap();
                use std::io::Write;
                child
                    .stdin
                    .take()
                    .unwrap()
                    .write_all(script.as_bytes())
                    .unwrap();
                let out = child.wait_with_output().unwrap();
                assert!(
                    out.status.success(),
                    "{name} failed /bin/sh -n: {}",
                    String::from_utf8_lossy(&out.stderr)
                );
            }
        }
    }
}

