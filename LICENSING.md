# Quark Drive Lite 授权架构与开源边界说明 · Licensing Guide

Copyright © 2026 xiaodianshiuwu

Quark Drive Lite 客户端全部自有代码——**包括完整的高速传输引擎（`crates/quark-transfer/src/engine/`）**、桌面与 Web 前端、Tauri 桌面壳、Android 原生客户端与 JNI 桥接、网盘业务核心、云工具及 AI / MCP 子系统——均以标准 **GNU Affero General Public License v3.0 only (`AGPL-3.0-only`)** 在本仓库完全开源。

当前仅作者私有的**可选在线 Hub 服务覆盖层及服务端基础设施**（官方更新、公告、反馈、脱敏诊断客户端覆盖层 `hub.rs` 及 VPS 服务端）保持独立闭源。本文件说明各组件的许可证归属、开源与可选官方服务边界、官方预编译发行版的双重授权机制及历史版本处理原则。本文件为说明性文档，不修改或限制标准 `LICENSE`（GNU AGPL-3.0）的任何条款。

---

## 1. 组件授权边界总览

| 组件类别 | 涵盖范围 | 授权协议 | 源码公开情况 |
|---|---|---|---|
| **公开项目自有代码（完整客户端与高速传输引擎）** | 完整桌面/Web 前端 UI（`src/renderer`）、Tauri 桌面壳与 IPC 契约（`src-tauri`）、Android 原生客户端与 JNI 桥接（`android/`、`crates/quark-android`）、网盘 API / 会话 / 加密存储 / 云工具（`crates/quark-core` 公开主体及离线 `hub.rs` 空桩）、**完整传输任务调度/持久化与高速传输引擎**（`crates/quark-transfer`，含 `src/engine/` 内的 HTTP/1.1 独立下载池、4 工况自适应下载并发、多 IPv4 轮询 + 单 IP EWMA 慢节点降权、`< 384 MiB` 硬分片上限、仅尾部投机对冲、流水线预授权上传、快传通道与真断点续传）、共享应用层（`crates/quark-app`）、无桌面 Web 服务（`crates/quark-web`）、AI 实验室与 MCP / Agent 子系统（`crates/quark-agent`）、测试脚本、构建工具与项目文档 | **`AGPL-3.0-only`**（见根目录 [`LICENSE`](LICENSE)） | **完全公开**于本仓库 |
| **作者私有在线服务覆盖层（可选）** | 官方服务器客户端接入实现（私有 `hub.rs` 覆盖层：签发更新校验、公告、双向反馈与可选脱敏诊断）、私有安全防滥用体系、VPS 服务端与管理后台、服务端安全配置 | **独立专有许可**（作者保留所有权利） | **闭源**（独立于开源客户端；客户端源码无需此覆盖层即可完整编译与高速传输） |
| **第三方开源依赖与对照材料** | Rust 锁定外部依赖树、Node 开发期构建工具（`@tauri-apps/cli`、`hls.js` 等）、`reference/` 协议对照源码（`alist`、`OpenList`） | **保留各自原始许可证**（详见 [`THIRD_PARTY_LICENSES.md`](THIRD_PARTY_LICENSES.md)） | 遵循上游各自协议 |

---

## 2. 公开仓库（`AGPL-3.0-only`）

- 除上述明确列出的可选作者私有在线 Hub 服务覆盖层、服务端设施及第三方代码外，本公开仓库中所有项目自有代码（含完整的高速下载/上传与快传引擎 `crates/quark-transfer/src/engine/`、`ENGINE_KIND = "open-source"`）均统一采用标准 **`AGPL-3.0-only`** 许可证（见根目录 [`LICENSE`](LICENSE)）。
- **无额外商业限制**：本项目不采用自定义非商业条款，完全尊重并保留标准 `AGPL-3.0-only` 所允许的一切合法使用、修改、商业应用及再分发权利（前提是履行 AGPL-3.0 义务，包括保留版权声明、以相同协议开源衍生代码，以及在提供网络交互服务时按第 13 条提供对应源码）。
- **纯公开源码构建说明**：本公开仓库无需作者私有服务器或任何闭源源码，即可独立编译、启动、执行**全功能高速下载/上传与快传**，并运行全部公开测试（`npm run check`、`cargo test --workspace --locked`、`npm test`、`npm run verify:native`）。公开构建默认内置离线 `hub.rs` 空桩，不向作者服务器发起任何连接。历史遗留的 `proprietary-engine` Cargo 特性与 `QDL_REQUIRE_PROPRIETARY_ENGINE=1` 环境变量作为向后兼容的无副作用空操作保留。

---

## 3. 官方预编译发行版（双重授权说明）

> **重要区分**：GitHub Releases 与官方更新通道发布的预编译安装包在 **AGPL-3.0-only 开源客户端主体（含完整开源传输引擎）** 之上，额外集成了**可选的作者私有在线 Hub 服务覆盖层**（正式版默认关闭连服开关），因此**官方预编译发行版包含专有在线服务覆盖层，并非纯开源软件**。

- **双重授权合法性**：截至架构迁移基准提交，本仓库全部历史提交均为作者 `xiaodianshiuwu` 单一版权人独立创作，且项目全部第三方依赖中不存在任何 GPL / AGPL / SSPL 强传染性库（详见 [`THIRD_PARTY_LICENSES.md`](THIRD_PARTY_LICENSES.md)）；后续外部贡献者通过 [`CLA.md`](CLA.md) 授予作者对应的双重授权许可。
- 因此，作为全部自有代码的版权人，作者依法同时：
  1. 将完整客户端与高速传输引擎以标准 **`AGPL-3.0-only`** 协议向社区完全公开发布；
  2. 将额外包含可选官方在线 Hub 服务覆盖层的**官方预编译发行版**以独立软件使用许可（见 [`docs/OFFICIAL_RELEASE_EULA.md`](docs/OFFICIAL_RELEASE_EULA.md)）免费提供给终端用户使用，同时完整履行所有第三方依赖（含未修改的 MPL-2.0 Crate）的署名与源码告知义务。
- 官方发行版采用独立许可发布，**绝不影响**任何用户根据 [`LICENSE`](LICENSE) 对本公开仓库全部代码（含完整高速传输引擎）享有的 `AGPL-3.0-only` 权利。

---

## 4. 高速传输引擎全面开源说明与保留边界

- **高速传输引擎已全面开源**：此前独立维护的高速下载、高速上传、快传调度与动态调优引擎现已完全合入本仓库 [`crates/quark-transfer/src/engine/`](crates/quark-transfer/src/engine/)，采用 **`AGPL-3.0-only`** 许可公开，**不再需要向作者单独申请传输引擎源码访问**。开发者可直接阅读、审计、编译并按 AGPL-3.0-only 参与改进。
- **仍保留私有的范围**：仅作者运营的官方在线 Hub 服务端基础设施（VPS 服务端、管理后台、私有防滥用策略与安全配置）以及官方发行版中的可选私有 `hub.rs` 客户端覆盖层继续保持闭源，不对外开放源码。

---

## 5. 历史版本与旧 MIT 授权说明

- 本项目 **`v1.3.6` 及之前的历史公开版本**曾以 MIT 许可证发布于本仓库。
- 历史版本已公开发布代码的 MIT 授权继续有效。GitHub 逐版本保留旧版发行记录，历史页只保留版本资料。仓库曾清理含私有组件的 Git 历史。
- 本次开源整合与 `AGPL-3.0-only` 授权适用于**本次变更提交及之后的所有公开代码（含完整传输引擎）与新版本演进**。
