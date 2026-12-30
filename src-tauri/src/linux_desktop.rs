use crate::{desktop_locale, linux_guide, shell_error};
use gtk::prelude::*;
use quark_core::{Error, Result};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use tauri::Manager;

pub async fn show_item(path: &Path) -> Result<()> {
    let uri = tauri::Url::from_file_path(path)
        .map_err(|_| Error::new("INVALID_ARG", "无法生成本地文件地址"))?;
    let call = async {
        let bus = zbus::Connection::session().await.map_err(shell_error)?;
        bus.call_method(
            Some("org.freedesktop.FileManager1"),
            "/org/freedesktop/FileManager1",
            Some("org.freedesktop.FileManager1"),
            "ShowItems",
            &(vec![uri.as_str()], ""),
        )
        .await
        .map_err(shell_error)?;
        Ok::<(), Error>(())
    };
    tokio::time::timeout(std::time::Duration::from_secs(3), call)
        .await
        .map_err(|_| Error::new("TIMEOUT", "文件管理器响应超时"))??;
    Ok(())
}

pub async fn dialog(app: &tauri::AppHandle, method: &str, params: Value) -> Result<Value> {
    let window = app
        .get_webview_window("main")
        .ok_or_else(|| Error::new("SYSTEM", "主窗口已关闭"))?;
    let method = method.to_string();
    let (send, receive) = tokio::sync::oneshot::channel();
    app.run_on_main_thread(move || {
        gtk::glib::MainContext::default().spawn_local(async move {
            let result = match window.gtk_window() {
                Ok(parent) => show_dialog(&parent, &method, params).await,
                Err(error) => Err(shell_error(error)),
            };
            let _ = send.send(result);
        });
    })
    .map_err(shell_error)?;
    receive.await.map_err(shell_error)?
}

async fn show_dialog(
    parent: &gtk::ApplicationWindow,
    method: &str,
    params: Value,
) -> Result<Value> {
    if method == "dialog.confirm" {
        let (title, message, detail) = desktop_locale::confirmation(&params);
        let dialog = gtk::MessageDialog::new(
            Some(parent),
            gtk::DialogFlags::MODAL | gtk::DialogFlags::DESTROY_WITH_PARENT,
            gtk::MessageType::Question,
            gtk::ButtonsType::OkCancel,
            message,
        );
        dialog.set_title(title);
        dialog.set_secondary_text(Some(detail).filter(|text| !text.is_empty()));
        dialog.set_default_response(gtk::ResponseType::Cancel);
        let response = dialog.run_future().await;
        dialog.close();
        unsafe {
            dialog.destroy();
        }
        return Ok(json!(response == gtk::ResponseType::Ok));
    }

    let (title, action, multiple) = match method {
        "dialog.pickFiles" => (
            desktop_locale::text("pick_files"),
            gtk::FileChooserAction::Open,
            true,
        ),
        "dialog.pickDirs" => (
            desktop_locale::pick_dirs_title(&params),
            gtk::FileChooserAction::SelectFolder,
            true,
        ),
        "dialog.saveDir" => (
            desktop_locale::directory_picker_title(&params),
            gtk::FileChooserAction::SelectFolder,
            false,
        ),
        _ => return Err(Error::new("INVALID_ARG", "未知系统操作")),
    };
    let picker = gtk::FileChooserNative::new(Some(title), Some(parent), action, None, None);
    picker.set_modal(true);
    picker.set_select_multiple(multiple);
    if let Some(path) = params["defaultPath"].as_str().filter(|p| !p.is_empty()) {
        picker.set_current_folder(path);
    }
    let response = picker.run_future().await;
    let paths = if response == gtk::ResponseType::Accept {
        picker.filenames()
    } else {
        Vec::new()
    };
    picker.destroy();
    let paths = paths
        .into_iter()
        .map(|path| {
            path.into_os_string()
                .into_string()
                .map_err(|_| Error::new("INVALID_ARG", "当前文件路径无法以 UTF-8 表示"))
        })
        .collect::<Result<Vec<_>>>()?;
    if multiple {
        Ok(json!(paths))
    } else {
        Ok(json!(paths.first()))
    }
}

pub fn handle_cli_flags_and_exit_if_requested() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    for arg in &args {
        match arg.as_str() {
            "-h" | "--help" => {
                print_linux_cli_help();
                std::process::exit(0);
            }
            "-V" | "--version" => {
                let loader = if std::env::var_os("QDL_COMPAT_LOADER").as_deref()
                    == Some(std::ffi::OsStr::new("1"))
                {
                    "AppImage 隔离兼容运行时"
                } else {
                    "系统原生运行时"
                };
                println!(
                    "Quark Drive Lite v{} (Linux/{} · {})",
                    env!("CARGO_PKG_VERSION"),
                    std::env::consts::ARCH,
                    loader
                );
                std::process::exit(0);
            }
            "--linux-diagnostics" => {
                print_linux_diagnostics();
                std::process::exit(0);
            }
            "--linux-install-desktop" => {
                let persist_x11 = args.iter().any(|a| a == "--linux-x11");
                let persist_sw = args.iter().any(|a| a == "--linux-software-rendering");
                match install_user_desktop_entry(persist_x11, persist_sw) {
                    Ok(path) => {
                        println!(
                            "已创建桌面应用菜单快捷方式：{}\n现在可以在系统开始菜单 / 应用启动器中搜索「夸克网盘极简版」或「Quark Drive Lite」并固定到任务栏。",
                            path.display()
                        );
                        std::process::exit(0);
                    }
                    Err(err) => {
                        eprintln!("创建桌面快捷方式失败：{err}");
                        std::process::exit(1);
                    }
                }
            }
            _ => {}
        }
    }
}

fn read_os_release() -> linux_guide::LinuxOsRelease {
    let raw = std::fs::read_to_string("/etc/os-release")
        .or_else(|_| std::fs::read_to_string("/usr/lib/os-release"))
        .unwrap_or_default();
    linux_guide::parse_os_release(&raw)
}

fn detect_install_kind() -> &'static str {
    if std::env::var_os("FLATPAK_ID").is_some() {
        return "flatpak";
    }
    if std::env::var_os("APPIMAGE").is_some() {
        return "appimage";
    }
    if let Ok(exe) = std::env::current_exe() {
        if exe.starts_with("/nix/store") {
            return "nix";
        }
        if let Some(owner) = crate::updater::linux_package_owner(&exe) {
            return owner;
        }
    }
    "binary"
}

fn detect_has_nvidia() -> bool {
    Path::new("/proc/driver/nvidia/version").exists() || Path::new("/dev/nvidiactl").exists()
}

fn detect_has_fuse2() -> bool {
    let dirs = [
        "/lib/x86_64-linux-gnu",
        "/usr/lib/x86_64-linux-gnu",
        "/lib/aarch64-linux-gnu",
        "/usr/lib/aarch64-linux-gnu",
        "/lib64",
        "/usr/lib64",
        "/usr/lib",
        "/lib",
    ];
    dirs.iter()
        .any(|d| Path::new(d).join("libfuse.so.2").exists())
}

fn detect_has_portal() -> bool {
    [
        "/usr/libexec/xdg-desktop-portal",
        "/usr/lib/xdg-desktop-portal",
        "/usr/lib/xdg-desktop-portal/xdg-desktop-portal",
    ]
    .iter()
    .any(|p| Path::new(p).is_file())
        || std::env::var_os("FLATPAK_ID").is_some()
}

fn detect_input_method() -> String {
    for key in ["GTK_IM_MODULE", "XMODIFIERS", "QT_IM_MODULE"] {
        if let Ok(val) = std::env::var(key) {
            let trimmed = val.trim();
            if !trimmed.is_empty() {
                return trimmed.to_string();
            }
        }
    }
    String::new()
}

fn collect_env_snapshot(display_override: Option<String>) -> linux_guide::LinuxEnvSnapshot {
    let os = read_os_release();
    let wayland = std::env::var("WAYLAND_DISPLAY").unwrap_or_default();
    let x11 = std::env::var("DISPLAY").unwrap_or_default();
    let display = display_override.unwrap_or_else(|| {
        if !wayland.is_empty() {
            "Wayland".to_string()
        } else if !x11.is_empty() {
            "X11".to_string()
        } else {
            "无图形会话".to_string()
        }
    });
    let desktop = std::env::var("XDG_CURRENT_DESKTOP")
        .or_else(|_| std::env::var("DESKTOP_SESSION"))
        .unwrap_or_default();
    linux_guide::LinuxEnvSnapshot {
        distro: os.pretty_name,
        distro_id: os.id,
        distro_family: os.family,
        arch: std::env::consts::ARCH,
        desktop,
        display,
        has_xwayland: !wayland.is_empty() && !x11.is_empty(),
        install_kind: detect_install_kind(),
        compat_loader: std::env::var_os("QDL_COMPAT_LOADER").as_deref()
            == Some(std::ffi::OsStr::new("1")),
        software_rendering: std::env::var_os("WEBKIT_DISABLE_COMPOSITING_MODE").as_deref()
            == Some(std::ffi::OsStr::new("1")),
        has_nvidia: detect_has_nvidia(),
        has_portal: detect_has_portal(),
        has_fuse2: detect_has_fuse2(),
        input_method: detect_input_method(),
    }
}

fn install_user_desktop_entry(persist_x11: bool, persist_sw: bool) -> std::io::Result<PathBuf> {
    let exec_path = if let Some(appimage) = std::env::var_os("APPIMAGE").filter(|v| !v.is_empty()) {
        PathBuf::from(appimage)
    } else {
        std::env::current_exe()?
    };
    let exec_str = exec_path.to_string_lossy().into_owned();
    let mut extra: Vec<&str> = Vec::new();
    let is_appimage = std::env::var_os("APPIMAGE").is_some();
    if is_appimage && !detect_has_fuse2() {
        extra.push("--appimage-extract-and-run");
    }
    if persist_x11 {
        extra.push("--linux-x11");
    }
    if persist_sw {
        extra.push("--linux-software-rendering");
    }

    let data_home = std::env::var_os("XDG_DATA_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/share")))
        .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::NotFound, "未找到用户目录 HOME"))?;
    let apps_dir = data_home.join("applications");
    std::fs::create_dir_all(&apps_dir)?;

    let mut icon_value = "quark-drive-lite-tauri".to_string();
    if let Some(appdir) = std::env::var_os("APPDIR").filter(|v| !v.is_empty()) {
        let src_icon = PathBuf::from(appdir)
            .join("usr/share/icons/hicolor/128x128/apps/quark-drive-lite-tauri.png");
        if src_icon.is_file() {
            let icon_dir = data_home.join("icons/hicolor/128x128/apps");
            if std::fs::create_dir_all(&icon_dir).is_ok() {
                let dst_icon = icon_dir.join("quark-drive-lite-tauri.png");
                if std::fs::copy(&src_icon, &dst_icon).is_ok() {
                    icon_value = dst_icon.to_string_lossy().into_owned();
                }
            }
        }
    }

    let desktop_path = apps_dir.join("quark-drive-lite.desktop");
    let content = linux_guide::render_user_desktop_entry(&exec_str, &extra, &icon_value);
    std::fs::write(&desktop_path, content)?;
    let mut udb = std::process::Command::new("update-desktop-database");
    crate::updater::strip_linux_compat_env(&mut udb);
    let _ = udb.arg(&apps_dir).status();
    Ok(desktop_path)
}

fn print_linux_cli_help() {
    let ver = env!("CARGO_PKG_VERSION");
    let arch = std::env::consts::ARCH;
    let arch_slug = if arch == "aarch64" { "arm64" } else { "x64" };
    println!(
        r#"夸克网盘极简版 · Linux 桌面客户端 (Quark Drive Lite v{ver}, linux/{arch})

用法:
  quark-drive-lite-tauri [选项]
  ./QuarkDriveLite-{ver}-Linux-{arch_slug}.AppImage [选项]

常用命令行选项:
  -h, --help                     显示本帮助说明与 Linux 排障教程
  -V, --version                  显示当前版本、架构与加载模式
      --linux-diagnostics        输出本机发行版、显示后端、NVIDIA/门户/输入法与专属排障建议
      --linux-install-desktop    一键将当前 AppImage / 二进制注册到系统开始菜单快捷方式
      --linux-x11                强制使用 X11 (GDK_BACKEND=x11)，用于排查 Wayland 兼容/输入法/窗口问题
      --linux-software-rendering 强制关闭 WebKit 硬件合成（用于排查 NVIDIA/虚拟机/旧显卡白屏或花屏）

AppImage 额外选项与环境变量:
  --appimage-extract-and-run     系统缺少 FUSE 2 (libfuse.so.2) 时免挂载直接解压运行
  QDL_FORCE_COMPAT_LOADER=1      强制使用 AppImage 内置隔离兼容运行时（含私载 glibc/libstdc++/Mesa）
  QK_PROFILE_DIR=/path/to/dir    指定独立资料与加密会话目录（可用于多实例隔离或自定义存储位置）

典型场景排障速查:
  1. 首次运行白屏 / 闪烁 / NVIDIA + Wayland 异常:
       ./QuarkDriveLite-{ver}-Linux-{arch_slug}.AppImage --linux-software-rendering
     若同时需要持久化到桌面菜单快捷方式:
       ./QuarkDriveLite-{ver}-Linux-{arch_slug}.AppImage --linux-install-desktop --linux-software-rendering

  2. 中文输入法 (Fcitx5 / IBus) 在 Wayland 下无法输入:
       quark-drive-lite-tauri --linux-x11
     或配置环境变量 GTK_IM_MODULE=fcitx（详见 docs/LINUX_GUIDE.md）

  3. 银河麒麟 V10 SP1 / 统信 UOS 20 / Ubuntu 20.04 / Debian 10-11 / Rocky 8-9:
     通用 AppImage 自动切换内置隔离兼容运行时；缺 libfuse2 时附加 --appimage-extract-and-run。

  4. 一条命令智能安装（自动选包 + 校验 SHA-256 + 建菜单图标）:
       bash packaging/linux/install-linux-desktop.sh --doctor

  5. 无桌面 Linux 服务器 / SSH 终端 / NAS / 树莓派:
       tar -xzf QuarkDriveLite-{ver}-Linux-{arch_slug}-Web.tar.gz && ./quark-web --help
       或 Docker Compose: docker compose up -d（详见 docs/DOCKER_AND_NAS.md）

  更多完整发行版教程见 docs/LINUX_GUIDE.md | QQ 交流群: 1054152586"#
    );
}

fn print_linux_diagnostics() {
    let snap = collect_env_snapshot(None);
    let display_env = std::env::var("DISPLAY").unwrap_or_default();
    let wayland_env = std::env::var("WAYLAND_DISPLAY").unwrap_or_default();
    let session = std::env::var("XDG_SESSION_TYPE").unwrap_or_else(|_| "(未设置)".into());
    let appimage = std::env::var("APPIMAGE").unwrap_or_else(|_| "(非 AppImage 启动)".into());
    let profile_env = std::env::var("QK_PROFILE_DIR").unwrap_or_else(|_| "(默认 XDG 数据目录)".into());
    let hints = linux_guide::build_linux_hints(&snap);

    println!("══════════════════════════════════════════════════════════════════════");
    println!("  Quark Drive Lite v{} · Linux 运行环境诊断", env!("CARGO_PKG_VERSION"));
    println!("══════════════════════════════════════════════════════════════════════");
    println!("  系统发行版   : {} [{}]", snap.distro, snap.distro_family);
    println!("  CPU 架构     : {}", snap.arch);
    println!("  桌面环境     : {}", if snap.desktop.is_empty() { "(未设置)" } else { &snap.desktop });
    println!("  安装形态     : {}", snap.install_kind);
    println!("  会话类型     : {session} (WAYLAND={}, X11={})",
        if wayland_env.is_empty() { "-" } else { &wayland_env },
        if display_env.is_empty() { "-" } else { &display_env }
    );
    println!("  AppImage     : {appimage}");
    println!("  加载模式     : {}", if snap.compat_loader { "AppImage 内置隔离兼容运行时 (glibc/Mesa 私有栈)" } else { "宿主机原生运行时" });
    println!("  软件渲染     : {}", if snap.software_rendering { "已开启 (WEBKIT_DISABLE_COMPOSITING_MODE=1)" } else { "关闭（默认硬件加速）" });
    println!("  NVIDIA 检测  : {}", if snap.has_nvidia { "已检测到 NVIDIA 驱动" } else { "未检测到" });
    println!("  桌面门户     : {}", if snap.has_portal { "已安装 xdg-desktop-portal" } else { "未检测到（建议安装以优化文件选择框）" });
    println!("  FUSE 2 支持  : {}", if snap.has_fuse2 { "已安装 libfuse.so.2" } else { "未检测到（AppImage 请加 --appimage-extract-and-run）" });
    println!("  输入法环境   : {}", if snap.input_method.is_empty() { "(未检测到 GTK_IM_MODULE / XMODIFIERS)" } else { &snap.input_method });
    println!("  资料目录配置 : {profile_env}");
    println!("──────────────────────────────────────────────────────────────────────");
    if display_env.is_empty() && wayland_env.is_empty() {
        println!("  [诊断建议] 当前终端未检测到图形显示会话 (DISPLAY / WAYLAND_DISPLAY 均为空)。");
        println!("             如果你在无桌面服务器或 SSH 中，请改用全静态 Web 服务端: ./quark-web");
    } else if hints.is_empty() {
        println!("  [诊断建议] 图形会话与桌面依赖状态良好！完整分发行版指南见 docs/LINUX_GUIDE.md");
    } else {
        for (idx, h) in hints.iter().enumerate() {
            println!("  [建议 {}] {}", idx + 1, h.title);
            println!("           {}", h.detail);
            if let Some(cmd) = &h.command {
                println!("           命令: {cmd}");
            }
        }
    }
    println!("══════════════════════════════════════════════════════════════════════");
}

pub fn print_terminal_startup_hint(profile: &Path, runtime: &Value) {
    if std::env::var_os("QK_SMOKE_REPORT").is_some() {
        return;
    }
    let display = runtime["display"].as_str().unwrap_or("GTK");
    let kind = runtime["installKind"].as_str().unwrap_or("binary");
    let compat = runtime["compatLoader"].as_bool().unwrap_or(false);
    let mode = if compat { "AppImage 隔离兼容模式" } else { "原生模式" };
    eprintln!(
        "[QuarkDriveLite v{}] 已启动 | 安装方式: {kind} | 显示后端: {display} | 运行模式: {mode} | 资料目录: {}",
        env!("CARGO_PKG_VERSION"),
        profile.display()
    );
    eprintln!(
        "[QuarkDriveLite] 排障提示: 白屏/NVIDIA 可加 --linux-software-rendering；Wayland/输入法异常可加 --linux-x11；AppImage 建菜单图标加 --linux-install-desktop；完整指南见 docs/LINUX_GUIDE.md"
    );
}

pub fn configure_rendering() {
    // GTK and WebKit read their rendering environment during initialization.
    for arg in std::env::args_os().skip(1) {
        if arg == "--linux-x11"
            && std::env::var_os("DISPLAY").is_some_and(|value| !value.is_empty())
        {
            std::env::set_var("GDK_BACKEND", "x11");
        } else if arg == "--linux-software-rendering" {
            std::env::set_var("WEBKIT_DISABLE_COMPOSITING_MODE", "1");
        }
    }
}

pub fn runtime_info() -> Value {
    let display = gtk::gdk::Display::default().map(|display| match display.type_().name() {
        "GdkWaylandDisplay" => "Wayland".to_string(),
        "GdkX11Display" => "X11".to_string(),
        _ => "GTK".to_string(),
    });
    let snap = collect_env_snapshot(display);
    linux_guide::snapshot_to_json(&snap)
}
