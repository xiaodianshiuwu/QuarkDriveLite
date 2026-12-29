package cn.quarkdrive.lite.ui.screens

import android.content.Intent
import android.net.Uri
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.lazy.rememberLazyListState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.rounded.ArrowBack
import androidx.compose.material.icons.automirrored.rounded.Send
import androidx.compose.material.icons.rounded.*
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.input.PasswordVisualTransformation
import androidx.compose.ui.unit.dp
import cn.quarkdrive.lite.data.FeedbackCategoryMapper
import cn.quarkdrive.lite.data.FeedbackItem
import cn.quarkdrive.lite.data.HubLiveBanner
import cn.quarkdrive.lite.data.HubPopup
import cn.quarkdrive.lite.ui.MainTab
import cn.quarkdrive.lite.ui.MainViewModel
import cn.quarkdrive.lite.ui.theme.QuarkAmber
import cn.quarkdrive.lite.ui.theme.QuarkGreen
import cn.quarkdrive.lite.ui.theme.QuarkRed

/**
 * Global top announcement & update notification bar shown across main tabs,
 * matching the PC Hub `liveBanner` / `notice` / `hasUpdate` UX.
 */
@Composable
fun HubGlobalBanners(vm: MainViewModel) {
    val context = LocalContext.current
    val hub by vm.hubUi.collectAsState()

    val openUrl: (String, String) -> Unit = { url, action ->
        when {
            action == "update" -> {
                vm.selectTab(MainTab.SETTINGS)
                vm.checkForUpdates(silent = false)
            }
            url.startsWith("https://", ignoreCase = true) -> {
                runCatching {
                    context.startActivity(Intent(Intent.ACTION_VIEW, Uri.parse(url)).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK))
                }.onFailure { vm.toast("无法打开链接：${it.message}") }
            }
        }
    }

    Column(modifier = Modifier.fillMaxWidth()) {
        hub.activeBanner?.let { banner ->
            HubBannerStrip(
                banner = banner,
                onCta = { openUrl(banner.ctaUrl, banner.ctaAction) },
                onDismiss = { vm.dismissLiveBanner(banner.id) },
            )
        }

        val upd = hub.updateCheck
        if (upd != null && upd.hasUpdate && (!hub.updateBannerDismissed || upd.forceUpgrade)) {
            val isForce = upd.forceUpgrade
            val bg = if (isForce) QuarkRed.copy(alpha = 0.12f) else MaterialTheme.colorScheme.primaryContainer.copy(alpha = 0.85f)
            val tint = if (isForce) QuarkRed else MaterialTheme.colorScheme.primary
            Surface(color = bg, modifier = Modifier.fillMaxWidth()) {
                Row(
                    modifier = Modifier
                        .fillMaxWidth()
                        .padding(horizontal = 12.dp, vertical = 8.dp),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(8.dp),
                ) {
                    Icon(Icons.Rounded.SystemUpdate, contentDescription = null, tint = tint, modifier = Modifier.size(18.dp))
                    Column(modifier = Modifier.weight(1f)) {
                        Text(
                            if (isForce) "【重要更新】请升级至 v${upd.latestVersion}" else "发现 Android 新版本 v${upd.latestVersion}",
                            style = MaterialTheme.typography.labelLarge,
                            fontWeight = FontWeight.SemiBold,
                            color = tint,
                        )
                        if (hub.downloading) {
                            Text(
                                hub.downloadStatus.ifBlank { "正在下载更新包 (${hub.downloadPercent}%)…" },
                                style = MaterialTheme.typography.bodySmall,
                            )
                        } else {
                            Text(
                                "支持应用内一键下载、SHA-256 验签并安装",
                                style = MaterialTheme.typography.bodySmall,
                                color = MaterialTheme.colorScheme.onSurfaceVariant,
                            )
                        }
                    }
                    Button(
                        onClick = { vm.downloadAndInstallUpdate() },
                        enabled = !hub.downloading,
                        contentPadding = PaddingValues(horizontal = 10.dp, vertical = 4.dp),
                    ) {
                        Text(if (hub.downloading) "${hub.downloadPercent}%" else "一键更新", style = MaterialTheme.typography.labelMedium)
                    }
                    if (!isForce) {
                        IconButton(onClick = { vm.dismissUpdateBanner() }, modifier = Modifier.size(28.dp)) {
                            Icon(Icons.Rounded.Close, contentDescription = "关闭", modifier = Modifier.size(16.dp))
                        }
                    }
                }
            }
        }
    }

    hub.activePopup?.let { popup ->
        HubPopupDialog(
            popup = popup,
            onCta = {
                vm.dismissPopup(popup.id)
                openUrl(popup.ctaUrl, popup.ctaAction)
            },
            onDismiss = { vm.dismissPopup(popup.id) },
        )
    }
}

@Composable
private fun HubBannerStrip(
    banner: HubLiveBanner,
    onCta: () -> Unit,
    onDismiss: () -> Unit,
) {
    val (bg, tint, icon) = when (banner.level.lowercase()) {
        "error" -> Triple(QuarkRed.copy(alpha = 0.13f), QuarkRed, Icons.Rounded.ErrorOutline)
        "warn", "warning" -> Triple(QuarkAmber.copy(alpha = 0.16f), Color(0xFFB45309), Icons.Rounded.Campaign)
        else -> Triple(MaterialTheme.colorScheme.secondaryContainer.copy(alpha = 0.85f), MaterialTheme.colorScheme.primary, Icons.Rounded.Campaign)
    }
    Surface(color = bg, modifier = Modifier.fillMaxWidth()) {
        Row(
            modifier = Modifier
                .fillMaxWidth()
                .padding(horizontal = 12.dp, vertical = 8.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(8.dp),
        ) {
            Icon(icon, contentDescription = null, tint = tint, modifier = Modifier.size(18.dp))
            Text(
                "公告：${banner.text}",
                style = MaterialTheme.typography.bodySmall,
                modifier = Modifier.weight(1f),
            )
            if (banner.ctaLabel.isNotBlank() && (banner.ctaAction == "update" || banner.ctaUrl.startsWith("https://", true))) {
                TextButton(
                    onClick = onCta,
                    contentPadding = PaddingValues(horizontal = 8.dp, vertical = 2.dp),
                ) {
                    Text(banner.ctaLabel, style = MaterialTheme.typography.labelMedium)
                }
            }
            if (banner.dismissible) {
                IconButton(onClick = onDismiss, modifier = Modifier.size(28.dp)) {
                    Icon(Icons.Rounded.Close, contentDescription = "关闭公告", modifier = Modifier.size(16.dp))
                }
            }
        }
    }
}

@Composable
private fun HubPopupDialog(
    popup: HubPopup,
    onCta: () -> Unit,
    onDismiss: () -> Unit,
) {
    AlertDialog(
        onDismissRequest = { if (popup.dismissible) onDismiss() },
        icon = {
            Icon(
                if (popup.level == "warn" || popup.level == "error") Icons.Rounded.WarningAmber else Icons.Rounded.Campaign,
                contentDescription = null,
                tint = if (popup.level == "error") QuarkRed else MaterialTheme.colorScheme.primary,
            )
        },
        title = { Text(popup.title, fontWeight = FontWeight.Bold) },
        text = { Text(popup.body, style = MaterialTheme.typography.bodyMedium) },
        confirmButton = {
            if (popup.ctaLabel.isNotBlank() && (popup.ctaAction == "update" || popup.ctaUrl.startsWith("https://", true))) {
                Button(onClick = onCta) { Text(popup.ctaLabel) }
            } else {
                Button(onClick = onDismiss) { Text("我知道了") }
            }
        },
        dismissButton = if (popup.dismissible && popup.ctaLabel.isNotBlank()) {
            { TextButton(onClick = onDismiss) { Text("稍后再说") } }
        } else {
            null
        },
    )
}

@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun FeedbackCenterScreen(vm: MainViewModel) {
    val hub by vm.hubUi.collectAsState()
    var category by remember { mutableStateOf("download") }
    var message by remember { mutableStateOf("") }
    var contact by remember { mutableStateOf("") }
    var includeLogs by remember { mutableStateOf(true) }
    val categories = listOf(
        "download" to "下载问题",
        "upload" to "上传问题",
        "preview" to "在线预览",
        "login" to "登录异常",
        "feature" to "功能建议",
        "other" to "其他",
    )

    LaunchedEffect(Unit) { vm.refreshFeedback() }

    Scaffold(
        topBar = {
            TopAppBar(
                title = { Text("意见反馈与回复", fontWeight = FontWeight.Bold) },
                navigationIcon = {
                    IconButton(onClick = { vm.closeCloudToolsModal() }) {
                        Icon(Icons.AutoMirrored.Rounded.ArrowBack, contentDescription = "返回")
                    }
                },
                actions = {
                    IconButton(onClick = { vm.refreshFeedback() }) {
                        Icon(Icons.Rounded.Refresh, contentDescription = "刷新")
                    }
                },
            )
        },
    ) { padding ->
        LazyColumn(
            modifier = Modifier
                .fillMaxSize()
                .padding(padding),
            contentPadding = PaddingValues(14.dp),
            verticalArrangement = Arrangement.spacedBy(12.dp),
        ) {
            item {
                Card(shape = RoundedCornerShape(16.dp)) {
                    Column(modifier = Modifier.padding(14.dp), verticalArrangement = Arrangement.spacedBy(10.dp)) {
                        Text("提交新反馈", style = MaterialTheme.typography.titleSmall, fontWeight = FontWeight.SemiBold)
                        Row(
                            modifier = Modifier.fillMaxWidth(),
                            horizontalArrangement = Arrangement.spacedBy(6.dp),
                        ) {
                            categories.take(3).forEach { (k, lbl) ->
                                FilterChip(selected = category == k, onClick = { category = k }, label = { Text(lbl) })
                            }
                        }
                        Row(
                            modifier = Modifier.fillMaxWidth(),
                            horizontalArrangement = Arrangement.spacedBy(6.dp),
                        ) {
                            categories.drop(3).forEach { (k, lbl) ->
                                FilterChip(selected = category == k, onClick = { category = k }, label = { Text(lbl) })
                            }
                        }
                        OutlinedTextField(
                            value = message,
                            onValueChange = { message = it },
                            label = { Text("请描述遇到的问题或建议（至少 2 字）") },
                            minLines = 3,
                            maxLines = 6,
                            modifier = Modifier.fillMaxWidth(),
                        )
                        OutlinedTextField(
                            value = contact,
                            onValueChange = { contact = it },
                            label = { Text("联系方式（选填，如邮箱/QQ）") },
                            singleLine = true,
                            modifier = Modifier.fillMaxWidth(),
                        )
                        Row(
                            verticalAlignment = Alignment.CenterVertically,
                            horizontalArrangement = Arrangement.SpaceBetween,
                            modifier = Modifier.fillMaxWidth(),
                        ) {
                            Column(modifier = Modifier.weight(1f)) {
                                Text("附带脱敏本地诊断日志", style = MaterialTheme.typography.bodyMedium)
                                Text("不含任何 Cookie、Token 或签名链接", style = MaterialTheme.typography.bodySmall, color = MaterialTheme.colorScheme.onSurfaceVariant)
                            }
                            Switch(checked = includeLogs, onCheckedChange = { includeLogs = it })
                        }
                        Button(
                            onClick = {
                                val body = message.trim()
                                if (body.length < 2) {
                                    vm.toast("请至少输入 2 个字的反馈内容")
                                } else {
                                    vm.submitFeedback(category, body, contact.trim(), includeLogs) {
                                        message = ""
                                    }
                                }
                            },
                            enabled = !hub.feedbackSubmitting,
                            modifier = Modifier.fillMaxWidth(),
                        ) {
                            Text(if (hub.feedbackSubmitting) "正在加密提交…" else "提交反馈")
                        }
                    }
                }
            }

            item {
                Text(
                    "我的历史反馈（${hub.feedbackItems.size}）",
                    style = MaterialTheme.typography.labelLarge,
                    color = MaterialTheme.colorScheme.primary,
                    fontWeight = FontWeight.SemiBold,
                )
            }

            if (hub.feedbackLoading && hub.feedbackItems.isEmpty()) {
                item {
                    Box(Modifier.fillMaxWidth().padding(24.dp), contentAlignment = Alignment.Center) {
                        CircularProgressIndicator()
                    }
                }
            } else if (hub.feedbackItems.isEmpty()) {
                item {
                    Text(
                        "暂无历史反馈记录，提交后可在此实时查看作者回复。",
                        style = MaterialTheme.typography.bodySmall,
                        color = MaterialTheme.colorScheme.onSurfaceVariant,
                    )
                }
            } else {
                items(hub.feedbackItems, key = { it.id }) { fb ->
                    FeedbackRecordCard(
                        item = fb,
                        onReply = { text -> vm.replyFeedback(fb.id, text) },
                    )
                }
            }
        }
    }
}

@Composable
private fun FeedbackRecordCard(
    item: FeedbackItem,
    onReply: (String) -> Unit,
) {
    var replyText by remember(item.id) { mutableStateOf("") }
    Card(shape = RoundedCornerShape(14.dp)) {
        Column(modifier = Modifier.padding(14.dp), verticalArrangement = Arrangement.spacedBy(6.dp)) {
            Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                Text("#${item.id}", style = MaterialTheme.typography.labelMedium, fontWeight = FontWeight.Bold, color = MaterialTheme.colorScheme.primary)
                Text(
                    FeedbackCategoryMapper.displayLabel(item.category),
                    style = MaterialTheme.typography.labelSmall,
                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                )
                Spacer(Modifier.weight(1f))
                val statusLabel = when (item.status.lowercase()) {
                    "resolved", "closed" -> "已处理"
                    "replied" -> "已回复"
                    else -> "处理中"
                }
                Text(
                    statusLabel,
                    style = MaterialTheme.typography.labelSmall,
                    color = if (item.status.lowercase() in setOf("resolved", "closed", "replied")) QuarkGreen else QuarkAmber,
                    fontWeight = FontWeight.Medium,
                )
            }
            Text(item.message, style = MaterialTheme.typography.bodyMedium)
            val adminReplyAlreadyInThread = item.adminReply.isNotBlank() &&
                item.replies.any { it.isAdmin && it.message.trim() == item.adminReply.trim() }
            if (item.adminReply.isNotBlank() && !adminReplyAlreadyInThread) {
                Surface(color = MaterialTheme.colorScheme.primaryContainer.copy(alpha = 0.5f), shape = RoundedCornerShape(10.dp)) {
                    Text(
                        "作者回复：${item.adminReply}",
                        style = MaterialTheme.typography.bodySmall,
                        modifier = Modifier.fillMaxWidth().padding(10.dp),
                    )
                }
            }
            item.replies.forEach { rep ->
                val prefix = if (rep.isAdmin) "作者" else "我"
                Surface(
                    color = if (rep.isAdmin) MaterialTheme.colorScheme.primaryContainer.copy(alpha = 0.45f)
                    else MaterialTheme.colorScheme.surfaceVariant.copy(alpha = 0.6f),
                    shape = RoundedCornerShape(10.dp),
                ) {
                    Text(
                        "$prefix：${rep.message}",
                        style = MaterialTheme.typography.bodySmall,
                        modifier = Modifier.fillMaxWidth().padding(8.dp),
                    )
                }
            }
            Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                OutlinedTextField(
                    value = replyText,
                    onValueChange = { replyText = it },
                    placeholder = { Text("追加补充说明…") },
                    singleLine = true,
                    modifier = Modifier.weight(1f),
                )
                IconButton(
                    onClick = {
                        val trimmed = replyText.trim()
                        if (trimmed.isNotEmpty()) {
                            onReply(trimmed)
                            replyText = ""
                        }
                    },
                ) {
                    Icon(Icons.AutoMirrored.Rounded.Send, contentDescription = "发送回复")
                }
            }
        }
    }
}

@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun AiAssistantScreen(vm: MainViewModel) {
    val chat by vm.chatUi.collectAsState()
    var showConfig by remember { mutableStateOf(false) }
    var input by remember { mutableStateOf("") }
    var baseUrl by remember(chat.status.baseUrl) { mutableStateOf(chat.status.baseUrl) }
    var model by remember(chat.status.model) { mutableStateOf(chat.status.model) }
    var apiKey by remember { mutableStateOf("") }
    val listState = rememberLazyListState()

    LaunchedEffect(Unit) { vm.refreshChatState() }
    LaunchedEffect(chat.messages.size) {
        if (chat.messages.isNotEmpty()) {
            listState.animateScrollToItem(chat.messages.lastIndex)
        }
    }

    Scaffold(
        topBar = {
            TopAppBar(
                title = {
                    Column {
                        Text("AI 网盘助手", fontWeight = FontWeight.Bold)
                        Text(
                            if (chat.status.configured) chat.status.model.ifBlank { "已配置" } else "未配置模型接口",
                            style = MaterialTheme.typography.labelSmall,
                            color = MaterialTheme.colorScheme.onSurfaceVariant,
                        )
                    }
                },
                navigationIcon = {
                    IconButton(onClick = { vm.closeCloudToolsModal() }) {
                        Icon(Icons.AutoMirrored.Rounded.ArrowBack, contentDescription = "返回")
                    }
                },
                actions = {
                    IconButton(onClick = { showConfig = !showConfig }) {
                        Icon(Icons.Rounded.Tune, contentDescription = "模型配置")
                    }
                    IconButton(onClick = { vm.clearChatHistory() }) {
                        Icon(Icons.Rounded.DeleteSweep, contentDescription = "清空对话")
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
            if (showConfig || !chat.status.configured) {
                Card(
                    shape = RoundedCornerShape(14.dp),
                    modifier = Modifier.fillMaxWidth().padding(12.dp),
                ) {
                    Column(modifier = Modifier.padding(12.dp), verticalArrangement = Arrangement.spacedBy(8.dp)) {
                        Text("OpenAI 兼容接口配置（密钥加密保存在本机）", style = MaterialTheme.typography.titleSmall, fontWeight = FontWeight.SemiBold)
                        OutlinedTextField(
                            value = baseUrl,
                            onValueChange = { baseUrl = it },
                            label = { Text("Base URL（如 https://api.deepseek.com/v1）") },
                            singleLine = true,
                            modifier = Modifier.fillMaxWidth(),
                        )
                        OutlinedTextField(
                            value = model,
                            onValueChange = { model = it },
                            label = { Text("模型名称（如 deepseek-chat / gpt-4o-mini）") },
                            singleLine = true,
                            modifier = Modifier.fillMaxWidth(),
                        )
                        OutlinedTextField(
                            value = apiKey,
                            onValueChange = { apiKey = it },
                            label = { Text(if (chat.status.configured) "API Key（留空保持原密钥）" else "API Key") },
                            singleLine = true,
                            visualTransformation = PasswordVisualTransformation(),
                            modifier = Modifier.fillMaxWidth(),
                        )
                        Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                            Button(
                                onClick = {
                                    vm.saveChatConfig(baseUrl, apiKey, model) {
                                        apiKey = ""
                                        showConfig = false
                                    }
                                },
                                modifier = Modifier.weight(1f),
                            ) { Text("保存配置") }
                            OutlinedButton(
                                onClick = { vm.testChatConfig(baseUrl, apiKey, model) },
                                modifier = Modifier.weight(1f),
                            ) { Text("测试连接") }
                        }
                    }
                }
            }

            LazyColumn(
                state = listState,
                modifier = Modifier.weight(1f).fillMaxWidth(),
                contentPadding = PaddingValues(12.dp),
                verticalArrangement = Arrangement.spacedBy(8.dp),
            ) {
                if (chat.messages.isEmpty()) {
                    item {
                        Text(
                            "可直接让助手帮你查找网盘文件、统计容量、新建目录、批量整理或规划下载任务。",
                            style = MaterialTheme.typography.bodySmall,
                            color = MaterialTheme.colorScheme.onSurfaceVariant,
                            modifier = Modifier.padding(8.dp),
                        )
                    }
                }
                items(chat.messages) { msg ->
                    val isUser = msg.role == "user"
                    Row(
                        modifier = Modifier.fillMaxWidth(),
                        horizontalArrangement = if (isUser) Arrangement.End else Arrangement.Start,
                    ) {
                        Surface(
                            color = if (isUser) MaterialTheme.colorScheme.primaryContainer else MaterialTheme.colorScheme.surfaceVariant,
                            shape = RoundedCornerShape(14.dp),
                            modifier = Modifier.widthIn(max = 320.dp),
                        ) {
                            Text(
                                msg.content,
                                style = MaterialTheme.typography.bodyMedium,
                                modifier = Modifier.padding(12.dp),
                            )
                        }
                    }
                }
                if (chat.sending) {
                    item {
                        Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                            CircularProgressIndicator(modifier = Modifier.size(16.dp), strokeWidth = 2.dp)
                            Text("助手正在思考并调用网盘工具…", style = MaterialTheme.typography.bodySmall)
                            TextButton(onClick = { vm.cancelChat() }) { Text("中止") }
                        }
                    }
                }
            }

            HorizontalDivider()
            Row(
                modifier = Modifier
                    .fillMaxWidth()
                    .navigationBarsPadding()
                    .padding(horizontal = 12.dp, vertical = 8.dp),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(8.dp),
            ) {
                OutlinedTextField(
                    value = input,
                    onValueChange = { input = it },
                    placeholder = { Text("输入指令，如：帮我找最近的大视频") },
                    singleLine = true,
                    enabled = !chat.sending,
                    modifier = Modifier.weight(1f),
                )
                FilledIconButton(
                    onClick = {
                        val text = input.trim()
                        if (text.isNotEmpty()) {
                            input = ""
                            vm.sendChatMessage(text)
                        }
                    },
                    enabled = !chat.sending && input.isNotBlank(),
                ) {
                    Icon(Icons.AutoMirrored.Rounded.Send, contentDescription = "发送")
                }
            }
        }
    }
}
