{
  description = "Quark Drive Lite — Lightweight native Quark Cloud Drive desktop & headless Web client (Tauri 2 + Rust, AGPL-3.0-only)";

  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";
  };

  outputs = { self, nixpkgs }:
    let
      version = (builtins.fromJSON (builtins.readFile ./package.json)).version;
      allSystems = [ "x86_64-linux" "aarch64-linux" "x86_64-darwin" "aarch64-darwin" ];
      linuxSystems = [ "x86_64-linux" "aarch64-linux" ];
      forAllSystems = f: nixpkgs.lib.genAttrs allSystems (system: f system (import nixpkgs { inherit system; }));
    in
    {
      packages = forAllSystems (system: pkgs:
        let
          isLinux = pkgs.stdenv.isLinux;

          quark-web = pkgs.rustPlatform.buildRustPackage {
            pname = "quark-web";
            inherit version;
            src = ./.;
            cargoLock.lockFile = ./Cargo.lock;
            cargoBuildFlags = [ "-p" "quark-web" ];
            cargoTestFlags = [ "-p" "quark-web" ];
            doCheck = false;

            meta = with pkgs.lib; {
              description = "Quark Drive Lite headless Web server (Rust + embedded desktop UI)";
              homepage = "https://github.com/xiaodianshiuwu/QuarkDriveLite";
              license = licenses.agpl3Only;
              mainProgram = "quark-web";
              platforms = platforms.unix;
            };
          };

          quark-drive-lite = pkgs.rustPlatform.buildRustPackage {
            pname = "quark-drive-lite";
            inherit version;
            src = ./.;
            cargoLock.lockFile = ./Cargo.lock;
            cargoBuildFlags = [ "--manifest-path" "src-tauri/Cargo.toml" ];
            doCheck = false;

            nativeBuildInputs = with pkgs; [
              pkg-config
              wrapGAppsHook3
            ];

            buildInputs = with pkgs; [
              atk
              cairo
              gdk-pixbuf
              glib
              glib-networking
              gtk3
              libsoup_3
              openssl
              pango
              webkitgtk_4_1
              gst_all_1.gstreamer
              gst_all_1.gst-plugins-base
              gst_all_1.gst-plugins-good
              gst_all_1.gst-libav
            ];

            postInstall = ''
              ln -s quark-drive-lite-tauri "$out/bin/quark-drive-lite"
              install -Dm644 LICENSE "$out/share/licenses/quark-drive-lite/LICENSE"
              install -Dm644 src-tauri/icons/32x32.png "$out/share/icons/hicolor/32x32/apps/quark-drive-lite-tauri.png"
              install -Dm644 src-tauri/icons/128x128.png "$out/share/icons/hicolor/128x128/apps/quark-drive-lite-tauri.png"
              install -Dm644 src-tauri/icons/128x128@2x.png "$out/share/icons/hicolor/256x256@2/apps/quark-drive-lite-tauri.png"
              install -Dm644 packaging/linux/cn.quarkdrive.lite.tauri.metainfo.xml \
                "$out/share/metainfo/cn.quarkdrive.lite.tauri.metainfo.xml"
              mkdir -p "$out/share/applications"
              cat > "$out/share/applications/quark-drive-lite.desktop" <<'DESKTOP'
              [Desktop Entry]
              Name=Quark Drive Lite
              Name[zh_CN]=夸克网盘极简版
              Comment=Lightweight native Quark Cloud Drive client
              Comment[zh_CN]=夸克网盘极简客户端
              Exec=quark-drive-lite-tauri %U
              Icon=quark-drive-lite-tauri
              Terminal=false
              Type=Application
              Categories=Utility;Network;FileTransfer;
              StartupWMClass=quark-drive-lite-tauri
              DESKTOP
            '';

            meta = with pkgs.lib; {
              description = "Lightweight native Quark Cloud Drive desktop client (Tauri 2 + Rust)";
              homepage = "https://github.com/xiaodianshiuwu/QuarkDriveLite";
              license = licenses.agpl3Only;
              mainProgram = "quark-drive-lite-tauri";
              platforms = platforms.linux;
            };
          };
        in
        {
          inherit quark-web;
          default = if isLinux then quark-drive-lite else quark-web;
        }
        // nixpkgs.lib.optionalAttrs isLinux {
          inherit quark-drive-lite;
        }
      );

      nixosModules.quark-web = { config, lib, pkgs, ... }:
        let
          cfg = config.services.quark-drive-lite-web;
        in
        {
          options.services.quark-drive-lite-web = {
            enable = lib.mkEnableOption "Quark Drive Lite headless Web service (quark-web)";

            package = lib.mkOption {
              type = lib.types.package;
              default = self.packages.${pkgs.stdenv.hostPlatform.system}.quark-web;
              description = "The quark-web package to run.";
            };

            bind = lib.mkOption {
              type = lib.types.str;
              default = "127.0.0.1";
              example = "0.0.0.0";
              description = "IP address to bind quark-web to.";
            };

            port = lib.mkOption {
              type = lib.types.port;
              default = 8787;
              description = "TCP port to listen on.";
            };

            allowedHosts = lib.mkOption {
              type = lib.types.listOf lib.types.str;
              default = [ ];
              example = [ "nas.local" "quark.example.com" ];
              description = "Optional Host allowlist for reverse proxy / LAN access.";
            };

            dataDir = lib.mkOption {
              type = lib.types.path;
              default = "/var/lib/quark-drive-lite-web";
              description = "Persistent encrypted profile directory (enforced 0700).";
            };

            downloadDir = lib.mkOption {
              type = lib.types.path;
              default = "/var/lib/quark-drive-lite-web/downloads";
              description = "Default download directory for completed cloud transfers.";
            };

            environmentFile = lib.mkOption {
              type = lib.types.nullOr lib.types.path;
              default = null;
              example = "/run/secrets/quark-web.env";
              description = "Optional EnvironmentFile containing QDL_WEB_ACCESS_KEY or proxy overrides.";
            };

            openFirewall = lib.mkOption {
              type = lib.types.bool;
              default = false;
              description = "Whether to open the configured TCP port in the NixOS firewall.";
            };
          };

          config = lib.mkIf cfg.enable {
            networking.firewall.allowedTCPPorts = lib.mkIf cfg.openFirewall [ cfg.port ];

            users.users.quark-web = {
              isSystemUser = true;
              group = "quark-web";
              home = cfg.dataDir;
            };
            users.groups.quark-web = { };

            systemd.tmpfiles.rules = [
              "d '${cfg.dataDir}' 0700 quark-web quark-web -"
              "d '${cfg.downloadDir}' 0750 quark-web quark-web -"
            ];

            systemd.services.quark-drive-lite-web = {
              description = "Quark Drive Lite Headless Web Server";
              after = [ "network-online.target" ];
              wants = [ "network-online.target" ];
              wantedBy = [ "multi-user.target" ];
              environment = {
                QDL_WEB_BIND = cfg.bind;
                QDL_WEB_PORT = toString cfg.port;
                QK_PROFILE_DIR = toString cfg.dataDir;
                QDL_WEB_DOWNLOAD_DIR = toString cfg.downloadDir;
              } // lib.optionalAttrs (cfg.allowedHosts != [ ]) {
                QDL_WEB_ALLOWED_HOSTS = lib.concatStringsSep "," cfg.allowedHosts;
              };
              serviceConfig = {
                User = "quark-web";
                Group = "quark-web";
                ExecStart = "${lib.getExe cfg.package}";
                Restart = "on-failure";
                RestartSec = "5s";
                TimeoutStopSec = "20s";
                NoNewPrivileges = true;
                PrivateTmp = true;
                ProtectSystem = "strict";
                ProtectHome = true;
                ReadWritePaths = [ cfg.dataDir cfg.downloadDir ];
                UMask = "0077";
              } // lib.optionalAttrs (cfg.environmentFile != null) {
                EnvironmentFile = cfg.environmentFile;
              };
            };
          };
        };

      devShells = forAllSystems (system: pkgs: {
        default = pkgs.mkShell {
          packages = with pkgs; [
            cargo
            rustc
            rustfmt
            clippy
            nodejs_24
            pkg-config
          ] ++ pkgs.lib.optionals pkgs.stdenv.isLinux [
            gtk3
            webkitgtk_4_1
            libsoup_3
            glib-networking
          ];
        };
      });
    };
}
