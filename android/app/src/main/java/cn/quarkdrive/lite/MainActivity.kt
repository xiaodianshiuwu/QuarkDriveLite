package cn.quarkdrive.lite

import android.Manifest
import android.app.PictureInPictureParams
import android.content.Intent
import android.content.pm.PackageManager
import android.content.res.Configuration
import android.net.Uri
import android.os.Build
import android.os.Bundle
import android.util.Rational
import androidx.activity.ComponentActivity
import androidx.activity.compose.BackHandler
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.compose.setContent
import androidx.activity.enableEdgeToEdge
import androidx.activity.result.PickVisualMediaRequest
import androidx.activity.result.contract.ActivityResultContracts
import androidx.activity.viewModels
import androidx.compose.foundation.layout.*
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.rounded.*
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalConfiguration
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.dp
import androidx.core.content.ContextCompat
import cn.quarkdrive.lite.data.optNonNullString
import cn.quarkdrive.lite.storage.BackgroundKeepAliveHelper
import cn.quarkdrive.lite.storage.ShareLinkDetector
import cn.quarkdrive.lite.ui.MainTab
import cn.quarkdrive.lite.ui.MainViewModel
import cn.quarkdrive.lite.ui.PendingIntentAction
import cn.quarkdrive.lite.ui.screens.*
import cn.quarkdrive.lite.ui.theme.QuarkDriveTheme

class MainActivity : ComponentActivity() {
    private val viewModel: MainViewModel by viewModels()
    private val inPipMode = mutableStateOf(false)

    private val notificationPermissionLauncher = registerForActivityResult(
        ActivityResultContracts.RequestPermission(),
    ) { /* TransferForegroundService gracefully handles either outcome */ }

    private val legacyStoragePermissionLauncher = registerForActivityResult(
        ActivityResultContracts.RequestPermission(),
    ) { granted ->
        viewModel.onLegacyStoragePermissionResult(granted)
    }

    override fun onCreate(savedInstanceState: Bundle?) {
        enableEdgeToEdge()
        super.onCreate(savedInstanceState)

        inPipMode.value = isInPictureInPictureMode
        requestNotificationPermissionIfNeeded()
        requestLegacyStoragePermissionIfNeeded()
        if (savedInstanceState == null) {
            handleIncomingIntent(intent)
        }

        setContent {
            val settings by viewModel.settings.collectAsState()
            val themeMode = settings.optNonNullString("theme", "system").ifBlank { "system" }

            LaunchedEffect(Unit) {
                viewModel.requestLegacyStoragePermission.collect {
                    requestLegacyStoragePermissionIfNeeded()
                }
            }

            QuarkDriveTheme(themeMode = themeMode) {
                LayoutProvider {
                    QuarkDriveAppRoot(
                        vm = viewModel,
                        isInPip = inPipMode.value,
                        onEnterPip = { enterVideoPip() },
                    )
                }
            }
        }
    }

    override fun onPictureInPictureModeChanged(
        isInPictureInPictureMode: Boolean,
        newConfig: Configuration,
    ) {
        super.onPictureInPictureModeChanged(isInPictureInPictureMode, newConfig)
        inPipMode.value = isInPictureInPictureMode
    }

    override fun onNewIntent(intent: Intent) {
        super.onNewIntent(intent)
        setIntent(intent)
        handleIncomingIntent(intent)
    }

    override fun onResume() {
        super.onResume()
        viewModel.checkClipboardForShare()
    }

    override fun onStop() {
        super.onStop()
        viewModel.onAppBackgrounded()
    }

    private fun requestNotificationPermissionIfNeeded() {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
            val granted = ContextCompat.checkSelfPermission(
                this,
                Manifest.permission.POST_NOTIFICATIONS,
            ) == PackageManager.PERMISSION_GRANTED
            if (!granted) {
                notificationPermissionLauncher.launch(Manifest.permission.POST_NOTIFICATIONS)
            }
        }
    }

    private fun requestLegacyStoragePermissionIfNeeded() {
        if (Build.VERSION.SDK_INT <= Build.VERSION_CODES.P) {
            val granted = ContextCompat.checkSelfPermission(
                this,
                Manifest.permission.WRITE_EXTERNAL_STORAGE,
            ) == PackageManager.PERMISSION_GRANTED
            if (!granted) {
                legacyStoragePermissionLauncher.launch(Manifest.permission.WRITE_EXTERNAL_STORAGE)
            }
        }
    }

    private fun enterVideoPip() {
        runCatching {
            val bounds = android.graphics.Rect()
            window.decorView.getGlobalVisibleRect(bounds)
            val builder = PictureInPictureParams.Builder()
                .setAspectRatio(Rational(16, 9))
            if (!bounds.isEmpty) {
                builder.setSourceRectHint(bounds)
            }
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
                builder.setAutoEnterEnabled(false)
                builder.setSeamlessResizeEnabled(true)
            }
            enterPictureInPictureMode(builder.build())
        }
    }

    private fun handleIncomingIntent(intent: Intent?) {
        if (intent == null) return
        if (intent.getBooleanExtra(EXTRA_INTENT_CONSUMED, false)) return
        when (intent.getStringExtra(EXTRA_OPEN_TAB)) {
            "transfers" -> viewModel.enqueueIncomingIntent(PendingIntentAction.OpenTab(MainTab.TRANSFERS))
            "share" -> viewModel.enqueueIncomingIntent(PendingIntentAction.OpenTab(MainTab.SHARE))
        }
        if (intent.getBooleanExtra(EXTRA_RESUME_TRANSFERS, false)) {
            intent.removeExtra(EXTRA_RESUME_TRANSFERS)
            viewModel.enqueueIncomingIntent(PendingIntentAction.ResumeTransfers)
        }
        when (intent.action) {
            Intent.ACTION_VIEW -> {
                val url = intent.dataString
                if (!url.isNullOrBlank()) {
                    ShareLinkDetector.detect(url)?.let { detected ->
                        viewModel.enqueueIncomingIntent(PendingIntentAction.OpenShareLink(detected.url, detected.passcode))
                        markIntentConsumed(intent)
                    }
                }
            }
            Intent.ACTION_SEND -> {
                val text = intent.getStringExtra(Intent.EXTRA_TEXT)
                val detected = ShareLinkDetector.detect(text)
                if (detected != null) {
                    viewModel.enqueueIncomingIntent(PendingIntentAction.OpenShareLink(detected.url, detected.passcode))
                    markIntentConsumed(intent)
                    return
                }
                @Suppress("DEPRECATION")
                val uri = (if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
                    intent.getParcelableExtra(Intent.EXTRA_STREAM, Uri::class.java)
                } else {
                    intent.getParcelableExtra(Intent.EXTRA_STREAM)
                }) ?: extractClipDataUris(intent).firstOrNull()
                if (uri != null) {
                    viewModel.enqueueIncomingIntent(PendingIntentAction.UploadUris(listOf(uri)))
                    markIntentConsumed(intent)
                }
            }
            Intent.ACTION_SEND_MULTIPLE -> {
                @Suppress("DEPRECATION")
                val streamUris = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
                    intent.getParcelableArrayListExtra(Intent.EXTRA_STREAM, Uri::class.java)
                } else {
                    intent.getParcelableArrayListExtra(Intent.EXTRA_STREAM)
                }
                val uris = if (!streamUris.isNullOrEmpty()) streamUris else extractClipDataUris(intent)
                if (uris.isNotEmpty()) {
                    viewModel.enqueueIncomingIntent(PendingIntentAction.UploadUris(uris))
                    markIntentConsumed(intent)
                }
            }
        }
    }

    private fun extractClipDataUris(intent: Intent): List<Uri> {
        val clip = intent.clipData ?: return emptyList()
        val out = ArrayList<Uri>(clip.itemCount)
        for (i in 0 until clip.itemCount) {
            clip.getItemAt(i)?.uri?.let { out.add(it) }
        }
        return out
    }

    private fun markIntentConsumed(intent: Intent) {
        intent.putExtra(EXTRA_INTENT_CONSUMED, true)
        intent.action = null
        intent.removeExtra(Intent.EXTRA_STREAM)
        intent.removeExtra(Intent.EXTRA_TEXT)
        intent.removeExtra(EXTRA_RESUME_TRANSFERS)
        intent.clipData = null
        intent.data = null
    }

    companion object {
        const val EXTRA_OPEN_TAB = "extra_open_tab"
        const val EXTRA_RESUME_TRANSFERS = "extra_resume_transfers"
        private const val EXTRA_INTENT_CONSUMED = "extra_qdl_intent_consumed"
    }
}

@Composable
private fun QuarkDriveAppRoot(
    vm: MainViewModel,
    isInPip: Boolean,
    onEnterPip: () -> Unit,
) {
    val context = LocalContext.current
    val initialized by vm.initialized.collectAsState()
    val initError by vm.initError.collectAsState()
    val auth by vm.auth.collectAsState()
    val filesState by vm.files.collectAsState()
    val activeTab by vm.activeTab.collectAsState()
    val transferSummary by vm.transferSummary.collectAsState()
    val previewSession by vm.previewSession.collectAsState()
    val cloudTools by vm.cloudTools.collectAsState()
    val featurePrompt by vm.featurePrompt.collectAsState()
    val dirRecoveryPrompt by vm.downloadDirRecoveryPrompt.collectAsState()
    val incompleteDownload by vm.pendingIncompleteDownload.collectAsState()
    val snackbarHostState = remember { SnackbarHostState() }

    LaunchedEffect(Unit) {
        vm.snackbar.collect { msg ->
            snackbarHostState.showSnackbar(msg, duration = SnackbarDuration.Short)
        }
    }

    val filePicker = rememberLauncherForActivityResult(ActivityResultContracts.OpenMultipleDocuments()) { uris ->
        if (uris.isNotEmpty()) vm.uploadUris(uris)
    }
    val mediaPicker = rememberLauncherForActivityResult(ActivityResultContracts.PickMultipleVisualMedia()) { uris ->
        if (uris.isNotEmpty()) vm.uploadUris(uris)
    }
    val folderPicker = rememberLauncherForActivityResult(ActivityResultContracts.OpenDocumentTree()) { treeUri ->
        if (treeUri != null) vm.uploadDocumentTree(treeUri)
    }

    val a1 = LocalA1.current.enabled
    var home by rememberSaveable(a1, auth.loggedIn) { mutableStateOf(a1 && activeTab == MainTab.FILES) }
    val atHome = a1 && home && activeTab == MainTab.FILES
    fun visit(tab: MainTab, landing: Boolean = false) {
        home = landing
        vm.selectTab(tab)
    }
    LaunchedEffect(activeTab) { if (activeTab != MainTab.FILES) home = false }
    val canNavigateUpInFiles = filesState.selectionMode || filesState.isSearchMode || filesState.breadcrumbs.size > 1
    BackHandler(enabled = a1 && auth.loggedIn && !atHome && cloudTools.activeModal == null && previewSession == null) {
        visit(MainTab.FILES, true)
    }
    BackHandler(enabled = !atHome && auth.loggedIn && activeTab == MainTab.FILES && previewSession == null && cloudTools.activeModal == null && canNavigateUpInFiles) {
        vm.navigateUp()
    }

    Surface(modifier = Modifier.fillMaxSize(), color = MaterialTheme.colorScheme.background) {
        when {
            initError != null -> {
                Box(Modifier.fillMaxSize().padding(24.dp), contentAlignment = Alignment.Center) {
                    Column(horizontalAlignment = Alignment.CenterHorizontally, verticalArrangement = Arrangement.spacedBy(12.dp)) {
                        Icon(Icons.Rounded.ErrorOutline, contentDescription = null, modifier = Modifier.size(56.dp), tint = MaterialTheme.colorScheme.error)
                        Text("内核初始化失败", style = MaterialTheme.typography.titleLarge, fontWeight = FontWeight.Bold)
                        Text(initError ?: "", color = MaterialTheme.colorScheme.onSurfaceVariant)
                        Button(onClick = { vm.boot() }) { Text("重新初始化") }
                    }
                }
            }
            !initialized -> {
                Box(Modifier.fillMaxSize(), contentAlignment = Alignment.Center) {
                    Column(horizontalAlignment = Alignment.CenterHorizontally, verticalArrangement = Arrangement.spacedBy(12.dp)) {
                        CircularProgressIndicator()
                        Text("正在加载 Rust 安全内核…", color = MaterialTheme.colorScheme.onSurfaceVariant)
                    }
                }
            }
            !auth.loggedIn -> {
                Box(Modifier.fillMaxSize()) {
                    LoginScreen(vm = vm)
                    SnackbarHost(
                        hostState = snackbarHostState,
                        modifier = Modifier.align(Alignment.BottomCenter).navigationBarsPadding(),
                    )
                }
            }
            previewSession != null -> {
                PreviewOverlay(session = previewSession!!, vm = vm, isInPip = isInPip, onEnterPip = onEnterPip)
            }
            cloudTools.activeModal != null -> {
                CloudToolsOverlay(state = cloudTools, vm = vm)
            }
            else -> {
                val isWide = LocalConfiguration.current.screenWidthDp >= 600
                if (isWide) {
                    Row(modifier = Modifier.fillMaxSize()) {
                        NavigationRail(
                            modifier = Modifier.statusBarsPadding().navigationBarsPadding(),
                        ) {
                            if (a1) NavigationRailItem(
                                selected = atHome, onClick = { visit(MainTab.FILES, true) },
                                icon = { Icon(Icons.Rounded.Home, "首页") }, label = { Text("首页") },
                            )
                            MainTab.entries.forEach { tab ->
                                val icon = when (tab) {
                                    MainTab.FILES -> Icons.Rounded.Folder
                                    MainTab.TRANSFERS -> Icons.Rounded.SwapVert
                                    MainTab.SHARE -> Icons.Rounded.Link
                                    MainTab.SETTINGS -> Icons.Rounded.Settings
                                }
                                NavigationRailItem(
                                    selected = !atHome && activeTab == tab,
                                    onClick = { visit(tab) },
                                    icon = {
                                        if (tab == MainTab.TRANSFERS && transferSummary.active > 0) {
                                            BadgedBox(badge = { Badge { Text("${transferSummary.active}") } }) {
                                                Icon(icon, contentDescription = tab.label)
                                            }
                                        } else {
                                            Icon(icon, contentDescription = tab.label)
                                        }
                                    },
                                    label = { Text(tab.label) },
                                )
                            }
                        }
                        Box(modifier = Modifier.weight(1f).fillMaxHeight()) {
                            Scaffold(snackbarHost = { SnackbarHost(snackbarHostState) }) { innerPad ->
                                Column(modifier = Modifier.fillMaxSize().padding(bottom = innerPad.calculateBottomPadding())) {
                                    Box(modifier = Modifier.statusBarsPadding()) { HubGlobalBanners(vm) }
                                    Box(modifier = Modifier.weight(1f).fillMaxWidth()) {
                                        when (activeTab) {
                                            MainTab.FILES -> if (atHome) A1Home(vm, { visit(it) }, { filePicker.launch(arrayOf("*/*")) }) else FilesScreen(
                                                vm = vm,
                                                onPickUploadFiles = { filePicker.launch(arrayOf("*/*")) },
                                                onPickUploadMedia = {
                                                    mediaPicker.launch(PickVisualMediaRequest(ActivityResultContracts.PickVisualMedia.ImageAndVideo))
                                                },
                                                onPickUploadFolder = { folderPicker.launch(null) },
                                            )
                                            MainTab.TRANSFERS -> TransfersScreen(vm = vm)
                                            MainTab.SHARE -> ShareScreen(vm = vm)
                                            MainTab.SETTINGS -> SettingsScreen(vm = vm)
                                        }
                                    }
                                }
                            }
                        }
                    }
                } else {
                    Scaffold(
                        snackbarHost = { SnackbarHost(snackbarHostState) },
                        bottomBar = {
                            NavigationBar {
                                if (a1) NavigationBarItem(
                                    selected = atHome, onClick = { visit(MainTab.FILES, true) },
                                    icon = { Icon(Icons.Rounded.Home, "首页") }, label = { Text("首页") },
                                )
                                MainTab.entries.forEach { tab ->
                                    val icon = when (tab) {
                                        MainTab.FILES -> Icons.Rounded.Folder
                                        MainTab.TRANSFERS -> Icons.Rounded.SwapVert
                                        MainTab.SHARE -> Icons.Rounded.Link
                                        MainTab.SETTINGS -> Icons.Rounded.Settings
                                    }
                                    NavigationBarItem(
                                        selected = !atHome && activeTab == tab,
                                        onClick = { visit(tab) },
                                        icon = {
                                            if (tab == MainTab.TRANSFERS && transferSummary.active > 0) {
                                                BadgedBox(badge = { Badge { Text("${transferSummary.active}") } }) {
                                                    Icon(icon, contentDescription = tab.label)
                                                }
                                            } else {
                                                Icon(icon, contentDescription = tab.label)
                                            }
                                        },
                                        label = { Text(tab.label) },
                                    )
                                }
                            }
                        },
                    ) { outerPadding ->
                        Column(modifier = Modifier.fillMaxSize().padding(bottom = outerPadding.calculateBottomPadding())) {
                            Box(modifier = Modifier.statusBarsPadding()) { HubGlobalBanners(vm) }
                            Box(modifier = Modifier.weight(1f).fillMaxWidth()) {
                                when (activeTab) {
                                    MainTab.FILES -> if (atHome) A1Home(vm, { visit(it) }, { filePicker.launch(arrayOf("*/*")) }) else FilesScreen(
                                        vm = vm,
                                        onPickUploadFiles = { filePicker.launch(arrayOf("*/*")) },
                                        onPickUploadMedia = {
                                            mediaPicker.launch(PickVisualMediaRequest(ActivityResultContracts.PickVisualMedia.ImageAndVideo))
                                        },
                                        onPickUploadFolder = { folderPicker.launch(null) },
                                    )
                                    MainTab.TRANSFERS -> TransfersScreen(vm = vm)
                                    MainTab.SHARE -> ShareScreen(vm = vm)
                                    MainTab.SETTINGS -> SettingsScreen(vm = vm)
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    if (featurePrompt != null) {
        val prompt = featurePrompt!!
        AlertDialog(
            onDismissRequest = { vm.dismissFeaturePrompt() },
            title = { Text("按需开启「${prompt.featureTitle}」？") },
            text = { Text(prompt.reason) },
            confirmButton = {
                Button(onClick = prompt.onConfirm) { Text("立即开启") }
            },
            dismissButton = {
                TextButton(onClick = { vm.dismissFeaturePrompt() }) { Text("暂不开启") }
            },
        )
    }

    if (dirRecoveryPrompt != null) {
        val prompt = dirRecoveryPrompt!!
        AlertDialog(
            onDismissRequest = { vm.dismissDownloadDirRecoveryPrompt() },
            title = { Text("系统下载目录暂不可用") },
            text = {
                Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
                    Text(prompt.reason)
                    Text(
                        "目标路径：${prompt.dirPath}\n原文件仍安全保存在应用下载目录，可直接分享/打开、重置下载目录，或检查系统存储后重试。",
                        style = MaterialTheme.typography.bodySmall,
                        color = MaterialTheme.colorScheme.onSurfaceVariant,
                    )
                }
            },
            confirmButton = {
                Button(onClick = {
                    vm.dismissDownloadDirRecoveryPrompt()
                    vm.exportTaskToDownloads(prompt.task)
                }) { Text("重试导出") }
            },
            dismissButton = {
                Row(horizontalArrangement = Arrangement.spacedBy(4.dp)) {
                    TextButton(onClick = {
                        vm.dismissDownloadDirRecoveryPrompt()
                        vm.resetAppDownloadDirToDefault()
                    }) { Text("重置下载目录") }
                    TextButton(onClick = {
                        vm.dismissDownloadDirRecoveryPrompt()
                        if (!vm.storage.shareLocalFile(prompt.task.localPath)) {
                            BackgroundKeepAliveHelper.openAppDetailsSettings(context)
                        }
                    }) { Text("直接分享") }
                }
            },
        )
    }

    if (incompleteDownload != null) {
        val pending = incompleteDownload!!
        AlertDialog(
            onDismissRequest = { vm.dismissPendingIncompleteDownload() },
            title = { Text("文件夹扫描未完整") },
            text = {
                Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
                    Text(
                        "有 ${pending.incompleteFolders.size} 个目录分页未完整返回（当前已发现 ${pending.discoveredEntries.size} 个文件），直接下载可能会遗漏部分文件。",
                    )
                    pending.incompleteFolders.take(5).forEach { folder ->
                        val totalText = folder.expectedTotal?.let { " / 预期 $it 项" }.orEmpty()
                        Text(
                            "• ${folder.folderName}：已发现 ${folder.discoveredCount}$totalText（${folder.reason}）",
                            style = MaterialTheme.typography.bodySmall,
                            color = MaterialTheme.colorScheme.onSurfaceVariant,
                        )
                    }
                    if (pending.incompleteFolders.size > 5) {
                        Text(
                            "… 另有 ${pending.incompleteFolders.size - 5} 个受影响目录",
                            style = MaterialTheme.typography.bodySmall,
                            color = MaterialTheme.colorScheme.onSurfaceVariant,
                        )
                    }
                }
            },
            confirmButton = {
                Button(onClick = { vm.retryPendingIncompleteDownload() }) {
                    Text("重试扫描")
                }
            },
            dismissButton = {
                Row(horizontalArrangement = Arrangement.spacedBy(4.dp)) {
                    if (pending.discoveredEntries.isNotEmpty()) {
                        TextButton(onClick = { vm.confirmDownloadDiscoveredOnly() }) {
                            Text("仅下载已发现项")
                        }
                    }
                    TextButton(onClick = { vm.dismissPendingIncompleteDownload() }) {
                        Text("取消")
                    }
                }
            },
        )
    }
}
