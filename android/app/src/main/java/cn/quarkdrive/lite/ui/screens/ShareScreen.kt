package cn.quarkdrive.lite.ui.screens

import androidx.compose.foundation.clickable
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.rounded.*
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import cn.quarkdrive.lite.data.Formatters
import cn.quarkdrive.lite.ui.MainViewModel
import cn.quarkdrive.lite.ui.theme.QuarkRed

@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun ShareScreen(vm: MainViewModel) {
    val state by vm.share.collectAsState()
    var subTab by remember { mutableIntStateOf(0) } // 0=导入外链, 1=我的分享
    var showSaveFolderPicker by remember { mutableStateOf(false) }

    LaunchedEffect(subTab) {
        if (subTab == 1 && state.myShares.isEmpty()) {
            vm.loadMyShares()
        }
    }

    Scaffold(
        topBar = {
            TopAppBar(
                title = { Text("分享与外链", fontWeight = FontWeight.Bold) },
                actions = {
                    if (subTab == 0) {
                        TextButton(onClick = {
                            val clip = vm.storage.readClipboardShare()
                            if (clip != null) {
                                vm.openShareFromLink(clip.url, clip.passcode)
                            } else {
                                vm.toast("剪贴板未检测到夸克分享链接")
                            }
                        }) {
                            Icon(Icons.Rounded.ContentPaste, contentDescription = null, modifier = Modifier.size(18.dp))
                            Spacer(Modifier.width(4.dp))
                            Text("粘贴识别")
                        }
                    } else {
                        IconButton(onClick = { vm.loadMyShares() }) {
                            Icon(Icons.Rounded.Refresh, contentDescription = "刷新")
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
            PrimaryTabRow(selectedTabIndex = subTab) {
                Tab(selected = subTab == 0, onClick = { subTab = 0 }, text = { Text("导入外链 / 免转存直下") })
                Tab(selected = subTab == 1, onClick = { subTab = 1 }, text = { Text("我的分享") })
            }

            if (subTab == 0) {
                Column(
                    modifier = Modifier
                        .fillMaxSize()
                        .padding(14.dp),
                    verticalArrangement = Arrangement.spacedBy(10.dp),
                ) {
                    OutlinedTextField(
                        value = state.inputUrl,
                        onValueChange = { vm.updateShareInputs(url = it) },
                        label = { Text("夸克分享链接或完整口令") },
                        placeholder = { Text("https://pan.quark.cn/s/...") },
                        singleLine = true,
                        modifier = Modifier.fillMaxWidth(),
                    )
                    Row(horizontalArrangement = Arrangement.spacedBy(10.dp), verticalAlignment = Alignment.CenterVertically) {
                        OutlinedTextField(
                            value = state.passcode,
                            onValueChange = { vm.updateShareInputs(passcode = it) },
                            label = { Text("提取码（可选）") },
                            singleLine = true,
                            modifier = Modifier.weight(1f),
                        )
                        Button(
                            onClick = { vm.inspectCurrentShare("0") },
                            enabled = !state.loading,
                            modifier = Modifier.height(54.dp),
                        ) {
                            if (state.loading) {
                                CircularProgressIndicator(modifier = Modifier.size(18.dp), strokeWidth = 2.dp)
                            } else {
                                Text("解析外链")
                            }
                        }
                    }

                    if (state.error != null) {
                        Text(state.error!!, color = QuarkRed, style = MaterialTheme.typography.bodySmall)
                    }

                    val inspected = state.inspected
                    if (inspected != null) {
                        // Breadcrumbs
                        Row(
                            modifier = Modifier
                                .fillMaxWidth()
                                .horizontalScroll(rememberScrollState()),
                            verticalAlignment = Alignment.CenterVertically,
                        ) {
                            state.shareBreadcrumbs.forEachIndexed { idx, crumb ->
                                if (idx > 0) {
                                    Icon(Icons.Rounded.ChevronRight, contentDescription = null, modifier = Modifier.size(16.dp))
                                }
                                FilterChip(
                                    selected = idx == state.shareBreadcrumbs.lastIndex,
                                    onClick = { vm.inspectCurrentShare(crumb.fid, crumb.name) },
                                    label = { Text(crumb.name, maxLines = 1) },
                                )
                            }
                        }

                        // Action bar: Save to Drive & Direct Download
                        val loadedInfo = if (inspected.hasMore) {
                            "已加载 ${inspected.files.size} 项（第 ${inspected.page} 页，还有更多）"
                        } else {
                            "已加载全部 ${inspected.files.size} 项"
                        }
                        Text(
                            loadedInfo,
                            style = MaterialTheme.typography.labelSmall,
                            color = MaterialTheme.colorScheme.onSurfaceVariant,
                        )
                        Row(
                            modifier = Modifier.fillMaxWidth(),
                            horizontalArrangement = Arrangement.spacedBy(10.dp),
                        ) {
                            val countText = when {
                                state.selectedShareFids.isNotEmpty() -> "已选 (${state.selectedShareFids.size})"
                                inspected.hasMore -> "已加载 (${inspected.files.size})"
                                else -> "全部 (${inspected.files.size})"
                            }
                            Button(
                                onClick = { showSaveFolderPicker = true },
                                enabled = state.canOperateOnInspected,
                                modifier = Modifier.weight(1f),
                            ) {
                                Icon(Icons.Rounded.CloudDone, contentDescription = null, modifier = Modifier.size(18.dp))
                                Spacer(Modifier.width(6.dp))
                                Text("转存 $countText", maxLines = 1)
                            }
                            FilledTonalButton(
                                onClick = { vm.directDownloadSelectedShare() },
                                enabled = state.canOperateOnInspected,
                                modifier = Modifier.weight(1f),
                            ) {
                                Icon(Icons.Rounded.Download, contentDescription = null, modifier = Modifier.size(18.dp))
                                Spacer(Modifier.width(6.dp))
                                Text("免转存直下", maxLines = 1)
                            }
                        }

                        LazyColumn(
                            modifier = Modifier.weight(1f),
                            contentPadding = PaddingValues(bottom = 24.dp),
                        ) {
                            items(inspected.files, key = { it.fid }) { file ->
                                val checked = file.fid in state.selectedShareFids
                                ListItem(
                                    headlineContent = { Text(file.name, maxLines = 1, overflow = TextOverflow.Ellipsis) },
                                    supportingContent = {
                                        Text(if (file.isDir) "文件夹 · 点此浏览子目录" else Formatters.bytes(file.size))
                                    },
                                    leadingContent = {
                                        Row(verticalAlignment = Alignment.CenterVertically) {
                                            Checkbox(checked = checked, onCheckedChange = { vm.toggleShareSelect(file.fid) })
                                            FileTypeIcon(file, size = 28.dp)
                                        }
                                    },
                                    modifier = Modifier.clickable {
                                        if (file.isDir) vm.inspectCurrentShare(file.fid, file.name)
                                        else vm.toggleShareSelect(file.fid)
                                    },
                                )
                            }
                            if (inspected.hasMore) {
                                item(key = "share-load-more") {
                                    Box(
                                        modifier = Modifier
                                            .fillMaxWidth()
                                            .padding(12.dp),
                                        contentAlignment = Alignment.Center,
                                    ) {
                                        if (state.loadingMore) {
                                            CircularProgressIndicator(modifier = Modifier.size(22.dp), strokeWidth = 2.dp)
                                        } else {
                                            TextButton(onClick = { vm.loadMoreShareFiles() }) {
                                                Text("加载更多（已加载 ${inspected.files.size} / ${maxOf(inspected.total, inspected.files.size)}）")
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    } else if (!state.loading) {
                        Box(Modifier.weight(1f).fillMaxWidth(), contentAlignment = Alignment.Center) {
                            Text(
                                "支持解析夸克分享链接、浏览子目录、保存到网盘或免转存直接下载。\n系统浏览器点击 pan.quark.cn/s/... 也可直接唤起本页。",
                                style = MaterialTheme.typography.bodySmall,
                                color = MaterialTheme.colorScheme.onSurfaceVariant,
                            )
                        }
                    }
                }
            } else {
                if (state.loadingMyShares) {
                    Box(Modifier.fillMaxSize(), contentAlignment = Alignment.Center) {
                        CircularProgressIndicator()
                    }
                } else if (state.myShares.isEmpty()) {
                    Box(Modifier.fillMaxSize(), contentAlignment = Alignment.Center) {
                        Text("暂无已创建的分享记录", color = MaterialTheme.colorScheme.onSurfaceVariant)
                    }
                } else {
                    LazyColumn(
                        contentPadding = PaddingValues(12.dp),
                        verticalArrangement = Arrangement.spacedBy(8.dp),
                    ) {
                        items(state.myShares, key = { it.shareId.ifBlank { it.pwdId } }) { rec ->
                            Card(shape = RoundedCornerShape(14.dp)) {
                                ListItem(
                                    headlineContent = { Text(rec.title, maxLines = 1, overflow = TextOverflow.Ellipsis, fontWeight = FontWeight.Medium) },
                                    supportingContent = {
                                        val pass = if (rec.passcode.isNotBlank()) "提取码: ${rec.passcode} · " else ""
                                        Text("${pass}浏览 ${rec.clickCount}")
                                    },
                                    trailingContent = {
                                        IconButton(enabled = rec.shareUrl.isNotBlank(), onClick = {
                                            val text = if (rec.passcode.isNotBlank()) "${rec.shareUrl} 提取码：${rec.passcode}" else rec.shareUrl
                                            vm.storage.copyText("夸克分享", text)
                                            vm.toast("已复制分享链接")
                                        }) {
                                            Icon(Icons.Rounded.ContentCopy, contentDescription = "复制链接")
                                        }
                                    },
                                )
                            }
                        }
                        if (state.mySharesHasMore) {
                            item(key = "my-shares-load-more") {
                                Box(
                                    modifier = Modifier
                                        .fillMaxWidth()
                                        .padding(12.dp),
                                    contentAlignment = Alignment.Center,
                                ) {
                                    if (state.loadingMoreMyShares) {
                                        CircularProgressIndicator(modifier = Modifier.size(22.dp), strokeWidth = 2.dp)
                                    } else {
                                        TextButton(onClick = { vm.loadMoreMyShares() }) {
                                            Text("加载更多（已显示 ${state.myShares.size} / ${maxOf(state.mySharesTotal, state.myShares.size)}）")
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

    if (showSaveFolderPicker) {
        FolderPickerDialog(
            vm = vm,
            title = "选择转存到网盘的目录",
            onDismiss = { showSaveFolderPicker = false },
            onSelected = { destFid ->
                showSaveFolderPicker = false
                if (state.canOperateOnInspected) {
                    vm.saveSelectedShareToDrive(destFid)
                } else {
                    vm.toast("分享链接已变更，请重新解析后再转存")
                }
            },
        )
    }
}
