package cn.quarkdrive.lite.ui.screens

import androidx.compose.foundation.ExperimentalFoundationApi
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.combinedClickable
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.grid.GridCells
import androidx.compose.foundation.lazy.grid.GridItemSpan
import androidx.compose.foundation.lazy.grid.LazyVerticalGrid
import androidx.compose.foundation.lazy.grid.items
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.KeyboardActions
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.rounded.ArrowBack
import androidx.compose.material.icons.automirrored.rounded.Article
import androidx.compose.material.icons.automirrored.rounded.DriveFileMove
import androidx.compose.material.icons.automirrored.rounded.InsertDriveFile
import androidx.compose.material.icons.automirrored.rounded.Sort
import androidx.compose.material.icons.automirrored.rounded.ViewList
import androidx.compose.material.icons.rounded.*
import androidx.compose.material3.*
import androidx.compose.material3.pulltorefresh.PullToRefreshBox
import androidx.compose.runtime.*
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.input.ImeAction
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import cn.quarkdrive.lite.data.AuthStatus
import cn.quarkdrive.lite.data.DriveFile
import cn.quarkdrive.lite.data.Formatters
import cn.quarkdrive.lite.data.deduplicateDriveFiles
import cn.quarkdrive.lite.ui.MainViewModel
import cn.quarkdrive.lite.ui.theme.QuarkAmber
import cn.quarkdrive.lite.ui.theme.QuarkBlue
import cn.quarkdrive.lite.ui.theme.QuarkGreen
import cn.quarkdrive.lite.ui.theme.QuarkRed
import cn.quarkdrive.lite.ui.theme.QuarkTeal
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.Job
import kotlinx.coroutines.launch

@OptIn(ExperimentalMaterial3Api::class, ExperimentalFoundationApi::class)
@Composable
fun FilesScreen(
    vm: MainViewModel,
    onPickUploadFiles: () -> Unit,
    onPickUploadMedia: () -> Unit,
    onPickUploadFolder: () -> Unit,
) {
    val a1 = LocalA1.current.enabled
    val options by vm.settings.collectAsState()
    var toolTarget by remember { mutableStateOf<Pair<String, DriveFile>?>(null) }
    val auth by vm.auth.collectAsState()
    val state by vm.files.collectAsState()
    val displayItems = remember(state.items) { deduplicateDriveFiles(state.items) }
    val detailPair by vm.fileDetail.collectAsState()
    val clipboardShare by vm.clipboardShare.collectAsState()

    var searchOpen by remember { mutableStateOf(false) }
    var searchDraft by remember { mutableStateOf(state.searchQuery) }
    LaunchedEffect(state.searchQuery) {
        searchDraft = state.searchQuery
    }
    LaunchedEffect(state.isSearchMode) {
        if (state.isSearchMode) searchOpen = true
    }
    var showFabMenu by remember { mutableStateOf(false) }
    var showMkdirDialog by remember { mutableStateOf(false) }
    var showSortSheet by remember { mutableStateOf(false) }
    var renameTarget by remember { mutableStateOf<DriveFile?>(null) }
    var deleteConfirmFids by remember { mutableStateOf<List<String>?>(null) }
    var folderPickerAction by remember { mutableStateOf<Pair<String, List<String>>?>(null) } // "move"|"copy"
    var createShareTarget by remember { mutableStateOf<Triple<List<String>, String, Boolean>?>(null) }

    Scaffold(
        topBar = {
            if (state.selectionMode) {
                TopAppBar(
                    title = { Text("已选 ${state.selectedFids.size} 项", fontWeight = FontWeight.SemiBold) },
                    navigationIcon = {
                        IconButton(onClick = { vm.clearSelection() }) {
                            Icon(Icons.Rounded.Close, contentDescription = "取消选择")
                        }
                    },
                    actions = {
                        IconButton(onClick = { vm.selectAllVisible() }) {
                            Icon(Icons.Rounded.SelectAll, contentDescription = "全选")
                        }
                    },
                    colors = TopAppBarDefaults.topAppBarColors(
                        containerColor = MaterialTheme.colorScheme.primaryContainer,
                    ),
                )
            } else if (searchOpen || state.isSearchMode) {
                TopAppBar(
                    title = {
                        OutlinedTextField(
                            value = searchDraft,
                            onValueChange = { searchDraft = it },
                            placeholder = { Text("搜索网盘文件…") },
                            singleLine = true,
                            keyboardOptions = KeyboardOptions(imeAction = ImeAction.Search),
                            keyboardActions = KeyboardActions(onSearch = { vm.search(searchDraft) }),
                            modifier = Modifier.fillMaxWidth(),
                        )
                    },
                    navigationIcon = {
                        IconButton(onClick = {
                            searchOpen = false
                            searchDraft = ""
                            if (state.isSearchMode) vm.leaveSearch()
                        }) {
                            Icon(Icons.AutoMirrored.Rounded.ArrowBack, contentDescription = "返回")
                        }
                    },
                    actions = {
                        IconButton(onClick = { vm.search(searchDraft) }) {
                            Icon(Icons.Rounded.Search, contentDescription = "搜索")
                        }
                    },
                )
            } else {
                TopAppBar(
                    title = {
                        Text(
                            state.breadcrumbs.lastOrNull()?.name ?: "全部文件",
                            maxLines = 1,
                            overflow = TextOverflow.Ellipsis,
                            fontWeight = FontWeight.Bold,
                        )
                    },
                    navigationIcon = {
                        if (state.breadcrumbs.size > 1) {
                            IconButton(onClick = { vm.navigateUp() }) {
                                Icon(Icons.AutoMirrored.Rounded.ArrowBack, contentDescription = "上级目录")
                            }
                        }
                    },
                    actions = {
                        IconButton(onClick = { searchOpen = true }) {
                            Icon(Icons.Rounded.Search, contentDescription = "搜索")
                        }
                        IconButton(onClick = { vm.toggleGridMode() }) {
                            Icon(
                                if (state.gridMode) Icons.AutoMirrored.Rounded.ViewList else Icons.Rounded.GridView,
                                contentDescription = "切换视图",
                            )
                        }
                        IconButton(onClick = { showSortSheet = true }) {
                            Icon(Icons.AutoMirrored.Rounded.Sort, contentDescription = "排序")
                        }
                    },
                )
            }
        },
        bottomBar = {
            if (state.selectionMode) {
                val selectedFiles = displayItems.filter { it.fid in state.selectedFids }
                Surface(tonalElevation = 6.dp, shadowElevation = 8.dp) {
                    Row(
                        modifier = Modifier
                            .fillMaxWidth()
                            .padding(horizontal = 8.dp, vertical = 6.dp),
                        horizontalArrangement = Arrangement.SpaceAround,
                    ) {
                        BatchActionItem(Icons.Rounded.Download, "下载") { vm.downloadFiles(selectedFiles) }
                        BatchActionItem(Icons.Rounded.Share, "分享") {
                            val fids = selectedFiles.map { it.fid }
                            if (fids.isNotEmpty()) {
                                createShareTarget = Triple(fids, selectedFiles.firstOrNull()?.name ?: "夸克网盘分享", true)
                            }
                        }
                        BatchActionItem(Icons.AutoMirrored.Rounded.DriveFileMove, "移动") {
                            folderPickerAction = "move" to selectedFiles.map { it.fid }
                        }
                        if (selectedFiles.size == 1) {
                            BatchActionItem(Icons.Rounded.Edit, "重命名") { renameTarget = selectedFiles.first() }
                        } else {
                            BatchActionItem(Icons.Rounded.ContentCopy, "复制") {
                                folderPickerAction = "copy" to selectedFiles.map { it.fid }
                            }
                        }
                        BatchActionItem(Icons.Rounded.DeleteOutline, "删除", tint = QuarkRed) {
                            deleteConfirmFids = selectedFiles.map { it.fid }
                        }
                    }
                }
            }
        },
        floatingActionButton = {
            if (!state.selectionMode) {
                FloatingActionButton(
                    onClick = { showFabMenu = true },
                    containerColor = MaterialTheme.colorScheme.primary,
                    contentColor = MaterialTheme.colorScheme.onPrimary,
                ) {
                    Icon(Icons.Rounded.Add, contentDescription = "上传或新建")
                }
            }
        },
    ) { padding ->
        Column(
            modifier = Modifier
                .fillMaxSize()
                .padding(padding),
        ) {
            if (clipboardShare != null) {
                val share = clipboardShare!!
                Surface(
                    color = MaterialTheme.colorScheme.primaryContainer,
                    modifier = Modifier
                        .fillMaxWidth()
                        .padding(horizontal = 12.dp, vertical = 6.dp)
                        .clip(RoundedCornerShape(12.dp)),
                ) {
                    Row(
                        modifier = Modifier.padding(12.dp),
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(8.dp),
                    ) {
                        Icon(Icons.Rounded.Link, contentDescription = null, tint = MaterialTheme.colorScheme.primary)
                        Column(modifier = Modifier.weight(1f)) {
                            Text("检测到剪贴板夸克分享链接", style = MaterialTheme.typography.labelLarge, fontWeight = FontWeight.SemiBold)
                            Text(share.url, maxLines = 1, overflow = TextOverflow.Ellipsis, style = MaterialTheme.typography.bodySmall)
                        }
                        TextButton(onClick = { vm.openShareFromLink(share.url, share.passcode) }) { Text("导入") }
                        IconButton(onClick = { vm.dismissClipboardShare() }, modifier = Modifier.size(28.dp)) {
                            Icon(Icons.Rounded.Close, contentDescription = "忽略", modifier = Modifier.size(16.dp))
                        }
                    }
                }
            }

            if (!a1 && !state.isSearchMode && state.breadcrumbs.size == 1) {
                AccountSummaryCard(
                    auth = auth,
                    onClickStorage = { vm.openStorageBreakdown() },
                    onClickRecycle = { vm.openRecycleBin() },
                )
            }

            if (state.breadcrumbs.size > 1 && !state.isSearchMode) {
                Row(
                    modifier = Modifier
                        .fillMaxWidth()
                        .horizontalScroll(rememberScrollState())
                        .padding(horizontal = 12.dp, vertical = 4.dp),
                    verticalAlignment = Alignment.CenterVertically,
                ) {
                    state.breadcrumbs.forEachIndexed { idx, crumb ->
                        if (idx > 0) {
                            Icon(
                                Icons.Rounded.ChevronRight,
                                contentDescription = null,
                                modifier = Modifier.size(16.dp),
                                tint = MaterialTheme.colorScheme.onSurfaceVariant,
                            )
                        }
                        FilterChip(
                            selected = idx == state.breadcrumbs.lastIndex,
                            onClick = { vm.loadDirectory(crumb.fid, crumb.name) },
                            label = { Text(crumb.name, maxLines = 1) },
                        )
                    }
                }
            }

            PullToRefreshBox(
                isRefreshing = state.loading,
                onRefresh = { vm.refreshCurrentDirectory() },
                modifier = Modifier.fillMaxSize(),
            ) {
                when {
                    state.error != null && displayItems.isEmpty() -> {
                        Box(Modifier.fillMaxSize(), contentAlignment = Alignment.Center) {
                            Column(horizontalAlignment = Alignment.CenterHorizontally, verticalArrangement = Arrangement.spacedBy(8.dp)) {
                                Icon(Icons.Rounded.CloudOff, contentDescription = null, modifier = Modifier.size(48.dp), tint = MaterialTheme.colorScheme.onSurfaceVariant)
                                Text(state.error ?: "加载失败", color = MaterialTheme.colorScheme.onSurfaceVariant)
                                FilledTonalButton(onClick = { vm.refreshCurrentDirectory() }) { Text("重试") }
                            }
                        }
                    }
                    !state.loading && displayItems.isEmpty() -> {
                        Box(Modifier.fillMaxSize(), contentAlignment = Alignment.Center) {
                            Column(horizontalAlignment = Alignment.CenterHorizontally, verticalArrangement = Arrangement.spacedBy(8.dp)) {
                                Icon(Icons.Rounded.FolderOpen, contentDescription = null, modifier = Modifier.size(56.dp), tint = MaterialTheme.colorScheme.onSurfaceVariant.copy(alpha = 0.6f))
                                Text(
                                    if (state.isSearchMode) "未找到匹配的文件" else "此目录暂无文件",
                                    style = MaterialTheme.typography.bodyLarge,
                                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                                )
                            }
                        }
                    }
                    state.gridMode -> {
                        LazyVerticalGrid(
                            columns = GridCells.Adaptive(minSize = 112.dp),
                            contentPadding = PaddingValues(12.dp, 8.dp, 12.dp, 88.dp),
                            horizontalArrangement = Arrangement.spacedBy(10.dp),
                            verticalArrangement = Arrangement.spacedBy(10.dp),
                        ) {
                            items(displayItems, key = { it.fid }) { file ->
                                val selected = file.fid in state.selectedFids
                                FileGridCard(
                                    file = file,
                                    selected = selected,
                                    onClick = {
                                        if (state.selectionMode) vm.toggleSelect(file.fid)
                                        else if (file.isDir) vm.loadDirectory(file.fid, file.name)
                                        else if (file.isPreviewable) vm.openPreview(file)
                                        else if (file.isArchive) vm.openArchive(file)
                                        else vm.openFileDetail(file)
                                    },
                                    onLongClick = { vm.toggleSelect(file.fid) },
                                )
                            }
                            if (state.hasMore) {
                                item(key = "load-more", span = { GridItemSpan(maxLineSpan) }) {
                                    Box(
                                        modifier = Modifier
                                            .fillMaxWidth()
                                            .padding(16.dp),
                                        contentAlignment = Alignment.Center,
                                    ) {
                                        if (state.loadingMore) {
                                            CircularProgressIndicator(modifier = Modifier.size(24.dp), strokeWidth = 2.dp)
                                        } else {
                                            TextButton(onClick = { vm.loadMoreFiles() }) {
                                                Text("加载更多（已显示 ${displayItems.size} / ${state.total}）")
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                    else -> {
                        LazyColumn(
                            contentPadding = PaddingValues(bottom = 88.dp),
                        ) {
                            items(displayItems, key = { it.fid }) { file ->
                                val selected = file.fid in state.selectedFids
                                FileListRow(
                                    file = file,
                                    selected = selected,
                                    selectionMode = state.selectionMode,
                                    onClick = {
                                        if (state.selectionMode) vm.toggleSelect(file.fid)
                                        else if (file.isDir) vm.loadDirectory(file.fid, file.name)
                                        else if (file.isPreviewable) vm.openPreview(file)
                                        else if (file.isArchive) vm.openArchive(file)
                                        else vm.openFileDetail(file)
                                    },
                                    onLongClick = { vm.toggleSelect(file.fid) },
                                    onMoreClick = { vm.openFileDetail(file) },
                                )
                            }
                            if (state.hasMore) {
                                item(key = "load-more") {
                                    Box(
                                        modifier = Modifier
                                            .fillMaxWidth()
                                            .padding(16.dp),
                                        contentAlignment = Alignment.Center,
                                    ) {
                                        if (state.loadingMore) {
                                            CircularProgressIndicator(modifier = Modifier.size(24.dp), strokeWidth = 2.dp)
                                        } else {
                                            TextButton(onClick = { vm.loadMoreFiles() }) {
                                                Text("加载更多（已显示 ${displayItems.size} / ${state.total}）")
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    // FAB action sheet
    if (showFabMenu) {
        ModalBottomSheet(onDismissRequest = { showFabMenu = false }) {
            Column(modifier = Modifier.padding(bottom = 24.dp)) {
                Text(
                    "上传与新建",
                    style = MaterialTheme.typography.titleMedium,
                    fontWeight = FontWeight.Bold,
                    modifier = Modifier.padding(horizontal = 20.dp, vertical = 8.dp),
                )
                SheetActionRow(Icons.Rounded.UploadFile, "上传本地文件", "选择任意文档、压缩包或大文件") {
                    showFabMenu = false
                    onPickUploadFiles()
                }
                SheetActionRow(Icons.Rounded.PermMedia, "上传相册图片 / 视频", "从系统相册批量选取上传") {
                    showFabMenu = false
                    onPickUploadMedia()
                }
                SheetActionRow(Icons.Rounded.DriveFolderUpload, "上传整个文件夹", "保留子目录结构递归直传") {
                    showFabMenu = false
                    onPickUploadFolder()
                }
                SheetActionRow(Icons.Rounded.CreateNewFolder, "新建文件夹", "在当前目录创建子文件夹") {
                    showFabMenu = false
                    showMkdirDialog = true
                }
                SheetActionRow(Icons.Rounded.Link, "导入夸克分享外链", "保存到网盘或免转存直连下载") {
                    showFabMenu = false
                    vm.selectTab(cn.quarkdrive.lite.ui.MainTab.SHARE)
                }
            }
        }
    }

    // Sort sheet
    if (showSortSheet) {
        val options = listOf(
            "file_type:asc,file_name:asc" to "名称正序（文件夹优先）",
            "file_type:asc,file_name:desc" to "名称倒序",
            "file_type:asc,updated_at:desc" to "最近修改优先",
            "file_type:asc,updated_at:asc" to "最早修改优先",
            "file_type:asc,size:desc" to "文件体积从大到小",
            "file_type:asc,size:asc" to "文件体积从小到大",
        )
        ModalBottomSheet(onDismissRequest = { showSortSheet = false }) {
            Column(modifier = Modifier.padding(bottom = 24.dp)) {
                Text("排序方式", style = MaterialTheme.typography.titleMedium, fontWeight = FontWeight.Bold, modifier = Modifier.padding(horizontal = 20.dp, vertical = 8.dp))
                for ((spec, label) in options) {
                    ListItem(
                        headlineContent = { Text(label) },
                        trailingContent = {
                            if (state.sortSpec == spec) Icon(Icons.Rounded.Check, contentDescription = null, tint = MaterialTheme.colorScheme.primary)
                        },
                        modifier = Modifier.clickable {
                            showSortSheet = false
                            vm.setSortSpec(spec)
                        },
                    )
                }
            }
        }
    }

    // File details bottom sheet
    if (detailPair != null) {
        val (file, info) = detailPair!!
        ModalBottomSheet(onDismissRequest = { vm.closeFileDetail() }) {
            Column(
                modifier = Modifier
                    .fillMaxWidth()
                    .padding(horizontal = 20.dp, vertical = 8.dp)
                    .padding(bottom = 24.dp),
                verticalArrangement = Arrangement.spacedBy(10.dp),
            ) {
                Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(12.dp)) {
                    FileTypeIcon(file, size = 36.dp)
                    Column(modifier = Modifier.weight(1f)) {
                        Text(file.name, style = MaterialTheme.typography.titleMedium, fontWeight = FontWeight.Bold)
                        val sizeText = if (file.isDir) {
                            val totalBytes = info?.optLong("totalSize", info.optLong("size", 0L)) ?: 0L
                            val count = info?.optInt("items", info.optInt("fileCount", info.optInt("count", 0))) ?: 0
                            if (totalBytes > 0L || count > 0) "文件夹 · $count 个文件 · ${Formatters.bytes(totalBytes)}" else "文件夹"
                        } else {
                            Formatters.bytes(file.size)
                        }
                        Text("$sizeText · ${Formatters.timestamp(file.updatedAt)}", style = MaterialTheme.typography.bodySmall, color = MaterialTheme.colorScheme.onSurfaceVariant)
                    }
                }
                HorizontalDivider()
                if (!file.isDir) {
                    if (file.isPreviewable) {
                        SheetActionRow(Icons.Rounded.PlayCircleOutline, "在线预览 / 播放", "通过 Rust 本地鉴权代理流式打开") {
                            vm.closeFileDetail()
                            vm.openPreview(file)
                        }
                    }
                    if (file.isArchive) {
                        SheetActionRow(Icons.Rounded.FolderZip, "云端浏览与解压", "在线查看压缩包目录并云解压") {
                            vm.closeFileDetail()
                            vm.openArchive(file)
                        }
                    }
                    SheetActionRow(Icons.Rounded.Download, "下载到本地", "支持高速分片与后台续传") {
                        vm.closeFileDetail()
                        vm.downloadFiles(listOf(file))
                    }
                }
                if (a1 && file.isDocument && options.optBoolean("docConvert")) {
                    SheetActionRow(Icons.Rounded.PictureAsPdf, "云端文档转换", null) {
                        vm.closeFileDetail()
                        toolTarget = "docConvert" to file
                    }
                }
                if (a1 && file.isDir && options.optBoolean("favoriteFolders")) {
                    SheetActionRow(Icons.Rounded.BookmarkBorder, "固定到常用文件夹", null) {
                        vm.closeFileDetail()
                        toolTarget = "favoriteFolders" to file
                    }
                }
                SheetActionRow(Icons.Rounded.Edit, "重命名", null) {
                    vm.closeFileDetail()
                    renameTarget = file
                }
                SheetActionRow(Icons.AutoMirrored.Rounded.DriveFileMove, "移动到其他目录", null) {
                    vm.closeFileDetail()
                    folderPickerAction = "move" to listOf(file.fid)
                }
                SheetActionRow(Icons.Rounded.Share, "创建分享链接", null) {
                    vm.closeFileDetail()
                    createShareTarget = Triple(listOf(file.fid), file.name, false)
                }
                SheetActionRow(Icons.Rounded.DeleteOutline, "移入回收站", null, tint = QuarkRed) {
                    vm.closeFileDetail()
                    deleteConfirmFids = listOf(file.fid)
                }
            }
        }
    }

    toolTarget?.let { (key, file) ->
        A1CloudSheet(vm, key, file, onFiles = {}, dismiss = { toolTarget = null })
    }

    // Dialogs
    if (showMkdirDialog) {
        TextInputDialog(
            title = "新建文件夹",
            placeholder = "输入文件夹名称",
            confirmLabel = "创建",
            onDismiss = { showMkdirDialog = false },
            onConfirm = { name ->
                showMkdirDialog = false
                vm.createFolder(name)
            },
        )
    }

    if (renameTarget != null) {
        val target = renameTarget!!
        TextInputDialog(
            title = "重命名",
            initialValue = target.name,
            placeholder = "输入新名称",
            confirmLabel = "保存",
            onDismiss = { renameTarget = null },
            onConfirm = { newName ->
                renameTarget = null
                vm.renameFile(target, newName)
            },
        )
    }

    if (deleteConfirmFids != null) {
        val fids = deleteConfirmFids!!
        AlertDialog(
            onDismissRequest = { deleteConfirmFids = null },
            title = { Text("移入回收站？") },
            text = { Text("确定将选中的 ${fids.size} 项文件移入云端回收站吗？后续可在回收站中恢复。") },
            confirmButton = {
                TextButton(onClick = {
                    deleteConfirmFids = null
                    vm.deleteFiles(fids)
                }) { Text("删除", color = QuarkRed) }
            },
            dismissButton = {
                TextButton(onClick = { deleteConfirmFids = null }) { Text("取消") }
            },
        )
    }

    if (folderPickerAction != null) {
        val (kind, fids) = folderPickerAction!!
        FolderPickerDialog(
            vm = vm,
            title = if (kind == "move") "移动到目标目录" else "复制到目标目录",
            onDismiss = { folderPickerAction = null },
            onSelected = { destFid ->
                folderPickerAction = null
                if (kind == "move") vm.moveFiles(fids, destFid) else vm.copyFiles(fids, destFid)
            },
        )
    }

    createShareTarget?.let { (fids, defaultTitle, clearSelection) ->
        CreateShareDialog(
            defaultTitle = defaultTitle,
            onDismiss = { createShareTarget = null },
            onConfirm = { title, expiredType, pass ->
                createShareTarget = null
                vm.createShareForFids(fids, title, expiredType, pass, clearSelectionAfter = clearSelection)
            },
        )
    }
}

@Composable
private fun AccountSummaryCard(
    auth: AuthStatus,
    onClickStorage: () -> Unit,
    onClickRecycle: () -> Unit,
) {
    Card(
        modifier = Modifier
            .fillMaxWidth()
            .padding(horizontal = 12.dp, vertical = 6.dp),
        shape = RoundedCornerShape(16.dp),
        colors = CardDefaults.cardColors(containerColor = MaterialTheme.colorScheme.surface),
    ) {
        Column(modifier = Modifier.padding(14.dp), verticalArrangement = Arrangement.spacedBy(8.dp)) {
            Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(10.dp)) {
                Box(
                    modifier = Modifier
                        .size(38.dp)
                        .clip(CircleShape)
                        .background(MaterialTheme.colorScheme.primaryContainer),
                    contentAlignment = Alignment.Center,
                ) {
                    Text(
                        auth.nickname.take(1).ifBlank { "夸" },
                        color = MaterialTheme.colorScheme.primary,
                        fontWeight = FontWeight.Bold,
                    )
                }
                Column(modifier = Modifier.weight(1f)) {
                    Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(6.dp)) {
                        Text(auth.nickname.ifBlank { "已登录账号" }, fontWeight = FontWeight.SemiBold, maxLines = 1, overflow = TextOverflow.Ellipsis)
                        Surface(
                            color = if (auth.memberTier.contains("VIP")) QuarkAmber.copy(alpha = 0.2f) else MaterialTheme.colorScheme.surfaceVariant,
                            shape = RoundedCornerShape(6.dp),
                        ) {
                            Text(
                                auth.memberLabel.ifBlank { "普通" },
                                style = MaterialTheme.typography.labelSmall,
                                color = if (auth.memberTier.contains("VIP")) Color(0xFFB45309) else MaterialTheme.colorScheme.onSurfaceVariant,
                                modifier = Modifier.padding(horizontal = 6.dp, vertical = 2.dp),
                            )
                        }
                    }
                    if (auth.totalCapacity > 0L) {
                        Text(
                            "已用 ${Formatters.bytes(auth.usedCapacity)} / ${Formatters.bytes(auth.totalCapacity)}",
                            style = MaterialTheme.typography.labelSmall,
                            color = MaterialTheme.colorScheme.onSurfaceVariant,
                        )
                    }
                }
                IconButton(onClick = onClickStorage) {
                    Icon(Icons.Rounded.PieChart, contentDescription = "空间明细", tint = MaterialTheme.colorScheme.primary)
                }
                IconButton(onClick = onClickRecycle) {
                    Icon(Icons.Rounded.Recycling, contentDescription = "回收站", tint = MaterialTheme.colorScheme.onSurfaceVariant)
                }
            }
            if (auth.totalCapacity > 0L) {
                LinearProgressIndicator(
                    progress = { auth.usageRatio },
                    modifier = Modifier
                        .fillMaxWidth()
                        .height(5.dp)
                        .clip(RoundedCornerShape(3.dp)),
                )
            }
        }
    }
}

@OptIn(ExperimentalFoundationApi::class)
@Composable
private fun FileListRow(
    file: DriveFile,
    selected: Boolean,
    selectionMode: Boolean,
    onClick: () -> Unit,
    onLongClick: () -> Unit,
    onMoreClick: () -> Unit,
) {
    val compact = LocalA1.current.enabled
    Surface(
        color = if (selected) MaterialTheme.colorScheme.primaryContainer.copy(alpha = 0.45f) else Color.Transparent,
        modifier = Modifier
            .fillMaxWidth()
            .combinedClickable(onClick = onClick, onLongClick = onLongClick),
    ) {
        Row(
            modifier = Modifier.padding(horizontal = 14.dp, vertical = if (compact) 6.dp else 10.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(12.dp),
        ) {
            if (selectionMode) {
                Checkbox(checked = selected, onCheckedChange = { onClick() })
            }
            FileTypeIcon(file, size = if (compact) 30.dp else 34.dp)
            Column(modifier = Modifier.weight(1f)) {
                Text(
                    file.name,
                    style = MaterialTheme.typography.bodyLarge,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                )
                val subtitle = buildString {
                    if (!file.isDir) {
                        append(Formatters.bytes(file.size))
                        append(" · ")
                    }
                    append(Formatters.timestamp(file.updatedAt).ifBlank { if (file.isDir) "文件夹" else "" })
                }
                Text(
                    subtitle,
                    style = MaterialTheme.typography.bodySmall,
                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                    maxLines = 1,
                )
            }
            if (!selectionMode) {
                IconButton(onClick = onMoreClick) {
                    Icon(Icons.Rounded.MoreVert, contentDescription = "更多操作", tint = MaterialTheme.colorScheme.onSurfaceVariant)
                }
            }
        }
    }
}

@OptIn(ExperimentalFoundationApi::class)
@Composable
private fun FileGridCard(
    file: DriveFile,
    selected: Boolean,
    onClick: () -> Unit,
    onLongClick: () -> Unit,
) {
    Card(
        shape = RoundedCornerShape(14.dp),
        colors = CardDefaults.cardColors(
            containerColor = if (selected) MaterialTheme.colorScheme.primaryContainer else MaterialTheme.colorScheme.surface,
        ),
        modifier = Modifier.combinedClickable(onClick = onClick, onLongClick = onLongClick),
    ) {
        Column(
            modifier = Modifier
                .fillMaxWidth()
                .padding(12.dp),
            horizontalAlignment = Alignment.CenterHorizontally,
            verticalArrangement = Arrangement.spacedBy(8.dp),
        ) {
            FileTypeIcon(file, size = 40.dp)
            Text(
                file.name,
                style = MaterialTheme.typography.bodySmall,
                maxLines = 2,
                overflow = TextOverflow.Ellipsis,
            )
            if (!file.isDir) {
                Text(
                    Formatters.bytes(file.size),
                    style = MaterialTheme.typography.labelSmall,
                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                )
            }
        }
    }
}

@Composable
fun FileTypeIcon(file: DriveFile, size: androidx.compose.ui.unit.Dp = 32.dp) {
    val (icon, tint) = when {
        file.isDir -> Icons.Rounded.Folder to QuarkAmber
        file.isVideo -> Icons.Rounded.Movie to QuarkBlue
        file.isAudio -> Icons.Rounded.MusicNote to Color(0xFF8B5CF6)
        file.isImage -> Icons.Rounded.Image to QuarkGreen
        file.isArchive -> Icons.Rounded.FolderZip to Color(0xFFEA580C)
        file.isDocument -> Icons.Rounded.Description to QuarkTeal
        file.isText -> Icons.AutoMirrored.Rounded.Article to MaterialTheme.colorScheme.secondary
        else -> Icons.AutoMirrored.Rounded.InsertDriveFile to MaterialTheme.colorScheme.onSurfaceVariant
    }
    Icon(icon, contentDescription = null, tint = tint, modifier = Modifier.size(size))
}

@Composable
private fun BatchActionItem(
    icon: ImageVector,
    label: String,
    tint: Color = MaterialTheme.colorScheme.onSurface,
    onClick: () -> Unit,
) {
    Column(
        modifier = Modifier
            .clip(RoundedCornerShape(10.dp))
            .clickable(onClick = onClick)
            .padding(horizontal = 10.dp, vertical = 6.dp),
        horizontalAlignment = Alignment.CenterHorizontally,
    ) {
        Icon(icon, contentDescription = label, tint = tint, modifier = Modifier.size(22.dp))
        Text(label, style = MaterialTheme.typography.labelSmall, color = tint)
    }
}

@Composable
fun SheetActionRow(
    icon: ImageVector,
    title: String,
    subtitle: String?,
    tint: Color = MaterialTheme.colorScheme.onSurface,
    onClick: () -> Unit,
) {
    ListItem(
        headlineContent = { Text(title, color = tint) },
        supportingContent = if (subtitle != null) ({ Text(subtitle) }) else null,
        leadingContent = { Icon(icon, contentDescription = null, tint = tint) },
        modifier = Modifier.clickable(onClick = onClick),
    )
}

@Composable
fun TextInputDialog(
    title: String,
    initialValue: String = "",
    placeholder: String = "",
    confirmLabel: String = "确定",
    onDismiss: () -> Unit,
    onConfirm: (String) -> Unit,
) {
    var value by remember { mutableStateOf(initialValue) }
    AlertDialog(
        onDismissRequest = onDismiss,
        title = { Text(title) },
        text = {
            OutlinedTextField(
                value = value,
                onValueChange = { value = it },
                placeholder = { Text(placeholder) },
                singleLine = true,
                modifier = Modifier.fillMaxWidth(),
            )
        },
        confirmButton = {
            TextButton(onClick = { onConfirm(value) }, enabled = value.isNotBlank()) { Text(confirmLabel) }
        },
        dismissButton = {
            TextButton(onClick = onDismiss) { Text("取消") }
        },
    )
}

@Composable
fun FolderPickerDialog(
    vm: MainViewModel,
    title: String,
    onDismiss: () -> Unit,
    onSelected: (String) -> Unit,
) {
    var curFid by remember { mutableStateOf("0") }
    var stack by remember { mutableStateOf(listOf("0" to "全部文件")) }
    var folders by remember { mutableStateOf<List<DriveFile>>(emptyList()) }
    var page by remember { mutableIntStateOf(1) }
    var hasMore by remember { mutableStateOf(false) }
    var loading by remember { mutableStateOf(true) }
    var loadingMore by remember { mutableStateOf(false) }
    var loadError by remember { mutableStateOf<String?>(null) }
    var loadJob by remember { mutableStateOf<Job?>(null) }
    val scope = rememberCoroutineScope()

    fun load(fid: String, reset: Boolean = true) {
        loadJob?.cancel()
        val targetPage = if (reset) 1 else page + 1
        if (reset) {
            loading = true
            loadingMore = false
            folders = emptyList()
            page = 1
            hasMore = false
            loadError = null
        } else {
            loadingMore = true
            loadError = null
        }
        loadJob = scope.launch {
            val result = runCatching { vm.repo.listFiles(fid, page = targetPage, size = 100) }
            if (fid != curFid) return@launch
            result.onSuccess { filesPage ->
                val dirs = deduplicateDriveFiles(filesPage.items.filter { it.isDir })
                folders = if (reset) dirs else deduplicateDriveFiles(folders, dirs)
                page = targetPage
                hasMore = filesPage.hasMore && filesPage.items.isNotEmpty()
                loadError = null
            }.onFailure { err ->
                if (err is CancellationException) return@onFailure
                loadError = err.message?.takeIf { it.isNotBlank() } ?: "读取目录失败，请重试"
            }
            loading = false
            loadingMore = false
        }
    }

    LaunchedEffect(curFid) { load(curFid, reset = true) }

    AlertDialog(
        onDismissRequest = onDismiss,
        title = { Text(title) },
        text = {
            Column(modifier = Modifier.heightIn(min = 180.dp, max = 360.dp)) {
                Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(6.dp)) {
                    if (stack.size > 1) {
                        IconButton(
                            onClick = {
                                stack = stack.dropLast(1)
                                curFid = stack.last().first
                            },
                            modifier = Modifier.size(28.dp),
                        ) {
                            Icon(Icons.AutoMirrored.Rounded.ArrowBack, contentDescription = "返回")
                        }
                    }
                    Text("当前：${stack.last().second}", style = MaterialTheme.typography.labelLarge, fontWeight = FontWeight.SemiBold)
                }
                HorizontalDivider(modifier = Modifier.padding(vertical = 6.dp))
                if (loading) {
                    Box(Modifier.fillMaxWidth().height(120.dp), contentAlignment = Alignment.Center) {
                        CircularProgressIndicator()
                    }
                } else if (loadError != null && folders.isEmpty()) {
                    Box(Modifier.fillMaxWidth().height(120.dp), contentAlignment = Alignment.Center) {
                        Column(
                            horizontalAlignment = Alignment.CenterHorizontally,
                            verticalArrangement = Arrangement.spacedBy(8.dp),
                        ) {
                            Text(loadError.orEmpty(), color = QuarkRed, style = MaterialTheme.typography.bodySmall)
                            FilledTonalButton(onClick = { load(curFid, reset = true) }) {
                                Text("重试")
                            }
                        }
                    }
                } else if (folders.isEmpty()) {
                    Box(Modifier.fillMaxWidth().height(120.dp), contentAlignment = Alignment.Center) {
                        Text("无子文件夹", color = MaterialTheme.colorScheme.onSurfaceVariant)
                    }
                } else {
                    val displayFolders = remember(folders) { deduplicateDriveFiles(folders) }
                    LazyColumn {
                        items(displayFolders, key = { it.fid }) { dir ->
                            ListItem(
                                headlineContent = { Text(dir.name, maxLines = 1, overflow = TextOverflow.Ellipsis) },
                                leadingContent = { Icon(Icons.Rounded.Folder, contentDescription = null, tint = QuarkAmber) },
                                modifier = Modifier.clickable {
                                    stack = stack + (dir.fid to dir.name)
                                    curFid = dir.fid
                                },
                            )
                        }
                        if (loadError != null) {
                            item(key = "load-more-error") {
                                Row(
                                    modifier = Modifier.fillMaxWidth().padding(8.dp),
                                    horizontalArrangement = Arrangement.Center,
                                    verticalAlignment = Alignment.CenterVertically,
                                ) {
                                    Text(
                                        loadError.orEmpty(),
                                        color = QuarkRed,
                                        style = MaterialTheme.typography.bodySmall,
                                        modifier = Modifier.weight(1f),
                                    )
                                    TextButton(onClick = { load(curFid, reset = false) }) {
                                        Text("重试")
                                    }
                                }
                            }
                        } else if (hasMore) {
                            item(key = "load-more-dirs") {
                                Box(Modifier.fillMaxWidth().padding(8.dp), contentAlignment = Alignment.Center) {
                                    if (loadingMore) {
                                        CircularProgressIndicator(modifier = Modifier.size(20.dp), strokeWidth = 2.dp)
                                    } else {
                                        TextButton(onClick = { load(curFid, reset = false) }) {
                                            Text("加载更多目录")
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        },
        confirmButton = {
            Button(onClick = { onSelected(curFid) }) { Text("选定此处") }
        },
        dismissButton = {
            TextButton(onClick = onDismiss) { Text("取消") }
        },
    )
}

@Composable
private fun CreateShareDialog(
    defaultTitle: String,
    onDismiss: () -> Unit,
    onConfirm: (String, Int, String) -> Unit,
) {
    var title by remember { mutableStateOf(defaultTitle) }
    var passcode by remember { mutableStateOf("") }
    var expiredType by remember { mutableIntStateOf(1) } // 1=永久, 2=1天, 3=7天, 4=30天

    AlertDialog(
        onDismissRequest = onDismiss,
        title = { Text("创建分享链接") },
        text = {
            Column(verticalArrangement = Arrangement.spacedBy(10.dp)) {
                OutlinedTextField(
                    value = title,
                    onValueChange = { title = it },
                    label = { Text("分享标题") },
                    singleLine = true,
                    modifier = Modifier.fillMaxWidth(),
                )
                OutlinedTextField(
                    value = passcode,
                    onValueChange = { if (it.length <= 4) passcode = it },
                    label = { Text("提取码（可选，4 位字母/数字，留空公开）") },
                    singleLine = true,
                    modifier = Modifier.fillMaxWidth(),
                )
                Row(horizontalArrangement = Arrangement.spacedBy(6.dp)) {
                    listOf(1 to "永久", 2 to "1天", 3 to "7天", 4 to "30天").forEach { (code, label) ->
                        FilterChip(
                            selected = expiredType == code,
                            onClick = { expiredType = code },
                            label = { Text(label) },
                        )
                    }
                }
            }
        },
        confirmButton = {
            Button(onClick = { onConfirm(title.ifBlank { defaultTitle }, expiredType, passcode) }) {
                Text("生成并复制")
            }
        },
        dismissButton = {
            TextButton(onClick = onDismiss) { Text("取消") }
        },
    )
}
