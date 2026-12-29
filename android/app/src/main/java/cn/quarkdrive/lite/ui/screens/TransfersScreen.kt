package cn.quarkdrive.lite.ui.screens

import androidx.compose.foundation.clickable
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.rounded.*
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.compose.LifecycleEventEffect
import cn.quarkdrive.lite.data.Formatters
import cn.quarkdrive.lite.data.TransferTask
import cn.quarkdrive.lite.storage.BackgroundKeepAliveHelper
import cn.quarkdrive.lite.ui.MainViewModel
import cn.quarkdrive.lite.ui.theme.*

@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun TransfersScreen(vm: MainViewModel) {
    val context = LocalContext.current
    val tasks by vm.transfers.collectAsState()
    val summary by vm.transferSummary.collectAsState()
    val settings by vm.settings.collectAsState()
    val appInfo by vm.appInfo.collectAsState()
    val hub by vm.hubUi.collectAsState()
    var filterTab by remember { mutableIntStateOf(0) } // 0=进行中, 1=已完成, 2=全部
    var keepAliveGuide by remember { mutableStateOf(BackgroundKeepAliveHelper.inspect(context)) }
    var keepAliveHintDismissed by remember { mutableStateOf(false) }

    LifecycleEventEffect(Lifecycle.Event.ON_RESUME) {
        keepAliveGuide = BackgroundKeepAliveHelper.inspect(context)
    }

    val a1 = LocalA1.current.enabled
    var query by remember { mutableStateOf("") }
    var searching by remember { mutableStateOf(false) }
    var shareSaveTask by remember { mutableStateOf<TransferTask?>(null) }
    val fastEnabled = settings.optString("downloadChannel") == "fast"
    val doneCount = remember(tasks) { tasks.count { it.status == "done" } }
    val inProgressCount = remember(tasks) { tasks.count { it.status != "done" } }
    val filtered = remember(tasks, filterTab, a1, query) {
        if (a1) return@remember tasks.filter { it.matchesQueue(filterTab, query) }
        when (filterTab) {
            0 -> tasks.filter { it.status != "done" }
            1 -> tasks.filter { it.status == "done" }
            else -> tasks
        }
    }

    Scaffold(
        topBar = {
            TopAppBar(
                title = { Text(if (a1) "传输" else "传输管理", fontWeight = FontWeight.Bold) },
                actions = {
                    if (a1) IconButton(onClick = { searching = !searching; query = "" }) {
                        Icon(if (searching) Icons.Rounded.Close else Icons.Rounded.Search, "搜索任务")
                    }
                    if (summary.active > 0) {
                        IconButton(onClick = { vm.transferAction("transfer.pauseAll") }) {
                            Icon(Icons.Rounded.PauseCircleOutline, contentDescription = "全部暂停")
                        }
                    } else if (summary.paused > 0) {
                        IconButton(onClick = { vm.transferAction("transfer.resumeAll") }) {
                            Icon(Icons.Rounded.PlayCircleOutline, contentDescription = "全部继续")
                        }
                    }
                    if (summary.failed > 0) {
                        IconButton(onClick = { vm.transferAction("transfer.retryFailed") }) {
                            Icon(Icons.Rounded.Refresh, contentDescription = "重试失败")
                        }
                    }
                    if (doneCount > 0) {
                        IconButton(onClick = { vm.clearCompletedTransfers() }) {
                            Icon(Icons.Rounded.CleaningServices, contentDescription = "清理已完成")
                        }
                    }
                },
            )
        },
    ) { padding ->
        Column(
            modifier = Modifier
                .fillMaxSize()
                .padding(padding),
        ) {
            // Defensive fallback notice if a custom build explicitly reports the legacy "public-stub" engine kind
            if (!appInfo.isProprietaryEngine) {
                Surface(
                    color = QuarkAmber.copy(alpha = 0.14f),
                    modifier = Modifier
                        .fillMaxWidth()
                        .padding(horizontal = 12.dp, vertical = 4.dp)
                        .clip(RoundedCornerShape(12.dp)),
                ) {
                    Row(
                        modifier = Modifier.padding(10.dp),
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(8.dp),
                    ) {
                        Icon(Icons.Rounded.Info, contentDescription = null, tint = Color(0xFFB45309), modifier = Modifier.size(18.dp))
                        Text(
                            "当前构建未启用内置传输引擎，仅队列与断点管理可用。",
                            style = MaterialTheme.typography.bodySmall,
                        )
                    }
                }
            }

            if (hub.coupon.qualified && !hub.coupon.active) {
                Surface(
                    color = QuarkGreen.copy(alpha = 0.14f),
                    modifier = Modifier
                        .fillMaxWidth()
                        .padding(horizontal = 12.dp, vertical = 4.dp)
                        .clip(RoundedCornerShape(12.dp)),
                ) {
                    Row(
                        modifier = Modifier.padding(horizontal = 12.dp, vertical = 8.dp),
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(8.dp),
                    ) {
                        Icon(Icons.Rounded.Bolt, contentDescription = null, tint = QuarkGreen, modifier = Modifier.size(18.dp))
                        Text(
                            "检测到可用极速下载券，点击可立即加速当前下载",
                            style = MaterialTheme.typography.bodySmall,
                            modifier = Modifier.weight(1f),
                        )
                        TextButton(
                            onClick = { vm.consumeCoupon() },
                            contentPadding = PaddingValues(horizontal = 8.dp, vertical = 2.dp),
                        ) {
                            Text("一键加速", style = MaterialTheme.typography.labelMedium)
                        }
                    }
                }
            }

            if (summary.active > 0 && !keepAliveHintDismissed && (!keepAliveGuide.batteryExempt || !keepAliveGuide.notificationsEnabled)) {
                Surface(
                    color = MaterialTheme.colorScheme.primaryContainer.copy(alpha = 0.65f),
                    modifier = Modifier
                        .fillMaxWidth()
                        .padding(horizontal = 12.dp, vertical = 4.dp)
                        .clip(RoundedCornerShape(12.dp)),
                ) {
                    Row(
                        modifier = Modifier.padding(horizontal = 12.dp, vertical = 8.dp),
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(8.dp),
                    ) {
                        Icon(
                            Icons.Rounded.BatteryChargingFull,
                            contentDescription = null,
                            tint = MaterialTheme.colorScheme.primary,
                            modifier = Modifier.size(18.dp),
                        )
                        Text(
                            when {
                                !keepAliveGuide.notificationsEnabled -> "开启通知权限可在通知栏实时查看传输进度"
                                else -> "建议开启电池无限制，防止息屏后台断流"
                            },
                            style = MaterialTheme.typography.bodySmall,
                            modifier = Modifier.weight(1f),
                        )
                        TextButton(
                            onClick = {
                                if (!keepAliveGuide.notificationsEnabled) {
                                    BackgroundKeepAliveHelper.openAppNotificationSettings(context)
                                } else {
                                    BackgroundKeepAliveHelper.requestIgnoreBatteryOptimizations(context)
                                }
                            },
                            contentPadding = PaddingValues(horizontal = 8.dp, vertical = 2.dp),
                        ) {
                            Text("一键开启", style = MaterialTheme.typography.labelMedium)
                        }
                        IconButton(
                            onClick = { keepAliveHintDismissed = true },
                            modifier = Modifier.size(28.dp),
                        ) {
                            Icon(Icons.Rounded.Close, contentDescription = "关闭提示", modifier = Modifier.size(16.dp))
                        }
                    }
                }
            }

            if (a1) {
                if (searching) OutlinedTextField(
                    value = query, onValueChange = { query = it }, placeholder = { Text("按任务名称筛选") },
                    singleLine = true, modifier = Modifier.fillMaxWidth().padding(horizontal = 16.dp),
                )
                Row(Modifier.fillMaxWidth().padding(horizontal = 16.dp), verticalAlignment = Alignment.CenterVertically) {
                    Text("↓ " + Formatters.speed(summary.downSpeed) + "   ↑ " + Formatters.speed(summary.upSpeed),
                        Modifier.weight(1f), color = MaterialTheme.colorScheme.primary, style = MaterialTheme.typography.labelLarge)
                    TextButton(onClick = { vm.selectDownloadChannel(!fastEnabled) }) {
                        Text(if (fastEnabled) "快传优先" else "普通通道")
                    }
                }
                Row(Modifier.horizontalScroll(rememberScrollState()).padding(horizontal = 12.dp),
                    horizontalArrangement = Arrangement.spacedBy(6.dp)) {
                    listOf("全部", "进行中", "暂停", "失败", "完成", "取消").forEachIndexed { i, name ->
                        val count = tasks.count { it.matchesQueue(i, query) }
                        FilterChip(selected = i == filterTab, onClick = { filterTab = i }, label = { Text("$name $count") })
                    }
                }
            } else {
                // Live aggregate speed & channel banner
                Card(
                    modifier = Modifier
                        .fillMaxWidth()
                        .padding(horizontal = 12.dp, vertical = 6.dp),
                    shape = RoundedCornerShape(16.dp),
                    colors = CardDefaults.cardColors(containerColor = MaterialTheme.colorScheme.surface),
                ) {
                    Row(
                        modifier = Modifier
                            .fillMaxWidth()
                            .padding(14.dp),
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.SpaceBetween,
                    ) {
                        Column(verticalArrangement = Arrangement.spacedBy(4.dp)) {
                            Text(
                                "↓ ${Formatters.speed(summary.downSpeed)}   ↑ ${Formatters.speed(summary.upSpeed)}",
                                style = MaterialTheme.typography.titleMedium,
                                fontWeight = FontWeight.Bold,
                                color = MaterialTheme.colorScheme.primary,
                            )
                            Text(
                                "进行中 ${summary.active} · 暂停 ${summary.paused} · 失败 ${summary.failed} · 已完成 $doneCount",
                                style = MaterialTheme.typography.labelSmall,
                                color = MaterialTheme.colorScheme.onSurfaceVariant,
                            )
                        }
                        FilterChip(
                            selected = fastEnabled,
                            onClick = { vm.selectDownloadChannel(!fastEnabled) },
                            label = { Text(if (fastEnabled) "快传优先: 开" else "普通通道") },
                            leadingIcon = {
                                Icon(
                                    if (fastEnabled) Icons.Rounded.Bolt else Icons.Rounded.Speed,
                                    contentDescription = null,
                                    modifier = Modifier.size(16.dp),
                                )
                            },
                        )
                    }
                }

                SingleChoiceSegmentedButtonRow(
                    modifier = Modifier
                        .fillMaxWidth()
                        .padding(horizontal = 12.dp, vertical = 4.dp),
                ) {
                    val labels = listOf(
                        "进行中 ($inProgressCount)",
                        "已完成 ($doneCount)",
                        "全部 (${tasks.size})",
                    )
                    labels.forEachIndexed { idx, label ->
                        SegmentedButton(
                            selected = filterTab == idx,
                            onClick = { filterTab = idx },
                            shape = SegmentedButtonDefaults.itemShape(idx, labels.size),
                        ) {
                            Text(label, maxLines = 1)
                        }
                    }
                }
            }

            if (filtered.isEmpty()) {
                Box(Modifier.fillMaxSize(), contentAlignment = Alignment.Center) {
                    Column(horizontalAlignment = Alignment.CenterHorizontally, verticalArrangement = Arrangement.spacedBy(8.dp)) {
                        Icon(
                            Icons.Rounded.SwapVert,
                            contentDescription = null,
                            modifier = Modifier.size(52.dp),
                            tint = MaterialTheme.colorScheme.onSurfaceVariant.copy(alpha = 0.55f),
                        )
                        Text("暂无传输任务", color = MaterialTheme.colorScheme.onSurfaceVariant)
                    }
                }
            } else {
                LazyColumn(
                    contentPadding = PaddingValues(12.dp, 6.dp, 12.dp, 88.dp),
                    verticalArrangement = Arrangement.spacedBy(if (a1) 0.dp else 8.dp),
                ) {
                    items(filtered, key = { it.id }) { task ->
                        TransferTaskCard(
                            task = task,
                            onPause = { vm.transferAction("transfer.pause", id = task.id) },
                            onResume = { vm.transferAction("transfer.resume", id = task.id) },
                            onRetry = { vm.transferAction("transfer.retry", id = task.id) },
                            onRemove = { vm.cancelOrRemoveTask(task) },
                            onOpenLocal = {
                                if (!vm.storage.openLocalFile(task.localPath)) {
                                    vm.toast("未找到可打开此文件的应用或本地文件不存在")
                                }
                            },
                            onShareLocal = {
                                if (!vm.storage.shareLocalFile(task.localPath)) {
                                    vm.toast("本地文件不存在，无法分享")
                                }
                            },
                            onExportDownloads = { vm.exportTaskToDownloads(task) },
                            onSaveRestricted41020 = {
                                if (task.canSaveShare) {
                                    shareSaveTask = task
                                } else {
                                    vm.saveRestrictedShareTask(task)
                                }
                            },
                        )
                    }
                }
            }
        }
    }

    shareSaveTask?.let { task ->
        FolderPickerDialog(
            vm = vm,
            title = "选择转存到网盘的目录",
            onDismiss = { shareSaveTask = null },
            onSelected = { destFid ->
                shareSaveTask = null
                vm.saveRestrictedShareTask(task, destFid)
            },
        )
    }
}

@Composable
private fun TransferTaskCard(
    task: TransferTask,
    onPause: () -> Unit,
    onResume: () -> Unit,
    onRetry: () -> Unit,
    onRemove: () -> Unit,
    onOpenLocal: () -> Unit,
    onShareLocal: () -> Unit,
    onExportDownloads: () -> Unit,
    onSaveRestricted41020: () -> Unit,
) {
    val compact = LocalA1.current.enabled
    var expanded by remember(task.id) { mutableStateOf(false) }
    if (compact) {
        CompactTask(task, expanded, { expanded = !expanded }, onPause, onResume, onRetry, onOpenLocal)
        if (!expanded) return
    }
    Card(
        shape = RoundedCornerShape(14.dp),
        colors = CardDefaults.cardColors(containerColor = MaterialTheme.colorScheme.surface),
    ) {
        Column(modifier = Modifier.padding(14.dp), verticalArrangement = Arrangement.spacedBy(8.dp)) {
            Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                Icon(
                    if (task.isUpload) Icons.Rounded.Upload else Icons.Rounded.Download,
                    contentDescription = null,
                    tint = if (task.isUpload) QuarkTeal else QuarkBlue,
                    modifier = Modifier.size(20.dp),
                )
                Text(
                    task.name.ifBlank { task.id },
                    style = MaterialTheme.typography.bodyLarge,
                    fontWeight = FontWeight.Medium,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                    modifier = Modifier.weight(1f),
                )
                val badgeText = task.channelBadgeLabel
                if (badgeText.isNotBlank()) {
                    val badgeColor = when {
                        task.channel.equals("fast", ignoreCase = true) -> QuarkGreen
                        task.isFastFallback -> QuarkAmber
                        else -> MaterialTheme.colorScheme.secondary
                    }
                    Surface(
                        color = badgeColor.copy(alpha = 0.16f),
                        shape = RoundedCornerShape(6.dp),
                    ) {
                        Text(
                            badgeText,
                            style = MaterialTheme.typography.labelSmall,
                            color = badgeColor,
                            modifier = Modifier.padding(horizontal = 6.dp, vertical = 2.dp),
                        )
                    }
                }
            }

            if (task.status != "done") {
                LinearProgressIndicator(
                    progress = { task.progress },
                    modifier = Modifier
                        .fillMaxWidth()
                        .height(5.dp)
                        .clip(RoundedCornerShape(3.dp)),
                    color = if (task.status == "error") QuarkRed else MaterialTheme.colorScheme.primary,
                )
            }

            val statusLine = when (task.status) {
                "running" -> {
                    val rem = (task.size - task.transferred).coerceAtLeast(0L)
                    "${Formatters.bytes(task.transferred)} / ${Formatters.bytes(task.size)} · ${Formatters.speed(task.speed)} · 剩余 ${Formatters.eta(rem, task.speed)}"
                }
                "pending" -> "排队等待中…"
                "paused" -> {
                    val reason = task.pauseReason.ifBlank { task.error }
                    if (reason.isNotBlank()) "已暂停：$reason"
                    else "已暂停 · ${Formatters.bytes(task.transferred)} / ${Formatters.bytes(task.size)}"
                }
                "done" -> "已完成 · ${Formatters.bytes(task.size)}"
                "error" -> if (task.isShareRestricted41020) {
                    "该分享不支持直接下载，请先转存到自己的网盘后再下载"
                } else {
                    "失败：${task.error.ifBlank { task.errorCode.ifBlank { "传输异常" } }}"
                }
                else -> task.status
            }
            Text(
                statusLine,
                style = MaterialTheme.typography.bodySmall,
                color = if (task.status == "error") QuarkRed else MaterialTheme.colorScheme.onSurfaceVariant,
                maxLines = 2,
                overflow = TextOverflow.Ellipsis,
            )
            if (task.fallbackReasonLabel.isNotBlank()) {
                Text(
                    task.fallbackReasonLabel,
                    style = MaterialTheme.typography.labelSmall,
                    color = if (task.isFastFallback) Color(0xFFB45309) else MaterialTheme.colorScheme.onSurfaceVariant,
                    maxLines = 2,
                    overflow = TextOverflow.Ellipsis,
                )
            }

            Row(
                modifier = Modifier.fillMaxWidth().horizontalScroll(rememberScrollState()),
                horizontalArrangement = Arrangement.End,
                verticalAlignment = Alignment.CenterVertically,
            ) {
                when (task.status) {
                    "running", "pending" -> {
                        TextButton(onClick = onPause) { Text("暂停") }
                    }
                    "paused" -> {
                        if (task.isShareRestricted41020) {
                            FilledTonalButton(onClick = onSaveRestricted41020) { Text(task.shareSaveGuidanceLabel) }
                            Spacer(Modifier.width(6.dp))
                        }
                        TextButton(onClick = onResume) { Text("继续") }
                    }
                    "error" -> {
                        if (task.isShareRestricted41020) {
                            FilledTonalButton(onClick = onSaveRestricted41020) { Text(task.shareSaveGuidanceLabel) }
                            Spacer(Modifier.width(6.dp))
                        }
                        TextButton(onClick = onRetry) { Text("重试") }
                    }
                    "done" -> {
                        if (!task.isUpload && task.localPath.isNotBlank()) {
                            TextButton(onClick = onExportDownloads) { Text("存到系统下载") }
                            TextButton(onClick = onShareLocal) { Text("分享") }
                            FilledTonalButton(onClick = onOpenLocal) { Text("打开") }
                        }
                    }
                }
                IconButton(onClick = onRemove) {
                    Icon(
                        if (task.isActive) Icons.Rounded.Cancel else Icons.Rounded.DeleteOutline,
                        contentDescription = if (task.isActive) "取消任务" else "移除任务",
                        tint = MaterialTheme.colorScheme.onSurfaceVariant,
                    )
                }
            }
        }
    }
}
