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
    let ver_tmp = stage.join("ready.version.tmp");
    let ver_dst = stage.join("ready.version");
    let written = (|| -> std::io::Result<()> {
        let mut ver_marker = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .open(&ver_tmp)?;
        writeln!(ver_marker, "{}", env!("CARGO_PKG_VERSION"))?;
        ver_marker.sync_all()?;
        std::fs::rename(&ver_tmp, &ver_dst)?;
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
        let _ = std::fs::remove_file(&ver_tmp);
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

#[cfg(any(target_os = "windows", test))]
fn normalize_win_path_components(raw: &str) -> Vec<String> {
    let trimmed = raw
        .trim()
        .strip_prefix(r"\\?\UNC\")
        .or_else(|| raw.trim().strip_prefix(r"\\?\"))
        .unwrap_or(raw.trim());
    trimmed
        .split(['\\', '/'])
        .filter(|seg| !seg.is_empty())
        .map(|seg| seg.to_ascii_lowercase())
        .collect()
}

#[cfg(any(target_os = "windows", test))]
fn win_path_under_prefix(path: &str, prefix: &str) -> bool {
    let p = normalize_win_path_components(path);
    let pre = normalize_win_path_components(prefix);
    !pre.is_empty() && p.len() >= pre.len() && p[..pre.len()] == pre[..]
}

#[cfg(any(target_os = "windows", test))]
pub(crate) fn classify_windows_install_type(
    exe_path: &str,
    standard_install_roots: &[String],
    registry_install_dirs: &[String],
) -> &'static str {
    let exe_comps = normalize_win_path_components(exe_path);
    if exe_comps.len() < 2 {
        return "win_portable";
    }
    let parent_dir = exe_comps[..exe_comps.len() - 1].join("\\");
    if standard_install_roots
        .iter()
        .any(|root| !root.trim().is_empty() && win_path_under_prefix(&parent_dir, root))
    {
        return "win_setup";
    }
    if registry_install_dirs
        .iter()
        .any(|dir| !dir.trim().is_empty() && normalize_win_path_components(dir) == exe_comps[..exe_comps.len() - 1])
    {
        return "win_setup";
    }
    "win_portable"
}

#[cfg(target_os = "windows")]
fn detect_windows_install_type_for_exe(exe: &std::path::Path) -> &'static str {
    let mut standard_roots = Vec::new();
    for var in ["ProgramFiles", "ProgramFiles(x86)"] {
        if let Ok(val) = std::env::var(var) {
            if !val.trim().is_empty() {
                standard_roots.push(val);
            }
        }
    }
    if let Ok(local_app) = std::env::var("LOCALAPPDATA") {
        if !local_app.trim().is_empty() {
            standard_roots.push(format!(
                r"{}\Programs",
                local_app.trim_end_matches(['\\', '/'])
            ));
        }
    }
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let mut reg_dirs = Vec::new();
    for root in [
        r"HKCU\Software\Microsoft\Windows\CurrentVersion\Uninstall",
        r"HKLM\Software\Microsoft\Windows\CurrentVersion\Uninstall",
        r"HKLM\Software\WOW6432Node\Microsoft\Windows\CurrentVersion\Uninstall",
    ] {
        for sub in ["QuarkDriveLite", "quark-drive-lite", "夸克网盘极简版"] {
            let full = format!(r"{root}\{sub}");
            if let Ok(out) = std::process::Command::new("reg")
                .args(["query", &full, "/v", "InstallLocation"])
                .creation_flags(CREATE_NO_WINDOW)
                .output()
            {
                if out.status.success() {
                    let text = String::from_utf8_lossy(&out.stdout);
                    for line in text.lines() {
                        if let Some(idx) = line.find("REG_SZ") {
                            let val = line[idx + "REG_SZ".len()..].trim();
                            if !val.is_empty() {
                                reg_dirs.push(val.to_string());
                            }
                        }
                    }
                }
            }
        }
    }
    classify_windows_install_type(&exe.to_string_lossy(), &standard_roots, &reg_dirs)
}

#[cfg(any(target_os = "linux", test))]
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct LinuxPackageVersionDecision {
    pub is_downgrade: bool,
}

#[cfg(any(target_os = "linux", test))]
pub(crate) fn normalize_linux_pkg_version(raw: &str) -> String {
    let trimmed = raw.trim().trim_start_matches('v');
    let no_epoch = trimmed
        .split_once(':')
        .filter(|(epoch, _)| !epoch.is_empty() && epoch.bytes().all(|b| b.is_ascii_digit()))
        .map(|(_, rest)| rest)
        .unwrap_or(trimmed);
    let tilde_norm = no_epoch.replace('~', "-");
    if let Some((base, suffix)) = tilde_norm.split_once('-') {
        let low = suffix.to_ascii_lowercase();
        if !(low.starts_with("alpha") || low.starts_with("beta") || low.starts_with("rc")) {
            return base.to_string();
        }
    }
    tilde_norm
}

#[cfg(any(target_os = "linux", test))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum LinuxPackageFormat {
    Deb,
    Rpm,
}

#[cfg(any(target_os = "linux", test))]
pub(crate) fn validate_linux_package_version(
    raw_pkg_version: &str,
    current_version: &str,
    verified_manifest_version: &str,
    allow_rollback: bool,
    format: LinuxPackageFormat,
) -> Result<LinuxPackageVersionDecision> {
    let normalized_pkg = normalize_linux_pkg_version(raw_pkg_version);
    let normalized_cur = normalize_linux_pkg_version(current_version);
    let normalized_manifest = normalize_linux_pkg_version(verified_manifest_version);
    if normalized_pkg.is_empty() {
        return Err(Error::new("INVALID_MANIFEST", "更新包版本与当前版本不匹配"));
    }
    if quark_core::hub::version_is_newer(&normalized_pkg, &normalized_cur) {
        // DEB packages with hyphenated Cargo prerelease versions (e.g. `1.6.0-beta.4`) sort higher
        // than `1.6.0` in dpkg/apt and require `--allow-downgrades`. RPM prereleases use tilde
        // (`1.6.0~beta.4`), which sorts lower than `1.6.0` and is a normal upgrade, not a downgrade.
        let needs_downgrade_flag = format == LinuxPackageFormat::Deb
            && !current_version.contains('~')
            && !normalized_pkg.contains('-')
            && normalized_cur.starts_with(&format!("{normalized_pkg}-"));
        return Ok(LinuxPackageVersionDecision {
            is_downgrade: needs_downgrade_flag,
        });
    }
    if allow_rollback
        && !normalized_manifest.is_empty()
        && normalized_pkg == normalized_manifest
        && quark_core::hub::version_is_newer(&normalized_cur, &normalized_pkg)
    {
        return Ok(LinuxPackageVersionDecision { is_downgrade: true });
    }
    Err(Error::new("INVALID_MANIFEST", "更新包版本与当前版本不匹配"))
}

#[cfg(target_os = "linux")]
pub(crate) fn linux_package_owner(exe: &std::path::Path) -> Option<&'static str> {
    for rpm_bin in ["/usr/bin/rpm", "/bin/rpm"] {
        if std::path::Path::new(rpm_bin).is_file() {
            if let Ok(out) = std::process::Command::new(rpm_bin)
                .args(["-qf", "--qf", "%{NAME}\n"])
                .arg(exe)
                .output()
            {
                if out.status.success()
                    && String::from_utf8_lossy(&out.stdout).trim() == "quark-drive-lite"
                {
                    return Some("rpm");
                }
            }
        }
    }
    for dpkg_bin in ["/usr/bin/dpkg-query", "/bin/dpkg-query"] {
        if std::path::Path::new(dpkg_bin).is_file() {
            if let Ok(out) = std::process::Command::new(dpkg_bin)
                .arg("-S")
                .arg(exe)
                .output()
            {
                if out.status.success()
                    && String::from_utf8_lossy(&out.stdout)
                        .lines()
                        .any(|line| line.starts_with("quark-drive-lite:"))
                {
                    return Some("deb");
                }
            }
        }
    }
    for pacman_bin in ["/usr/bin/pacman", "/bin/pacman"] {
        if std::path::Path::new(pacman_bin).is_file() {
            if let Ok(out) = std::process::Command::new(pacman_bin)
                .args(["-Qoq"])
                .arg(exe)
                .output()
            {
                if out.status.success() {
                    let owner = String::from_utf8_lossy(&out.stdout).trim().to_string();
                    if matches!(
                        owner.as_str(),
                        "quark-drive-lite" | "quark-drive-lite-bin" | "quark-drive-lite-git"
                    ) {
                        return Some("aur");
                    }
                }
            }
        }
    }
    None
}

pub(crate) async fn install_verified_update(
    state: &tauri::State<'_, State>,
    update: quark_core::hub::VerifiedUpdate,
    silent_install: bool,
    cleanup_source: bool,
    allow_rollback: bool,
) -> Result<Value> {
    #[cfg(target_os = "macos")]
    let _ = (silent_install, allow_rollback);
    #[cfg(target_os = "windows")]
    let _ = allow_rollback;
    #[cfg_attr(target_os = "macos", allow(unused_variables))]
    let target_version = update.version().to_owned();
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
        let detected_portable = matches!(rec_key.as_str(), "windows-x64-portable" | "windows-arm64-portable")
            || (rec_key.is_empty() && detect_windows_install_type_for_exe(&target) == "win_portable");
        let portable = filename.ends_with("-portable.zip")
            && detected_portable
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
                    .env("QDL_UPDATE_STATUS", profile.join("update-result.txt"))
                    .env("QDL_UPDATE_TARGET_VERSION", &target_version);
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
                            let status_path = state.core.profile_dir().join("update-result.txt");
                            if spawn_macos_privileged_update(
                                std::process::id(),
                                &staged_path,
                                staging.path(),
                                &app_bundle,
                                &status_path,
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
            && linux_package_owner(&target) == Some("deb")
            && (std::path::Path::new("/usr/bin/pkcon").is_file()
                || (std::path::Path::new("/usr/bin/pkexec").is_file()
                    && (std::path::Path::new("/usr/bin/apt-get").is_file()
                        || std::path::Path::new("/usr/bin/dpkg").is_file())));
        if can_auto_deb {
            let (staging, staged_path) =
                stage_verified_update(&update, &state.core.profile_dir()).await?;
            let paused_ids = state.transfers.pause_all_returning_ids().await?;
            let manifest_ver = target_version.clone();
            let joined = tauri::async_runtime::spawn_blocking(move || {
                let result = install_deb_package(&staged_path, &manifest_ver, allow_rollback);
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
            && linux_package_owner(&target) == Some("rpm")
            && std::path::Path::new("/usr/bin/rpm").is_file()
            && (std::path::Path::new("/usr/bin/pkcon").is_file()
                || std::path::Path::new("/usr/bin/pkexec").is_file());
        if can_auto_rpm {
            let (staging, staged_path) =
                stage_verified_update(&update, &state.core.profile_dir()).await?;
            let paused_ids = state.transfers.pause_all_returning_ids().await?;
            let manifest_ver = target_version.clone();
            let joined = tauri::async_runtime::spawn_blocking(move || {
                let result = install_rpm_package(&staged_path, &manifest_ver, allow_rollback);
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

#[cfg(any(target_os = "macos", all(test, unix)))]
const MACOS_PRIVILEGED_HELPER: &str = r##"#!/bin/sh
pid=$1
pkg_path=$2
stage=$3
app_dest=$4
status_file=$5
orig_uid=$6
cleanup_source=${7:-}
mnt_dir="$stage/mnt"
unpacked="$stage/unpacked"
previous="$stage/previous.app"
dmg_mounted=0
keep_previous=1

cleanup_elevated() {
  if [ "$dmg_mounted" = 1 ]; then
    /usr/bin/hdiutil detach "$mnt_dir" -quiet 2>/dev/null || /usr/bin/hdiutil detach "$mnt_dir" -force -quiet 2>/dev/null || true
  fi
  /bin/rm -rf -- "$unpacked" "$mnt_dir" "$stage/failed.app" "$stage/launched_pid" "$stage/ready" "$stage/ready.tmp" "$stage/ready.version" "$stage/ready.version.tmp" "$stage/result" 2>/dev/null || true
  if [ "$keep_previous" = 0 ] && [ -d "$app_dest" ]; then
    /bin/rm -rf -- "$previous" 2>/dev/null || true
  fi
}
trap cleanup_elevated EXIT

save_status() {
  /usr/bin/printf '%s\n' "$1" > "$stage/result" || return 1
  if [ "$(/usr/bin/id -u)" = 0 ] && [ -n "$orig_uid" ] && [ "$orig_uid" != 0 ]; then
    /usr/sbin/chown "$orig_uid" "$stage/result" 2>/dev/null || true
  fi
  /bin/mv -f "$stage/result" "$status_file"
}

launch_bundle_exec() {
  exec_name=$1
  /bin/rm -f -- "$stage/launched_pid" 2>/dev/null || true
  if [ "$(/usr/bin/id -u)" = 0 ] && [ -n "$orig_uid" ] && [ "$orig_uid" != 0 ]; then
    /bin/launchctl asuser "$orig_uid" /usr/bin/sudo -u "#$orig_uid" -- \
      /bin/sh -c 'echo $$ > "$1/launched_pid"; exec /usr/bin/env QDL_MAC_UPDATE_STAGE="$1" "$2"' _ "$stage" "$app_dest/Contents/MacOS/$exec_name" \
      </dev/null >/dev/null 2>&1 &
  else
    QDL_MAC_UPDATE_STAGE="$stage" "$app_dest/Contents/MacOS/$exec_name" </dev/null >/dev/null 2>&1 &
    echo "$!" > "$stage/launched_pid"
  fi
  for _ in $(/usr/bin/seq 1 40); do
    if [ -s "$stage/launched_pid" ]; then
      break
    fi
    /bin/sleep 0.1
  done
  /bin/cat "$stage/launched_pid" 2>/dev/null || true
}

open_bundle_as_user() {
  open_bin=${QDL_OPEN_BIN:-/usr/bin/open}
  if [ "$(/usr/bin/id -u)" = 0 ] && [ -n "$orig_uid" ] && [ "$orig_uid" != 0 ]; then
    /bin/launchctl asuser "$orig_uid" /usr/bin/sudo -u "#$orig_uid" -- "$open_bin" "$app_dest" >/dev/null 2>&1 || true
  else
    "$open_bin" "$app_dest" >/dev/null 2>&1 || true
  fi
}

fail_before_swap() {
  save_status failed || true
  keep_previous=0
  exit 1
}

for _ in $(/usr/bin/seq 1 160); do
  kill -0 "$pid" 2>/dev/null || break
  /bin/sleep 0.25
done
if kill -0 "$pid" 2>/dev/null; then fail_before_swap; fi

plist=/usr/libexec/PlistBuddy
bundle_id=$("$plist" -c 'Print CFBundleIdentifier' "$app_dest/Contents/Info.plist") || fail_before_swap
old_executable=$("$plist" -c 'Print CFBundleExecutable' "$app_dest/Contents/Info.plist") || fail_before_swap
/bin/mkdir -p "$unpacked" || fail_before_swap
case "$pkg_path" in
  *.dmg|*.DMG)
    /bin/mkdir -p "$mnt_dir" || fail_before_swap
    /usr/bin/hdiutil attach -nobrowse -readonly -noverify -mountpoint "$mnt_dir" "$pkg_path" >/dev/null 2>&1 || fail_before_swap
    dmg_mounted=1
    dmg_app=$(/usr/bin/find "$mnt_dir" -maxdepth 2 -name '*.app' -type d -print -quit)
    [ -n "$dmg_app" ] || fail_before_swap
    src_app="$unpacked/$(basename "$dmg_app")"
    /usr/bin/ditto "$dmg_app" "$src_app" || fail_before_swap
    if /usr/bin/hdiutil detach "$mnt_dir" -quiet 2>/dev/null; then
      dmg_mounted=0
    fi
    ;;
  *)
    /usr/bin/ditto -x -k "$pkg_path" "$unpacked" || fail_before_swap
    src_app=$(/usr/bin/find "$unpacked" -maxdepth 2 -name '*.app' -type d -print -quit)
    ;;
esac
[ -n "$src_app" ] || fail_before_swap
/usr/bin/xattr -dr com.apple.quarantine "$src_app" >/dev/null 2>&1 || true
if [ "${QDL_SKIP_CODESIGN_FOR_TEST:-0}" != 1 ]; then
  /usr/bin/codesign --verify --deep --strict "$src_app" >/dev/null 2>&1 || fail_before_swap
fi
[ "$("$plist" -c 'Print CFBundleIdentifier' "$src_app/Contents/Info.plist")" = "$bundle_id" ] || fail_before_swap
executable=$("$plist" -c 'Print CFBundleExecutable' "$src_app/Contents/Info.plist") || fail_before_swap
case "$executable" in ''|.|..|*/*) fail_before_swap ;; esac
[ -f "$src_app/Contents/MacOS/$executable" ] && [ ! -L "$src_app/Contents/MacOS/$executable" ] || fail_before_swap

/bin/mv "$app_dest" "$previous" || fail_before_swap
if /bin/mv "$src_app" "$app_dest"; then
  new_pid=$(launch_bundle_exec "$executable")
  if [ -n "$new_pid" ]; then
    for _ in $(/usr/bin/seq 1 45); do
      kill -0 "$new_pid" 2>/dev/null || break
      if [ "$(/bin/cat "$stage/ready" 2>/dev/null)" = "$new_pid" ]; then
        /bin/sleep 1
        if kill -0 "$new_pid" 2>/dev/null; then
          keep_previous=0
          /bin/rm -rf -- "$previous" "$unpacked" "$pkg_path"
          if [ -n "$cleanup_source" ] && [ -f "$cleanup_source" ] && [ ! -L "$cleanup_source" ]; then
            /bin/rm -f -- "$cleanup_source" 2>/dev/null || true
          fi
          open_bundle_as_user
          exit 0
        fi
        break
      fi
      /bin/sleep 1
    done
    if kill -0 "$new_pid" 2>/dev/null; then
      kill -TERM "$new_pid" 2>/dev/null || true
      for _ in $(/usr/bin/seq 1 20); do
        kill -0 "$new_pid" 2>/dev/null || break
        /bin/sleep 0.25
      done
      if kill -0 "$new_pid" 2>/dev/null; then
        kill -KILL "$new_pid" 2>/dev/null || true
        for _ in $(/usr/bin/seq 1 20); do
          kill -0 "$new_pid" 2>/dev/null || break
          /bin/sleep 0.25
        done
      fi
      if kill -0 "$new_pid" 2>/dev/null; then
        /usr/bin/touch "$stage/keep_stage" 2>/dev/null || true
        exit 1
      fi
    fi
  fi
  if ! /bin/mv "$app_dest" "$stage/failed.app"; then
    /usr/bin/touch "$stage/keep_stage" 2>/dev/null || true
    exit 1
  fi
fi

if ! /bin/mv "$previous" "$app_dest"; then
  /usr/bin/touch "$stage/keep_stage" 2>/dev/null || true
  exit 1
fi
keep_previous=0
save_status restored || true
open_bundle_as_user
exit 1
"##;

#[cfg(any(target_os = "macos", all(test, unix)))]
const MACOS_PRIVILEGED_WRAPPER: &str = r#"
stage=$1; helper=$2; pid=$3; pkg=$4; app=$5; status_file=$6; orig_uid=$7; cleanup=${8:-}
osascript_bin=${QDL_OSASCRIPT_BIN:-/usr/bin/osascript}
open_bin=${QDL_OPEN_BIN:-/usr/bin/open}
cleanup_wrapper() {
  if [ ! -f "$stage/keep_stage" ]; then
    /bin/rm -rf -- "$stage" 2>/dev/null || true
  fi
}
trap cleanup_wrapper EXIT
"$osascript_bin" \
  -e 'on run argv' \
  -e 'set cmd to "/bin/sh " & quoted form of (item 1 of argv) & " " & quoted form of (item 2 of argv) & " " & quoted form of (item 3 of argv) & " " & quoted form of (item 4 of argv) & " " & quoted form of (item 5 of argv) & " " & quoted form of (item 6 of argv) & " " & quoted form of (item 7 of argv) & " " & quoted form of (item 8 of argv)' \
  -e 'do shell script cmd with administrator privileges' \
  -e 'end run' \
  -- "$helper" "$pid" "$pkg" "$stage" "$app" "$status_file" "$orig_uid" "$cleanup" >/dev/null 2>&1
rc=$?
if [ "$rc" -ne 0 ]; then
  if [ ! -f "$status_file" ]; then
    /usr/bin/printf 'failed\n' > "$stage/result" 2>/dev/null &&
      /bin/mv -f "$stage/result" "$status_file" 2>/dev/null || true
  fi
  if ! kill -0 "$pid" 2>/dev/null; then
    status_val=$(/bin/cat "$status_file" 2>/dev/null || true)
    if [ "$status_val" != "restored" ] && [ -d "$app" ]; then
      "$open_bin" "$app" >/dev/null 2>&1 || true
    fi
  fi
  exit "$rc"
fi
exit 0
"#;

#[cfg(target_os = "macos")]
fn spawn_macos_privileged_update(
    pid: u32,
    pkg_path: &std::path::Path,
    stage: &std::path::Path,
    app_dest: &std::path::Path,
    status_file: &std::path::Path,
    cleanup_source: Option<&std::path::Path>,
) -> std::io::Result<()> {
    use std::io::Write;
    use std::os::unix::fs::PermissionsExt;
    let helper = stage.join("elevated_swap.sh");
    {
        let mut f = std::fs::File::create_new(&helper)?;
        f.write_all(MACOS_PRIVILEGED_HELPER.as_bytes())?;
        f.sync_all()?;
        std::fs::set_permissions(&helper, std::fs::Permissions::from_mode(0o700))?;
    }
    let orig_uid = unsafe { libc::geteuid() }.to_string();
    let mut cmd = std::process::Command::new("/bin/sh");
    cmd.arg("-c")
        .arg(MACOS_PRIVILEGED_WRAPPER)
        .arg("qdl-elevated-updater")
        .arg(stage)
        .arg(&helper)
        .arg(pid.to_string())
        .arg(pkg_path)
        .arg(app_dest)
        .arg(status_file)
        .arg(orig_uid)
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
fn install_deb_package(
    path: &std::path::Path,
    verified_manifest_version: &str,
    allow_rollback: bool,
) -> Result<bool> {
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
        .filter(|v| !v.is_empty())
        .ok_or_else(|| Error::new("INVALID_MANIFEST", "更新包版本与当前版本不匹配"))?;
    let decision = validate_linux_package_version(
        &version,
        env!("CARGO_PKG_VERSION"),
        verified_manifest_version,
        allow_rollback,
        LinuxPackageFormat::Deb,
    )?;
    if control("Package").as_deref() != Some(PACKAGE) {
        return Err(Error::new(
            "INVALID_MANIFEST",
            "更新包与系统已安装的软件不一致",
        ));
    }
    let is_downgrade = decision.is_downgrade;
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
        if !succeeded
            && std::path::Path::new("/usr/bin/dpkg").is_file()
            && std::process::Command::new("/usr/bin/pkexec")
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
fn install_rpm_package(
    path: &std::path::Path,
    verified_manifest_version: &str,
    allow_rollback: bool,
) -> Result<bool> {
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
    let decision = validate_linux_package_version(
        &raw_version,
        env!("CARGO_PKG_VERSION"),
        verified_manifest_version,
        allow_rollback,
        LinuxPackageFormat::Rpm,
    )?;
    if query("%{NAME}").as_deref() != Some(PACKAGE) {
        return Err(Error::new(
            "INVALID_MANIFEST",
            "更新包与系统已安装的软件不一致",
        ));
    }
    let is_downgrade = decision.is_downgrade;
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
            command.args(["/usr/bin/dnf", if is_downgrade { "downgrade" } else { "install" }, "-y"]);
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
        if !succeeded
            && std::path::Path::new("/usr/bin/zypper").is_file()
            && std::process::Command::new("/usr/bin/pkexec")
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
                ("macos_privileged_helper", MACOS_PRIVILEGED_HELPER),
                ("macos_privileged_wrapper", MACOS_PRIVILEGED_WRAPPER),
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

    #[test]
    fn windows_install_type_does_not_misclassify_portable_program_files_n01() {
        let std_roots = vec![
            r"C:\Program Files".to_string(),
            r"C:\Program Files (x86)".to_string(),
            r"C:\Users\Alice\AppData\Local\Programs".to_string(),
        ];
        let reg_dirs = vec![r"D:\InstalledApps\QuarkDriveLite".to_string()];

        assert_eq!(
            classify_windows_install_type(
                r"D:\Portable Program Files Backup\夸克网盘极简版.exe",
                &std_roots,
                &reg_dirs
            ),
            "win_portable"
        );
        assert_eq!(
            classify_windows_install_type(
                r"D:\Downloads\夸克网盘极简版.exe",
                &std_roots,
                &reg_dirs
            ),
            "win_portable"
        );
        assert_eq!(
            classify_windows_install_type(
                r"D:\工具[便携]\AppData\Local\Programs\夸克网盘极简版.exe",
                &std_roots,
                &reg_dirs
            ),
            "win_portable"
        );
        assert_eq!(
            classify_windows_install_type(
                r"C:\Program Files\QuarkDriveLite\quark-drive-lite-tauri.exe",
                &std_roots,
                &reg_dirs
            ),
            "win_setup"
        );
        assert_eq!(
            classify_windows_install_type(
                r"C:\Users\Alice\AppData\Local\Programs\QuarkDriveLite\quark-drive-lite-tauri.exe",
                &std_roots,
                &reg_dirs
            ),
            "win_setup"
        );
        assert_eq!(
            classify_windows_install_type(
                r"D:\InstalledApps\QuarkDriveLite\quark-drive-lite-tauri.exe",
                &std_roots,
                &reg_dirs
            ),
            "win_setup"
        );
    }

    #[test]
    fn linux_package_version_allows_authorized_rollback_and_blocks_unauthorized_l04() {
        // Authorized Beta -> Stable rollback (DEB & RPM tilde)
        assert_eq!(
            validate_linux_package_version(
                "1.5.1",
                "1.6.0-beta.1",
                "1.5.1",
                true,
                LinuxPackageFormat::Deb
            )
            .unwrap(),
            LinuxPackageVersionDecision { is_downgrade: true }
        );
        assert_eq!(
            validate_linux_package_version(
                "1.5.1-1",
                "1.6.0~beta.1",
                "1.5.1",
                true,
                LinuxPackageFormat::Rpm
            )
            .unwrap(),
            LinuxPackageVersionDecision { is_downgrade: true }
        );
        // Unauthorized downgrade MUST be rejected
        assert_eq!(
            validate_linux_package_version(
                "1.5.1",
                "1.6.0-beta.1",
                "1.5.1",
                false,
                LinuxPackageFormat::Deb
            )
            .unwrap_err()
            .code,
            "INVALID_MANIFEST"
        );
        // Authorized rollback MUST match the signed manifest target version
        assert_eq!(
            validate_linux_package_version(
                "1.4.0",
                "1.6.0-beta.1",
                "1.5.1",
                true,
                LinuxPackageFormat::Deb
            )
            .unwrap_err()
            .code,
            "INVALID_MANIFEST"
        );
        // Normal upgrades including RPM tilde prereleases
        assert_eq!(
            validate_linux_package_version(
                "1.6.0~beta.1",
                "1.5.1",
                "1.6.0-beta.1",
                false,
                LinuxPackageFormat::Rpm
            )
            .unwrap(),
            LinuxPackageVersionDecision { is_downgrade: false }
        );
        assert_eq!(
            validate_linux_package_version(
                "1.6.0~beta.2",
                "1.6.0-beta.1",
                "1.6.0-beta.2",
                false,
                LinuxPackageFormat::Rpm
            )
            .unwrap(),
            LinuxPackageVersionDecision { is_downgrade: false }
        );
        // Same base version beta -> stable: DEB hyphenated beta requires downgrade flag,
        // while RPM tilde beta (1.6.0~beta.4 < 1.6.0) is a normal upgrade (NOT a downgrade).
        assert_eq!(
            validate_linux_package_version(
                "1.6.0",
                "1.6.0-beta.1",
                "1.6.0",
                false,
                LinuxPackageFormat::Deb
            )
            .unwrap(),
            LinuxPackageVersionDecision { is_downgrade: true }
        );
        assert_eq!(
            validate_linux_package_version(
                "1.6.0",
                "1.6.0-beta.4",
                "1.6.0",
                false,
                LinuxPackageFormat::Rpm
            )
            .unwrap(),
            LinuxPackageVersionDecision { is_downgrade: false }
        );
        assert_eq!(
            validate_linux_package_version(
                "1.6.0",
                "1.6.0~beta.4",
                "1.6.0",
                false,
                LinuxPackageFormat::Rpm
            )
            .unwrap(),
            LinuxPackageVersionDecision { is_downgrade: false }
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_privileged_update_restores_on_early_exit_and_propagates_auth_denial_m01_g08() {
        use std::os::unix::fs::PermissionsExt;

        let make_dummy_app = |dir: &std::path::Path, version: &str, body_script: &str| {
            let app = dir.join("Dummy.app");
            let macos = app.join("Contents").join("MacOS");
            std::fs::create_dir_all(&macos).unwrap();
            let plist = format!(
                r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
  <key>CFBundleIdentifier</key><string>cn.quarkdrive.lite.test</string>
  <key>CFBundleExecutable</key><string>dummy</string>
  <key>CFBundleShortVersionString</key><string>{version}</string>
</dict></plist>"#
            );
            std::fs::write(app.join("Contents").join("Info.plist"), plist).unwrap();
            let bin = macos.join("dummy");
            std::fs::write(&bin, body_script).unwrap();
            std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
            std::fs::write(app.join("Contents").join("version.txt"), version).unwrap();
            app
        };

        // Case 1: Admin authorization denied (osascript exits 1) -> status=failed, old app intact, non-zero exit
        {
            let tmp = tempfile::tempdir().unwrap();
            let app = make_dummy_app(tmp.path(), "1.5.1", "#!/bin/sh\nexit 0\n");
            let stage = tmp.path().join("qdl-update-auth");
            std::fs::create_dir_all(&stage).unwrap();
            let helper = stage.join("elevated_swap.sh");
            std::fs::write(&helper, MACOS_PRIVILEGED_HELPER).unwrap();
            let pkg = stage.join("pkg.zip");
            std::fs::write(&pkg, b"dummy").unwrap();
            let status_file = tmp.path().join("update-result.txt");
            let fake_osascript = tmp.path().join("fake-osascript.sh");
            std::fs::write(&fake_osascript, "#!/bin/sh\nexit 1\n").unwrap();
            std::fs::set_permissions(&fake_osascript, std::fs::Permissions::from_mode(0o755)).unwrap();
            let open_log = tmp.path().join("open.log");
            let fake_open = tmp.path().join("fake-open.sh");
            std::fs::write(
                &fake_open,
                format!("#!/bin/sh\nprintf '%s\\n' \"$1\" >> \"{}\"\n", open_log.display()),
            )
            .unwrap();
            std::fs::set_permissions(&fake_open, std::fs::Permissions::from_mode(0o755)).unwrap();

            let out = std::process::Command::new("/bin/sh")
                .arg("-c")
                .arg(MACOS_PRIVILEGED_WRAPPER)
                .arg("qdl-elevated-updater")
                .arg(&stage)
                .arg(&helper)
                .arg("999999")
                .arg(&pkg)
                .arg(&app)
                .arg(&status_file)
                .arg(unsafe { libc::geteuid() }.to_string())
                .arg("")
                .env("QDL_OSASCRIPT_BIN", &fake_osascript)
                .env("QDL_OPEN_BIN", &fake_open)
                .output()
                .unwrap();

            assert!(!out.status.success(), "denied auth wrapper must exit non-zero");
            assert_eq!(std::fs::read_to_string(&status_file).unwrap().trim(), "failed");
            assert_eq!(
                std::fs::read_to_string(app.join("Contents/version.txt")).unwrap(),
                "1.5.1"
            );
            assert_eq!(
                std::fs::read_to_string(&open_log).unwrap().trim(),
                app.display().to_string(),
                "denied auth wrapper must relaunch exited app once"
            );
            assert!(!stage.exists(), "stage directory should be cleaned on auth denial");
        }

        // Case 2: Privileged helper swaps new app that exits immediately without writing ready ->
        // MUST restore previous.app (1.5.1), write "restored", relaunch once via open, clean unpacked, and exit non-zero!
        {
            let tmp = tempfile::tempdir().unwrap();
            let app = make_dummy_app(tmp.path(), "1.5.1", "#!/bin/sh\nexit 0\n");
            let src_dir = tmp.path().join("src_new");
            std::fs::create_dir_all(&src_dir).unwrap();
            let new_app = make_dummy_app(&src_dir, "1.6.0-beta.1", "#!/bin/sh\nexit 42\n");
            let stage = tmp.path().join("qdl-update-early");
            std::fs::create_dir_all(&stage).unwrap();
            let pkg = stage.join("update.zip");
            let zip_status = std::process::Command::new("/usr/bin/ditto")
                .args(["-c", "-k", "--keepParent"])
                .arg(&new_app)
                .arg(&pkg)
                .status()
                .unwrap();
            assert!(zip_status.success());

            let helper = stage.join("elevated_swap.sh");
            std::fs::write(&helper, MACOS_PRIVILEGED_HELPER).unwrap();
            std::fs::set_permissions(&helper, std::fs::Permissions::from_mode(0o700)).unwrap();
            let status_file = tmp.path().join("update-result.txt");
            let open_log = tmp.path().join("open-rollback.log");
            let fake_open = tmp.path().join("fake-open-rollback.sh");
            std::fs::write(
                &fake_open,
                format!("#!/bin/sh\nprintf '%s\\n' \"$1\" >> \"{}\"\n", open_log.display()),
            )
            .unwrap();
            std::fs::set_permissions(&fake_open, std::fs::Permissions::from_mode(0o755)).unwrap();

            let out = std::process::Command::new("/bin/sh")
                .arg(&helper)
                .arg("999999")
                .arg(&pkg)
                .arg(&stage)
                .arg(&app)
                .arg(&status_file)
                .arg(unsafe { libc::geteuid() }.to_string())
                .arg("")
                .env("QDL_SKIP_CODESIGN_FOR_TEST", "1")
                .env("QDL_OPEN_BIN", &fake_open)
                .output()
                .unwrap();

            assert!(!out.status.success(), "early-exiting replacement must fail and roll back");
            assert_eq!(std::fs::read_to_string(&status_file).unwrap().trim(), "restored");
            assert_eq!(
                std::fs::read_to_string(app.join("Contents/version.txt")).unwrap(),
                "1.5.1",
                "previous.app must be restored intact"
            );
            assert_eq!(
                std::fs::read_to_string(&open_log).unwrap().lines().count(),
                1,
                "rollback must relaunch previous app exactly once via open"
            );
            assert!(!stage.join("unpacked").exists(), "unpacked must be cleaned in cleanup_elevated");
            assert!(!stage.join("failed.app").exists(), "failed.app must be cleaned in cleanup_elevated");
        }
    }
}

