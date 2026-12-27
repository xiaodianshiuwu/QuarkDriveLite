# 参与贡献指南 · Contributing to Quark Drive Lite

欢迎参与 **Quark Drive Lite** 的改进与共建！无论是修复 Bug、优化桌面与 Android 界面体验、改进多平台打包、打磨高速传输引擎、扩展云工具 / AI / MCP 能力，还是补充文档、国际化与自动化测试，我们都非常欢迎。

Thank you for your interest in contributing to **Quark Drive Lite**! Bug fixes, UX improvements, cross-platform packaging, transfer engine enhancements, Android improvements, tests, and documentation/localization PRs are all welcome.

---

## 1. 全量开源架构（GNU AGPL-3.0-only）

Quark Drive Lite 客户端全部代码已统一采用 **`AGPL-3.0-only`** 完全开源：

- 完整桌面 / Web 前端界面（`src/renderer/`，支持新版 P1 现代工作台与经典旧版自由切换）；
- Tauri 2 原生桌面壳与受控 IPC 桥接（`src-tauri/`）；
- 原生 Android 客户端（Kotlin + Jetpack Compose + Media3 + 前台服务实时进度 + 国产 ROM 一键保活）与 16KB 页对齐 JNI 桥接（`android/`、`crates/quark-android/`）；
- 网盘业务核心、QCK2 AES-256-GCM 加密存储、在线预览与云端工具（`crates/quark-core/`）；
- 完整开源高速传输引擎与持久化队列（`crates/quark-transfer/src/engine/`，含 L1 零污染快传、五工况自适应下载、防限速熔断、双栈 IPv6/IPv4 Happy Eyeballs、HTTP/2 双客户端、`pds_version="std"` 上传、硬件加速摘要与水位线 CRC64 流式校验）；
- 按需启用的 AI 实验室与本地 MCP 网关（`crates/quark-agent/`）；
- 共享应用层（`crates/quark-app/`）与无桌面静态 Web 服务端（`crates/quark-web/`）。

> 直接从本仓库克隆即可编译完整客户端与全速传输引擎，运行全部测试，**无需任何私有仓库或闭源依赖**。

---

## 2. 代码目录导航

| 目录 | 职责说明 |
|---|---|
| `src/renderer/` | 内置桌面与 Web 前端、虚拟滚动文件/传输列表、P1/经典双布局与功能模块（`app-*.js`、`feature-*.js`） |
| `src-tauri/` | Tauri 2 原生壳、受限 IPC 命令（`qk_call`）、单实例锁、原生剪贴板/对话框与验签更新器 |
| `crates/quark-core/` | 夸克 HTTP API 客户端、会话/Cookie 管理、QCK2 AES-256-GCM 加密存储、云工具、功能开关与离线 `hub.rs` 桩 |
| `crates/quark-transfer/` | 持久化传输队列（`manager/`）、协议安全清洗（`protocol.rs`）与完整开源高速传输引擎（`engine/`） |
| `crates/quark-agent/` | 按需启用的 AI 实验室、20 项网盘/传输工具、授权目录白名单、审计日志与本地 MCP 网关 |
| `crates/quark-app/` | 桌面、Web 与 Android 共用的应用编排与模块生命周期层 |
| `crates/quark-web/` | 独立无桌面 Linux 静态 Web 服务端（`quark-web`），复用同一套前端与 Rust 内核 |
| `crates/quark-android/` & `android/` | 16KB 页对齐 Android JNI 桥接、本地鉴权媒体代理与 Kotlin + Jetpack Compose 原生客户端（Android 8.0–16） |
| `test/` & `scripts/` | 自动化测试套件（Node / Chrome E2E / Web / 原生冒烟）、构建脚本与许可证一致性校验工具 |

---

## 3. 开发环境配置

### 环境要求
- **Rust**：`stable` 工具链（CI 锁定版本见 `.github/workflows/p0-compatibility.yml`）
- **Node.js**：`>= 24.18.0`（与 `package.json` 一致）
- **平台构建依赖**：参考 [Tauri 2 官方前提条件](https://v2.tauri.app/start/prerequisites/)
  - **Linux（Debian / Ubuntu）**：`libwebkit2gtk-4.1-dev`、`build-essential`、`curl`、`wget`、`file`、`libxdo-dev`、`libssl-dev`、`librsvg2-dev`、`libayatana-appindicator3-dev`
  - **macOS**：Xcode Command Line Tools
  - **Windows**：Visual Studio C++ Build Tools 与 WebView2 Runtime
  - **Android（可选）**：JDK 17、Android SDK & NDK、Rust `aarch64-linux-android` / `armv7-linux-androideabi` 目标

### 克隆与本地运行

```sh
git clone https://github.com/xiaodianshiuwu/QuarkDriveLite.git
cd QuarkDriveLite
npm ci --ignore-scripts
npm start
```

> `npm start` 通过 `node scripts/tauri.js dev --no-dev-server` 直接加载打包本地资源，与 `src-tauri/src/main.rs` 的严格本地源安全策略保持一致。

---

## 4. 本地测试与验收命令

提交 Pull Request 前，请在本地运行以下验证：

```sh
npm run check                  # JS 语法、JSON 配置、第三方许可证锁校验与 cargo check
npm run test:rust              # Rust 全工作区单元测试（cargo test --workspace --locked）
npm test                       # 前端契约、AI 门控与无头 Chrome 全量 DOM E2E 测试
node test/web-headless.test.js # 无桌面 quark-web HTTP/鉴权/RPC 与源隔离实测
npm run verify:native          # 原生系统 WebView 端到端冒烟验证（需桌面会话）
node scripts/build-android.mjs --abi arm64-v8a,armeabi-v7a --release --test  # Android 单元测试与通用 APK 构建
```

- 在无头 Linux 环境下可使用 Xvfb 运行原生冒烟测试：
  ```sh
  dbus-run-session -- xvfb-run -a npm run verify:native
  ```
- 如增删或升级 Cargo / npm 依赖，请同步更新第三方许可证清单并核对：
  ```sh
  node scripts/sync-third-party-licenses.mjs
  npm run check:licenses
  ```
- 更多架构与开发细则请参阅 [`docs/DEVELOPMENT.md`](docs/DEVELOPMENT.md) 与 [`docs/TAURI_ARCHITECTURE.md`](docs/TAURI_ARCHITECTURE.md)。

---

## 5. 推荐外部贡献方向

- **开源传输引擎（`crates/quark-transfer/src/engine/`）**：自适应下载并发、双栈 DNS 优选、零污染快传、`std` 分片上传、断点可靠性与基准压测；
- **前端体验与国际化（`src/renderer/`）**：P1 / 经典双布局细节打磨、键盘无障碍导航、深浅色对比度与多语言界面支持；
- **Android 端体验（`android/`）**：A1 界面交互、更多国产 ROM 保活适配、媒体播放与文件管理体验；
- **跨平台打包与 Linux 兼容（`src-tauri/`、`scripts/`）**：`.deb` / `.rpm` / `.AppImage` 发行包、Wayland/X11 Portal 兼容与无头 Web 部署文档；
- **按需 AI 实验室 / MCP（`crates/quark-agent/`）**：只读安全工具扩展、适配器回归测试与 Schema 校验；
- **自动化测试与文档（`test/`、`docs/`）**：回归用例、双语文档与各发行版实机验证报告。

---

## 6. Pull Request 提交规范

1. **Fork 与分支**：从 `main` 创建目标清晰的特性或修复分支（如 `fix/folder-back-nav`、`feat/android-keepalive`）；
2. **改动聚焦**：单次 PR 聚焦一个主题，避免夹带无关重构或顺手改动无关业务代码；
3. **提交信息**：推荐使用规范格式（`feat(...)`、`fix(...)`、`docs(...)`、`test(...)`、`chore(...)`）；
4. **贡献者协议**：提交 PR 时请按模板确认 [`CLA.md`](CLA.md)；
5. **CI 检查**：确保 `CI checks (Tauri 2 + Rust)` 在 Linux、macOS、Windows 与无头 Web 任务全部通过。

---

## 7. 安全与质量红线

- **严禁提交任何敏感信息**：切勿提交本地配置目录、Cookie、下载直链、账号凭据、`.work/` 临时目录或任何私有密钥；
- **兼顾跨平台差异**：涉及路径、文件锁、剪贴板、系统托盘或子进程时，注意覆盖 Windows / macOS / Linux / Android 差异；
- **依赖许可证合规**：不得引入与 `AGPL-3.0-only` 冲突的第三方库，保持 `Cargo.lock`、`package-lock.json` 与 `THIRD_PARTY_LICENSES.md` 完全一致；
- **安全漏洞请走私密通道**：切勿在公开 Issue / PR 中披露未修复漏洞，请遵循 [`SECURITY.md`](SECURITY.md)。

---

## 8. 交流与反馈

- **GitHub Issues**：[提交 Bug 或功能建议](https://github.com/xiaodianshiuwu/QuarkDriveLite/issues)
- **行为准则**：参与社区讨论请遵守 [`CODE_OF_CONDUCT.md`](CODE_OF_CONDUCT.md)
- **QQ 交流群**：**`1054152586`**（自愿加入）
