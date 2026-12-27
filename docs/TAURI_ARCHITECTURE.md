# Tauri 2 + Rust 开源架构说明

Quark Drive Lite 采用单一 Rust Workspace 与无侧车原生架构，客户端全部自有代码（含完整高速传输引擎）统一采用 **`AGPL-3.0-only`** 开源，仅与可选的作者私有在线 Hub 服务覆盖层隔离：

- `src/renderer`（**AGPL-3.0-only**）：打包内置桌面与 Web 前端、虚拟列表、文件工作台、云工具与 `window.qk` 适配层。渲染层不包含任何账号凭据或直连网络代码。
- `src-tauri`（**AGPL-3.0-only**）：原生窗口管理、最小权限 IPC 白名单（`qk_call` 仅对受信任主窗口开放，远端登录窗口零本地权限）、登录 Cookie 采集、系统对话框、单实例锁温和退出（无崩溃弹窗）及跨平台更新安装器协调。
- `crates/quark-core`（**AGPL-3.0-only**，仅官方发行版可选注入私有 `hub.rs` 覆盖层）：与桌面壳解耦的夸克官方 HTTP/API 客户端、Cookie 轮换、QCK2 AES-256-GCM 加密会话/设置存储（含跨平台原子写入重试）、云工具接口及通用调优参数载体（`tuning.rs`）。
  - 公开源码构建内置离线 `hub.rs` 空桩（零远端服务器地址与外连）；
  - 官方预编译发行版通过 Release CI 注入可选的私有 `hub.rs`（Ed25519 清单验签 + SHA-256 更新下载 + X25519/AES-256-GCM 加密零 PII 诊断与反馈，正式版默认关闭、拒绝即零外传）。
- `crates/quark-transfer`（**全量 AGPL-3.0-only**）：
  - **调度壳与协议**：`lib.rs`、`manager/`（持久化队列、任务生命周期、批量重排与状态事件分发）、`protocol.rs`（跨平台文件名/路径清洗与 Content-Range 校验）及 `build.rs`（构建完整性检查，兼容保留历史无副作用特性 `proprietary-engine` 与 `QDL_REQUIRE_PROPRIETARY_ENGINE=1`）。
  - **内置完整开源高速传输引擎**（`src/engine/`，`ENGINE_KIND = "open-source"`）：HTTP/1.1 独立下载池、4 工况自适应下载并发调度、多 IPv4 轮询与单 IP EWMA 慢节点降权（`dns_pool.rs`）、`< 384 MiB` 硬分片上限、仅尾部投机对冲（tail-only speculative hedging）、流水线预授权上传、全局连接与缓冲预算、卡死检测自愈、快传通道（`fast_transfer.rs`）、OSS 协议封装（`oss_protocol.rs`）与增量 SHA-1 前缀算法（`sha1_state.rs`）。
- `crates/quark-agent`（**AGPL-3.0-only**）：目录白名单策略、20 个网盘与传输工具（通过 `TransferManager::call` 接口调用）、内容绑定计划、加密配置、审计日志、内置对话及本地鉴权 MCP 网关（Unix socket / Windows named pipe，默认关闭）。

- `crates/quark-app`（**AGPL-3.0-only**）：桌面、Web 与 Android 共用的应用层，依赖 Core、Agent 和 Transfer 接口。负责可选功能的配置、运行状态、启停和任务准入。
- `crates/quark-web`（**AGPL-3.0-only**）：无桌面的独立运行方式。静态编译相同的应用层、渲染层和开源高速传输引擎，保留既有回环服务、访问密钥与请求源校验。同一资料目录仍由进程锁独占。
- `crates/quark-android` & `android/`（**AGPL-3.0-only**）：16KB 页对齐 Android JNI 桥接、本地鉴权媒体代理与 Kotlin + Jetpack Compose 原生移动端，共享同一套 Rust 核心与开源高速传输引擎。

## 功能生命周期

| 功能 | 配置与依赖 | 启停 |
| --- | --- | --- |
| 分享外链、云解压 | Core 的加密设置、登录会话与请求池 | 入口检查开关，按需执行。关闭撤销在途请求并等待请求退出，前端移除弹窗和本地轮询。 |
| 剪贴板识别 | 原生宿主，识别依赖外链 | 仅在启用时注册焦点探测。关闭后清理订阅。 |
| AI 实验室 | Agent 授权与共享 Core/Transfer；对话保留原有直连和禁止重定向策略 | 网关按已保存授权恢复，对话首次调用时初始化。关闭时取消模型调用，等待网关和连接退出，移除桥接凭据文件。 |
| 在线播放、图片查看、文本阅读 | Core 登录会话、按模块签发的随机票据 | 首次打开时加载预览界面。关闭和切换账号撤销票据，关闭模块取消进行中的响应。文本只返回受限纯文本。 |
| 全盘分类 | Core 的分类接口 | 开关关闭后停止请求、退出分类并清理分类历史。 |
| 登录保活 | 共享的 FeatureSettings | 启用时启动一个调度任务，关闭后结束。 |
| 作者服务器 | 独立授权与原有 Hub 客户端 | 入口由授权状态控制，后端沿用 Beta.4 的 Hub 生命周期，预设不改变其授权。 |

视频请求直接使用已登录的官方服务。Rust 将单层 HLS 清单重写为本地编号，拒绝不支持的加密和分层清单。Tauri 使用自定义协议与二进制 IPC，Web 使用已认证的同源接口。桌面不新增 HTTP 监听端口。播放器库随客户端打包，打开视频时才加载。

将一个新功能加入 `crates/quark-core/src/features.rs` 的静态清单并指定稳定的配置键。无状态功能在 RPC 入口借用 Core 的 `run_feature`。需要长期持有资源的功能由 `quark-app` 中对应的业务模块拥有句柄，使用现有运行时，关闭后等待任务退出。桌面专用行为留在 Tauri 宿主。渲染资源通过 `feature-*.js` 懒加载，挂载时注册订阅，卸载时清理。增加资源时同步更新 Web 静态路由和两个签名界面资产清单。

模块选择作用于业务入口。传输调度、网络流、分片、校验和落盘仍由内置开源高速引擎处理。关闭外链导入会停止新增外链任务，已入队任务继续按下载器的生命周期运行。独立的模型客户端、HTTP/1.1 CDN 池与作者服务客户端分别维持已存在的代理、重定向、验签与传输策略。

## 运行时安全与生命周期不变量

- 无 Electron、无 Node 运行时侧车，桌面产物完全由 Rust 原生二进制与系统 WebView 构成。
- 单实例资料锁（`app.lock`）防止多进程并发破坏会话与任务存储；冲突时友好提示并正常退出（退出码 0），不触发系统崩溃报告。
- 优雅退出先通知执行器暂停并落盘检查点；异常中断重启后任务默认保持暂停态，不自动修改云端数据。

更多产品需求见 [`PRODUCT.md`](PRODUCT.md)，完整开源与可选官方覆盖层边界见 [`../LICENSING.md`](../LICENSING.md)。
