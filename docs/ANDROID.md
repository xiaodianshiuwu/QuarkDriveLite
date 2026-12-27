# Quark Drive Lite · Android 原生客户端说明（Kotlin + Jetpack Compose + Rust）

Quark Drive Lite Android 端采用 **Kotlin + Jetpack Compose (Material 3) + Media3 ExoPlayer + Coil + SAF/MediaStore + ForegroundService** 作为原生界面与系统集成层，并通过 **`crates/quark-android`** JNI 共享桌面端 100% 同一套开源 Rust 核心（`quark-core`、`quark-app`、`quark-transfer` 及内置 `AGPL-3.0-only` 高速传输引擎）。

---

## 1. 架构总览

```text
android/ (Kotlin 2.1 + Jetpack Compose Material 3)
├── MainActivity.kt               # Edge-to-Edge 宿主页、系统分享接收 (ACTION_SEND/SEND_MULTIPLE)、外链 DeepLink、画中画 (PiP)
├── ui/
│   ├── MainViewModel.kt          # 统一 UDF 状态管理（文件/传输/外链/预览/云工具/设置/剪贴板探测）
│   └── screens/
│       ├── LoginScreen.kt        # 桌面 UA WebView 单机短信/微信登录 + 纯 Compose 离线矢量二维码 + 手动 Cookie
│       ├── FilesScreen.kt        # 账号资料卡、搜索、面包屑、列表/网格、排序、长按多选、批量操作、目录选择器、新建分享
│       ├── TransfersScreen.kt    # 实时聚合速率、快传/普通通道徽章与一键切换、41020 一键转存、导出系统「下载」
│       ├── ShareScreen.kt        # 夸克外链导入、子目录浏览、保存到网盘、免转存直连下载、我的分享管理
│       ├── PreviewScreens.kt     # Media3 全屏沉浸/倍速/画质/PiP 音视频播放 + Coil 双指缩放图库 + 文档分页/文本阅读
│       ├── CloudToolsScreens.kt  # 空间占用分类明细、云端回收站、压缩包云解压、23 项功能管理、脱敏诊断日志
│       └── SettingsScreen.kt     # 主题切换、并发与快传配置、剪贴板外链本地探测、账号与内核版本信息
├── storage/AndroidStorageHelper.kt     # SAF 单文件/多文件/整文件夹递归暂存、MediaStore 公共下载导出、FileProvider 打开与分享
├── storage/BackgroundKeepAliveHelper.kt # 12 大国产/原生 ROM 识别、一键电池无限制/自启动/通知权限跳转与锁定后台指引
├── service/TransferForegroundService.kt # dataSync 前台服务、WakeLock/WifiLock、通知栏实时速率/进度/ETA/展开明细与一键暂停续传
└── bridge/QuarkNativeBridge.kt   # 协程安全 JNI 调用与统一异常映射

crates/quark-android/ (Rust cdylib -> libquark_android.so, 16KB 页对齐)
├── 共享 quark-core / quark-app / quark-transfer（含完整开源高速传输引擎）
├── 内置 127.0.0.1 随机 256-bit Token 鉴权本地媒体代理（供 Media3 HLS/Range、Coil 图片、文档分页直连）
├── Android 专属 Hub 资产隔离（android-arm64-apk，杜绝误推桌面安装包）
└── Panic-Safe JNI 入口与优雅停机断点落盘
```

---

## 2. 系统要求与亮点能力

- **系统兼容范围**：最低支持 **Android 8.0（API 26）**，完整覆盖 **Android 8.0–16（API 26–35+）**（果断放弃过旧的 Android 7.x 及以下版本）；支持 `arm64-v8a` + `armeabi-v7a` 双架构通用 APK，原生通过 **Android 15 / 16 16KB 页大小对齐**与 **API 26 零 `LIBC_P+` 符号审计**。
- **全新 A1 现代界面**：默认启用简洁高效的 A1 布局（首页概览、单手直达、紧凑可展开传输队列），并可在设置中随时无损切回经典旧版。
- **国产/原生 ROM 一键后台保活与实时通知栏进度**：
  - 自动识别小米 HyperOS/MIUI、华为 HarmonyOS/EMUI、荣耀 MagicOS、OPPO ColorOS、一加、真我、vivo/iQOO OriginOS、三星 One UI、魅族 Flyme、联想 ZUI、努比亚红魔及原生 Android，在「设置 → 后台保活与通知栏实时进度」提供实时授权状态检测与**一键跳转电池无限制、自启动/后台管理、通知权限及按机型定制的多任务卡片锁定指引**；
  - 集成 `FOREGROUND_SERVICE_DATA_SYNC` 前台服务 + `PARTIAL_WAKE_LOCK` / `WifiLock`，锁屏或切后台时持续传输并在通知栏实时展示上传/下载图标、总进度条、实时上下行速率、已传/总字节、剩余时间（ETA）、展开多任务明细及一键暂停/继续按钮，并完整适配 Android 15 `onTimeout` 6 小时配额优雅暂停续传提醒。
- **Android 系统深度联动**：
  - 从微信、相册或任意文件管理器通过系统「分享」菜单直接上传单个或多个文件到网盘；
  - 点击浏览器或聊天里的 `https://pan.quark.cn/s/...` 链接可直接唤起「外链导入」页；
  - 下载完成可一键导出至系统公共目录 `Download/QuarkDriveLite/`，或通过 `FileProvider` 直接调用本机应用打开/分享。

---

## 3. 本地构建与测试

### 前置条件
- **Rust**（已安装 `aarch64-linux-android`、`x86_64-linux-android` 或 `armv7-linux-androideabi` 目标）
- **JDK 17 / 21**
- **Android SDK & NDK**（已设置 `ANDROID_HOME` 或位于 `~/Library/Android/sdk`）

### 一键构建脚本

```sh
# 1. 编译 ARM64 Rust 核心 + 运行 Kotlin JVM 单元测试 + 打 Debug APK（内置完整开源高速传输引擎）
node scripts/build-android.mjs --abi arm64-v8a --test

# 2. 构建双架构通用 Release APK（ARM64 + ARMv7，兼容 Android 8.0–16）
node scripts/build-android.mjs --abi arm64-v8a,armeabi-v7a --release --test

# 3. 仅运行 Rust 侧 Android 桥接与本地媒体代理单测（本机直接跑）
cargo test -p quark-android

# 4. 兼容参数（--proprietary 作为无副作用兼容开关保留）
node scripts/build-android.mjs --abi arm64-v8a --release --proprietary
```

### 公开源码构建说明
与 PC 桌面端一致，公开仓库中直接构建的 Android APK 即包含完整的原生 UI、登录、文件管理、外链浏览与免转存直下、在线音视频/图片/文档/文本预览、云解压、回收站、空间明细、队列持久化以及**完整开源 `AGPL-3.0-only` 高速下载/上传与快传引擎（`engineKind = "open-source"`）**，仅不包含可选的作者私有在线 Hub 服务覆盖层。`--proprietary` 参数保留为向后兼容的空操作别名。
