use crate::{HostResult, VERSION};
use std::net::IpAddr;
use std::path::{Path, PathBuf};

pub(crate) struct WebCliOptions {
    pub(crate) bind_override: Option<IpAddr>,
    pub(crate) port_override: Option<u16>,
    pub(crate) profile_override: Option<PathBuf>,
    pub(crate) print_key: bool,
    pub(crate) quiet: bool,
    pub(crate) show_help: bool,
    pub(crate) show_version: bool,
}

pub(crate) fn parse_web_cli() -> HostResult<WebCliOptions> {
    let mut opts = WebCliOptions {
        bind_override: None,
        port_override: None,
        profile_override: None,
        print_key: false,
        quiet: false,
        show_help: false,
        show_version: false,
    };
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "-h" | "--help" => opts.show_help = true,
            "-V" | "--version" => opts.show_version = true,
            "--print-key" => opts.print_key = true,
            "-q" | "--quiet" => opts.quiet = true,
            "-b" | "--bind" => {
                let raw = args
                    .next()
                    .ok_or("参数 --bind 需要指定监听 IP 地址（例如 127.0.0.1 或 0.0.0.0）")?;
                let parsed = raw
                    .trim()
                    .parse::<IpAddr>()
                    .map_err(|_| format!("无效监听地址: {raw}（请输入合法 IPv4/IPv6 地址）"))?;
                opts.bind_override = Some(parsed);
            }
            "-p" | "--port" => {
                let raw = args
                    .next()
                    .ok_or("参数 --port 需要指定端口号（0–65535，0 表示随机空闲端口）")?;
                let parsed = raw
                    .parse::<u16>()
                    .map_err(|_| format!("无效端口号: {raw}（请输入 0–65535 之间的整数）"))?;
                opts.port_override = Some(parsed);
            }
            "--profile" => {
                let raw = args
                    .next()
                    .ok_or("参数 --profile 需要指定绝对路径作为资料目录")?;
                let path = PathBuf::from(raw);
                if !path.is_absolute() {
                    return Err("参数 --profile 必须是绝对路径（例如 /var/lib/quark-drive-lite）".into());
                }
                opts.profile_override = Some(path);
            }
            other if other.starts_with("--bind=") => {
                let raw = other["--bind=".len()..].trim();
                let parsed = raw
                    .parse::<IpAddr>()
                    .map_err(|_| format!("无效监听地址: {raw}（请输入合法 IPv4/IPv6 地址）"))?;
                opts.bind_override = Some(parsed);
            }
            other if other.starts_with("--port=") => {
                let raw = &other["--port=".len()..];
                let parsed = raw
                    .parse::<u16>()
                    .map_err(|_| format!("无效端口号: {raw}（请输入 0–65535 之间的整数）"))?;
                opts.port_override = Some(parsed);
            }
            other if other.starts_with("--profile=") => {
                let path = PathBuf::from(&other["--profile=".len()..]);
                if !path.is_absolute() {
                    return Err("参数 --profile 必须是绝对路径（例如 /var/lib/quark-drive-lite）".into());
                }
                opts.profile_override = Some(path);
            }
            other => {
                return Err(format!(
                    "未知命令行参数: {other}\n提示: 运行 `quark-web --help` 查看全部可用参数与部署教程。"
                )
                .into());
            }
        }
    }
    Ok(opts)
}

pub(crate) fn web_abi_label() -> &'static str {
    #[cfg(all(target_os = "linux", target_env = "musl"))]
    {
        "Linux 静态 musl（零 glibc/GTK 依赖）"
    }
    #[cfg(all(target_os = "linux", not(target_env = "musl")))]
    {
        "Linux glibc"
    }
    #[cfg(not(target_os = "linux"))]
    {
        std::env::consts::OS
    }
}

pub(crate) fn engine_label(kind: &str) -> &'static str {
    match kind {
        "public-stub" => "公开源码适配层（不含高速传输引擎）",
        "open-source" => "开源高速传输引擎（AGPL-3.0-only，支持四态自适应并发、多 IP 优选、慢尾对冲与预签上传）",
        _ => "高速传输引擎（支持分片并发、断点续传与可选快传）",
    }
}

pub(crate) fn print_web_help() {
    println!(
        r#"夸克网盘极简版 · 无桌面 Web 服务端 (quark-web v{VERSION})
平台架构: {os}/{arch} ({abi})

用法:
  quark-web [选项]

常用选项:
  -b, --bind <IP>        指定监听地址（默认 127.0.0.1；Docker/NAS 可设为 0.0.0.0；也可通过 QDL_WEB_BIND 设置）
  -p, --port <PORT>      指定监听端口（默认 8787；设为 0 自动分配空闲端口；也可通过 QDL_WEB_PORT 设置）
      --profile <DIR>    指定独立资料目录的绝对路径（也可通过 QK_PROFILE_DIR 设置）
      --print-key        启动时在终端显式打印访问密钥（默认隐藏以防日志泄露；也可通过 QDL_WEB_PRINT_KEY=1 开启）
  -q, --quiet            精简模式：仅输出地址与密钥文件路径（适合脚本解析）
  -V, --version          显示版本、架构与编译环境信息
  -h, --help             显示本帮助文档与快速部署教程

环境变量:
  QDL_WEB_BIND           监听 IP 地址（默认 127.0.0.1；容器内可设为 0.0.0.0）
  QDL_WEB_PORT           默认监听端口（命令行 --port 优先级更高）
  QDL_WEB_ALLOWED_HOSTS  允许访问的 Host 白名单（逗号分隔，或 * 允许局域网/反代；默认仅 127.0.0.1/localhost）
  QDL_WEB_ACCESS_KEY     自定义访问密钥（16–128 位非空白 ASCII；不设则自动生成 0600 权限 web-access.key）
  QDL_WEB_PRINT_KEY      设为 1/true 时在启动日志打印访问密钥
  QDL_WEB_DOWNLOAD_DIR   默认下载目录绝对路径（优先级高于 XDG_DOWNLOAD_DIR，适合 Docker 挂载 /downloads）
  QK_PROFILE_DIR         独立资料与加密会话目录（默认: $XDG_DATA_HOME/quark-drive-lite-web 或 ~/.local/share/quark-drive-lite-web）

快速上手教程:
  1. 本机直接运行:
       ./quark-web
     随后在浏览器打开提示的 http://127.0.0.1:8787/ 并粘贴 web-access.key 内容登录。

  2. 远程 Linux 服务器 / NAS / 树莓派安全访问（推荐 SSH 端口转发）:
     在服务器运行 ./quark-web，在你的本地电脑终端执行:
       ssh -N -L 8787:127.0.0.1:8787 <用户名>@<服务器IP>
     然后在本机浏览器打开 http://127.0.0.1:8787/ 即可加密访问，无需暴露公网端口。

  3. 后台常驻运行示例（tmux / screen / systemd）:
       nohup ./quark-web --port 8787 --profile /opt/quark-web-data > /tmp/quark-web.log 2>&1 &
     退出时发送 SIGTERM 或按 Ctrl+C，服务会自动暂停全部传输并安全保存断点。

安全边界说明:
  - 服务端强制仅绑定 127.0.0.1 回环地址，并校验 Host/Origin 与 0600 权限访问密钥。
  - 登录凭据采用本地 QCK2 AES-256-GCM 加密存储，切勿将 web-access.key 分享给他人。
  - 更多排障与平台支持矩阵见项目文档: docs/PLATFORM_SUPPORT.md"#,
        os = std::env::consts::OS,
        arch = std::env::consts::ARCH,
        abi = web_abi_label(),
    );
}


pub(crate) struct StartupBannerInfo<'a> {
    pub(crate) addr: std::net::SocketAddr,
    pub(crate) key_path: &'a Path,
    pub(crate) profile: &'a Path,
    pub(crate) download_dir: &'a str,
    pub(crate) engine_kind: &'a str,
    pub(crate) init_ms: u64,
    pub(crate) key: &'a str,
    pub(crate) cli: &'a WebCliOptions,
}

pub(crate) fn print_web_startup_banner(info: &StartupBannerInfo<'_>) {
    let StartupBannerInfo {
        addr,
        key_path,
        profile,
        download_dir,
        engine_kind,
        init_ms,
        key,
        cli,
    } = *info;
    let url = if addr.ip().is_unspecified() {
        format!("http://127.0.0.1:{}/", addr.port())
    } else if addr.is_ipv6() {
        format!("http://[{}]:{}/", addr.ip(), addr.port())
    } else {
        format!("http://{addr}/")
    };
    if cli.quiet {
        println!("URL: {url}");
        println!("KEY_FILE: {}", key_path.display());
        if cli.print_key {
            println!("ACCESS_KEY: {key}");
        }
        return;
    }
    println!("============================================================");
    println!(" 夸克网盘极简版 · 无桌面 Web 服务端 (quark-web v{VERSION})");
    println!("============================================================");
    println!(" 监听地址   : {addr}");
    println!(" 访问地址   : {url}");
    println!(" 密钥文件   : {} (权限 0600)", key_path.display());
    if cli.print_key {
        println!(" 访问密钥   : {key}");
    } else {
        println!(" 获取密钥   : cat \"{}\"", key_path.display());
    }
    println!(" 资料目录   : {}", profile.display());
    println!(" 下载目录   : {download_dir}");
    println!(
        " 运行环境   : {}/{} ({}) · {} · 启动 {}ms",
        std::env::consts::OS,
        std::env::consts::ARCH,
        web_abi_label(),
        engine_label(engine_kind),
        init_ms
    );
    println!("------------------------------------------------------------");
    println!(" 远程访问（SSH 加密转发，在你的本地电脑终端运行）:");
    println!(
        "   ssh -N -L {port}:127.0.0.1:{port} <用户名>@<服务器IP>",
        port = addr.port()
    );
    println!("   随后在本地浏览器打开 {url} 并粘贴访问密钥登录");
    println!(" 常用参数   : --help 查看完整部署教程 | --port / --profile / --print-key");
    println!(" 安全退出   : 按 Ctrl+C 或发送 SIGTERM（自动暂停并保存断点）");
    println!("============================================================");
}
