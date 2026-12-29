#![cfg_attr(not(target_os = "linux"), allow(dead_code))]

use serde_json::{json, Value};

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct LinuxOsRelease {
    pub(crate) pretty_name: String,
    pub(crate) id: String,
    pub(crate) id_like: String,
    pub(crate) family: &'static str,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct LinuxEnvSnapshot {
    pub(crate) distro: String,
    pub(crate) distro_id: String,
    pub(crate) distro_family: &'static str,
    pub(crate) arch: &'static str,
    pub(crate) desktop: String,
    pub(crate) display: String,
    pub(crate) has_xwayland: bool,
    pub(crate) install_kind: &'static str,
    pub(crate) compat_loader: bool,
    pub(crate) software_rendering: bool,
    pub(crate) has_nvidia: bool,
    pub(crate) has_portal: bool,
    pub(crate) has_fuse2: bool,
    pub(crate) input_method: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct LinuxGuideHint {
    pub(crate) level: &'static str,
    pub(crate) title: String,
    pub(crate) detail: String,
    pub(crate) command: Option<String>,
}

/// Parse `/etc/os-release` content into normalized distro metadata and family classification.
pub(crate) fn parse_os_release(raw: &str) -> LinuxOsRelease {
    let mut pretty = String::new();
    let mut id = String::new();
    let mut id_like = String::new();
    for line in raw.lines() {
        let trimmed = line.trim();
        if let Some(v) = trimmed.strip_prefix("PRETTY_NAME=") {
            pretty = v.trim_matches(['"', '\'']).to_string();
        } else if let Some(v) = trimmed.strip_prefix("ID=") {
            id = v.trim_matches(['"', '\'']).to_ascii_lowercase();
        } else if let Some(v) = trimmed.strip_prefix("ID_LIKE=") {
            id_like = v.trim_matches(['"', '\'']).to_ascii_lowercase();
        }
    }
    if pretty.is_empty() {
        pretty = if id.is_empty() {
            "未知 Linux 发行版".to_string()
        } else {
            id.clone()
        };
    }
    let family = classify_distro_family(&id, &id_like, &pretty);
    LinuxOsRelease {
        pretty_name: pretty,
        id,
        id_like,
        family,
    }
}

pub(crate) fn classify_distro_family(id: &str, id_like: &str, pretty: &str) -> &'static str {
    let id_l = id.to_ascii_lowercase();
    let like_l = id_like.to_ascii_lowercase();
    let pretty_l = pretty.to_ascii_lowercase();
    let tokens = format!(" {id_l} {like_l} ");

    if id_l == "kylin"
        || id_l == "openkylin"
        || id_l == "uos"
        || id_l == "deepin"
        || pretty_l.contains("kylin")
        || pretty_l.contains("麒麟")
        || pretty_l.contains("uos")
        || pretty_l.contains("统信")
        || pretty_l.contains("deepin")
    {
        return "kylin_uos";
    }
    if id_l == "steamos" || id_l == "bazzite" || pretty_l.contains("steamos") {
        return "steamos";
    }
    if id_l == "nixos" {
        return "nixos";
    }
    if id_l == "alpine" {
        return "alpine";
    }
    if id_l == "arch"
        || id_l == "manjaro"
        || id_l == "endeavouros"
        || id_l == "cachyos"
        || id_l == "garuda"
        || tokens.contains(" arch ")
    {
        return "arch";
    }
    if id_l.starts_with("opensuse") || id_l == "sles" || tokens.contains(" suse ") {
        return "opensuse";
    }
    if id_l == "fedora"
        || id_l == "rhel"
        || id_l == "rocky"
        || id_l == "almalinux"
        || id_l == "centos"
        || id_l == "nobara"
        || tokens.contains(" fedora ")
        || tokens.contains(" rhel ")
    {
        return "fedora_rhel";
    }
    if id_l == "ubuntu"
        || id_l == "debian"
        || id_l == "linuxmint"
        || id_l == "pop"
        || id_l == "zorin"
        || id_l == "elementary"
        || id_l == "kali"
        || tokens.contains(" debian ")
        || tokens.contains(" ubuntu ")
    {
        return "debian_ubuntu";
    }
    "other"
}

fn portal_install_command(family: &str, desktop: &str) -> &'static str {
    let de = desktop.to_ascii_lowercase();
    let is_kde = de.contains("kde") || de.contains("plasma");
    let is_hypr = de.contains("hyprland");
    match family {
        "arch" => {
            if is_hypr {
                "sudo pacman -S --needed xdg-desktop-portal-hyprland xdg-desktop-portal-gtk"
            } else if is_kde {
                "sudo pacman -S --needed xdg-desktop-portal-kde"
            } else {
                "sudo pacman -S --needed xdg-desktop-portal xdg-desktop-portal-gtk"
            }
        }
        "fedora_rhel" => {
            if is_kde {
                "sudo dnf install -y xdg-desktop-portal-kde"
            } else {
                "sudo dnf install -y xdg-desktop-portal xdg-desktop-portal-gtk"
            }
        }
        "opensuse" => {
            if is_kde {
                "sudo zypper install -y xdg-desktop-portal-kde"
            } else {
                "sudo zypper install -y xdg-desktop-portal xdg-desktop-portal-gtk"
            }
        }
        "debian_ubuntu" | "kylin_uos" => {
            if is_kde {
                "sudo apt install -y xdg-desktop-portal-kde"
            } else {
                "sudo apt install -y xdg-desktop-portal xdg-desktop-portal-gtk"
            }
        }
        _ => "xdg-desktop-portal (请使用系统包管理器安装对应桌面环境的 portal 后端)",
    }
}

/// Generate actionable, distro-aware Linux hints based on real runtime diagnostics.
pub(crate) fn build_linux_hints(snap: &LinuxEnvSnapshot) -> Vec<LinuxGuideHint> {
    let mut hints = Vec::new();
    let exe_hint = if snap.install_kind == "appimage" {
        "./QuarkDriveLite.AppImage"
    } else {
        "quark-drive-lite-tauri"
    };

    if snap.has_nvidia && snap.display == "Wayland" && !snap.software_rendering {
        hints.push(LinuxGuideHint {
            level: "warn",
            title: "检测到 NVIDIA 显卡 + Wayland 会话".into(),
            detail: "部分 NVIDIA 专有驱动在 WebKitGTK Wayland 下可能出现白屏、闪烁或视频黑屏；如遇异常请使用兼容软件渲染启动。".into(),
            command: Some(format!("{exe_hint} --linux-software-rendering")),
        });
    }

    if !snap.has_portal && snap.install_kind != "flatpak" {
        hints.push(LinuxGuideHint {
            level: "info",
            title: "未检测到 xdg-desktop-portal 桌面门户".into(),
            detail: "安装对应桌面环境的 portal 后，可获得更佳的原生文件选择框、下载目录授权与系统主题联动体验。".into(),
            command: Some(portal_install_command(snap.distro_family, &snap.desktop).into()),
        });
    }

    if snap.install_kind == "appimage" {
        if !snap.has_fuse2 {
            hints.push(LinuxGuideHint {
                level: "warn",
                title: "系统缺少 FUSE 2 (libfuse.so.2)".into(),
                detail: "AppImage 仍可通过内置解压模式直接运行，无需安装系统库；一键写入开始菜单快捷方式会自动附加该参数。".into(),
                command: Some(format!("{exe_hint} --appimage-extract-and-run --linux-install-desktop")),
            });
        } else {
            hints.push(LinuxGuideHint {
                level: "info",
                title: "一键将 AppImage 添加到系统应用菜单".into(),
                detail: "执行下方命令即可自动在 ~/.local/share/applications/ 生成快捷方式，方便从启动器打开并固定到任务栏。".into(),
                command: Some(format!("{exe_hint} --linux-install-desktop")),
            });
        }
    }

    if snap.install_kind == "aur" {
        hints.push(LinuxGuideHint {
            level: "info",
            title: "Arch Linux (AUR) 推荐通过包管理器升级".into(),
            detail: "如需应用内 MP4/H.264 视频预览解码支持，请确认已安装可选依赖 gst-plugins-good 与 gst-libav。".into(),
            command: Some("yay -Syu quark-drive-lite-bin && sudo pacman -S --needed gst-plugins-good gst-libav".into()),
        });
    }

    if snap.display == "Wayland" && snap.input_method.is_empty() {
        hints.push(LinuxGuideHint {
            level: "info",
            title: "Wayland 中文输入法小提示".into(),
            detail: "如在搜索框或重命名中无法呼出 Fcitx5 / IBus 中文输入法，可尝试附加 --linux-x11 启动或在系统环境中配置 GTK_IM_MODULE=fcitx。".into(),
            command: Some(format!("{exe_hint} --linux-x11")),
        });
    }

    if snap.compat_loader {
        hints.push(LinuxGuideHint {
            level: "info",
            title: "当前正运行于 AppImage 内置隔离兼容模式".into(),
            detail: "已自动启用内置 glibc / libstdc++ / Mesa 软件渲染私有栈，兼容旧版与国产 Linux 桌面环境。".into(),
            command: Some(format!("{exe_hint} --qdl-compat-info")),
        });
    }

    hints
}

pub(crate) fn snapshot_to_json(snap: &LinuxEnvSnapshot) -> Value {
    let hints: Vec<Value> = build_linux_hints(snap)
        .into_iter()
        .map(|h| {
            json!({
                "level": h.level,
                "title": h.title,
                "detail": h.detail,
                "command": h.command,
            })
        })
        .collect();
    json!({
        "distro": snap.distro,
        "distroId": snap.distro_id,
        "distroFamily": snap.distro_family,
        "arch": snap.arch,
        "desktop": (!snap.desktop.is_empty()).then_some(snap.desktop.as_str()),
        "display": snap.display,
        "hasXwayland": snap.has_xwayland,
        "installKind": snap.install_kind,
        "compatLoader": snap.compat_loader,
        "softwareRendering": snap.software_rendering,
        "hasNvidia": snap.has_nvidia,
        "hasPortal": snap.has_portal,
        "hasFuse2": snap.has_fuse2,
        "inputMethod": (!snap.input_method.is_empty()).then_some(snap.input_method.as_str()),
        "hints": hints,
    })
}

/// Escape an executable path for the `Exec=` field of a Freedesktop `.desktop` file.
pub(crate) fn escape_desktop_exec_arg(raw: &str) -> String {
    let needs_quotes = raw.chars().any(|c| {
        c.is_whitespace()
            || matches!(
                c,
                '"' | '\'' | '\\' | '$' | '`' | '>' | '<' | '~' | '|' | '&' | ';' | '*' | '?' | '#' | '(' | ')'
            )
    });
    if !needs_quotes {
        return raw.replace('%', "%%");
    }
    let mut out = String::with_capacity(raw.len() + 4);
    out.push('"');
    for ch in raw.chars() {
        match ch {
            '"' | '`' | '$' | '\\' => {
                out.push('\\');
                out.push(ch);
            }
            '%' => out.push_str("%%"),
            _ => out.push(ch),
        }
    }
    out.push('"');
    out
}

/// Render a standard Freedesktop `.desktop` entry pointing to the given AppImage or binary.
pub(crate) fn render_user_desktop_entry(
    exec_path: &str,
    extra_args: &[&str],
    icon_value: &str,
) -> String {
    let mut exec_parts = vec![escape_desktop_exec_arg(exec_path)];
    for arg in extra_args {
        exec_parts.push(escape_desktop_exec_arg(arg));
    }
    exec_parts.push("%U".to_string());
    let exec_line = exec_parts.join(" ");
    format!(
        "[Desktop Entry]\n\
         Name=Quark Drive Lite\n\
         Name[zh_CN]=夸克网盘极简版\n\
         Comment=Lightweight native Quark Cloud Drive client\n\
         Comment[zh_CN]=夸克网盘极简客户端\n\
         Exec={exec_line}\n\
         Icon={icon_value}\n\
         Terminal=false\n\
         Type=Application\n\
         Categories=Utility;Network;FileTransfer;\n\
         StartupWMClass=quark-drive-lite-tauri\n"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_os_release_classifies_all_major_linux_families() {
        let cases = [
            ("PRETTY_NAME=\"Ubuntu 24.04.1 LTS\"\nID=ubuntu\nID_LIKE=debian\n", "debian_ubuntu"),
            ("PRETTY_NAME=\"Linux Mint 22\"\nID=linuxmint\nID_LIKE=\"ubuntu debian\"\n", "debian_ubuntu"),
            ("PRETTY_NAME=\"Fedora Linux 41 (Workstation Edition)\"\nID=fedora\n", "fedora_rhel"),
            ("PRETTY_NAME=\"Rocky Linux 9.4 (Blue Onyx)\"\nID=\"rocky\"\nID_LIKE=\"rhel centos fedora\"\n", "fedora_rhel"),
            ("PRETTY_NAME=\"Arch Linux\"\nID=arch\n", "arch"),
            ("PRETTY_NAME=\"CachyOS Linux\"\nID=cachyos\nID_LIKE=arch\n", "arch"),
            ("PRETTY_NAME=\"openSUSE Tumbleweed\"\nID=\"opensuse-tumbleweed\"\nID_LIKE=\"opensuse suse\"\n", "opensuse"),
            ("PRETTY_NAME=\"Kylin Linux Desktop V10 (SP1)\"\nID=kylin\nID_LIKE=debian\n", "kylin_uos"),
            ("PRETTY_NAME=\"UnionTech OS Desktop 20\"\nID=uos\nID_LIKE=debian\n", "kylin_uos"),
            ("PRETTY_NAME=\"Deepin 23\"\nID=deepin\n", "kylin_uos"),
            ("PRETTY_NAME=\"NixOS 25.05\"\nID=nixos\n", "nixos"),
            ("PRETTY_NAME=\"SteamOS\"\nID=steamos\nID_LIKE=arch\n", "steamos"),
            ("PRETTY_NAME=\"Alpine Linux v3.21\"\nID=alpine\n", "alpine"),
        ];
        for (raw, expected) in cases {
            let parsed = parse_os_release(raw);
            assert_eq!(parsed.family, expected, "os-release failed for: {raw}");
        }
    }

    #[test]
    fn build_linux_hints_surfaces_nvidia_wayland_fuse2_portal_and_aur_guidance() {
        let snap = LinuxEnvSnapshot {
            distro: "Arch Linux".into(),
            distro_id: "arch".into(),
            distro_family: "arch",
            arch: "x86_64",
            desktop: "Hyprland".into(),
            display: "Wayland".into(),
            has_xwayland: true,
            install_kind: "appimage",
            compat_loader: false,
            software_rendering: false,
            has_nvidia: true,
            has_portal: false,
            has_fuse2: false,
            input_method: String::new(),
        };
        let hints = build_linux_hints(&snap);
        assert!(hints.iter().any(|h| h.title.contains("NVIDIA")));
        assert!(hints.iter().any(|h| h.command.as_deref().is_some_and(|c| c.contains("xdg-desktop-portal-hyprland"))));
        assert!(hints.iter().any(|h| h.command.as_deref().is_some_and(|c| c.contains("--appimage-extract-and-run"))));
        assert!(hints.iter().any(|h| h.title.contains("输入法")));

        let aur_snap = LinuxEnvSnapshot {
            install_kind: "aur",
            has_portal: true,
            has_fuse2: true,
            has_nvidia: false,
            input_method: "fcitx".into(),
            ..snap
        };
        let aur_hints = build_linux_hints(&aur_snap);
        assert!(aur_hints.iter().any(|h| h.command.as_deref().is_some_and(|c| c.contains("gst-plugins-good"))));
        assert!(!aur_hints.iter().any(|h| h.title.contains("NVIDIA")));
        assert!(!aur_hints.iter().any(|h| h.title.contains("输入法")));
    }

    #[test]
    fn render_user_desktop_entry_escapes_spaces_and_preserves_flags() {
        let entry = render_user_desktop_entry(
            "/home/user/我的 应用/QuarkDriveLite.AppImage",
            &["--appimage-extract-and-run", "--linux-software-rendering"],
            "quark-drive-lite-tauri",
        );
        assert!(entry.contains("Exec=\"/home/user/我的 应用/QuarkDriveLite.AppImage\" --appimage-extract-and-run --linux-software-rendering %U"));
        assert!(entry.contains("Name[zh_CN]=夸克网盘极简版"));
        assert!(entry.contains("StartupWMClass=quark-drive-lite-tauri"));
    }
}
