# 安全策略 · Security Policy

## 支持的安全维护版本（Supported Versions）

仅最新稳定分支与当前公测 Beta 分支持续接收安全修复与验签更新。

| 版本 | 安全维护状态 |
|---|---|
| `1.6.x-beta`（当前 Beta 公测） | 支持（活跃修复） |
| `1.5.x`（当前最新正式版） | 支持 |
| `< 1.5.0` | 不再维护，请尽快升级至最新版本 |

---

## 如何报告安全漏洞（Reporting a Vulnerability）

**请勿通过公开 GitHub Issue 或 Pull Request 披露尚未修复的安全漏洞，也切勿在公开讨论中粘贴任何账号 Cookie、Token、下载直链、分享提取码或个人凭据。**

1. **首选通道（GitHub 私密安全通告 / Private Vulnerability Reporting）**：
   - 打开本仓库的 **Security** → **Advisories** → **Report a vulnerability**：  
     <https://github.com/xiaodianshiuwu/QuarkDriveLite/security/advisories/new>
2. **建议包含的信息**：
   - 受影响的版本号与安装包形态（Windows 安装版/便携版、macOS arm64/x64、Linux DEB/RPM/AppImage/静态 Web、Android APK 或源码自编译版）；
   - 清晰的复现步骤或最小复现示例（PoC）；
   - 安全影响评估（如 IPC 边界绕过、本地凭据泄露、更新验签绕过、路径穿越、Web RPC 鉴权/源校验绕过等）；
   - 可选的修复建议或补丁思路。

### 响应时间预期

- **首次确认收到**：通常在 **3 个工作日内**回复；
- **复现与定级**：通常在 **7 天内**确认影响等级并同步修复计划；
- **协调披露**：请在官方发布已验证修复版本后再进行公开披露；如报告者希望署名致谢，我们将在更新日志与安全通告中予以鸣谢。

---

## 安全边界说明（Security Scope）

### 属于本项目安全范围（In Scope）

- **桌面端 IPC 与来源隔离（`src-tauri`）**：远程登录窗口或不可信来源绕过限制调用 `qk_call`、`qdl-media://` 或 `qdl-ui://` 协议；
- **本地凭据与资料目录保护（`crates/quark-core`）**：QCK2 AES-256-GCM 加密缺陷，会话/Cookie/快传令牌泄露至前端 DOM、标准输出或日志，或临时分享凭据未及时擦除；
- **更新器完整性（`src-tauri`）**：绕过 Ed25519 清单签名校验、SHA-256 安装包摘要校验或存在不安全的暂存/回滚路径；
- **无头 Web 服务（`crates/quark-web`）**：鉴权绕过、`Host`/`Origin` CSRF 防护绕过、访问密钥泄露或意外暴露至非回环网卡；
- **按需 AI 实验室与 MCP 网关（`crates/quark-agent`）**：绕过授权目录白名单、只读模式下触发意外写入、或本机 Socket/命名管道权限过宽；
- **文件传输路径与完整性安全（`crates/quark-transfer` / `crates/quark-android`）**：远端文件名路径穿越、符号链接覆盖（`O_NOFOLLOW`）、上传源站白名单绕过、HTTP/80 降级越界或跳过完整性校验落盘。

### 不属于本项目控制范围（Out of Scope）

- 上游夸克网盘官方服务端 API 自身的安全漏洞（请直接向夸克/阿里安全应急响应中心上报）；
- 经第三方非官方篡改的二进制包，或用户主动关闭操作系统安全防护机制引起的问题；
- 同一操作系统用户下已运行的其他恶意进程直接读取当前用户资料目录造成的本地沦陷（见 [`docs/DEVELOPMENT.md`](docs/DEVELOPMENT.md)）。

---

## 隐私与发行完整性

- 正式版默认完全关闭作者服务器连接（**严格零后台遥测**）；源码自编译版本内置离线 `hub.rs` 空桩，不向任何第三方作者服务器发起请求。
- 每次官方发布均附带 `SHA256SUMS.txt` 与 `BUILD_INPUTS.sha256` 供独立核验。
- 本项目全部客户端与高速传输引擎源码均以 **[GNU AGPL-3.0-only](LICENSE)** 公开接受社区审计。
