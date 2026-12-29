# Windows Scoop Manifest

本目录维护夸克网盘极简版（Quark Drive Lite）的官方 [Scoop](https://scoop.sh/) 便携版清单：[`quark-drive-lite.json`](quark-drive-lite.json)。

## 安装包特性

- 拉取官方免安装便携压缩包 `QuarkDriveLite-<version>-Windows-x64-Portable.zip`（如后续提供 `Windows-arm64-Portable.zip`，同步脚本会自动生成 `architecture.arm64`）
- 自动提取内部顶层目录 `夸克网盘极简版-v<version>-便携版`，并为 `夸克网盘极简版.exe` 创建开始菜单快捷方式 **Quark Drive Lite**
- 配置标准 `checkver`（GitHub Releases）与 `autoupdate`（自动从同版本 `SHA256SUMS.txt` 提取校验值）
- 依赖 Windows 10/11 系统内置的 Microsoft Edge WebView2 运行时

## 安装方式（Windows PowerShell）

### 直接从本地清单或 Raw URL 安装

```powershell
# 克隆本仓库后本地安装
scoop install .\packaging\scoop\quark-drive-lite.json

# 或直接通过 GitHub Raw 地址安装
scoop install https://raw.githubusercontent.com/xiaodianshiuwu/QuarkDriveLite/main/packaging/scoop/quark-drive-lite.json
```

### 加入自定义 Bucket

可将 `quark-drive-lite.json` 放入独立 Scoop Bucket 仓库的 `bucket/` 目录，用户即可通过 `scoop bucket add ... && scoop install quark-drive-lite` 管理与更新。

## 维护者同步命令

```bash
node scripts/sync-packaging-manifests.mjs \
  --version <ver> --tag v<ver> --date <YYYY-MM-DD> --sha256sums <SHA256SUMS.txt>

node scripts/sync-packaging-manifests.mjs --check
```
