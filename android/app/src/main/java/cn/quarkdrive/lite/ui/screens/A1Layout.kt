package cn.quarkdrive.lite.ui.screens

import android.content.Context
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.KeyboardActions
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.rounded.ManageSearch
import androidx.compose.material.icons.rounded.*
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.luminance
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.input.ImeAction
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import cn.quarkdrive.lite.data.*
import cn.quarkdrive.lite.ui.MainTab
import cn.quarkdrive.lite.ui.MainViewModel

internal class A1Layout(val enabled: Boolean = false, val change: (Boolean) -> Unit = {})
internal val LocalA1 = staticCompositionLocalOf { A1Layout() }

@Composable
internal fun LayoutProvider(content: @Composable () -> Unit) {
    val context = LocalContext.current
    val prefs = remember(context) { context.getSharedPreferences("renderer", Context.MODE_PRIVATE) }
    var enabled by remember(prefs) { mutableStateOf(prefs.getBoolean("a1", true)) }
    val layout = remember(enabled, prefs) {
        A1Layout(enabled) { next ->
            prefs.edit().putBoolean("a1", next).apply()
            enabled = next
        }
    }
    // Preserve composition identity when switching. Navigation and transfer state live in the same VM.
    val base = MaterialTheme.colorScheme
    val palette = when {
        !enabled -> base
        base.surface.luminance() < 0.5f -> base.copy(
            primary = Color(0xFFCFBBFF), background = Color(0xFF14121B), surface = Color(0xFF1E1B25),
            secondaryContainer = Color(0xFF433666), onSecondaryContainer = Color(0xFFE9DFFF),
        )
        else -> base.copy(
            primary = Color(0xFF6342BB), background = Color(0xFFFAF8FF), surface = Color.White,
            secondaryContainer = Color(0xFFEEE8FF), onSecondaryContainer = Color(0xFF5133A3),
            primaryContainer = Color(0xFFEEE7FF), onPrimaryContainer = Color(0xFF362171),
        )
    }
    CompositionLocalProvider(LocalA1 provides layout) {
        MaterialTheme(colorScheme = palette, content = content)
    }
}

@Composable
internal fun LayoutSetting() {
    val pref = LocalA1.current
    Surface(shape = RoundedCornerShape(18.dp), onClick = { pref.change(!pref.enabled) }) {
        ListItem(
            leadingContent = { Icon(Icons.Rounded.DashboardCustomize, null) },
            headlineContent = { Text(if (pref.enabled) "新版 A1 · 切回旧版" else "旧版 · 试用新版 A1", fontWeight = FontWeight.SemiBold) },
            supportingContent = { Text("仅影响本机界面，保留账号与传输进度") },
            trailingContent = { Switch(checked = pref.enabled, onCheckedChange = null) },
        )
    }
}

internal data class ToolLink(val key: String, val label: String, val icon: ImageVector)

internal val a1Tools = listOf(
    ToolLink("favoriteFolders", "常用与星标", Icons.Rounded.BookmarkBorder),
    ToolLink("recentFiles", "最近使用", Icons.Rounded.Schedule),
    ToolLink("recentSaved", "最近保存", Icons.Rounded.FileDownload),
    ToolLink("folderLayout", "目录视图", Icons.Rounded.GridView),
    ToolLink("duplicateFinder", "重复文件", Icons.Rounded.ContentCopy),
    ToolLink("contentSearch", "内容搜索", Icons.AutoMirrored.Rounded.ManageSearch),
    ToolLink("offlineDownload", "离线下载", Icons.Rounded.CloudDownload),
    ToolLink("privacySpace", "隐私空间", Icons.Rounded.Lock),
    ToolLink("seriesView", "剧集与合集", Icons.Rounded.Movie),
    ToolLink("deviceBackup", "设备与备份", Icons.Rounded.Devices),
    ToolLink("deepRecycle", "深度回收站", Icons.Rounded.RestoreFromTrash),
    ToolLink("docConvert", "文档转换", Icons.Rounded.PictureAsPdf),
)

@Composable
internal fun A1Home(vm: MainViewModel, openTab: (MainTab) -> Unit, pickFiles: () -> Unit) {
    val auth by vm.auth.collectAsState()
    val files by vm.files.collectAsState()
    val settings by vm.settings.collectAsState()
    val summary by vm.transferSummary.collectAsState()
    var query by rememberSaveable { mutableStateOf("") }
    var tool by remember { mutableStateOf<String?>(null) }
    val colors = MaterialTheme.colorScheme
    val categories = listOf(
        ToolLink("image", "图片", Icons.Rounded.PhotoLibrary),
        ToolLink("video", "视频", Icons.Rounded.PlayCircle),
        ToolLink("document", "文档", Icons.Rounded.Description),
        ToolLink("audio", "音频", Icons.Rounded.Headphones),
        ToolLink("package", "压缩包", Icons.Rounded.FolderZip),
    )
    fun search() {
        if (query.isBlank()) return
        vm.search(query.trim())
        openTab(MainTab.FILES)
    }
    fun openFile(file: DriveFile) {
        if (file.isDir) {
            vm.loadDirectory(file.fid, file.name)
            openTab(MainTab.FILES)
        } else if (file.isPreviewable) vm.openPreview(file)
        else {
            openTab(MainTab.FILES)
            vm.openFileDetail(file)
        }
    }
    LazyColumn(
        modifier = Modifier.fillMaxSize().statusBarsPadding().imePadding(),
        contentPadding = PaddingValues(start = 18.dp, end = 18.dp, top = 10.dp, bottom = 30.dp),
        verticalArrangement = Arrangement.spacedBy(10.dp),
    ) {
        item {
            Row(verticalAlignment = Alignment.CenterVertically) {
                Surface(color = colors.primary, shape = CircleShape, modifier = Modifier.size(38.dp)) {
                    Box(contentAlignment = Alignment.Center) { Icon(Icons.Rounded.Cloud, null, tint = colors.onPrimary) }
                }
                Spacer(Modifier.width(10.dp))
                Column(Modifier.weight(1f)) {
                    Text(auth.nickname.ifBlank { "我的网盘" }, style = MaterialTheme.typography.titleLarge,
                        maxLines = 1, overflow = TextOverflow.Ellipsis, fontWeight = FontWeight.Bold)
                    Text(if (auth.totalCapacity > 0) Formatters.bytes(auth.usedCapacity) + " / " + Formatters.bytes(auth.totalCapacity)
                        else auth.memberLabel, style = MaterialTheme.typography.labelMedium, color = colors.onSurfaceVariant)
                }
                IconButton(onClick = { openTab(MainTab.SETTINGS) }) { Icon(Icons.Rounded.Settings, "设置") }
                FilledIconButton(onClick = pickFiles) { Icon(Icons.Rounded.Add, "上传到当前目录") }
            }
        }
        item {
            OutlinedTextField(
                value = query, onValueChange = { query = it }, singleLine = true,
                modifier = Modifier.fillMaxWidth(), shape = RoundedCornerShape(20.dp),
                colors = OutlinedTextFieldDefaults.colors(unfocusedContainerColor = colors.surface,
                    unfocusedBorderColor = colors.surface),
                placeholder = { Text("搜索网盘文件") },
                trailingIcon = { IconButton(onClick = ::search) { Icon(Icons.Rounded.Search, "搜索") } },
                keyboardOptions = KeyboardOptions(imeAction = ImeAction.Search),
                keyboardActions = KeyboardActions(onSearch = { search() }),
            )
        }
        if (settings.optBoolean("globalCategories")) {
            val links = if (settings.optBoolean("favoriteFolders"))
                categories + ToolLink("starred", "星标", Icons.Rounded.Star)
            else categories
            val shades = listOf(0xFF167162, 0xFF6849B7, 0xFF305DCE, 0xFFA4436B, 0xFF97590E, 0xFF906313)
            links.chunked(2).forEachIndexed { index, pair ->
                item {
                    Row(Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.spacedBy(10.dp)) {
                        pair.forEachIndexed { col, link ->
                            val tint = Color(shades[index * 2 + col])
                            Surface(onClick = { tool = link.key }, modifier = Modifier.weight(1f),
                                color = tint.copy(alpha = if (colors.surface.luminance() < .5f) .23f else .09f),
                                shape = RoundedCornerShape(18.dp)) {
                                Row(Modifier.heightIn(min = 58.dp).padding(horizontal = 14.dp),
                                    verticalAlignment = Alignment.CenterVertically) {
                                    Icon(link.icon, null, Modifier.size(23.dp),
                                        tint = if (colors.surface.luminance() < .5f) colors.primary else tint)
                                    Spacer(Modifier.width(10.dp))
                                    Text(link.label, style = MaterialTheme.typography.titleSmall)
                                }
                            }
                        }
                        if (pair.size == 1) Spacer(Modifier.weight(1f))
                    }
                }
            }
        }
        if (summary.active + summary.paused + summary.failed > 0) {
            item {
                Surface(onClick = { openTab(MainTab.TRANSFERS) }, shape = RoundedCornerShape(14.dp),
                    color = colors.primaryContainer) {
                    Row(Modifier.fillMaxWidth().heightIn(min = 48.dp).padding(horizontal = 14.dp),
                        verticalAlignment = Alignment.CenterVertically) {
                        Icon(Icons.Rounded.SwapVert, null, Modifier.size(18.dp))
                        Text("  传输 ${summary.active} · 暂停 ${summary.paused} · 失败 ${summary.failed}",
                            Modifier.weight(1f), style = MaterialTheme.typography.labelMedium)
                        Text(Formatters.speed(summary.downSpeed + summary.upSpeed), style = MaterialTheme.typography.labelMedium)
                        Icon(Icons.Rounded.ChevronRight, null)
                    }
                }
            }
        }
        item {
            Row(verticalAlignment = Alignment.CenterVertically) {
                Text("常用工具", Modifier.weight(1f), style = MaterialTheme.typography.titleMedium, fontWeight = FontWeight.Bold)
                TextButton(onClick = vm::openFeatureManager) { Text("管理功能") }
            }
            Row(Modifier.horizontalScroll(rememberScrollState()), horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                fun access(link: ToolLink) {
                    when (link.key) {
                        "recycle" -> vm.openRecycleBin()
                        "storage" -> vm.openStorageBreakdown()
                        else -> tool = link.key
                    }
                }
                (a1Tools.filter { settings.optBoolean(it.key) } +
                    listOf(ToolLink("recycle", "回收站", Icons.Rounded.DeleteOutline),
                        ToolLink("storage", "空间明细", Icons.Rounded.PieChartOutline))).forEach { link ->
                    Surface(onClick = { access(link) }, shape = RoundedCornerShape(14.dp)) {
                        Row(Modifier.heightIn(min = 48.dp).padding(horizontal = 12.dp), verticalAlignment = Alignment.CenterVertically) {
                            Icon(link.icon, null, Modifier.size(18.dp), tint = colors.primary)
                            Text("  " + link.label, style = MaterialTheme.typography.labelLarge)
                        }
                    }
                }
            }
        }
        item {
            Row(verticalAlignment = Alignment.CenterVertically) {
                Text(if (files.isSearchMode) "搜索结果" else files.breadcrumbs.lastOrNull()?.name ?: "我的文件",
                    Modifier.weight(1f), maxLines = 1, overflow = TextOverflow.Ellipsis,
                    style = MaterialTheme.typography.titleMedium, fontWeight = FontWeight.Bold)
                TextButton(onClick = { openTab(MainTab.FILES) }) { Text("查看全部") }
            }
        }
        if (files.loading) item { LinearProgressIndicator(Modifier.fillMaxWidth()) }
        else if (files.items.isEmpty()) item {
            TextButton(onClick = { vm.refreshCurrentDirectory() }) { Text(if (files.error != null) "加载失败，点击重试" else "这里还没有文件 · 刷新") }
        }
        if (!files.loading) items(files.items.take(10), key = { it.fid }) { file ->
            Surface(onClick = { openFile(file) }, shape = RoundedCornerShape(14.dp)) {
                Row(Modifier.fillMaxWidth().heightIn(min = 58.dp).padding(horizontal = 12.dp),
                    verticalAlignment = Alignment.CenterVertically) {
                    FileTypeIcon(file, 28.dp)
                    Spacer(Modifier.width(12.dp))
                    Text(file.name, Modifier.weight(1f), style = MaterialTheme.typography.bodyMedium,
                        maxLines = 1, overflow = TextOverflow.Ellipsis)
                    if (file.isDir) Icon(Icons.Rounded.ChevronRight, null, tint = colors.onSurfaceVariant)
                    else Text(Formatters.bytes(file.size), style = MaterialTheme.typography.labelSmall, color = colors.onSurfaceVariant)
                }
            }
        }
    }
    tool?.let { key ->
        A1CloudSheet(vm, key, onFiles = { openTab(MainTab.FILES) }, dismiss = { tool = null })
    }
}
