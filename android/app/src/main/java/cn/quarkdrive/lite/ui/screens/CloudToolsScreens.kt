package cn.quarkdrive.lite.ui.screens

import androidx.activity.compose.BackHandler
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.rounded.ArrowBack
import androidx.compose.material.icons.rounded.*
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import cn.quarkdrive.lite.data.FeatureCatalog
import cn.quarkdrive.lite.data.Formatters
import cn.quarkdrive.lite.ui.CloudToolsUiState
import cn.quarkdrive.lite.ui.MainViewModel
import cn.quarkdrive.lite.ui.theme.QuarkAmber
import cn.quarkdrive.lite.ui.theme.QuarkRed

@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun CloudToolsOverlay(
    state: CloudToolsUiState,
    vm: MainViewModel,
) {
    BackHandler { vm.closeCloudToolsModal() }

    when (state.activeModal) {
        "storage" -> StorageBreakdownScreen(state, vm)
        "recycle" -> RecycleBinScreen(state, vm)
        "archive" -> CloudArchiveScreen(state, vm)
        "features" -> FeatureManagerScreen(vm)
        "diagnostics" -> DiagnosticsScreen(state, vm)
        "feedback" -> FeedbackCenterScreen(vm)
        "ai_chat" -> AiAssistantScreen(vm)
    }
}

@OptIn(ExperimentalMaterial3Api::class)
@Composable
private fun StorageBreakdownScreen(state: CloudToolsUiState, vm: MainViewModel) {
    val auth by vm.auth.collectAsState()
    val total = auth.usedCapacity.coerceAtLeast(state.storageCategories.sumOf { it.size }).coerceAtLeast(1L)

    Scaffold(
        topBar = {
            TopAppBar(
                title = { Text("空间占用分类明细", fontWeight = FontWeight.Bold) },
                navigationIcon = {
                    IconButton(onClick = { vm.closeCloudToolsModal() }) {
                        Icon(Icons.AutoMirrored.Rounded.ArrowBack, contentDescription = "返回")
                    }
                },
            )
        },
    ) { padding ->
        if (state.loading) {
            Box(Modifier.fillMaxSize().padding(padding), contentAlignment = Alignment.Center) {
                CircularProgressIndicator()
            }
        } else {
            LazyColumn(
                modifier = Modifier.fillMaxSize().padding(padding),
                contentPadding = PaddingValues(16.dp),
                verticalArrangement = Arrangement.spacedBy(12.dp),
            ) {
                item {
                    Card(shape = RoundedCornerShape(16.dp)) {
                        Column(modifier = Modifier.padding(16.dp), verticalArrangement = Arrangement.spacedBy(8.dp)) {
                            Text("总存储空间", style = MaterialTheme.typography.labelLarge)
                            Text(
                                "${Formatters.bytes(auth.usedCapacity)} / ${Formatters.bytes(auth.totalCapacity)}",
                                style = MaterialTheme.typography.headlineSmall,
                                fontWeight = FontWeight.Bold,
                            )
                            LinearProgressIndicator(
                                progress = { auth.usageRatio },
                                modifier = Modifier.fillMaxWidth().height(8.dp).clip(RoundedCornerShape(4.dp)),
                            )
                        }
                    }
                }
                items(state.storageCategories, key = { it.key }) { cat ->
                    val ratio = (cat.size.toDouble() / total.toDouble()).toFloat().coerceIn(0f, 1f)
                    Card(shape = RoundedCornerShape(14.dp)) {
                        Column(modifier = Modifier.padding(14.dp), verticalArrangement = Arrangement.spacedBy(6.dp)) {
                            Row(Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.SpaceBetween) {
                                Text(cat.label, fontWeight = FontWeight.SemiBold)
                                Text("${Formatters.bytes(cat.size)} (${cat.count} 项)", color = MaterialTheme.colorScheme.onSurfaceVariant)
                            }
                            LinearProgressIndicator(
                                progress = { ratio },
                                modifier = Modifier.fillMaxWidth().height(6.dp).clip(RoundedCornerShape(3.dp)),
                            )
                        }
                    }
                }
            }
        }
    }
}

@OptIn(ExperimentalMaterial3Api::class)
@Composable
private fun RecycleBinScreen(state: CloudToolsUiState, vm: MainViewModel) {
    var confirmClear by remember { mutableStateOf(false) }
    val settings by vm.settings.collectAsState()
    val showExpiry = LocalA1.current.enabled && settings.optBoolean("expiryNotice")
    var expiring by remember { mutableIntStateOf(0) }
    LaunchedEffect(showExpiry, state.loading) {
        expiring = if (!showExpiry || state.loading) 0
        else runCatching { library("expiry").getInt("total") }.getOrDefault(0)
    }

    Scaffold(
        topBar = {
            TopAppBar(
                title = { Text("云端回收站", fontWeight = FontWeight.Bold) },
                navigationIcon = {
                    IconButton(onClick = { vm.closeCloudToolsModal() }) {
                        Icon(Icons.AutoMirrored.Rounded.ArrowBack, contentDescription = "返回")
                    }
                },
                actions = {
                    if (state.recycleItems.isNotEmpty()) {
                        TextButton(onClick = { confirmClear = true }) {
                            Text("清空", color = QuarkRed)
                        }
                    }
                },
            )
        },
    ) { padding ->
        when {
            state.loading -> Box(Modifier.fillMaxSize().padding(padding), contentAlignment = Alignment.Center) {
                CircularProgressIndicator()
            }
            state.error != null -> Box(Modifier.fillMaxSize().padding(padding), contentAlignment = Alignment.Center) {
                TextButton(onClick = { vm.openRecycleBin() }) { Text("读取失败，点击重试") }
            }
            state.recycleItems.isEmpty() -> Box(Modifier.fillMaxSize().padding(padding), contentAlignment = Alignment.Center) {
                Text("回收站为空", color = MaterialTheme.colorScheme.onSurfaceVariant)
            }
            else -> LazyColumn(
                modifier = Modifier.fillMaxSize().padding(padding),
                contentPadding = PaddingValues(12.dp),
                verticalArrangement = Arrangement.spacedBy(8.dp),
            ) {
                if (expiring > 0) item {
                    Text("有 $expiring 项即将过期", color = MaterialTheme.colorScheme.error)
                }
                items(state.recycleItems, key = { it.recordId.ifBlank { it.fid } }) { item ->
                    Card(shape = RoundedCornerShape(14.dp)) {
                        ListItem(
                            headlineContent = { Text(item.name, maxLines = 1, overflow = TextOverflow.Ellipsis) },
                            supportingContent = { Text("${if (item.isDir) "文件夹" else Formatters.bytes(item.size)} · ${Formatters.timestamp(item.deletedAt)}") },
                            trailingContent = {
                                FilledTonalButton(onClick = { vm.restoreRecycleItems(listOf(item.recordId)) }) {
                                    Text("还原")
                                }
                            },
                        )
                    }
                }
                if (state.recycleHasMore) {
                    item(key = "recycle-load-more") {
                        Box(
                            modifier = Modifier
                                .fillMaxWidth()
                                .padding(12.dp),
                            contentAlignment = Alignment.Center,
                        ) {
                            if (state.loadingMoreRecycle) {
                                CircularProgressIndicator(modifier = Modifier.size(22.dp), strokeWidth = 2.dp)
                            } else {
                                TextButton(onClick = { vm.loadMoreRecycleBin() }) {
                                    Text("加载更多（已显示 ${state.recycleItems.size} / ${maxOf(state.recycleTotal, state.recycleItems.size)}）")
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    if (confirmClear) {
        val totalDisplay = maxOf(state.recycleTotal, state.recycleItems.size)
        AlertDialog(
            onDismissRequest = { confirmClear = false },
            title = { Text("清空回收站？") },
            text = { Text("清空后云端回收站中的全部 $totalDisplay 项文件将永久删除，无法恢复。") },
            confirmButton = {
                TextButton(onClick = {
                    confirmClear = false
                    vm.clearRecycleBin()
                }) { Text("永久清空", color = QuarkRed) }
            },
            dismissButton = {
                TextButton(onClick = { confirmClear = false }) { Text("取消") }
            },
        )
    }
}

@OptIn(ExperimentalMaterial3Api::class)
@Composable
private fun CloudArchiveScreen(state: CloudToolsUiState, vm: MainViewModel) {
    val file = state.archiveFile
    var pwdInput by remember(file?.fid) { mutableStateOf(state.archivePassword) }
    LaunchedEffect(state.archivePassword) {
        if (pwdInput != state.archivePassword) {
            pwdInput = state.archivePassword
        }
    }
    var showDestPicker by remember { mutableStateOf(false) }
    val inSubdir = state.archivePathStack.size > 1

    BackHandler(enabled = inSubdir) {
        vm.navigateArchiveUp()
    }

    Scaffold(
        topBar = {
            TopAppBar(
                title = { Text(file?.name ?: "压缩包云解压", maxLines = 1, overflow = TextOverflow.Ellipsis) },
                navigationIcon = {
                    IconButton(onClick = {
                        if (inSubdir) vm.navigateArchiveUp() else vm.closeCloudToolsModal()
                    }) {
                        Icon(Icons.AutoMirrored.Rounded.ArrowBack, contentDescription = "返回")
                    }
                },
                actions = {
                    Button(
                        onClick = { showDestPicker = true },
                        modifier = Modifier.padding(end = 8.dp),
                    ) {
                        Text("解压整包")
                    }
                },
            )
        },
    ) { padding ->
        Column(modifier = Modifier.fillMaxSize().padding(padding).padding(12.dp), verticalArrangement = Arrangement.spacedBy(10.dp)) {
            Row(horizontalArrangement = Arrangement.spacedBy(8.dp), verticalAlignment = Alignment.CenterVertically) {
                OutlinedTextField(
                    value = pwdInput,
                    onValueChange = {
                        pwdInput = it
                        vm.updateArchivePassword(it)
                    },
                    label = { Text("解压密码（如加密，提交解压时自动带入）") },
                    singleLine = true,
                    modifier = Modifier.weight(1f),
                )
                FilledTonalButton(onClick = {
                    if (file != null) vm.openArchive(file, pwd = pwdInput, path = state.archivePath)
                }) { Text("解锁浏览") }
            }
            if (inSubdir) {
                Row(
                    modifier = Modifier.fillMaxWidth(),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(8.dp),
                ) {
                    TextButton(onClick = { vm.navigateArchiveUp() }, contentPadding = PaddingValues(horizontal = 8.dp)) {
                        Text("返回上级")
                    }
                    TextButton(onClick = { vm.navigateArchiveRoot() }, contentPadding = PaddingValues(horizontal = 8.dp)) {
                        Text("根目录")
                    }
                    Text(
                        state.archivePathStack.joinToString(" / ") { it.second },
                        style = MaterialTheme.typography.bodySmall,
                        color = MaterialTheme.colorScheme.onSurfaceVariant,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                        modifier = Modifier.weight(1f),
                    )
                }
                Text(
                    "提示：当前正在浏览压缩包内子目录；点击右上角「解压整包」将解压整个压缩包到选定目标目录。",
                    style = MaterialTheme.typography.bodySmall,
                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                )
            }
            if (state.error != null) {
                Text(state.error, color = QuarkRed, style = MaterialTheme.typography.bodySmall)
            }
            if (state.loading) {
                Box(Modifier.fillMaxSize(), contentAlignment = Alignment.Center) { CircularProgressIndicator() }
            } else {
                LazyColumn(verticalArrangement = Arrangement.spacedBy(4.dp)) {
                    items(state.archiveEntries, key = { "${it.path}|${it.name}|${it.isDir}" }) { entry ->
                        ListItem(
                            headlineContent = { Text(entry.name, maxLines = 1, overflow = TextOverflow.Ellipsis) },
                            supportingContent = { Text(if (entry.isDir) "目录" else Formatters.bytes(entry.size)) },
                            leadingContent = {
                                Icon(
                                    if (entry.isDir) Icons.Rounded.Folder else Icons.Rounded.Description,
                                    contentDescription = null,
                                    tint = if (entry.isDir) QuarkAmber else MaterialTheme.colorScheme.onSurfaceVariant,
                                )
                            },
                            modifier = Modifier.clickable(enabled = entry.isDir && file != null) {
                                if (file != null) vm.openArchive(file, pwd = pwdInput, path = entry.path, pathName = entry.name)
                            },
                        )
                    }
                }
            }
        }
    }

    if (showDestPicker) {
        FolderPickerDialog(
            vm = vm,
            title = "解压整个压缩包到网盘目录",
            onDismiss = { showDestPicker = false },
            onSelected = { destFid ->
                showDestPicker = false
                vm.extractCurrentArchive(destFid, passwordOverride = pwdInput)
            },
        )
    }
}

@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun FeatureManagerScreen(vm: MainViewModel) {
    val settings by vm.settings.collectAsState()
    var query by remember { mutableStateOf("") }
    val catalog = if (LocalA1.current.enabled) FeatureCatalog.a1 else FeatureCatalog.all
    val filtered = remember(query, catalog) {
        val q = query.trim().lowercase()
        if (q.isEmpty()) catalog
        else catalog.filter {
            it.title.lowercase().contains(q) || it.subtitle.lowercase().contains(q) || it.category.lowercase().contains(q)
        }
    }

    Scaffold(
        topBar = {
            TopAppBar(
                title = { Text("功能管理（按需开启）", fontWeight = FontWeight.Bold) },
                navigationIcon = {
                    IconButton(onClick = { vm.closeCloudToolsModal() }) {
                        Icon(Icons.AutoMirrored.Rounded.ArrowBack, contentDescription = "返回")
                    }
                },
            )
        },
    ) { padding ->
        LazyColumn(
            modifier = Modifier.fillMaxSize().padding(padding),
            contentPadding = PaddingValues(14.dp),
            verticalArrangement = Arrangement.spacedBy(10.dp),
        ) {
            item {
                Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                    listOf("minimal" to "极简预设", "standard" to "标准预设", "advanced" to "高级预设").forEach { (mode, label) ->
                        val active = settings.optString("featurePreset") == mode
                        FilterChip(
                            selected = active,
                            onClick = { vm.applyFeaturePreset(mode) },
                            label = { Text(label) },
                        )
                    }
                }
            }
            item {
                OutlinedTextField(
                    value = query,
                    onValueChange = { query = it },
                    placeholder = { Text("检索功能名称或用途…") },
                    leadingIcon = { Icon(Icons.Rounded.Search, contentDescription = null) },
                    singleLine = true,
                    modifier = Modifier.fillMaxWidth(),
                )
            }
            items(filtered, key = { it.key }) { item ->
                val enabled = if (item.key == "downloadChannel") settings.optString(item.key) == "fast" else settings.optBoolean(item.key, false)
                val parent = when (item.key) {
                    "externalSubtitles", "resumePlayback", "continuousPlay" -> "mediaPlayback"
                    "imageGallery" -> "imagePreview"
                    "clipboardShareDetect" -> "shareLinksEnabled"
                    else -> null
                }
                val requires = parent?.takeIf { LocalA1.current.enabled && !settings.optBoolean(it) }
                Card(shape = RoundedCornerShape(14.dp)) {
                    ListItem(
                        headlineContent = { Text(item.title, fontWeight = FontWeight.Medium) },
                        supportingContent = {
                            val help = if (requires == null) item.subtitle
                                else "需开启「" + catalog.first { it.key == requires }.title + "」"
                            Text(help, style = MaterialTheme.typography.bodySmall)
                        },
                        trailingContent = {
                            Switch(
                                checked = enabled,
                                enabled = requires == null || enabled,
                                onCheckedChange = { if (item.key == "downloadChannel") vm.selectDownloadChannel(it) else vm.updateSetting(item.key, it) },
                            )
                        },
                    )
                }
            }
        }
    }
}

@OptIn(ExperimentalMaterial3Api::class)
@Composable
private fun DiagnosticsScreen(state: CloudToolsUiState, vm: MainViewModel) {
    Scaffold(
        topBar = {
            TopAppBar(
                title = { Text("本地诊断日志", fontWeight = FontWeight.Bold) },
                navigationIcon = {
                    IconButton(onClick = { vm.closeCloudToolsModal() }) {
                        Icon(Icons.AutoMirrored.Rounded.ArrowBack, contentDescription = "返回")
                    }
                },
                actions = {
                    IconButton(onClick = {
                        val dump = state.diagLogs.joinToString("\n") {
                            "[${Formatters.timestamp(it.ts)}] ${it.level.uppercase()} ${it.category} ${it.code} ${it.msg}"
                        }
                        vm.storage.copyText("QuarkDriveLite 诊断日志", dump)
                        vm.toast("已复制诊断日志（不含任何账号凭据）")
                    }) {
                        Icon(Icons.Rounded.ContentCopy, contentDescription = "复制全部")
                    }
                },
            )
        },
    ) { padding ->
        if (state.loading) {
            Box(Modifier.fillMaxSize().padding(padding), contentAlignment = Alignment.Center) { CircularProgressIndicator() }
        } else {
            LazyColumn(
                modifier = Modifier.fillMaxSize().padding(padding),
                contentPadding = PaddingValues(12.dp),
                verticalArrangement = Arrangement.spacedBy(6.dp),
            ) {
                items(state.diagLogs.reversed()) { log ->
                    Card(shape = RoundedCornerShape(10.dp)) {
                        Column(modifier = Modifier.padding(10.dp)) {
                            Text(
                                "${log.level.uppercase()} · ${log.category} · ${log.code}",
                                style = MaterialTheme.typography.labelSmall,
                                fontFamily = FontFamily.Monospace,
                                color = if (log.level == "error") QuarkRed else MaterialTheme.colorScheme.primary,
                            )
                            if (log.msg.isNotBlank()) {
                                Text(log.msg, style = MaterialTheme.typography.bodySmall)
                            }
                            Text(Formatters.timestamp(log.ts), style = MaterialTheme.typography.labelSmall, color = MaterialTheme.colorScheme.onSurfaceVariant)
                        }
                    }
                }
            }
        }
    }
}
