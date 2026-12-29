# macOS Homebrew Cask Packaging

本目录维护夸克网盘极简版（Quark Drive Lite）的官方 Homebrew Cask 定义：[`Casks/quark-drive-lite.rb`](Casks/quark-drive-lite.rb)。

## 架构与系统要求

- **最低系统版本**：macOS 11 Big Sur 及以上（`depends_on macos: ">= :big_sur"`）
- **Apple Silicon (`arm64`)**：拉取官方 `QuarkDriveLite-<version>-macOS-arm64.dmg`
- **Intel (`x86_64`)**：拉取官方 `QuarkDriveLite-<version>-macOS-x64.zip`（后续若发布 `macOS-x64.dmg`，同步脚本可自动切换）

## 安装方式

### 方式一：本地 Cask 直接安装（克隆本仓库后）

```bash
# 当前构建尚未经过 Apple 公证，推荐核对 SHA-256 后带 --no-quarantine 安装
brew install --cask --no-quarantine ./packaging/homebrew/Casks/quark-drive-lite.rb
```

### 方式二：作为自定义 Tap 分发

若将本目录同步至 `homebrew-quark-drive-lite` 等独立 Tap 仓库（保持 `Casks/quark-drive-lite.rb` 结构）：

```bash
brew tap xiaodianshiuwu/quark-drive-lite
brew install --cask --no-quarantine quark-drive-lite
```

### 首次启动 Gatekeeper 提示

安装包当前未使用 Apple Developer ID 签名/公证。若安装时未传 `--no-quarantine` 且系统提示无法验证开发者，请在确认来自官方 GitHub Release 并核对 SHA-256 后执行：

```bash
xattr -dr com.apple.quarantine "/Applications/QuarkDriveLite.app"
```

### 彻底卸载（含缓存与配置）

```bash
brew uninstall --cask --zap quark-drive-lite
```

## 维护者校验与同步

```bash
# Ruby 语法检查
ruby -c packaging/homebrew/Casks/quark-drive-lite.rb

# 仓库全量打包清单一致性校验
node scripts/sync-packaging-manifests.mjs --check

# 从 SHA256SUMS.txt 同步生成新版本清单（若提供 --macos-x64-dmg-sha256 或 SHA256SUMS.txt 含 macOS-x64.dmg 将自动切换 Intel 资产）
node scripts/sync-packaging-manifests.mjs \
  --version <ver> --tag v<ver> --date <YYYY-MM-DD> --sha256sums <SHA256SUMS.txt>
```
