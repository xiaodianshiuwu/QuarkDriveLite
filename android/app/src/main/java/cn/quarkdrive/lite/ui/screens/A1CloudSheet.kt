package cn.quarkdrive.lite.ui.screens

import androidx.activity.compose.BackHandler
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.rememberScrollState
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.rounded.*
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.input.PasswordVisualTransformation
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.window.Dialog
import androidx.compose.ui.window.DialogProperties
import androidx.compose.ui.window.SecureFlagPolicy
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.LifecycleEventObserver
import androidx.lifecycle.compose.LocalLifecycleOwner
import androidx.lifecycle.lifecycleScope
import cn.quarkdrive.lite.bridge.QuarkApiException
import cn.quarkdrive.lite.bridge.QuarkNativeBridge
import cn.quarkdrive.lite.data.DriveFile
import cn.quarkdrive.lite.data.Formatters
import cn.quarkdrive.lite.ui.MainViewModel
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.Job
import kotlinx.coroutines.NonCancellable
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch
import org.json.JSONArray
import org.json.JSONObject

private fun JSONObject.rows(key: String = "list"): List<JSONObject> {
    val a = optJSONArray(key) ?: return emptyList()
    return (0 until a.length()).mapNotNull { a.optJSONObject(it) }
}

internal fun documentSource(ext: String): String? = when (ext.lowercase()) {
    "doc", "docx" -> "WORD"
    "xls", "xlsx" -> "EXCEL"
    "ppt", "pptx" -> "PPT"
    "pdf" -> "PDF"
    else -> null
}

private val vaultAccess = Mutex()

internal fun duplicateCandidates(input: List<JSONObject>): List<JSONObject> =
    input.filter { !it.optBoolean("dir") && it.optLong("size") > 0 && it.optString("fid").isNotBlank() }
        .distinctBy { it.optString("fid") }.groupBy { it.optLong("size") }
        .filterValues { it.size > 1 }.toSortedMap(reverseOrder()).values.flatten()

private val categories = mapOf("image" to "图片", "video" to "视频", "audio" to "音频",
    "document" to "文档", "package" to "压缩包")
private val actions = mapOf("favoriteFolders" to "pins", "starred" to "starred", "folderLayout" to "layout", "recentFiles" to "recent", "recentSaved" to "saved",
    "contentSearch" to "content", "seriesView" to "series", "deepRecycle" to "deepRecycle", "deviceBackup" to "devices")

internal suspend fun library(action: String, params: JSONObject = JSONObject()) =
    QuarkNativeBridge.callObject("fs.library", params.put("action", action))

@Composable
private fun ToolRow(title: String, note: String, buttons: @Composable RowScope.() -> Unit = {}) {
    Row(Modifier.fillMaxWidth().heightIn(min = 60.dp).padding(vertical = 5.dp),
        verticalAlignment = Alignment.CenterVertically) {
        Column(Modifier.weight(1f)) {
            Text(title.ifBlank { "未命名" }, maxLines = 2, overflow = TextOverflow.Ellipsis,
                style = MaterialTheme.typography.bodyMedium, fontWeight = FontWeight.Medium)
            if (note.isNotBlank()) Text(note, color = MaterialTheme.colorScheme.onSurfaceVariant,
                style = MaterialTheme.typography.labelSmall)
        }
        buttons()
    }
    HorizontalDivider(color = MaterialTheme.colorScheme.surfaceVariant)
}

/** Cloud calls are opt-in and tied to a single sheet. Never persist passwords, URLs or returned tokens. */
@Composable
internal fun A1CloudSheet(
    vm: MainViewModel, key: String, file: DriveFile? = null, onFiles: () -> Unit, dismiss: () -> Unit,
) {
    val settings by vm.settings.collectAsState()
    val gate = when (key) {
        in categories -> "globalCategories"
        "starred" -> "favoriteFolders"
        else -> key
    }
    if (!settings.optBoolean(gate)) {
        LaunchedEffect(Unit) { dismiss() }
        return
    }
    val files by vm.files.collectAsState()
    val scope = rememberCoroutineScope()
    val owner = LocalLifecycleOwner.current
    val secret = key == "privacySpace"
    val title = if (key == "starred") "星标" else categories[key] ?: a1Tools.firstOrNull { it.key == key }?.label ?: "文件工具"
    var operation by remember { mutableStateOf<Job?>(null) }
    var busy by remember { mutableStateOf(false) }
    var note by remember { mutableStateOf("") }
    var input by remember { mutableStateOf("") }
    var keyword by remember { mutableStateOf("") }
    var action by remember { mutableStateOf(actions[key].orEmpty()) }
    var rows by remember { mutableStateOf(emptyList<JSONObject>()) }
    var meta by remember { mutableStateOf(JSONObject()) }
    var parsed by remember { mutableStateOf<JSONObject?>(null) }
    var page by remember { mutableIntStateOf(0) }
    var cursor by remember { mutableStateOf<JSONObject?>(null) }
    var unlocked by remember { mutableStateOf(false) }
    var folders by remember { mutableStateOf(emptyList<DriveFile>()) }
    var selected by remember { mutableStateOf(file) }
    var confirm by remember { mutableStateOf<Pair<String, suspend () -> Unit>?>(null) }

    fun runRequest(block: suspend () -> Unit) {
        if (busy) return
        busy = true
        note = ""
        operation = scope.launch {
            try { block() }
            catch (e: CancellationException) { throw e }
            catch (e: Exception) {
                if (secret && e is QuarkApiException) {
                    when (e.code) {
                        "SECRET_NOT_SET" -> note = e.message?.takeIf { it.isNotBlank() }
                            ?: "当前账号尚未设置隐私空间密码，请先在夸克网盘开启隐私空间"
                        "RATE_LIMIT" -> note = e.message?.takeIf { it.isNotBlank() }
                            ?: "隐私空间密码输错次数过多，请稍后再试"
                        "SECRET_LOCKED" -> {
                            unlocked = false
                            folders = emptyList()
                            rows = emptyList()
                            note = e.message?.takeIf { it.isNotBlank() }
                                ?: "隐私空间已锁定，请重新输入隐私密码解锁"
                        }
                        else -> note = e.message?.takeIf { it.isNotBlank() }
                            ?: "暂时无法打开，请检查密码、网络和账号状态"
                    }
                } else {
                    note = if (secret) "暂时无法打开，请检查密码、网络和账号状态" else e.message ?: "请求失败，请重试"
                }
            } finally { busy = false }
        }
    }
    suspend fun load(next: Boolean = false) {
        val index = if (next) page + 1 else 1
        if (!next) {
            rows = emptyList()
            meta = JSONObject()
            page = 0
            cursor = null
        }
        val p = JSONObject().put("page", index).put("size", 60)
        val result = when {
            secret -> QuarkNativeBridge.callObject("secret.list", p.put("pdirFid", folders.lastOrNull()?.fid))
            key == "offlineDownload" -> QuarkNativeBridge.callObject("offline.tasks")
            key == "folderLayout" -> library(action, p.put("fid", files.currentFid))
            key in categories -> QuarkNativeBridge.callObject("fs.category", p.put("cat", key))
            else -> library(action, p.put("keyword", keyword).put("cursor", cursor))
        }
        val batch = if (key == "deviceBackup") {
            listOf("devices" to "设备", "storageByDevice" to "空间", "backups" to "备份").flatMap { (field, group) ->
                result.rows(field).map { it.put("_group", group) }
            }
        } else result.rows()
        rows = if (next) rows + batch else batch
        page = index
        cursor = result.optJSONObject("cursor")
        meta = result
        if (rows.isEmpty() && key != "folderLayout") note = "暂无记录"
    }
    fun close() {
        input = ""
        parsed = null
        rows = emptyList()
        dismiss()
    }
    fun showItem(item: DriveFile) {
        if (secret) {
            when {
                item.isDir -> runRequest { folders = folders + item; load() }
                item.isPreviewable -> {
                    vm.openPreview(item.copy(secret = true))
                    close()
                }
            }
            return
        }
        dismiss()
        when {
            item.isDir -> { onFiles(); vm.loadFromLibrary(item.fid, item.name) }
            item.isPreviewable -> vm.openPreview(item)
            else -> { onFiles(); vm.openFileDetail(item) }
        }
    }
    if (secret) {
        DisposableEffect(owner) {
            val observer = LifecycleEventObserver { _, event ->
                if (event == Lifecycle.Event.ON_STOP) close()
            }
            owner.lifecycle.addObserver(observer)
            onDispose {
                owner.lifecycle.removeObserver(observer)
                // A native login may finish after UI cancellation. Wait for it before dropping the token,
                // unless we are transitioning directly into a secret PreviewOverlay (which owns locking).
                val pending = operation
                pending?.cancel()
                if (!vm.hasActiveOrPendingSecretPreview()) {
                    owner.lifecycleScope.launch(NonCancellable) {
                        vaultAccess.withLock { runCatching { QuarkNativeBridge.callObject("secret.lock") } }
                    }
                }
            }
        }
    }
    LaunchedEffect(key) {
        if (!secret && key !in setOf("contentSearch", "docConvert", "duplicateFinder")) runRequest { load() }
    }
    Dialog(
        onDismissRequest = {
            if (secret && unlocked && folders.isNotEmpty()) {
                if (!busy) runRequest { folders = folders.dropLast(1); load() }
            } else {
                close()
            }
        },
        properties = DialogProperties(
            usePlatformDefaultWidth = false,
            decorFitsSystemWindows = false,
            securePolicy = if (secret) SecureFlagPolicy.SecureOn else SecureFlagPolicy.Inherit,
        ),
    ) {
        BackHandler(enabled = secret && unlocked && folders.isNotEmpty()) {
            if (!busy) runRequest { folders = folders.dropLast(1); load() }
        }
        Surface(Modifier.fillMaxSize()) {
            Column(Modifier.fillMaxSize().safeDrawingPadding().imePadding().padding(horizontal = 18.dp)) {
                Row(Modifier.heightIn(min = 58.dp), verticalAlignment = Alignment.CenterVertically) {
                    IconButton(onClick = ::close) { Icon(Icons.Rounded.Close, if (secret) "锁定并退出" else "关闭") }
                    Text(title, Modifier.weight(1f), style = MaterialTheme.typography.titleLarge, fontWeight = FontWeight.Bold)
                    if ((!secret || unlocked) && key !in setOf("docConvert", "duplicateFinder") && (key != "contentSearch" || keyword.isNotBlank())) {
                        IconButton(enabled = !busy, onClick = { runRequest { load() } }) { Icon(Icons.Rounded.Refresh, "刷新") }
                    }
                }
                if (busy) LinearProgressIndicator(Modifier.fillMaxWidth())
                if (note.isNotEmpty()) Text(note, Modifier.padding(vertical = 8.dp), color = MaterialTheme.colorScheme.primary)
                LazyColumn(Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(6.dp)) {
                    if (secret && !unlocked) item {
                        Text("请使用已设置的隐私空间密码。关闭页面或切到后台时重新锁定。")
                        OutlinedTextField(input, { input = it.take(64) }, modifier = Modifier.fillMaxWidth(),
                            label = { Text("空间密码") }, singleLine = true, enabled = !busy,
                            visualTransformation = PasswordVisualTransformation())
                        Button(enabled = !busy && input.isNotBlank(), onClick = {
                            runRequest {
                                val payload = JSONObject().put("password", input)
                                input = ""
                                try {
                                    val answer = vaultAccess.withLock {
                                        QuarkNativeBridge.callObject("secret.login", payload)
                                    }
                                    unlocked = answer.optBoolean("unlocked")
                                } finally { payload.remove("password") }
                                if (unlocked) load()
                            }
                        }) { Text("解锁") }
                    }
                    if (secret && unlocked) item {
                        TextButton(enabled = !busy && folders.isNotEmpty(), onClick = {
                            runRequest { folders = folders.dropLast(1); load() }
                        }) { Text(if (folders.isEmpty()) "隐私空间 · 根目录" else "上一级 · " + folders.last().name) }
                    }
                    if (key == "contentSearch" || key == "offlineDownload") item {
                        val offline = key == "offlineDownload"
                        OutlinedTextField(input, { input = it; parsed = null }, modifier = Modifier.fillMaxWidth(),
                            label = { Text(if (offline) "离线链接" else "文件内容关键字") }, singleLine = true, enabled = !busy)
                        TextButton(enabled = input.isNotBlank() && !busy, onClick = {
                            runRequest {
                                if (offline) {
                                    parsed = QuarkNativeBridge.callObject("offline.parse", JSONObject().put("url", input.trim()))
                                } else {
                                    keyword = input.trim()
                                    load()
                                }
                            }
                        }) { Text(if (offline) "解析链接" else "搜索内容") }
                    }
                    parsed?.let { result ->
                        val destination = files.breadcrumbs.last()
                        item {
                            Text(result.optString("title") + " · " + Formatters.bytes(result.optLong("totalSize")))
                            Button(enabled = !busy && result.optString("token").isNotBlank(), onClick = {
                                confirm = "提交离线下载到「${destination.name}」？" to suspend {
                                    QuarkNativeBridge.callObject("offline.submit", JSONObject()
                                        .put("token", result.getString("token")).put("pdirFid", destination.fid))
                                    parsed = null
                                    input = ""
                                    load()
                                    note = "已提交到云端"
                                }
                            }) { Text("保存到 " + destination.name) }
                        }
                        items(result.rows("files")) { f -> Text(f.optString("name", f.optString("path")), maxLines = 2) }
                    }
                    if (key == "favoriteFolders" || key == "recentSaved") item {
                        val tabs = if (key == "favoriteFolders") listOf("pins" to "本机固定", "starred" to "星标", "common" to "常用")
                            else listOf("saved" to "最近转存", "created" to "最近新建")
                        Row(Modifier.horizontalScroll(rememberScrollState()), horizontalArrangement = Arrangement.spacedBy(6.dp)) {
                            tabs.forEach { (value, label) ->
                                FilterChip(selected = value == action, enabled = !busy, onClick = {
                                    runRequest { action = value; load() }
                                }, label = { Text(label) })
                            }
                        }
                        if (file != null && action == "pins" && meta.has("scope") && rows.none { it.optString("fid") == file.fid }) {
                            Button(enabled = !busy, onClick = {
                                runRequest {
                                    library("pin", JSONObject().put("name", file.name).put("fid", file.fid).put("scope", meta.get("scope")))
                                    load()
                                }
                            }) { Text("固定「${file.name}」") }
                        }
                    }
                    if (key == "duplicateFinder") item {
                        Text("仅按大小分组，不能证明内容一致。只检查当前目录，不删除文件。")
                        Button(enabled = !busy && !files.isSearchMode, onClick = {
                            runRequest {
                                val seen = mutableMapOf<String, JSONObject>()
                                rows = emptyList()
                                var n = 0
                                var more = true
                                while (more && n < 100) {
                                    val r = library("scan", JSONObject().put("fid", files.currentFid).put("page", ++n))
                                    val before = seen.size
                                    r.rows().forEach { obj -> seen[obj.getString("fid")] = obj }
                                    more = r.optBoolean("hasMore")
                                    if (more && seen.size == before) error("目录分页没有更新，请重试")
                                    note = "已读取 ${seen.size} 项"
                                }
                                rows = duplicateCandidates(seen.values.toList())
                                note = (if (more) "已达 100 页上限 · " else "") + "共 ${rows.size} 个同大小候选"
                            }
                        }) { Text(if (files.isSearchMode) "请先退出搜索" else "检查当前目录") }
                    }
                    if (key == "folderLayout") item {
                        val stored = meta.optJSONObject("value")
                        val scopeId = meta.optString("scope")
                        val active = !busy && !files.isSearchMode && scopeId.isNotBlank()
                        val mode = if (files.gridMode) "grid" else "list"
                        Text("当前目录 · " + files.breadcrumbs.last().name)
                        Text(if (files.isSearchMode) "请先退出搜索" else if (stored == null) "尚未保存" else "已保存独立视图，可手动套用")
                        Button(enabled = active, onClick = {
                            runRequest {
                                library("setLayout", JSONObject().put("fid", files.currentFid).put("scope", scopeId)
                                    .put("sortBy", files.sortSpec).put("viewMode", mode))
                                load()
                                note = "已保存排序和布局"
                            }
                        }) { Text("保存当前视图") }
                        if (stored != null) {
                            TextButton(enabled = active, onClick = {
                                if (stored.optString("viewMode") != mode) vm.toggleGridMode()
                                vm.setSortSpec(stored.getString("sortBy"))
                                close()
                                onFiles()
                            }) { Text("使用已保存的视图") }
                            TextButton(enabled = active, onClick = {
                                runRequest {
                                    library("clearLayout", JSONObject().put("fid", files.currentFid).put("scope", scopeId))
                                    load()
                                    note = "已清除该目录的视图记录"
                                }
                            }) { Text("清除视图记录") }
                        }
                    }
                    if (key == "docConvert") {
                        val sourceFile = selected
                        if (sourceFile == null) {
                            item { Text("选择当前列表中的 PDF 或 Office 文档，也可从文件详情进入。") }
                            items(files.items.filter { it.isDocument }) { f ->
                                ToolRow(f.name, Formatters.bytes(f.size)) { TextButton(onClick = { selected = f }) { Text("选择") } }
                            }
                            item { TextButton(onClick = { close(); onFiles() }) { Text("前往文件列表") } }
                        } else {
                            val origin = documentSource(sourceFile.ext)
                            val targets = if (origin == "PDF") listOf("WORD", "EXCEL", "PPT", "LONG_IMG") else listOf("PDF", "LONG_IMG")
                            item { Text(sourceFile.name + " · " + Formatters.bytes(sourceFile.size)) }
                            items(targets) { target ->
                                val label = if (target == "LONG_IMG") "长图" else target
                                OutlinedButton(enabled = !busy && origin != null, onClick = {
                                    confirm = "转换为 $label 并保存至网盘？" to suspend {
                                        val res = library("docConvert", JSONObject().put("fid", sourceFile.fid)
                                            .put("originType", origin).put("targetType", target).put("secret", false))
                                        val id = res.optString("taskId")
                                        var done = res.optBoolean("done")
                                        if (!done && id.isNotBlank()) {
                                            for (i in 0 until 30) {
                                                delay(1200)
                                                val state = library("docConvertTask", JSONObject().put("taskId", id).put("retryIndex", i))
                                                if (state.optBoolean("failed")) error("文档转换失败")
                                                if (state.optBoolean("done")) { done = true; break }
                                            }
                                        }
                                        note = if (done) "转换完成" else "已提交，请稍后在网盘中检查结果"
                                        if (done) vm.refreshCurrentDirectory()
                                    }
                                }) { Text("转为 $label") }
                            }
                        }
                    }
                    items(rows) { obj ->
                        val item = DriveFile.fromJson(obj)
                        val size = if (item.isDir) "文件夹" else Formatters.bytes(item.size)
                        when (key) {
                            "deviceBackup" -> ToolRow(
                                obj.optString("_group") + " · " + obj.optString("name").ifBlank { obj.optString("deviceModel") },
                                listOf(obj.optString("platform"), obj.optString("uploadDm"),
                                    if (obj.has("size")) size else "").filter { it.isNotBlank() }.joinToString(" · "))
                            "seriesView" -> {
                                val first = obj.rows("files").firstOrNull()?.let(DriveFile::fromJson)
                                ToolRow(obj.optString("title"), "共 ${obj.optInt("count")} 集") {
                                    if (first != null) {
                                        if (first.isPreviewable) TextButton(onClick = { showItem(first) }) { Text("首集") }
                                        TextButton(onClick = {
                                            close(); onFiles(); vm.loadFromLibrary(first.pdirFid, obj.optString("title"))
                                        }) { Text("目录") }
                                    }
                                }
                            }
                            "deepRecycle" -> ToolRow(item.name, "$size · " + obj.optString("pdirName")) {
                                val id = obj.optString("recordId")
                                if (id.isNotBlank()) TextButton(enabled = !busy, onClick = {
                                    confirm = "找回「${item.name}」并恢复到网盘？" to suspend {
                                        val result = library("deepRecycleRecover", JSONObject().put("recordIds", JSONArray().put(id)))
                                        load()
                                        note = if (result.optBoolean("done")) "已找回" else "恢复请求已提交"
                                    }
                                }) { Text("找回") }
                            }
                            "offlineDownload" -> ToolRow(obj.optString("title"), when (obj.optInt("status")) {
                                2 -> "已完成"
                                3 -> "失败"
                                else -> "处理中 · ${obj.optInt("progress")}%"
                            })
                            else -> ToolRow(item.name, size) {
                                if (action == "pins" && meta.has("scope")) TextButton(enabled = !busy, onClick = {
                                    runRequest {
                                        library("unpin", JSONObject().put("fid", item.fid).put("scope", meta.get("scope")))
                                        load()
                                    }
                                }) { Text("取消固定") }
                                if (!secret || item.isDir || item.isPreviewable) TextButton(enabled = !busy, onClick = { showItem(item) }) { Text("打开") }
                            }
                        }
                    }
                    if (meta.optBoolean("hasMore")) item {
                        TextButton(enabled = !busy, onClick = { runRequest { load(next = true) } }) { Text("加载更多") }
                    }
                }
            }
        }
        confirm?.let { (prompt, execute) ->
            AlertDialog(onDismissRequest = { confirm = null }, title = { Text(prompt) },
                confirmButton = { TextButton(onClick = { confirm = null; runRequest(execute) }) { Text("确认") } },
                dismissButton = { TextButton(onClick = { confirm = null }) { Text("取消") } })
        }
    }
}
