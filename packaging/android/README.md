# Android Obtainium Update Configuration

本目录维护夸克网盘极简版（Quark Drive Lite）的 [Obtainium](https://github.com/ImranR98/Obtainium) 一键导入配置：[`obtainium.json`](obtainium.json)，用于在 Android 8.0–16 设备上直接跟踪官方 GitHub Releases 并自动检测、下载更新。

## 配置说明

- **包名 (`id`)**：`cn.quarkdrive.lite`
- **更新源 (`overrideSource`)**：`GitHub`（`https://github.com/xiaodianshiuwu/QuarkDriveLite`）
- **APK 匹配正则 (`apkFilterRegEx`)**：`QuarkDriveLite-.*-Android-universal\.apk`（支持 `arm64-v8a` + `armeabi-v7a` 与 16KB 页对齐通用正式签名包）
- **预发布通道 (`includePrereleases`)**：`true`（含 `v1.6.0-beta.*` 等 Beta 预发布；若仅需稳定版，可在导入后手动关闭「包含预发布版本」）
- **Tag 严格校对 (`verifyLatestTag`)**：`false`

## 在 Obtainium 中导入

1. 在手机上安装并打开 **Obtainium**。
2. 进入 **导入/导出（Import/Export）→ Obtainium 导出（Import App JSON）**，或将 [`obtainium.json`](obtainium.json) 复制到手机后导入：
   - 也可直接打开 Raw 文件复制 JSON 内容，在 Obtainium 中选择「从剪贴板导入」：
     `https://raw.githubusercontent.com/xiaodianshiuwu/QuarkDriveLite/main/packaging/android/obtainium.json`
3. 确认应用信息为 **夸克网盘极简版**（`cn.quarkdrive.lite`）后保存，点击「安装 / 更新」即可自动拉取最新通用 APK。

> 提示：官方 Release APK 均采用正式发布签名并附带 `SHA256SUMS.txt`；若之前安装过不同签名的本地调试包（`.debug`），需先卸载旧调试版或并行安装。
