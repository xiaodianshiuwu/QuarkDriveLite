package cn.quarkdrive.lite.ui.screens

import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.rounded.Logout
import androidx.compose.material.icons.rounded.*
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.dp
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.compose.LifecycleEventEffect
import cn.quarkdrive.lite.data.optNonNullString
import cn.quarkdrive.lite.storage.BackgroundKeepAliveHelper
import cn.quarkdrive.lite.ui.MainViewModel
import cn.quarkdrive.lite.ui.theme.QuarkAmber
import cn.quarkdrive.lite.ui.theme.QuarkGreen
import cn.quarkdrive.lite.ui.theme.QuarkRed

@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun SettingsScreen(vm: MainViewModel) {
    val context = LocalContext.current
    val auth by vm.auth.collectAsState()
    val settings by vm.settings.collectAsState()
    val appInfo by vm.appInfo.collectAsState()
    val hub by vm.hubUi.collectAsState()
    var confirmLogout by remember { mutableStateOf(false) }
    var keepAliveGuide by remember { mutableStateOf(BackgroundKeepAliveHelper.inspect(context)) }
    var showGuideSteps by remember { mutableStateOf(false) }

    LifecycleEventEffect(Lifecycle.Event.ON_RESUME) {
        keepAliveGuide = BackgroundKeepAliveHelper.inspect(context)
    }

    val theme = settings.optNonNullString("theme", "system").ifBlank { "system" }
    val fastTransfer = settings.optNonNullString("downloadChannel") == "fast"
    val allowHttpTransfer = settings.optBoolean("allowHttpTransfer", false)
    val clipDetect = settings.optBoolean("clipboardShareDetect", true)
    val downloadStrategy = settings.optNonNullString("downloadStrategy", "auto").ifBlank { "auto" }
    val parallel = settings.optInt("downloadParallel", 16).coerceIn(1, 24)
    var parallelDraft by remember(parallel) { mutableFloatStateOf(parallel.toFloat()) }

    Scaffold(
        topBar = {
            TopAppBar(title = { Text("设置与管理", fontWeight = FontWeight.Bold) })
        },
    ) { padding ->
        LazyColumn(
            modifier = Modifier
                .fillMaxSize()
                .padding(padding),
            contentPadding = PaddingValues(14.dp),
            verticalArrangement = Arrangement.spacedBy(12.dp),
        ) {
            item { LayoutSetting() }
            item {
                SettingsGroupCard("模块化功能与云端工具") {
                    ListItem(
                        headlineContent = { Text("功能管理（按需开关与预设）") },
                        supportingContent = { Text("控制在线预览、外链导入、快传通道、云解压等模块") },
                        leadingContent = { Icon(Icons.Rounded.Tune, contentDescription = null) },
                        trailingContent = { Icon(Icons.Rounded.ChevronRight, contentDescription = null) },
                        modifier = Modifier.clickable { vm.openFeatureManager() },
                    )
                    HorizontalDivider()
                    ListItem(
                        headlineContent = { Text("空间占用分类明细") },
                        leadingContent = { Icon(Icons.Rounded.PieChart, contentDescription = null) },
                        trailingContent = { Icon(Icons.Rounded.ChevronRight, contentDescription = null) },
                        modifier = Modifier.clickable { vm.openStorageBreakdown() },
                    )
                    HorizontalDivider()
                    ListItem(
                        headlineContent = { Text("云端回收站") },
                        leadingContent = { Icon(Icons.Rounded.Recycling, contentDescription = null) },
                        trailingContent = { Icon(Icons.Rounded.ChevronRight, contentDescription = null) },
                        modifier = Modifier.clickable { vm.openRecycleBin() },
                    )
                    HorizontalDivider()
                    ListItem(
                        headlineContent = { Text("AI 网盘助手") },
                        supportingContent = { Text("配置自定义 OpenAI 兼容模型，对话检索、统计并整理网盘文件") },
                        leadingContent = { Icon(Icons.Rounded.AutoAwesome, contentDescription = null) },
                        trailingContent = { Icon(Icons.Rounded.ChevronRight, contentDescription = null) },
                        modifier = Modifier.clickable { vm.openAiAssistant() },
                    )
                }
            }

            item {
                SettingsGroupCard("后台保活与通知栏实时进度") {
                    Column(
                        modifier = Modifier.padding(14.dp),
                        verticalArrangement = Arrangement.spacedBy(10.dp),
                    ) {
                        Row(
                            verticalAlignment = Alignment.CenterVertically,
                            horizontalArrangement = Arrangement.spacedBy(8.dp),
                        ) {
                            Icon(
                                Icons.Rounded.BatteryChargingFull,
                                contentDescription = null,
                                tint = MaterialTheme.colorScheme.primary,
                            )
                            Column(modifier = Modifier.weight(1f)) {
                                Text(
                                    "当前设备：${keepAliveGuide.romLabel}",
                                    style = MaterialTheme.typography.titleSmall,
                                    fontWeight = FontWeight.SemiBold,
                                )
                                Text(
                                    "大文件上传/下载建议开启无限制后台与通知栏进度，息屏不中断",
                                    style = MaterialTheme.typography.bodySmall,
                                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                                )
                            }
                        }

                        Row(
                            modifier = Modifier.fillMaxWidth(),
                            horizontalArrangement = Arrangement.spacedBy(8.dp),
                        ) {
                            StatusBadgeChip(
                                label = if (keepAliveGuide.batteryExempt) "电池无限制：已开启" else "电池无限制：待开启",
                                ok = keepAliveGuide.batteryExempt,
                                modifier = Modifier.weight(1f),
                            )
                            StatusBadgeChip(
                                label = if (keepAliveGuide.notificationsEnabled) "通知栏进度：已开启" else "通知栏进度：未开启",
                                ok = keepAliveGuide.notificationsEnabled,
                                modifier = Modifier.weight(1f),
                            )
                        }

                        Row(
                            modifier = Modifier.fillMaxWidth(),
                            horizontalArrangement = Arrangement.spacedBy(8.dp),
                        ) {
                            Button(
                                onClick = {
                                    if (!BackgroundKeepAliveHelper.requestIgnoreBatteryOptimizations(context)) {
                                        vm.toast("请手动在系统设置中关闭本应用的电池优化")
                                    }
                                },
                                modifier = Modifier.weight(1f),
                                contentPadding = PaddingValues(horizontal = 10.dp, vertical = 8.dp),
                            ) {
                                Text(if (keepAliveGuide.batteryExempt) "检查电池设置" else "一键电池无限制", maxLines = 1)
                            }
                            OutlinedButton(
                                onClick = {
                                    if (!BackgroundKeepAliveHelper.openOemBackgroundSettings(context)) {
                                        vm.toast("未找到厂商专属入口，请从应用详情设置后台权限")
                                    }
                                },
                                modifier = Modifier.weight(1f),
                                contentPadding = PaddingValues(horizontal = 10.dp, vertical = 8.dp),
                            ) {
                                Text("自启动 / 后台管理", maxLines = 1)
                            }
                        }

                        Row(
                            modifier = Modifier.fillMaxWidth(),
                            horizontalArrangement = Arrangement.spacedBy(8.dp),
                        ) {
                            OutlinedButton(
                                onClick = { BackgroundKeepAliveHelper.openAppNotificationSettings(context) },
                                modifier = Modifier.weight(1f),
                                contentPadding = PaddingValues(horizontal = 10.dp, vertical = 8.dp),
                            ) {
                                Text("通知栏权限设置", maxLines = 1)
                            }
                            OutlinedButton(
                                onClick = { BackgroundKeepAliveHelper.openAppDetailsSettings(context) },
                                modifier = Modifier.weight(1f),
                                contentPadding = PaddingValues(horizontal = 10.dp, vertical = 8.dp),
                            ) {
                                Text("系统应用详情", maxLines = 1)
                            }
                        }
                    }

                    HorizontalDivider()
                    ListItem(
                        headlineContent = { Text("查看本机防杀后台与锁定卡片指引") },
                        supportingContent = { Text("含多任务界面锁定后台卡片、自启动与高耗电设置步骤") },
                        leadingContent = { Icon(Icons.Rounded.Lock, contentDescription = null) },
                        trailingContent = {
                            Icon(
                                if (showGuideSteps) Icons.Rounded.ExpandLess else Icons.Rounded.ExpandMore,
                                contentDescription = null,
                            )
                        },
                        modifier = Modifier.clickable { showGuideSteps = !showGuideSteps },
                    )
                    if (showGuideSteps) {
                        Column(
                            modifier = Modifier.padding(start = 16.dp, end = 16.dp, bottom = 14.dp),
                            verticalArrangement = Arrangement.spacedBy(6.dp),
                        ) {
                            Text(
                                "1. 锁定后台卡片（防止一键清理杀进程）",
                                style = MaterialTheme.typography.labelLarge,
                                fontWeight = FontWeight.SemiBold,
                                color = MaterialTheme.colorScheme.primary,
                            )
                            keepAliveGuide.lockTaskSteps.forEachIndexed { idx, step ->
                                Text("  ${idx + 1}) $step", style = MaterialTheme.typography.bodySmall)
                            }
                            Spacer(Modifier.height(4.dp))
                            Text(
                                "2. 系统无限制后台运行配置",
                                style = MaterialTheme.typography.labelLarge,
                                fontWeight = FontWeight.SemiBold,
                                color = MaterialTheme.colorScheme.primary,
                            )
                            keepAliveGuide.backgroundSteps.forEachIndexed { idx, step ->
                                Text("  ${idx + 1}) $step", style = MaterialTheme.typography.bodySmall)
                            }
                        }
                    }
                }
            }

            item {
                SettingsGroupCard("外观与交互") {
                    Column(modifier = Modifier.padding(14.dp), verticalArrangement = Arrangement.spacedBy(8.dp)) {
                        Text("界面主题", style = MaterialTheme.typography.titleSmall, fontWeight = FontWeight.SemiBold)
                        Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                            listOf("system" to "跟随系统", "light" to "浅色", "dark" to "深色").forEach { (key, label) ->
                                FilterChip(
                                    selected = theme == key,
                                    onClick = { vm.updateSetting("theme", key) },
                                    label = { Text(label) },
                                )
                            }
                        }
                    }
                    HorizontalDivider()
                    ListItem(
                        headlineContent = { Text("剪贴板分享外链本地识别") },
                        supportingContent = { Text("仅在本机内存匹配链接，绝不上传剪贴板原文") },
                        trailingContent = {
                            Switch(
                                checked = clipDetect,
                                onCheckedChange = { vm.updateSetting("clipboardShareDetect", it) },
                            )
                        },
                    )
                }
            }

            item {
                SettingsGroupCard("传输引擎与并发") {
                    ListItem(
                        headlineContent = { Text("快传优先通道") },
                        supportingContent = { Text("开启后 >2 MiB 个人网盘下载优先尝试零污染快传，失败自动回退普通通道") },
                        trailingContent = {
                            Switch(
                                checked = fastTransfer,
                                onCheckedChange = { vm.selectDownloadChannel(it) },
                            )
                        },
                    )
                    HorizontalDivider()
                    ListItem(
                        headlineContent = { Text("强校验 HTTP/80 数据加速（可选）") },
                        supportingContent = { Text("默认关闭（全 HTTPS）；仅对无 Cookie 的 PDS 数据节点生效，校验失败自动熔断回退 HTTPS") },
                        trailingContent = {
                            Switch(
                                checked = allowHttpTransfer,
                                onCheckedChange = { vm.updateSetting("allowHttpTransfer", it) },
                            )
                        },
                    )
                    HorizontalDivider()
                    Column(modifier = Modifier.padding(14.dp), verticalArrangement = Arrangement.spacedBy(8.dp)) {
                        Text("下载并发策略", style = MaterialTheme.typography.titleSmall, fontWeight = FontWeight.SemiBold)
                        Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                            listOf(
                                "auto" to "智能自动",
                                "parallel" to "手动并发",
                                "sequential" to "单连接顺序",
                            ).forEach { (key, label) ->
                                FilterChip(
                                    selected = downloadStrategy == key,
                                    onClick = {
                                        if (key == "parallel") {
                                            vm.setDownloadStrategy("parallel", parallelDraft.toInt().coerceIn(1, 24))
                                        } else {
                                            vm.setDownloadStrategy(key)
                                        }
                                    },
                                    label = { Text(label) },
                                )
                            }
                        }
                        val isManualParallel = downloadStrategy == "parallel"
                        val strategyDesc = when (downloadStrategy) {
                            "parallel" -> "手动并发连接数：${parallelDraft.toInt()}（对新启动的下载任务生效）"
                            "sequential" -> "当前为单连接顺序模式（固定 1 连接，适合弱网或限流环境）"
                            else -> "当前为智能自动模式（引擎按文件大小与账号等级自动调整并发；切至「手动并发」可自定义连接数）"
                        }
                        Text(
                            strategyDesc,
                            style = MaterialTheme.typography.bodySmall,
                            color = if (isManualParallel) MaterialTheme.colorScheme.onSurface else MaterialTheme.colorScheme.onSurfaceVariant,
                        )
                        Slider(
                            value = parallelDraft,
                            onValueChange = { parallelDraft = it },
                            onValueChangeFinished = {
                                vm.setDownloadStrategy("parallel", parallelDraft.toInt().coerceIn(1, 24))
                            },
                            enabled = isManualParallel,
                            valueRange = 1f..24f,
                            steps = 22,
                        )
                    }
                    HorizontalDivider()
                    ListItem(
                        headlineContent = { Text("默认本地下载目录") },
                        supportingContent = { Text(appInfo.downloadDir.ifBlank { "应用专属 Downloads 目录" }) },
                        leadingContent = { Icon(Icons.Rounded.Folder, contentDescription = null) },
                    )
                }
            }

            item {
                SettingsGroupCard("作者服务、公告与一键更新") {
                    val upd = hub.updateCheck
                    val canToggleOptIn = !hub.config.telemetryRequired
                    ListItem(
                        headlineContent = { Text("连接作者更新与公告服务") },
                        supportingContent = {
                            Text(
                                if (hub.config.telemetryRequired) {
                                    "重要提醒：当前为官方 Beta 测试版，强制启用脱敏安全遥测、实时公告与更新验签服务且应用内不可关闭（绝不采集文件内容、文件名、路径与账号凭据）；如需关闭遥测请改用正式版"
                                } else {
                                    "开启后自动接收官方公告、检查 Android 新版与提交问题反馈"
                                },
                            )
                        },
                        trailingContent = {
                            Switch(
                                checked = hub.config.optIn || hub.config.telemetryRequired,
                                enabled = canToggleOptIn,
                                onCheckedChange = { vm.setHubOptIn(it, it) },
                            )
                        },
                    )
                    HorizontalDivider()
                    Column(modifier = Modifier.padding(14.dp), verticalArrangement = Arrangement.spacedBy(8.dp)) {
                        val updateSummary = when {
                            hub.checking -> "正在检查更新并校验签名…"
                            hub.downloading -> hub.downloadStatus.ifBlank { "正在下载更新包 (${hub.downloadPercent}%)…" }
                            upd?.hasUpdate == true -> "发现 Android 新版本 v${upd.latestVersion}（支持 SHA-256 验签一键安装）"
                            upd != null -> "当前 v${appInfo.version} 已是最新 Android 版本"
                            else -> "当前版本 v${appInfo.version} · 点击检查 Android 最新版本与公告"
                        }
                        Text(updateSummary, style = MaterialTheme.typography.bodySmall, color = MaterialTheme.colorScheme.onSurfaceVariant)
                        if (hub.downloading) {
                            LinearProgressIndicator(
                                progress = { (hub.downloadPercent / 100f).coerceIn(0f, 1f) },
                                modifier = Modifier.fillMaxWidth(),
                            )
                        }
                        if (upd?.hasUpdate == true && upd.changelog.isNotBlank()) {
                            Text(
                                upd.changelog.take(280),
                                style = MaterialTheme.typography.bodySmall,
                                color = MaterialTheme.colorScheme.onSurfaceVariant,
                            )
                        }
                        Row(modifier = Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                            OutlinedButton(
                                onClick = { vm.checkForUpdates(silent = false) },
                                enabled = !hub.checking && !hub.downloading,
                                modifier = Modifier.weight(1f),
                            ) {
                                Text(if (hub.checking) "检查中…" else "检查更新与公告")
                            }
                            if (upd?.hasUpdate == true) {
                                Button(
                                    onClick = { vm.downloadAndInstallUpdate() },
                                    enabled = !hub.downloading,
                                    modifier = Modifier.weight(1f),
                                ) {
                                    Text(if (hub.downloading) "${hub.downloadPercent}%" else "一键下载安装")
                                }
                            }
                        }
                    }
                    HorizontalDivider()
                    ListItem(
                        headlineContent = { Text("意见反馈与作者回复") },
                        supportingContent = { Text("加密提交问题、可选附带脱敏日志并查看处理进度") },
                        leadingContent = { Icon(Icons.Rounded.Feedback, contentDescription = null) },
                        trailingContent = { Icon(Icons.Rounded.ChevronRight, contentDescription = null) },
                        modifier = Modifier.clickable { vm.openFeedbackCenter() },
                    )
                    HorizontalDivider()
                    ListItem(
                        headlineContent = { Text("查看本地诊断日志") },
                        supportingContent = { Text("所有敏感凭据与路径均已脱敏") },
                        leadingContent = { Icon(Icons.Rounded.BugReport, contentDescription = null) },
                        trailingContent = { Icon(Icons.Rounded.ChevronRight, contentDescription = null) },
                        modifier = Modifier.clickable { vm.openDiagnostics() },
                    )
                    HorizontalDivider()
                    ListItem(
                        headlineContent = { Text("版本与内核信息") },
                        supportingContent = {
                            val engineLabel = when (appInfo.engineKind) {
                                "public-stub" -> "公开源码适配层"
                                "open-source" -> "AGPL-3.0 开源高速传输引擎"
                                else -> "高速传输引擎"
                            }
                            Text("v${appInfo.version} · ${appInfo.arch} · $engineLabel\n本地媒体代理端口: ${appInfo.mediaProxyPort}")
                        },
                        leadingContent = { Icon(Icons.Rounded.Memory, contentDescription = null) },
                    )
                }
            }

            if (auth.loggedIn) {
                item {
                    OutlinedButton(
                        onClick = { confirmLogout = true },
                        colors = ButtonDefaults.outlinedButtonColors(contentColor = QuarkRed),
                        modifier = Modifier.fillMaxWidth(),
                    ) {
                        Icon(Icons.AutoMirrored.Rounded.Logout, contentDescription = null)
                        Spacer(Modifier.width(8.dp))
                        Text("退出当前账号（${auth.nickname.ifBlank { "已登录" }}）")
                    }
                }
            }
        }
    }

    if (confirmLogout) {
        AlertDialog(
            onDismissRequest = { confirmLogout = false },
            title = { Text("确认退出登录？") },
            text = { Text("退出将自动暂停进行中的传输任务并清除本地加密会话凭据。") },
            confirmButton = {
                TextButton(onClick = {
                    confirmLogout = false
                    vm.logout()
                }) { Text("退出", color = QuarkRed) }
            },
            dismissButton = {
                TextButton(onClick = { confirmLogout = false }) { Text("取消") }
            },
        )
    }
}

@Composable
private fun StatusBadgeChip(label: String, ok: Boolean, modifier: Modifier = Modifier) {
    val accent = if (ok) QuarkGreen else Color(0xFFB45309)
    val bg = if (ok) QuarkGreen.copy(alpha = 0.14f) else QuarkAmber.copy(alpha = 0.16f)
    Surface(
        color = bg,
        shape = RoundedCornerShape(10.dp),
        modifier = modifier,
    ) {
        Row(
            modifier = Modifier.padding(horizontal = 10.dp, vertical = 6.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(5.dp),
        ) {
            Icon(
                if (ok) Icons.Rounded.CheckCircle else Icons.Rounded.WarningAmber,
                contentDescription = null,
                tint = accent,
                modifier = Modifier.size(15.dp),
            )
            Text(
                label,
                style = MaterialTheme.typography.labelSmall,
                color = accent,
                fontWeight = FontWeight.Medium,
                maxLines = 1,
            )
        }
    }
}

@Composable
private fun SettingsGroupCard(title: String, content: @Composable ColumnScope.() -> Unit) {
    Column(verticalArrangement = Arrangement.spacedBy(6.dp)) {
        Text(
            title,
            style = MaterialTheme.typography.labelLarge,
            color = MaterialTheme.colorScheme.primary,
            fontWeight = FontWeight.SemiBold,
            modifier = Modifier.padding(horizontal = 4.dp),
        )
        Card(
            shape = RoundedCornerShape(16.dp),
            colors = CardDefaults.cardColors(containerColor = MaterialTheme.colorScheme.surface),
        ) {
            Column(content = content)
        }
    }
}
