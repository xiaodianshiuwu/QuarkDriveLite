# 开发说明（Tauri 2 + Rust 开源主线）

本项目主线为 Tauri 2 + Rust 原生桌面架构，客户端全部自有代码（含完整高速传输引擎）采用 `AGPL-3.0-only` 开源，仅作者私有的可选官方在线 Hub 服务覆盖层保持独立分离（详见 [`../LICENSING.md`](../LICENSING.md)）。

## 常用命令（公开源码构建，零私有依赖）

```sh
npm ci --ignore-scripts
npm start
npm run check
npm run test:rust
npm test
npm run verify:native
npm run verify:all
npm run build
```

> `npm start` 通过 `scripts/tauri.js dev --no-dev-server` 直接从内置本地静态资源加载前端，匹配 `src-tauri/src/main.rs` 的严格本机 origin 校验（PR #6 `@HuskeyDev`）。

需要 Node.js 24、Rust stable 和平台原生 Tauri 构建依赖。`package-lock.json` 与 `Cargo.lock` 均需保留。npm 脚本按副本路径隔离构建缓存，`CARGO_TARGET_DIR` 可覆盖。

macOS 默认构建 `.app`，Linux 默认构建 `.deb`、`.rpm` 与 `.AppImage`，Windows 生成 NSIS 安装包。macOS Intel 正式包在 x64 runner 上原生构建。源码运行与打包产物都使用系统 WebView，不包含 Node.js/Electron。

## 开源模块与可选官方覆盖层边界

- `crates/quark-core`（AGPL-3.0-only）：独立账号会话、API、文件操作、云工具、设置、加密存储与离线 `hub.rs` 诊断空桩（仅官方预编译发行版在构建期注入可选的私有 `hub.rs` 在线服务覆盖层）。
- `crates/quark-transfer`（**全量 AGPL-3.0-only**）：
  - 包含持久化任务队列与状态管理（`manager/`）、跨平台路径与 Range 清洗（`protocol.rs`），以及完整内置的开源高速传输引擎（`engine/`，`ENGINE_KIND = "open-source"`）；
  - 内置引擎覆盖 HTTP/1.1 独立下载池、4 工况自适应下载并发调度、多 IPv4 轮询与单 IP EWMA 慢节点降权（`dns_pool.rs`）、`< 384 MiB` 硬分片上限、仅尾部投机对冲（tail-only speculative hedging）、流水线预授权上传、快传通道与真断点续传；
  - 公开源码构建无需任何私有源码即可编译并运行完整高速传输与全部测试；历史遗留的 `--features proprietary-engine` 与 `QDL_REQUIRE_PROPRIETARY_ENGINE=1` 作为向后兼容的无副作用空操作保留，以确保既有 CI/发版脚本平滑兼容。
- `crates/quark-agent`（AGPL-3.0-only）：Agent 工具层（20 个工具，含 `delete_entries`）、本机 MCP 网关、内置对话与脱敏审计日志。
- `crates/quark-app` / `crates/quark-web` / `crates/quark-android`（AGPL-3.0-only）：桌面、无头 Web 与 Android 共享应用编排、静态 Web 服务与 16KB 页对齐 JNI 桥接。
- `src-tauri`（AGPL-3.0-only）：原生窗口、登录、系统对话框、受限 IPC 命令与生命周期。
- `src/renderer`（AGPL-3.0-only）：桌面与 Web 前端界面、Tauri bridge 与虚拟列表。

`core` / `transfer` 不依赖 Tauri。登录窗口的远端页面没有本地系统命令权限；仅打包主界面允许调用完整桥接。Cookie 只保存在本机加密资料目录，禁止提交资料目录、签名链接、凭据或任何私有源码覆盖文件。

登录绑定在换号或重新扫码时改变、普通 Cookie 轮换时保留；中断任务重启后为暂停，不自动访问云端。退出先保存暂停状态，最长等待 8 秒；提交中断的不确定阶段保留待核对记录，不自动重复创建上传。

## 验证边界

- `npm test` 使用受控 Chrome fixture；`verify:native` 使用系统 WebView 并走 Rust IPC。在没有桌面会话的 Linux 环境，可运行 `dbus-run-session -- xvfb-run -a npm run verify:native`。
- 公开仓库 CI（`p0-compatibility.yml`）直接验证包含完整开源高速传输引擎的纯公开 AGPL 构建；官方发版流水线（`release.yml`）在此基础上通过 `scripts/stage-official-engine.mjs` 仅注入可选的官方私有 Hub 服务覆盖层（`hub.rs`）并执行全量编译与单测（保留 `--features proprietary-engine` 与 `QDL_REQUIRE_PROPRIETARY_ENGINE=1` 兼容参数），缺失官方 Hub 覆盖层时硬失败中断。
- 用户资料采用本机随机密钥加密，不调用系统钥匙串或要求系统密码；同目录密钥不能防御拥有相同文件权限的进程。备份需同时保管密文与密钥。

## 官方构建与提交核对

- 维护者在提交前运行 `npm run check:git-identity`。命令使用当前 GitHub CLI 的认证账号核对实际 Git Author 和 Committer。提交后可运行 `npm run check:git-identity -- --ref HEAD` 核对已写入对象。已发布的旧对象按原哈希保留。
- 发布工作流要求标签指向使用仓库所有者 GitHub noreply 地址创建的提交。第三方 Actions 固定到完整 SHA。更新固定版本时应单独审查与运行跨平台兼容检查。
- 受保护的 `official-build` 环境提供官方私有 Hub 覆盖层凭据（`QDL_PRIVATE_OVERLAY_B64` 与解压后 SHA-256 `QDL_PRIVATE_OVERLAY_SHA256`）。由于高速传输引擎已全面开源并内置于公开仓库 `crates/quark-transfer/src/engine/`，`scripts/stage-official-engine.mjs` 仅校验并写入官方 `hub.rs` 覆盖层，同时对旧版工作流可能传入的 `QDL_PRIVATE_ENGINE_REF` 保持向后兼容并自动清理任何残留的临时目录。
- `official-release` 环境承载 Hub 部署凭据。仓库管理者应配置这两个环境的版本标签规则，并将对应 Secrets 从仓库范围迁入环境范围，再恢复在线发布。GitHub 环境的审批与规则由仓库所有者设置。


## 本地性能验收

- 下载并发对照使用回环服务，分别模拟全连接共享总速率与每条连接独立速率。比较时固定源文件、分片、连接上限和校验口径。官方测试用例还实际通过引擎跑两个模型并校验所有下载字节。
- 本地原生冒烟报告记录 WebView 导航到界面就绪的耗时 `uiReadyMs`。使用新的资料目录重复运行可比较冷启动，同一批结果使用中位数。这个数值以 WebView 导航为起点。
- Release 构建除 LTO 与符号剥离外，还会重映射工作区/构建缓存编译路径并校验不含残留调试符号或旧版私有暂存路径标记，确保产物路径整洁。原路径仍可在调试构建查阅。

## Beta 与正式版

- 例如 `v1.3.8-beta.1` 为 Beta，同一版本的后续候选依次用 `-beta.2` 等。Beta 可按天提供，GitHub 标记为预发行，Hub 仅向主动选择 Beta 的客户端提供。无法满足直链更新的安装形式可打开对应 GitHub 发布页。
- 推送 Beta 标签后，按该标签手动运行发布工作流（`workflow_dispatch`）执行跨平台构建、安装包验收与统一 SHA-256 审计；确认发布时勾选 `publish` 即可同步推送至 GitHub 与 Hub 双通道。正式版通常每 3–7 天发布，手动触发发布工作流时传入正式标签及同主版本号的已验收 Beta 标签，例如 `v1.3.8` 与 `v1.3.8-beta.1`。工作流核对公开源码、依赖锁和各构建环境的官方 Hub 覆盖层输入摘要，允许版本字段与 CHANGELOG 在提升时更新。每次发布生成 `BUILD_INPUTS.sha256`，可用于核对候选使用的官方 Hub 覆盖层一致性。
- 在 Beta 启用 Hub 直链前，需要先更新 Hub 到支持独立发布通道的版本。保持原有正式版为活动版本并检查两种签名清单，确认旧客户端默认收到正式版。两个通道分别更新，切换后不会自动降级。所有计划均按验收进度执行。
