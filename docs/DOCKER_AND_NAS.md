# Docker、NAS、反向代理与裸机 Linux 部署指南

本文档面向使用 **Quark Drive Lite 无桌面 Web 服务端（`quark-web`）** 在 Docker、主流 NAS（群晖、威联通、飞牛 fnOS、Unraid、绿联、极空间、CasaOS、1Panel）、Podman / Rootless Docker、HTTPS 反向代理及裸机 Linux / VPS / 树莓派上部署的用户。

- 官方多架构容器镜像：`ghcr.io/xiaodianshiuwu/quarkdrivelite`（原生支持 `linux/amd64` 与 `linux/arm64`，基于 `alpine:3.21` + 全静态 `musl` `quark-web`，零 glibc / GTK 依赖）
- 仓库内即用模板：
  - Docker Compose：[`docker-compose.yml`](../docker-compose.yml)
  - Podman / Rootless Compose：[`packaging/docker/podman-compose.yml`](../packaging/docker/podman-compose.yml)
  - Unraid 模板：[`packaging/docker/unraid/quark-drive-lite.xml`](../packaging/docker/unraid/quark-drive-lite.xml)
  - 反向代理模板：[`nginx.conf`](../packaging/docker/reverse-proxy/nginx.conf) · [`Caddyfile`](../packaging/docker/reverse-proxy/Caddyfile) · [`traefik-compose.yml`](../packaging/docker/reverse-proxy/traefik-compose.yml)
  - 裸机 Systemd 套件：[`install-quark-web.sh`](../packaging/systemd/install-quark-web.sh) · [`quark-web.service`](../packaging/systemd/quark-web.service) · [`quark-web.env.example`](../packaging/systemd/quark-web.env.example)

---

## 1. Docker Compose 快速部署

### 1.1 镜像标签说明

| 标签 | 通道 / 用途 | 说明 |
|---|---|---|
| `:latest` | 正式稳定版 | 指向最新正式发布版本（推荐生产与 NAS 日常使用） |
| `:beta` | 预览 / 测试版 | 指向最新预发布版本，适合尝鲜新特性 |
| `:<版本号>` | 固定版本（如 `:1.6.0`、`:1.6.0-beta.6`） | 锁定具体版本，便于灰度验证与回滚 |

### 1.2 三步启动（正式版 / Beta / 本地构建）

1. **准备工作目录与 `docker-compose.yml`**

```bash
mkdir -p quark-drive-lite/data quark-drive-lite/downloads
cd quark-drive-lite
curl -fsSLO https://raw.githubusercontent.com/xiaodianshiuwu/QuarkDriveLite/main/docker-compose.yml
```

- **Beta 预览版（当前可用）**：使用 `image: ghcr.io/xiaodianshiuwu/quarkdrivelite:beta`（或具体版本如 `:1.6.0-beta.6`）。
- **正式版**：待 `v1.6.0` 正式版发布后提供 `image: ghcr.io/xiaodianshiuwu/quarkdrivelite:latest`。
- **本地源码构建**：克隆仓库后，在仓库根目录 [`docker-compose.yml`](../docker-compose.yml) 中注释 `image:`、取消 `build: .` 注释，执行 `docker compose up -d --build`（多阶段 `Dockerfile` 基于 `rust:1.98-alpine` 静态编译 `quark-web`）。

2. **启动容器并查看首次访问密钥**

```bash
docker compose up -d
docker compose logs -f quark-drive-lite
```

> 若未配置自定义 `QDL_WEB_ACCESS_KEY` 且未将 `QDL_WEB_PRINT_KEY` 设为 `0`，容器入口脚本 [`entrypoint.sh`](../packaging/docker/entrypoint.sh) 会自动设置 `QDL_WEB_PRINT_KEY=1`，在启动日志中打印一次自动生成的 64 位十六进制密钥（同时持久化在 `./data/web-access.key`，权限 `0600`）。

3. **验证服务健康状态与登录**

```bash
curl -fsS http://127.0.0.1:8787/healthz
# 正常返回: {"ok":true,"version":"..."}
```

浏览器打开 `http://<宿主机IP>:8787/`，粘贴访问密钥解锁 Web 界面，随后使用夸克 App 扫码登录即可。

### 1.3 优雅停机与在线升级

`quark-web` 监听 `SIGTERM` 信号：收到信号后立刻对新请求返回 `503 SHUTTING_DOWN`，随后自动暂停全部活跃传输、刷盘断点状态、结束子模块并释放排他锁（最长约 17 秒内完成）。建议在 Compose 中保留或添加 `stop_grace_period: 25s`（`docker run` 使用 `--stop-timeout 25`），避免 Docker 默认 10 秒强制 `SIGKILL` 中断断点落盘。

```bash
docker compose pull
docker compose up -d
```

---

## 2. 环境变量与安全边界全表

### 2.1 环境变量总览

| 变量名 | 裸机默认值 | Docker 默认值 | 说明 |
|---|---|---|---|
| `QDL_WEB_BIND` | `127.0.0.1` | `0.0.0.0` | 监听 IP 地址（IPv4/IPv6；命令行 `--bind` 优先级更高） |
| `QDL_WEB_PORT` | `8787` | `8787` | 监听 TCP 端口（`0` 为随机端口；命令行 `--port` 优先级更高） |
| `QK_PROFILE_DIR` | `$XDG_DATA_HOME/quark-drive-lite-web` 或 `~/.local/share/quark-drive-lite-web` | `/data` | 独立资料目录绝对路径，存放加密会话 `session.bin`、`settings.json`、`web-access.key`、`app.lock` 与上传暂存 `web-uploads/`（强制 `0700`；命令行 `--profile` 优先级更高） |
| `QDL_WEB_DOWNLOAD_DIR` | 回退至 `XDG_DOWNLOAD_DIR` → `~/Downloads` → `<profile>/downloads` | `/downloads` | 默认下载目录绝对路径（新资料目录初始化时自动写入 `settings.json`；若用户已在界面保存过有效目录则保持用户配置） |
| `QDL_WEB_ALLOWED_HOSTS` | 未设置（按绑定地址推导策略） | 未设置（容器绑定 `0.0.0.0` 故默认允许任意合法同源 Host） | 允许访问的 `Host` 白名单，逗号分隔、不含端口（如 `nas.local,192.168.1.100,quark.example.com`），或 `*` 允许任意合法 Host。`127.0.0.1`、`localhost`、`::1` 始终放行（保障本地访问与 `/healthz` 探针） |
| `QDL_WEB_ACCESS_KEY` | 自动生成 64 位十六进制密钥（`web-access.key`，`0600`） | 同左 | 自定义 Web 访问密钥，须为 **16–128 位可见非空白 ASCII 字符**（不可含空格或控制字符） |
| `QDL_WEB_PRINT_KEY` | `0`（隐藏） | 未设自定义密钥时自动为 `1`，否则隐藏 | 设为 `1`/`true`/`yes`/`on` 时在启动日志打印访问密钥；设为 `0` 禁止打印 |
| `QDL_WEB_CONTAINER` | 未设置 | `1` | 容器运行标识（镜像内置，一般无需修改） |
| `PUID` / `PGID` | 不适用 | `1000` / `1000` | 容器启动降权目标 UID/GID（仅 Docker 入口脚本使用）。以 root 启动时通过 `su-exec` 降权；若 `PUID=0` 且 `PGID=0` 则不降权；若容器已按非 root 启动则直接运行 `quark-web` |
| `TZ` | 系统时区 | `Asia/Shanghai` | 容器时区（镜像已内置 `tzdata`） |
| `HTTP_PROXY` / `HTTPS_PROXY` / `ALL_PROXY` / `NO_PROXY` | 未设置 | 未设置 | 进程出站网络代理（用于访问夸克接口及传输，例如 `http://127.0.0.1:7890` 或 `socks5h://...`） |

### 2.2 为什么裸机默认 `127.0.0.1`、容器默认 `0.0.0.0`？

- **裸机默认 `127.0.0.1`（`LoopbackOnly`）**：直接在 VPS、工作站或 NAS 宿主机上运行 `./quark-web` 时，服务默认仅监听本机回环并拒绝一切非回环 `Host` 头（返回 `403 FORBIDDEN`），从根源避免在无 TLS 的公网/局域网意外暴露。推荐通过 SSH 端口转发（`ssh -N -L 8787:127.0.0.1:8787 user@host`）或本机 HTTPS 反向代理访问。
- **容器默认 `0.0.0.0`**：Docker/Podman 端口映射（`-p 8787:8787`）必须经过容器虚拟网卡而非容器内 `lo` 环回口，因此镜像默认 `QDL_WEB_BIND=0.0.0.0`。如需限制宿主机仅回环监听，应在宿主机侧映射 `127.0.0.1:8787:8787`（而非把容器内改为 `127.0.0.1`）。
- **纵深安全边界（即便绑定 `0.0.0.0` 仍强制生效）**：
  1. **严格同源防 CSRF / DNS Rebinding**：所有 `POST` 请求（`/api/access`、`/api/rpc`、`/api/upload*`）均强制验证 `Origin == http(s)://{Host}`；通过 `QDL_WEB_ALLOWED_HOSTS` 可进一步将允许的 `Host` 锁定到精确域名/IP。
  2. **访问密钥 + 安全会话 Cookie**：访问密钥采用恒定时间（constant-time）比对，验证通过后签发随机 256-bit 会话令牌 `Set-Cookie: qdl_web=...; Path=/api; HttpOnly; SameSite=Strict`，当浏览器通过 HTTPS 访问（`Origin: https://...`）时自动附加 `; Secure`。
  3. **最小权限与本地加密**：`/data` 强制 `0700`、`web-access.key` 强制 `0600`（若群组/其他用户有任意权限位会拒绝启动）、夸克账号凭据采用本地 **QCK2 AES-256-GCM** 加密存储、`app.lock` 防止多实例并发写坏配置。
  4. **公网暴露铁律**：若通过域名暴露至公网，**务必**配置 HTTPS 反向代理 + 显式 `QDL_WEB_ALLOWED_HOSTS=<你的域名>` + 高强度自定义 `QDL_WEB_ACCESS_KEY`（并将 `QDL_WEB_PRINT_KEY=0`）。

---

## 3. 主流 NAS 平台实操指南

> **通用前提**：所有 NAS 均应先在 SSH 终端执行 `id <你的日常用户名>` 获取真实 `uid` 和 `gid` 并填入 `PUID`/`PGID`，确保通过 SMB/File Station 可以正常读写 `/downloads` 中下载的文件；同时 `/data` 务必挂载在 NAS 本地文件系统上（不要挂载到远程 SMB/NFS 共享）。

### 3.1 群晖 Synology（DSM 7.2+ Container Manager）

1. **查询 UID / GID**：SSH 登录群晖，执行 `id <管理员或日常账号>`（群晖首个管理员常见为 `uid=1026`、`gid=100(users)`）。
2. **创建目录**：在 File Station 中建立 `/volume1/docker/quark-drive-lite/data` 与 `/volume1/downloads/quark`（可按需指向现有下载共享文件夹）。
3. **导入 Compose 项目**：打开 **Container Manager → 项目 → 新增**：
   - 项目名称：`quark-drive-lite`
   - 路径：`/volume1/docker/quark-drive-lite`
   - 来源：选择「创建 `docker-compose.yml`」，粘贴以下配置并替换 `PUID`/`PGID` 与路径：

```yaml
services:
  quark-drive-lite:
    image: ghcr.io/xiaodianshiuwu/quarkdrivelite:beta
    container_name: quark-drive-lite
    restart: unless-stopped
    stop_grace_period: 25s
    ports:
      - "8787:8787"
    environment:
      - TZ=Asia/Shanghai
      - PUID=1026
      - PGID=100
      - QDL_WEB_BIND=0.0.0.0
      - QDL_WEB_PORT=8787
      # 如需通过群晖反代或指定域名/IP 访问，取消注释并修改：
      # - QDL_WEB_ALLOWED_HOSTS=nas.local,192.168.1.100,quark.example.com
      # - QDL_WEB_ACCESS_KEY=ReplaceWithYourStrongAccessKey2026
      # - QDL_WEB_PRINT_KEY=0
    volumes:
      - /volume1/docker/quark-drive-lite/data:/data
      - /volume1/downloads/quark:/downloads
```

4. **DSM 内置反向代理提示**：若通过「控制面板 → 登录门户 → 高级 → 反向代理服务器」做 HTTPS 反代，请在**自定义标题**保持 `Host` 透传，并在代理配置中调大读取/发送超时（建议 `3600` 秒）；如需流式上传超大文件或彻底关闭缓冲，建议使用独立 Nginx / Caddy 模板（见第 5 节）。

### 3.2 威联通 QNAP（Container Station）

1. SSH 执行 `id <用户名>` 获取 `PUID`/`PGID`（常见管理员 `admin` 为 `0:0`，普通账号常为 `1000:100`）。
2. 在 File Station 创建 `/share/Container/quark-drive-lite/data` 和 `/share/Download/quark`。
3. 打开 **Container Station → 应用程序（Applications）→ 创建**，填入名称 `quark-drive-lite`，粘贴 Compose YAML（将上述两个卷路径改为 `/share/Container/quark-drive-lite/data:/data` 与 `/share/Download/quark:/downloads`，并填入对应 `PUID`/`PGID`），点击验证并创建。
4. 启动后在应用程序日志中查看首次自动生成的密钥（或自定义 `QDL_WEB_ACCESS_KEY`），访问 `http://<QNAP-IP>:8787/`。

### 3.3 飞牛 fnOS

1. 打开飞牛 Web 桌面 → **Docker → Compose → 新增项目**。
2. 项目路径选择本地存储卷（例如 `/vol1/1000/docker/quark-drive-lite`），在文件管理中提前建好 `data` 子目录与你的下载目录（如 `/vol1/1000/downloads/quark`）。
3. 飞牛首个管理员账号常见 `PUID=1000`、`PGID=1001`（或 `1000`，建议 SSH 执行 `id` 确认）。
4. 粘贴 Compose 配置，映射：
   - `/vol1/1000/docker/quark-drive-lite/data:/data`
   - `/vol1/1000/downloads/quark:/downloads`
   - 端口 `8787:8787`（确认飞牛防火墙已放行 `8787/tcp`）。
5. 若使用飞牛自带反向代理对外提供 HTTPS，务必设置 `QDL_WEB_ALLOWED_HOSTS=<你的域名>` 并取消代理层请求体大小限制。

### 3.4 Unraid（官方 XML 模板导入）

仓库已提供标准 Unraid v2 容器模板：[`packaging/docker/unraid/quark-drive-lite.xml`](../packaging/docker/unraid/quark-drive-lite.xml)，预置了：

- 镜像：`ghcr.io/xiaodianshiuwu/quarkdrivelite:beta`（`v1.6.0` 正式版发布后可用 `:latest`）
- WebUI：`http://[IP]:[PORT:8787]/`
- 优雅停机参数：`--stop-timeout 25`
- 标准 Unraid 权限：**`PUID=99`（`nobody`）、`PGID=100`（`users`）**
- 路径映射：`/data` → `/mnt/user/appdata/quark-drive-lite`、`/downloads` → `/mnt/user/downloads/quark`
- 环境变量：`TZ`、`QDL_WEB_ACCESS_KEY`（密码掩码）、`QDL_WEB_ALLOWED_HOSTS`、`QDL_WEB_PRINT_KEY`

**导入方式**：

```bash
# 在 Unraid 终端（SSH 或 Web Terminal）下载模板到用户模板目录：
mkdir -p /boot/config/plugins/dockerMan/templates-user
curl -fsSL \
  https://raw.githubusercontent.com/xiaodianshiuwu/QuarkDriveLite/main/packaging/docker/unraid/quark-drive-lite.xml \
  -o /boot/config/plugins/dockerMan/templates-user/my-quark-drive-lite.xml
```

随后进入 Unraid WebUI → **Docker → Add Container → Select a template**，选择 `quark-drive-lite`，按需修改下载目录或自定义访问密钥，点击 **Apply** 启动。

### 3.5 绿联 UGOS Pro / 极空间 / CasaOS / 1Panel

| 平台 | 推荐部署方式 | 关键配置要点 |
|---|---|---|
| **绿联 UGOS Pro** | Docker → 项目（Compose） | 映射本地路径到 `/data` 与 `/downloads`，端口 `8787:8787`，SSH 确认当前用户 `PUID`/`PGID`（常见 `1000:1000`），添加 `stop_grace_period: 25s` |
| **极空间** | Docker → 镜像仓库拉取 `ghcr.io/xiaodianshiuwu/quarkdrivelite:beta`（或导入 Compose） | 文件夹路径中将**本地独立空目录**挂到 `/data`、下载目录挂到 `/downloads`；端口 `8787` 映射到 `8787`；在环境变量中设置 `TZ=Asia/Shanghai` 与可选 `QDL_WEB_ACCESS_KEY` |
| **CasaOS** | App Store →右上角 **Custom Install → Import** | 直接导入仓库根目录 [`docker-compose.yml`](../docker-compose.yml)，将 `/data` 指向 `/DATA/AppData/quark-drive-lite/data`、`/downloads` 指向 `/DATA/Downloads/quark`，WebUI 端口 `8787` |
| **1Panel** | 容器 → 编排 → 创建编排 | 粘贴 [`docker-compose.yml`](../docker-compose.yml) 并设置 `stop_grace_period: 25s`；若使用 1Panel 内置 OpenResty 建站反代，**务必**在网站「配置文件」中加入第 5 节的 `client_max_body_size 0;`、`proxy_request_buffering off;`、`proxy_buffering off;` 与长超时，并在容器环境变量设置 `QDL_WEB_ALLOWED_HOSTS=<域名>` |

---

## 4. Podman / Rootless Docker 部署

在 Fedora、RHEL / Rocky / AlmaLinux（SELinux Enforcing 默认开启）或 Debian / Ubuntu 的无 root（Rootless）容器环境中，直接使用仓库提供的 [`packaging/docker/podman-compose.yml`](../packaging/docker/podman-compose.yml)：

```bash
mkdir -p ./data ./downloads
# Podman 4.7+ (内置 podman compose) 或 podman-compose：
podman compose -f packaging/docker/podman-compose.yml up -d
# 若使用 Rootless Docker：
docker compose -f packaging/docker/podman-compose.yml up -d
```

### 4.1 关键差异说明

1. **Rootless UID/GID 映射原理（避免 `Permission denied`）**：
   - 在 Rootless Podman / Rootless Docker 中，容器内的 `UID 0 / GID 0` 通过 Linux User Namespace 直接映射为**宿主机上启动容器的当前普通用户**（并非宿主机真实 root）。
   - 如果在 Rootless 下沿用 `PUID=1000`，容器内 `1000` 会落到宿主机 `subuid`（如 `100999`），导致宿主机普通用户无法直接读 `./downloads` 或 `./data` 权限冲突。
   - 因此 [`podman-compose.yml`](../packaging/docker/podman-compose.yml) 默认使用 **`PUID=0` + `PGID=0`**（即映射为当前普通宿主机用户）；也可以在 Podman 中改为取消注释 `userns_mode: keep-id` + `user: "${UID:-1000}:${GID:-1000}"` 并移除 `PUID`/`PGID`（`entrypoint.sh` 检测到非 root 运行会自动跳过 `su-exec` 直接启动 `quark-web`）。
   - **切勿**将 `PUID=0`/`PGID=0` 照搬到 Rootful（特权守护进程）Docker 中。
2. **SELinux 卷标签（`:Z` vs `:z`）**：
   - `:Z`（大写）为容器分配独占 SELinux 上下文，适合仅供本容器使用的 `./data` 与 `./downloads`。
   - **严禁对共享目录（如 `$HOME` 或 Jellyfin/Plex 共用的媒体库）使用 `:Z`**，否则会导致宿主机或其他容器失去读取权限；共享下载目录请改用小写 `:z`。
3. **开机自启建议（Fedora / RHEL / Debian）**：
   - Rootless Podman 建议启用用户 linger：`sudo loginctl enable-linger "$USER"`，并结合 Podman Quadlet（`~/.config/containers/systemd/`）托管开机自启。

---

## 5. 反向代理 + HTTPS 配置与大文件上传 / 视频预览避坑

仓库在 [`packaging/docker/reverse-proxy/`](../packaging/docker/reverse-proxy/) 提供了三套可直接用于生产的 HTTPS 反向代理模板：

| 反代引擎 | 模板路径 | 特点 |
|---|---|---|
| **Nginx / OpenResty** | [`packaging/docker/reverse-proxy/nginx.conf`](../packaging/docker/reverse-proxy/nginx.conf) | 显式关闭请求/响应缓冲、解除 1 MiB 限制、TLS 1.2/1.3、3600s 长超时 |
| **Caddy v2** | [`packaging/docker/reverse-proxy/Caddyfile`](../packaging/docker/reverse-proxy/Caddyfile) | 全自动申请与续签 Let's Encrypt HTTPS、`flush_interval -1` 零缓冲流式转发 |
| **Traefik v3** | [`packaging/docker/reverse-proxy/traefik-compose.yml`](../packaging/docker/reverse-proxy/traefik-compose.yml) | Docker 标签声明式路由、ACME HTTPS、`responseforwarding.flushinterval=-1` 与无超时限制 |

### 5.1 必须注意的 4 个核心避坑点

1. **解除请求体大小限制（避免 `413 Request Entity Too Large`）**：
   - 浏览器上传文件走流式接口 `POST /api/upload`，Nginx 默认 `client_max_body_size 1m` 会直接拦截超过 1 MiB 的文件，**必须设为 `client_max_body_size 0;`**。
   - Caddy 默认不限大小（模板中显式标注 `request_body { max_size 0 }`）；Traefik **不要**挂载小上限的 `buffering` 中间件（`maxRequestBodyBytes`）。
2. **关闭请求缓冲与响应缓冲（大文件流式上传 + 视频 `Range` 拖拽）**：
   - Nginx 必须同时配置 `proxy_request_buffering off;` 与 `proxy_buffering off;`；否则上传数 GB 文件时会先写爆 Nginx 临时盘，且下载（`/api/download`）和视频/音频预览（`/api/preview/<id>`，依赖 HTTP `Range` / `206 Partial Content`）拖拽进度条会明显卡顿。
   - Caddy 必须配置 `flush_interval -1`；Traefik 必须配置 `traefik.http.services.quark.loadbalancer.responseforwarding.flushinterval=-1`。
3. **正确透传 `Host` 并配置 `QDL_WEB_ALLOWED_HOSTS`**：
   - `quark-web` 对所有 `POST` 请求执行严格同源校验 `Origin == https://{Host}`，并在检测到 `Origin` 为 `https://` 时自动给 `qdl_web` 会话 Cookie 附加 `; Secure`。
   - **必须**在 `quark-web` 环境变量中设置 `QDL_WEB_ALLOWED_HOSTS=quark.example.com`（当 `quark-web` 绑定 `127.0.0.1` 时为**强制必需**，否则所有经反代进入的请求都会返回 `403 FORBIDDEN`）。
   - 反代层**绝不能**把 `Host` 改写为 `127.0.0.1`。标准 `443` 端口用 Nginx `proxy_set_header Host $host;`；**若对外使用非标准 HTTPS 端口（如 `https://quark.example.com:8443`）**，Nginx 必须改用 `proxy_set_header Host $http_host;`（保留 `:8443` 端口以匹配浏览器 `Origin`）。
4. **调大读写超时**：
   - 单个大文件流式上传/导出可能持续数十分钟，建议 Nginx 设置 `proxy_read_timeout 3600s; proxy_send_timeout 3600s; send_timeout 3600s;`，Caddy 设置 `read_timeout 1h` / `write_timeout 1h`，Traefik 设置 `respondingTimeouts.readTimeout=0s` / `writeTimeout=0s`。

---

## 6. 无 Docker 裸机 Linux / VPS / 树莓派 Systemd 一键部署

在无 Docker 环境的 Ubuntu、Debian、Rocky / AlmaLinux / RHEL、Fedora、Arch、Alpine / OpenRC、Raspberry Pi OS、Armbian 或 fnOS 宿主机上，可直接运行仓库内置的通用安装器 [`packaging/systemd/install-quark-web.sh`](../packaging/systemd/install-quark-web.sh)。

`quark-web` 发行包为全静态 `musl` 二进制（`PT_INTERP: none`、`DT_NEEDED: 0`），仅需 Linux 内核 ≥ 3.15，支持 `x86_64/amd64`（`x64`）与 `aarch64/arm64`（`arm64`），安装脚本会在解包前**强制对照官方 `SHA256SUMS.txt` 严格校验 SHA-256**，校验失败立即中止安装。

### 6.1 安装与升级命令

```bash
# 1. 先预览执行计划（无需 root，不修改任何系统文件）
curl -fsSL https://raw.githubusercontent.com/xiaodianshiuwu/QuarkDriveLite/main/packaging/systemd/install-quark-web.sh \
  | bash -s -- --dry-run

# 2. 一键安装 / 原位升级最新正式版（自动配置加固 systemd 服务）
curl -fsSL https://raw.githubusercontent.com/xiaodianshiuwu/QuarkDriveLite/main/packaging/systemd/install-quark-web.sh \
  | sudo bash

# 3. 安装最新预发布版（Beta）或指定版本
curl -fsSL https://raw.githubusercontent.com/xiaodianshiuwu/QuarkDriveLite/main/packaging/systemd/install-quark-web.sh \
  | sudo bash -s -- --prerelease
# 或指定版本：
# | sudo bash -s -- --version 1.5.1

# 4. 自定义监听地址、端口与目录（自动生成 systemd ReadWritePaths drop-in）
sudo bash packaging/systemd/install-quark-web.sh \
  --bind 127.0.0.1 \
  --port 8787 \
  --data-dir /var/lib/quark-drive-lite-web \
  --download-dir /srv/downloads/quark

# 5. 无 systemd 系统（Alpine / OpenRC、WSL、极简容器）
sudo bash packaging/systemd/install-quark-web.sh --no-systemd
```

### 6.2 常用运维命令

| 操作 | 命令 |
|---|---|
| 查看服务状态 | `sudo systemctl status quark-web.service` |
| 实时查看日志 | `sudo journalctl -u quark-web.service -f` |
| 读取自动生成的访问密钥 | `sudo cat /var/lib/quark-drive-lite-web/web-access.key` |
| 编辑配置并重启生效 | `sudo nano /etc/quark-drive-lite-web/env && sudo systemctl restart quark-web.service` |
| 检查健康状态 | `curl -fsS http://127.0.0.1:8787/healthz` |
| 卸载（保留用户数据与配置） | `sudo bash packaging/systemd/install-quark-web.sh --uninstall` |
| 彻底卸载并清除数据/用户 | `sudo bash packaging/systemd/install-quark-web.sh --uninstall --purge` |

- **Systemd 安全加固特性**：[`packaging/systemd/quark-web.service`](../packaging/systemd/quark-web.service) 以独立低权限账号 `quark-web:quark-web` 运行，启用了 `NoNewPrivileges=true`、`PrivateTmp=true`、`ProtectSystem=strict`、`ProtectHome=true`、`ProtectKernelTunables=true`、`ProtectControlGroups=true`、`UMask=0077`，并通过 `TimeoutStopSec=25` 确保 `SIGTERM` 优雅停机保存断点。
- **注意**：升级时会完整保留已有的 `/etc/quark-drive-lite-web/env`，不会覆盖你已修改的密钥或白名单；如后续手工修改 `QDL_WEB_DOWNLOAD_DIR` 到 `/var/lib/quark-drive-lite-web` 之外，请运行 `sudo systemctl edit quark-web.service` 追加 `ReadWritePaths=<新目录>`。
- **远程免公网安全访问**：保持默认 `QDL_WEB_BIND=127.0.0.1`，在自己电脑终端执行：
  ```bash
  ssh -N -L 8787:127.0.0.1:8787 <用户名>@<服务器IP>
  ```
  然后在本机浏览器打开 `http://127.0.0.1:8787/` 即可全程走 SSH 加密隧道访问。

---

## 7. 常见排障、备份与升级回滚

### 7.1 `403 FORBIDDEN`（Host 白名单或同源拦截）

- **错误信息**：「`请使用允许的主机地址访问（或在容器/反代场景配置 QDL_WEB_ALLOWED_HOSTS）`」
  - **原因 1**：裸机部署使用默认 `QDL_WEB_BIND=127.0.0.1`，但通过反向代理或局域网域名访问，未配置 `QDL_WEB_ALLOWED_HOSTS`。
    - **解决**：在 `/etc/quark-drive-lite-web/env`（或 Compose `environment`）中添加 `QDL_WEB_ALLOWED_HOSTS=quark.example.com` 并重启。
  - **原因 2**：已配置 `QDL_WEB_ALLOWED_HOSTS`，但实际访问的域名/局域网 IP 未列入逗号分隔列表。
    - **解决**：补全域名/IP（不含协议和端口，如 `nas.local,192.168.1.100,quark.example.com`）。
- **错误信息**：「`仅接受同源请求`」
  - **原因**：反代改写了 `Host` 头，或对外暴露了非标准端口（如 `:8443`）但 Nginx 使用了会剥离端口的 `Host $host`。
  - **解决**：确保反代透传原始 `Host`，非标准端口改用 `proxy_set_header Host $http_host;`。

### 7.2 `413` 上传超限 / 大文件上传中断或磁盘告警

- 浏览器向 `POST /api/upload` 上传大文件出现 `413`：**一定是反向代理层拦截**（`quark-web` 仅对 `/api/rpc` JSON 限制 4 MiB，对 `/api/upload` 文件流无固定上限）。请按第 5.1 节设置 `client_max_body_size 0;`、`proxy_request_buffering off;` 并调大超时。
- 上传阶段文件会先流式暂存在 `<profile>/web-uploads/`（容器内即 `/data/web-uploads/`），随后交给传输引擎秒传/分片上传；请确保 `/data` 所在分区留足单批上传所需的临时空间。未引用的孤儿暂存目录会在每次重启时及后台每 30 分钟（清理超过 6 小时的孤儿文件）自动回收。

### 7.3 SMB / NFS 网络卷挂载 `/data` 启动报错

- **症状**：日志提示无法设置 `0700` 权限、无法对 `web-access.key` 设置 `0600`、`请将 Web 密钥文件权限设为 0600` 或 `资料目录正在使用`（`app.lock` 文件锁失败）。
- **原因**：`quark-web` 强制要求资料目录权限 `0700`、密钥文件 `0600` 且需要 POSIX 排他锁（`flock`），而 CIFS/SMB、部分 NFSv3/NTFS 挂载不支持精细 POSIX 权限位或本地文件锁。
- **解决**：**务必将 `/data` 放在宿主机本地 POSIX 文件系统**（`ext4`/`btrfs`/`xfs`/`zfs`）；只有大容量的 `/downloads` 目录才适合挂载到 SMB/NFS 或共享存储池。

### 7.4 `PUID` / `PGID` 导致下载目录无写权限

- 容器入口脚本仅在 `/downloads` 顶层目录属主不等于 `PUID:PGID` 时执行一次**非递归** `chown`，以免每次重启扫描数 TB 现有媒体库。
- 如果宿主机下载目录内已有其他用户创建的子目录导致写入失败，请先执行 `id <用户>` 核对 `PUID`/`PGID` 是否与宿主机共享目录权限一致（Unraid 为 `99:100`，群晖常见 `1026:100`，Linux 常规首用户多为 `1000:1000`），或在宿主机为目标目录授予对应组写权限。

### 7.5 忘记或轮换 Web 访问密钥

- **查看自动生成的密钥**：
  - Docker：`cat ./data/web-access.key`（或在宿主机对应 `/data` 映射目录查看）
  - Systemd：`sudo cat /var/lib/quark-drive-lite-web/web-access.key`
- **轮换密钥**：
  - 若使用自定义 `QDL_WEB_ACCESS_KEY`：更新环境变量并重启即可立即生效，旧会话 Cookie 自动失效。
  - 若使用自动密钥：停止服务 → 删除 `web-access.key` → 启动服务自动生成新密钥。

### 7.6 备份、迁移与升级回滚

1. **安全备份 `/data`（请先优雅停机，避免热拷贝写坏断点状态）**：
   ```bash
   # Docker 场景
   docker compose stop -t 25 quark-drive-lite
   tar -cpzf "quark-data-backup-$(date +%Y%m%d).tar.gz" -C ./data .
   docker compose start quark-drive-lite

   # Bare-metal Systemd 场景
   sudo systemctl stop quark-web.service
   sudo tar -cpzf "quark-data-backup-$(date +%Y%m%d).tar.gz" -C /var/lib/quark-drive-lite-web .
   sudo systemctl start quark-web.service
   ```
   > 备份归档内含加密会话 `session.bin` 与访问密钥 `web-access.key`，请妥善加密保管并保持恢复后的权限（目录 `0700`、密钥 `0600`）。

2. **版本回滚**：
   - **Docker**：将 `docker-compose.yml` 中的镜像标签改为目标旧版本（例如 `ghcr.io/xiaodianshiuwu/quarkdrivelite:1.6.0-beta.4`），执行 `docker compose up -d`。
   - **裸机 Systemd**：直接用安装脚本指定旧版本号原位回滚（同样会严格校验该版本的 `SHA256SUMS.txt` 并保留现有配置与资料目录）：
     ```bash
     sudo bash packaging/systemd/install-quark-web.sh --version 1.5.1
     ```
