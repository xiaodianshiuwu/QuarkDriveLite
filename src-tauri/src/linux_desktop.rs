use crate::{desktop_locale, shell_error};
use gtk::prelude::*;
use quark_core::{Error, Result};
use serde_json::{json, Value};
use std::path::Path;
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
    for arg in std::env::args().skip(1) {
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
            _ => {}
        }
    }
}

fn read_os_pretty_name() -> String {
    std::fs::read_to_string("/etc/os-release")
        .or_else(|_| std::fs::read_to_string("/usr/lib/os-release"))
        .ok()
        .and_then(|info| {
            info.lines()
                .find_map(|line| line.strip_prefix("PRETTY_NAME="))
                .map(|name| name.trim_matches(['"', '\'']).to_string())
        })
        .unwrap_or_else(|| "未知 Linux 发行版".to_string())
}

fn print_linux_cli_help() {
    let ver = env!("CARGO_PKG_VERSION");
    let arch = std::env::consts::ARCH;
    println!(
        r#"夸克网盘极简版 · Linux 桌面客户端 (Quark Drive Lite v{ver}, linux/{arch})

用法:
  quark-drive-lite-tauri [选项]
  ./QuarkDriveLite-{ver}-Linux-x64.AppImage [选项]

常用命令行选项:
  -h, --help                     显示本帮助说明与 Linux 排障教程
  -V, --version                  显示当前版本、架构与加载模式
      --linux-diagnostics        输出本机发行版、显示后端、AppImage 兼容模式与排障建议后退出
      --linux-x11                强制使用 X11 (GDK_BACKEND=x11)，用于排查 Wayland 兼容/输入法/窗口问题
      --linux-software-rendering 强制关闭 WebKit 硬件合成（用于排查 NVIDIA/虚拟机/旧显卡白屏或花屏）

AppImage 额外选项与环境变量:
  --appimage-extract-and-run     系统缺少 FUSE 2 (libfuse.so.2) 时免挂载直接解压运行
  QDL_FORCE_COMPAT_LOADER=1      强制使用 AppImage 内置隔离兼容运行时（含私载 glibc/libstdc++/Mesa）
  QK_PROFILE_DIR=/path/to/dir    指定独立资料与加密会话目录（可用于多实例隔离或自定义存储位置）

典型场景排障教程:
  1. 首次运行无界面 / 白屏 / 显卡驱动异常:
       ./QuarkDriveLite-{ver}-Linux-x64.AppImage --linux-software-rendering
     若在 Wayland 桌面下窗口拖动或输入法异常，可同时追加 --linux-x11:
       ./QuarkDriveLite-{ver}-Linux-x64.AppImage --linux-x11 --linux-software-rendering

  2. 银河麒麟 V10 SP1 / 统信 UOS 20 / Ubuntu 20.04 / Debian 10-11 / Rocky 8-9:
     通用 AppImage 会自动检测宿主机 glibc/libstdc++ 并无感切换至内置隔离兼容运行时；
     如系统未安装 libfuse2，请加上 --appimage-extract-and-run。

  3. 无桌面 Linux 服务器 / SSH 终端 / NAS / 树莓派:
     桌面客户端需要 X11 或 Wayland 图形会话；无头服务器请改用同版本全静态 musl Web 版:
       tar -xzf QuarkDriveLite-{ver}-Linux-x64-Web.tar.gz && ./quark-web --help

  4. 查看完整平台兼容矩阵与社区反馈:
     文档: docs/PLATFORM_SUPPORT.md | QQ 交流群: 1054152586"#
    );
}

fn print_linux_diagnostics() {
    let distro = read_os_pretty_name();
    let display = std::env::var("DISPLAY").unwrap_or_default();
    let wayland = std::env::var("WAYLAND_DISPLAY").unwrap_or_default();
    let session = std::env::var("XDG_SESSION_TYPE").unwrap_or_else(|_| "(未设置)".into());
    let compat = std::env::var("QDL_COMPAT_LOADER").as_deref() == Ok("1");
    let appimage = std::env::var("APPIMAGE").unwrap_or_else(|_| "(非 AppImage 启动)".into());
    let sw = std::env::var("WEBKIT_DISABLE_COMPOSITING_MODE").as_deref() == Ok("1");
    let profile_env = std::env::var("QK_PROFILE_DIR").unwrap_or_else(|_| "(默认 XDG 数据目录)".into());
    println!("══════════════════════════════════════════════════════════════════════");
    println!("  Quark Drive Lite v{} · Linux 运行环境诊断", env!("CARGO_PKG_VERSION"));
    println!("══════════════════════════════════════════════════════════════════════");
    println!("  系统发行版   : {distro}");
    println!("  CPU 架构     : {}", std::env::consts::ARCH);
    println!("  会话类型     : {session}");
    println!("  WAYLAND      : {}", if wayland.is_empty() { "(未设置)" } else { &wayland });
    println!("  X11 DISPLAY  : {}", if display.is_empty() { "(未设置)" } else { &display });
    println!("  AppImage     : {appimage}");
    println!("  加载模式     : {}", if compat { "AppImage 内置隔离兼容运行时 (glibc/Mesa 私有栈)" } else { "宿主机原生运行时" });
    println!("  软件渲染     : {}", if sw { "已开启 (WEBKIT_DISABLE_COMPOSITING_MODE=1)" } else { "关闭（默认硬件加速）" });
    println!("  资料目录配置 : {profile_env}");
    println!("──────────────────────────────────────────────────────────────────────");
    if display.is_empty() && wayland.is_empty() {
        println!("  [诊断建议] 当前终端未检测到图形显示会话 (DISPLAY / WAYLAND_DISPLAY 均为空)。");
        println!("             如果你在无桌面服务器或 SSH 中，请改用全静态 Web 服务端: ./quark-web");
    } else if !wayland.is_empty() && !display.is_empty() {
        println!("  [诊断建议] 图形会话就绪（Wayland + XWayland）。如遇输入法或窗口异常可加 --linux-x11。");
    } else {
        println!("  [诊断建议] 图形会话就绪。如遇白屏或 GPU 兼容异常可加 --linux-software-rendering。");
    }
    println!("══════════════════════════════════════════════════════════════════════");
}

pub fn print_terminal_startup_hint(profile: &Path, runtime: &Value) {
    if std::env::var_os("QK_SMOKE_REPORT").is_some() {
        return;
    }
    let display = runtime["display"].as_str().unwrap_or("GTK");
    let compat = std::env::var("QDL_COMPAT_LOADER").as_deref() == Ok("1");
    let mode = if compat { "AppImage 隔离兼容模式" } else { "原生模式" };
    eprintln!(
        "[QuarkDriveLite v{}] 已启动 | 显示后端: {display} | 运行模式: {mode} | 资料目录: {}",
        env!("CARGO_PKG_VERSION"),
        profile.display()
    );
    eprintln!(
        "[QuarkDriveLite] 排障提示: 如遇白屏/渲染或 Wayland 异常，可加 --linux-software-rendering 或 --linux-x11；查看全部参数与教程请加 --help"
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
    let distro = Some(read_os_pretty_name());
    let display = gtk::gdk::Display::default().map(|display| match display.type_().name() {
        "GdkWaylandDisplay" => "Wayland",
        "GdkX11Display" => "X11",
        _ => "GTK",
    });
    json!({
        "distro": distro,
        "display": display,
        "softwareRendering": std::env::var_os("WEBKIT_DISABLE_COMPOSITING_MODE").as_deref() == Some(std::ffi::OsStr::new("1")),
    })
}
