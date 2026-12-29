# Windows Winget Multi-File Manifest

本目录维护夸克网盘极简版（Quark Drive Lite）的标准 **Windows Package Manager (Winget) v1.6.0** 多文件清单，路径结构完全对齐官方 `microsoft/winget-pkgs` 仓库规范：

```text
packaging/winget/manifests/x/xiaodianshiuwu/QuarkDriveLite/<version>/
├── xiaodianshiuwu.QuarkDriveLite.yaml               # version 清单
├── xiaodianshiuwu.QuarkDriveLite.installer.yaml     # installer 清单（NSIS 用户级静默 /S，大写 SHA256）
├── xiaodianshiuwu.QuarkDriveLite.locale.zh-CN.yaml  # 默认语言（简体中文）
└── xiaodianshiuwu.QuarkDriveLite.locale.en-US.yaml  # 英文语言描述
```

## 本地安装与验证（Windows 10/11）

```powershell
# 1. 验证多文件清单格式与架构
winget validate --manifest .\packaging\winget\manifests\x\xiaodianshiuwu\QuarkDriveLite\1.6.0-beta.1

# 2. 开启本地清单支持并测试安装（NSIS 用户级安装，无需管理员权限）
winget settings --enable LocalManifestFiles
winget install --manifest .\packaging\winget\manifests\x\xiaodianshiuwu\QuarkDriveLite\1.6.0-beta.1
```

## 提交到官方 `microsoft/winget-pkgs`

正式版发布后，可将对应版本的 4 个 YAML 文件直接复制到 `microsoft/winget-pkgs` 仓库的同路径下提交 PR，或使用 `wingetcreate` / GitHub Actions 自动同步。

> **注意**：Winget 规范要求 `InstallerSha256` 必须为 **64 位大写十六进制**，`scripts/sync-packaging-manifests.mjs` 已在生成和 `--check` 阶段自动强制校验。

## 维护者同步命令

```bash
node scripts/sync-packaging-manifests.mjs \
  --version <ver> --tag v<ver> --date <YYYY-MM-DD> --sha256sums <SHA256SUMS.txt>

node scripts/sync-packaging-manifests.mjs --check
```
