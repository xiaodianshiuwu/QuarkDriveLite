package cn.quarkdrive.lite.ui

import android.app.Application
import android.content.Context
import android.net.Uri
import android.webkit.CookieManager
import android.webkit.WebStorage
import androidx.lifecycle.AndroidViewModel
import androidx.lifecycle.viewModelScope
import cn.quarkdrive.lite.QuarkApplication
import cn.quarkdrive.lite.bridge.QuarkApiException
import cn.quarkdrive.lite.data.*
import cn.quarkdrive.lite.service.TransferForegroundService
import cn.quarkdrive.lite.storage.AndroidStorageHelper
import cn.quarkdrive.lite.storage.ApkUpdater
import cn.quarkdrive.lite.storage.GitHubAndroidRelease
import cn.quarkdrive.lite.storage.PublicExportResult
import cn.quarkdrive.lite.storage.ShareLinkDetector
import cn.quarkdrive.lite.storage.StagedUploadBatch
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineStart
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.NonCancellable
import kotlinx.coroutines.currentCoroutineContext
import kotlinx.coroutines.delay
import kotlinx.coroutines.ensureActive
import kotlinx.coroutines.flow.*
import kotlinx.coroutines.isActive
import kotlinx.coroutines.launch
import kotlinx.coroutines.suspendCancellableCoroutine
import kotlinx.coroutines.withContext
import kotlinx.coroutines.withTimeoutOrNull
import org.json.JSONArray
import org.json.JSONObject
import java.io.File
import java.util.Collections
import kotlin.coroutines.resume

sealed class PendingIntentAction {
    data class OpenTab(val tab: MainTab) : PendingIntentAction()
    data class OpenShareLink(val url: String, val passcode: String = "") : PendingIntentAction()
    data class UploadUris(val uris: List<Uri>) : PendingIntentAction()
    data object ResumeTransfers : PendingIntentAction()
}

data class DownloadDirRecoveryPrompt(
    val task: TransferTask,
    val dirPath: String,
    val reason: String,
)

data class IncompleteFolderScan(
    val fid: String,
    val folderName: String,
    val relPath: String,
    val discoveredCount: Int,
    val expectedTotal: Int?,
    val reason: String,
)

data class FolderDownloadScanResult(
    val entries: List<Pair<DriveFile, String>>,
    val incompleteFolders: List<IncompleteFolderScan>,
) {
    val isComplete: Boolean get() = incompleteFolders.isEmpty()
}

data class PendingIncompleteDownload(
    val originalTargets: List<DriveFile>,
    val discoveredEntries: List<Pair<DriveFile, String>>,
    val incompleteFolders: List<IncompleteFolderScan>,
)

internal enum class StagedUploadOutcome {
    COMMITTED,
    SESSION_MISMATCH,
}

internal fun isUncertainUploadEnqueueError(err: Throwable): Boolean =
    err is QuarkApiException && err.code in setOf("COMMIT_UNCERTAIN", "OUTCOME_UNKNOWN", "PARTIAL_COMMIT")

internal suspend fun commitStagedUpload(
    stageBatch: suspend () -> StagedUploadBatch,
    isSessionValid: () -> Boolean,
    enqueue: suspend (StagedUploadBatch) -> Unit,
    postCommit: suspend (StagedUploadBatch) -> Unit,
): StagedUploadOutcome {
    var stagedBatch: StagedUploadBatch? = null
    var handedOff = false
    try {
        val batch = stageBatch()
        stagedBatch = batch
        currentCoroutineContext().ensureActive()
        if (!isSessionValid()) {
            return StagedUploadOutcome.SESSION_MISMATCH
        }
        val commitResult = withContext(NonCancellable) {
            if (!isSessionValid()) {
                return@withContext StagedUploadOutcome.SESSION_MISMATCH
            }
            try {
                enqueue(batch)
                handedOff = true
                stagedBatch = null
                StagedUploadOutcome.COMMITTED
            } catch (err: Throwable) {
                if (isUncertainUploadEnqueueError(err)) {
                    handedOff = true
                    stagedBatch = null
                }
                throw err
            }
        }
        if (commitResult != StagedUploadOutcome.COMMITTED) {
            return commitResult
        }
        currentCoroutineContext().ensureActive()
        if (isSessionValid()) {
            runCatching { postCommit(batch) }
        }
        return StagedUploadOutcome.COMMITTED
    } finally {
        if (!handedOff) {
            stagedBatch?.let { runCatching { it.batchDir.deleteRecursively() } }
            stagedBatch = null
        }
    }
}

internal suspend fun scanDownloadTargets(
    files: List<DriveFile>,
    checkSession: () -> Unit = {},
    listFiles: suspend (fid: String, page: Int, size: Int) -> FilesPage,
): FolderDownloadScanResult {
    val expanded = mutableListOf<Pair<DriveFile, String>>()
    val incompleteFolders = mutableListOf<IncompleteFolderScan>()
    val plainFiles = files.filter { !it.isDir }
    val dirs = files.filter { it.isDir }
    plainFiles.forEach { expanded.add(it to "") }
    if (dirs.isNotEmpty()) {
        val visitedFids = HashSet<String>()
        val queue = ArrayDeque<Pair<DriveFile, String>>()
        for (dir in dirs) {
            val rootSeg = AndroidStorageHelper.sanitizeFilename(dir.name)
            if (visitedFids.add(dir.fid)) {
                queue.addLast(dir to rootSeg)
            }
        }
        while (queue.isNotEmpty()) {
            checkSession()
            val (dir, relPath) = queue.removeFirst()
            var page = 1
            val seenInDir = HashSet<String>()
            var maxReportedTotal = 0
            while (true) {
                checkSession()
                val filesPage = listFiles(dir.fid, page, 200)
                if (filesPage.total > maxReportedTotal) {
                    maxReportedTotal = filesPage.total
                }
                val batch = filesPage.items
                var added = 0
                for (child in batch) {
                    if (child.fid.isBlank()) continue
                    if (!seenInDir.add(child.fid)) continue
                    added++
                    if (child.isDir) {
                        if (visitedFids.add(child.fid)) {
                            val childSeg = AndroidStorageHelper.sanitizeFilename(child.name)
                            queue.addLast(child to "$relPath/$childSeg")
                        }
                    } else {
                        expanded.add(child to relPath)
                    }
                }
                val stalledEmpty = filesPage.hasMore && batch.isEmpty()
                val stalledRepeated = filesPage.hasMore && batch.isNotEmpty() && added == 0
                val stalledShortfall = !filesPage.hasMore &&
                    maxReportedTotal > 0 &&
                    seenInDir.size < maxReportedTotal &&
                    ((batch.isEmpty() && page > 1) || (batch.isNotEmpty() && added == 0))
                if (stalledEmpty || stalledRepeated || stalledShortfall) {
                    val reason = when {
                        stalledEmpty -> "第 $page 页返回空列表但仍标记有更多内容"
                        stalledRepeated -> "第 $page 页返回重复条目，分页未继续推进"
                        else -> "第 $page 页未返回剩余条目"
                    }
                    incompleteFolders.add(
                        IncompleteFolderScan(
                            fid = dir.fid,
                            folderName = dir.name,
                            relPath = relPath,
                            discoveredCount = seenInDir.size,
                            expectedTotal = maxReportedTotal.takeIf { it > 0 },
                            reason = reason,
                        ),
                    )
                    break
                }
                if (!filesPage.hasMore) break
                page++
            }
        }
    }
    return FolderDownloadScanResult(entries = expanded, incompleteFolders = incompleteFolders)
}

internal fun mergeAndroidUpdateResult(
    currentVer: String,
    hub: HubUpdateCheck?,
    gh: GitHubAndroidRelease?,
): HubUpdateCheck? {
    if (hub == null && gh == null) return null
    val hubHasApk = hub?.recommendedAsset?.filename?.endsWith(".apk", ignoreCase = true) == true
    val ghNewer = gh != null && ApkUpdater.isNewerVersion(gh.version, currentVer)
    val hubNewer = hub != null && hubHasApk &&
        (hub.hasUpdate || ApkUpdater.isNewerVersion(hub.latestVersion, currentVer))

    val preferGh = gh != null && (
        !hubHasApk ||
            ApkUpdater.isNewerVersion(gh.version, hub.latestVersion.ifBlank { currentVer })
        )
    return if (preferGh) {
        HubUpdateCheck(
            currentVersion = currentVer,
            latestVersion = gh.version,
            hasUpdate = ghNewer,
            forceUpgrade = ghNewer && hubHasApk && hub?.forceUpgrade == true,
            changelog = gh.changelog.ifBlank { hub?.changelog.orEmpty() },
            releaseUrl = gh.htmlUrl,
            recommendedAsset = HubUpdateAsset(
                assetKey = "android-universal-apk",
                filename = gh.apkFilename,
                url = gh.apkDownloadUrl,
                sha256 = gh.expectedSha256,
                size = gh.apkSize,
                fromHub = false,
            ),
            liveBanner = hub?.liveBanner,
            popup = hub?.popup,
            verifiedByHub = false,
        )
    } else {
        hub?.copy(
            hasUpdate = hubNewer,
            forceUpgrade = hubNewer && hub.forceUpgrade,
            verifiedByHub = hubHasApk && hub.verifiedByHub,
        )
    }
}

enum class MainTab(val id: String, val label: String) {
    FILES("files", "文件"),
    TRANSFERS("transfers", "传输"),
    SHARE("share", "外链"),
    SETTINGS("settings", "设置"),
}

data class BreadcrumbItem(val fid: String, val name: String)

data class FeatureEnablePrompt(
    val featureKey: String,
    val featureTitle: String,
    val reason: String,
    val onConfirm: () -> Unit,
)

data class FilesUiState(
    val breadcrumbs: List<BreadcrumbItem> = listOf(BreadcrumbItem("0", "全部文件")),
    val items: List<DriveFile> = emptyList(),
    val total: Int = 0,
    val page: Int = 1,
    val hasMore: Boolean = false,
    val loading: Boolean = false,
    val loadingMore: Boolean = false,
    val gridMode: Boolean = false,
    val sortSpec: String = "file_type:asc,file_name:asc",
    val searchQuery: String = "",
    val isSearchMode: Boolean = false,
    val selectedFids: Set<String> = emptySet(),
    val error: String? = null,
) {
    val currentFid: String get() = breadcrumbs.lastOrNull()?.fid ?: "0"
    val selectionMode: Boolean get() = selectedFids.isNotEmpty()
}

data class ShareUiState(
    val inputUrl: String = "",
    val passcode: String = "",
    val inspectedInputUrl: String = "",
    val inspectedPasscode: String = "",
    val loading: Boolean = false,
    val loadingMore: Boolean = false,
    val inspected: ShareInspectResult? = null,
    val shareBreadcrumbs: List<BreadcrumbItem> = listOf(BreadcrumbItem("0", "分享根目录")),
    val selectedShareFids: Set<String> = emptySet(),
    val myShares: List<MyShareRecord> = emptyList(),
    val mySharesPage: Int = 1,
    val mySharesTotal: Int = 0,
    val mySharesHasMore: Boolean = false,
    val loadingMyShares: Boolean = false,
    val loadingMoreMyShares: Boolean = false,
    val mySharesError: String? = null,
    val error: String? = null,
) {
    val canOperateOnInspected: Boolean
        get() = !loading && inspected != null && inputUrl.trim() == inspectedInputUrl
}

data class CloudToolsUiState(
    val activeModal: String? = null, // "storage" | "recycle" | "archive" | "features" | "diagnostics"
    val storageCategories: List<StorageCategoryItem> = emptyList(),
    val recycleItems: List<RecycleItem> = emptyList(),
    val recyclePage: Int = 1,
    val recycleTotal: Int = 0,
    val recycleHasMore: Boolean = false,
    val loadingMoreRecycle: Boolean = false,
    val selectedRecycleIds: Set<String> = emptySet(),
    val archiveFile: DriveFile? = null,
    val archivePassword: String = "",
    val archivePath: String = "/",
    val archivePathStack: List<Pair<String, String>> = listOf("/" to "根目录"),
    val archiveEntries: List<ArchiveEntry> = emptyList(),
    val diagLogs: List<DiagLogEntry> = emptyList(),
    val loading: Boolean = false,
    val error: String? = null,
)

data class HubUiState(
    val config: HubConfigInfo = HubConfigInfo(),
    val updateCheck: HubUpdateCheck? = null,
    val checking: Boolean = false,
    val downloading: Boolean = false,
    val downloadPercent: Int = 0,
    val downloadStatus: String = "",
    val downloadedApkPath: String = "",
    val activeBanner: HubLiveBanner? = null,
    val activePopup: HubPopup? = null,
    val updateBannerDismissed: Boolean = false,
    val feedbackItems: List<FeedbackItem> = emptyList(),
    val feedbackLoading: Boolean = false,
    val feedbackSubmitting: Boolean = false,
    val coupon: CouponInfo = CouponInfo(),
)

data class ChatUiState(
    val status: ChatConfigStatus = ChatConfigStatus(),
    val messages: List<ChatHistoryEntry> = emptyList(),
    val sending: Boolean = false,
    val error: String? = null,
)

class MainViewModel(application: Application) : AndroidViewModel(application) {
    private val app = application as QuarkApplication
    val repo = app.repository
    val storage = app.storageHelper
    private val hubPrefs = app.getSharedPreferences("qdl_hub_prefs", Context.MODE_PRIVATE)

    val appInfo: StateFlow<AppInfo> = repo.appInfo
    val auth: StateFlow<AuthStatus> = repo.auth
    val settings: StateFlow<JSONObject> = repo.settings
    val transfers: StateFlow<List<TransferTask>> = repo.transfers
    val transferSummary: StateFlow<TransferSummary> = repo.transferSummary

    private val _hubUi = MutableStateFlow(HubUiState())
    val hubUi: StateFlow<HubUiState> = _hubUi.asStateFlow()

    private val _chatUi = MutableStateFlow(ChatUiState())
    val chatUi: StateFlow<ChatUiState> = _chatUi.asStateFlow()

    private val _initialized = MutableStateFlow(false)
    val initialized: StateFlow<Boolean> = _initialized.asStateFlow()

    private val _initError = MutableStateFlow<String?>(null)
    val initError: StateFlow<String?> = _initError.asStateFlow()

    private val _activeTab = MutableStateFlow(MainTab.FILES)
    val activeTab: StateFlow<MainTab> = _activeTab.asStateFlow()

    private val _files = MutableStateFlow(FilesUiState())
    val files: StateFlow<FilesUiState> = _files.asStateFlow()

    private val _share = MutableStateFlow(ShareUiState())
    val share: StateFlow<ShareUiState> = _share.asStateFlow()

    private val _cloudTools = MutableStateFlow(CloudToolsUiState())
    val cloudTools: StateFlow<CloudToolsUiState> = _cloudTools.asStateFlow()

    private val _qrState = MutableStateFlow(QrLoginUiState())
    val qrState: StateFlow<QrLoginUiState> = _qrState.asStateFlow()

    private val _qrSession = MutableStateFlow<QrSession?>(null)
    val qrSession: StateFlow<QrSession?> = _qrSession.asStateFlow()

    private val _previewSession = MutableStateFlow<PreviewSession?>(null)
    val previewSession: StateFlow<PreviewSession?> = _previewSession.asStateFlow()

    private val _clipboardShare = MutableStateFlow<ShareLinkDetector.DetectedShare?>(null)
    val clipboardShare: StateFlow<ShareLinkDetector.DetectedShare?> = _clipboardShare.asStateFlow()

    private val _featurePrompt = MutableStateFlow<FeatureEnablePrompt?>(null)
    val featurePrompt: StateFlow<FeatureEnablePrompt?> = _featurePrompt.asStateFlow()

    private val _downloadDirRecoveryPrompt = MutableStateFlow<DownloadDirRecoveryPrompt?>(null)
    val downloadDirRecoveryPrompt: StateFlow<DownloadDirRecoveryPrompt?> = _downloadDirRecoveryPrompt.asStateFlow()

    private val _pendingIncompleteDownload = MutableStateFlow<PendingIncompleteDownload?>(null)
    val pendingIncompleteDownload: StateFlow<PendingIncompleteDownload?> = _pendingIncompleteDownload.asStateFlow()

    private val _fileDetail = MutableStateFlow<Pair<DriveFile, JSONObject?>?>(null)
    val fileDetail: StateFlow<Pair<DriveFile, JSONObject?>?> = _fileDetail.asStateFlow()

    private val _snackbar = MutableSharedFlow<String>(extraBufferCapacity = 16)
    val snackbar: SharedFlow<String> = _snackbar.asSharedFlow()

    private var qrStartJob: Job? = null
    private var qrPollJob: Job? = null
    private var qrRequestSeq: Long = 0L
    private var transferSyncJob: Job? = null
    private var filesLoadJob: Job? = null
    private var filesLoadMoreJob: Job? = null
    private var filesRequestSeq: Long = 0L
    private var shareInspectJob: Job? = null
    private var shareRequestSeq: Long = 0L
    private var previewOpenJob: Job? = null
    private var previewRequestSeq: Long = 0L
    @Volatile
    private var secretPreviewActiveOrPending: Boolean = false
    @Volatile
    private var logoutEpoch: Long = 0L
    private val activeStagingJobs: MutableSet<Job> = Collections.synchronizedSet(mutableSetOf())
    private val pendingIntentQueue: MutableList<PendingIntentAction> = Collections.synchronizedList(mutableListOf())
    private var lastDetectedClipboardUrl: String? = null

    init {
        boot()
    }

    fun boot() {
        viewModelScope.launch {
            _initError.value = null
            runCatching {
                app.ensureCoreInitialized()
            }.onSuccess {
                _initialized.value = true
                startTransferPolling()
                refreshHubConfigAndCheckSilent()
                if (repo.auth.value.loggedIn) {
                    loadDirectory("0", resetBreadcrumbs = true)
                    refreshCoupon()
                }
                flushPendingIntentActions()
            }.onFailure { err ->
                _initError.value = err.message ?: "Rust 内核启动失败"
            }
        }
    }

    fun enqueueIncomingIntent(action: PendingIntentAction) {
        if (_initialized.value && (action is PendingIntentAction.OpenTab || repo.auth.value.loggedIn)) {
            executeIncomingIntent(action)
        } else {
            pendingIntentQueue.add(action)
            if (_initialized.value && !repo.auth.value.loggedIn && action !is PendingIntentAction.OpenTab) {
                toast("请先登录网盘，登录后将自动继续处理所选内容")
            }
        }
    }

    private fun flushPendingIntentActions() {
        if (!_initialized.value) return
        val loggedIn = repo.auth.value.loggedIn
        val toRun = mutableListOf<PendingIntentAction>()
        synchronized(pendingIntentQueue) {
            val iter = pendingIntentQueue.iterator()
            while (iter.hasNext()) {
                val act = iter.next()
                if (act is PendingIntentAction.OpenTab || loggedIn) {
                    toRun.add(act)
                    iter.remove()
                }
            }
        }
        toRun.forEach { executeIncomingIntent(it) }
    }

    private fun executeIncomingIntent(action: PendingIntentAction) {
        when (action) {
            is PendingIntentAction.OpenTab -> selectTab(action.tab)
            is PendingIntentAction.OpenShareLink -> openShareFromLink(action.url, action.passcode)
            is PendingIntentAction.UploadUris -> {
                uploadUris(action.uris)
                selectTab(MainTab.TRANSFERS)
            }
            PendingIntentAction.ResumeTransfers -> {
                selectTab(MainTab.TRANSFERS)
                transferAction("transfer.resumeAll")
                TransferForegroundService.ensureStarted(app)
            }
        }
    }

    private fun startTransferPolling() {
        transferSyncJob?.cancel()
        transferSyncJob = viewModelScope.launch {
            var prevActive = 0
            while (isActive) {
                runCatching { repo.syncTransfers(force = false) }
                val summary = repo.transferSummary.value
                if (summary.active > 0 && (prevActive == 0 || !TransferForegroundService.isRunning)) {
                    TransferForegroundService.ensureStarted(app)
                }
                prevActive = summary.active
                delay(if (summary.active > 0) 600L else 2800L)
            }
        }
    }

    fun selectTab(tab: MainTab) {
        _activeTab.value = tab
        if (tab == MainTab.TRANSFERS) {
            viewModelScope.launch { runCatching { repo.syncTransfers(force = true) } }
        }
    }

    fun toast(msg: String) {
        _snackbar.tryEmit(msg)
    }

    private fun handleApiError(err: Throwable): Boolean {
        if (err is QuarkApiException && err.code == "NEED_LOGIN") {
            viewModelScope.launch {
                repo.handleAuthExpiredIfNeeded(err)
            }
            toast("登录状态已失效，请重新登录")
            return true
        }
        return false
    }

    fun hasActiveOrPendingSecretPreview(): Boolean =
        secretPreviewActiveOrPending || _previewSession.value?.secret == true

    fun onAppBackgrounded() {
        if (hasActiveOrPendingSecretPreview()) {
            closePreview()
        }
    }

    fun checkClipboardForShare() {
        if (!auth.value.loggedIn) return
        if (!settings.value.optBoolean("clipboardShareDetect", true)) return
        val detected = storage.readClipboardShare() ?: return
        if (detected.url == lastDetectedClipboardUrl) return
        lastDetectedClipboardUrl = detected.url
        _clipboardShare.value = detected
    }

    fun dismissClipboardShare() {
        _clipboardShare.value = null
    }

    fun openShareFromLink(rawText: String, passcode: String = "") {
        _clipboardShare.value = null
        _activeTab.value = MainTab.SHARE
        shareRequestSeq++
        shareInspectJob?.cancel()
        _share.update {
            it.copy(
                inputUrl = rawText,
                passcode = passcode,
                inspectedInputUrl = "",
                inspectedPasscode = "",
                inspected = null,
                shareBreadcrumbs = listOf(BreadcrumbItem("0", "分享根目录")),
                selectedShareFids = emptySet(),
                error = null,
            )
        }
        inspectCurrentShare()
    }

    // ---- Auth ----

    fun loginWithCookie(cookie: String, onDone: (Boolean) -> Unit = {}) {
        viewModelScope.launch {
            runCatching { repo.loginWithCookieString(cookie) }
                .onSuccess { status ->
                    toast(if (status.nickname.isNotBlank()) "欢迎回来，${status.nickname}" else "登录成功")
                    runCatching { repo.refreshSettings() }
                    loadDirectory("0", resetBreadcrumbs = true)
                    refreshCoupon()
                    flushPendingIntentActions()
                    onDone(true)
                }
                .onFailure { err ->
                    toast("登录失败：${err.message}")
                    onDone(false)
                }
        }
    }

    fun loginWithWebViewCookies(cookies: JSONArray, onDone: (Boolean) -> Unit = {}) {
        viewModelScope.launch {
            runCatching { repo.loginWithCookiesJson(cookies) }
                .onSuccess { status ->
                    toast(if (status.nickname.isNotBlank()) "已登录：${status.nickname}" else "登录成功")
                    runCatching { repo.refreshSettings() }
                    loadDirectory("0", resetBreadcrumbs = true)
                    refreshCoupon()
                    flushPendingIntentActions()
                    onDone(true)
                }
                .onFailure { err ->
                    toast("同步登录态失败：${err.message}")
                    onDone(false)
                }
        }
    }

    fun startQrLogin() {
        cancelQrLogin()
        val seq = ++qrRequestSeq
        _qrState.value = QrLoginUiState(loading = true, session = null, error = null)
        qrStartJob = viewModelScope.launch {
            runCatching { repo.startQrLogin() }
                .onSuccess { session ->
                    if (seq != qrRequestSeq) {
                        repo.cancelQrLogin(session)
                        return@onSuccess
                    }
                    _qrSession.value = session
                    _qrState.value = QrLoginUiState(loading = false, session = session, error = null)
                    qrPollJob = viewModelScope.launch {
                        var consecutiveFailures = 0
                        while (isActive && seq == qrRequestSeq) {
                            delay(1800L)
                            if (seq != qrRequestSeq) break
                            val pollOutcome = runCatching { repo.pollQrLogin(session) }
                            val pollRes = pollOutcome.getOrNull()
                            if (pollRes == null) {
                                consecutiveFailures++
                                if (consecutiveFailures >= 3) {
                                    val msg = pollOutcome.exceptionOrNull()?.message ?: "网络连接异常，请点击刷新重试"
                                    _qrState.value = QrLoginUiState(
                                        loading = false,
                                        session = null,
                                        error = "扫码状态检查失败：$msg",
                                    )
                                    _qrSession.value = null
                                    break
                                }
                                continue
                            }
                            consecutiveFailures = 0
                            when (pollRes.optNonNullString("state")) {
                                "ok" -> {
                                    _qrSession.value = null
                                    _qrState.value = QrLoginUiState()
                                    toast("扫码登录成功")
                                    loadDirectory("0", resetBreadcrumbs = true)
                                    refreshCoupon()
                                    flushPendingIntentActions()
                                    break
                                }
                                "scanned" -> {
                                    val updated = session.copy(statusText = "已扫码，请在夸克手机端点击确认登录")
                                    _qrSession.value = updated
                                    _qrState.value = QrLoginUiState(loading = false, session = updated, error = null)
                                }
                                "expired" -> {
                                    val updated = session.copy(statusText = "二维码已过期，请点击刷新")
                                    _qrSession.value = updated
                                    _qrState.value = QrLoginUiState(loading = false, session = updated, error = "二维码已过期，请点击刷新")
                                    break
                                }
                                "canceled", "error" -> {
                                    val errText = pollRes.optNonNullString("message", "扫码失败，请重试")
                                    _qrSession.value = null
                                    _qrState.value = QrLoginUiState(loading = false, session = null, error = errText)
                                    break
                                }
                            }
                        }
                    }
                }
                .onFailure { err ->
                    if (seq != qrRequestSeq) return@onFailure
                    val errMsg = err.message ?: "请检查网络连接后重试"
                    _qrSession.value = null
                    _qrState.value = QrLoginUiState(loading = false, session = null, error = "获取二维码失败：$errMsg")
                    toast("获取二维码失败：$errMsg")
                }
        }
    }

    fun cancelQrLogin() {
        qrRequestSeq++
        qrStartJob?.cancel()
        qrStartJob = null
        qrPollJob?.cancel()
        qrPollJob = null
        val cur = _qrSession.value
        _qrSession.value = null
        _qrState.value = QrLoginUiState()
        if (cur != null) {
            viewModelScope.launch { repo.cancelQrLogin(cur) }
        }
    }

    private suspend fun clearWebViewCookies() {
        withTimeoutOrNull(1500L) {
            runCatching {
                withContext(Dispatchers.Main.immediate) {
                    val cm = CookieManager.getInstance()
                    suspendCancellableCoroutine<Unit> { cont ->
                        cm.removeAllCookies {
                            runCatching { cm.flush() }
                            if (cont.isActive) cont.resume(Unit)
                        }
                    }
                    runCatching { WebStorage.getInstance().deleteAllData() }
                }
            }
        }
    }

    fun logout() {
        // Invalidate all in-flight account-scoped requests immediately before async logout RPC.
        logoutEpoch++
        filesRequestSeq++
        filesLoadJob?.cancel()
        filesLoadMoreJob?.cancel()
        shareRequestSeq++
        shareInspectJob?.cancel()
        previewRequestSeq++
        previewOpenJob?.cancel()
        secretPreviewActiveOrPending = false
        cancelQrLogin()
        synchronized(pendingIntentQueue) {
            pendingIntentQueue.clear()
        }
        synchronized(activeStagingJobs) {
            activeStagingJobs.toList().forEach { it.cancel() }
            activeStagingJobs.clear()
        }
        val activePreviewTicket = _previewSession.value?.ticket.orEmpty()
        _previewSession.value = null
        pendingExportTask = null
        lastDetectedClipboardUrl = null
        _downloadDirRecoveryPrompt.value = null
        _pendingIncompleteDownload.value = null
        _fileDetail.value = null
        _clipboardShare.value = null
        _featurePrompt.value = null
        _cloudTools.value = CloudToolsUiState()
        _chatUi.value = ChatUiState()
        _hubUi.update { it.copy(coupon = CouponInfo()) }

        viewModelScope.launch {
            clearWebViewCookies()
            if (activePreviewTicket.isNotBlank()) {
                repo.closePreview(activePreviewTicket)
            }
            runCatching { repo.logout() }
                .onSuccess {
                    _files.value = FilesUiState()
                    _share.value = ShareUiState()
                    toast("已退出登录")
                }
                .onFailure { toast("退出失败：${it.message}") }
        }
    }

    fun refreshProfileAndQuota() {
        viewModelScope.launch {
            runCatching { repo.refreshAuth(withProfileAndQuota = true) }
        }
    }

    // ---- Files ----

    fun loadFromLibrary(fid: String, name: String) {
        loadDirectory(fid, name, resetBreadcrumbs = true, fromLibrary = true)
    }

    fun loadDirectory(fid: String, name: String? = null, resetBreadcrumbs: Boolean = false, fromLibrary: Boolean = false) {
        val seq = ++filesRequestSeq
        filesLoadJob?.cancel()
        filesLoadMoreJob?.cancel()
        val capturedGen = repo.sessionGeneration
        val prevState = _files.value
        val switchingDir = prevState.currentFid != fid || prevState.isSearchMode || resetBreadcrumbs || fromLibrary
        val newCrumbs = when {
            fromLibrary && fid != "0" -> listOf(BreadcrumbItem("0", "全部文件"), BreadcrumbItem(fid, name ?: "所在目录"))
            resetBreadcrumbs -> listOf(BreadcrumbItem("0", "全部文件"))
            name != null -> {
                val cur = prevState.breadcrumbs
                val existingIdx = cur.indexOfFirst { it.fid == fid }
                if (existingIdx >= 0) cur.take(existingIdx + 1)
                else cur + BreadcrumbItem(fid, name)
            }
            else -> prevState.breadcrumbs
        }
        val sortSpec = prevState.sortSpec
        _files.update {
            it.copy(
                breadcrumbs = newCrumbs,
                items = if (switchingDir) emptyList() else it.items,
                total = if (switchingDir) 0 else it.total,
                hasMore = if (switchingDir) false else it.hasMore,
                loading = true,
                loadingMore = false,
                isSearchMode = false,
                searchQuery = "",
                selectedFids = emptySet(),
                error = null,
                page = 1,
            )
        }
        filesLoadJob = viewModelScope.launch {
            runCatching { repo.listFiles(fid, page = 1, sort = sortSpec) }
                .onSuccess { page ->
                    if (seq != filesRequestSeq || capturedGen != repo.sessionGeneration || !repo.auth.value.loggedIn) {
                        return@onSuccess
                    }
                    val uniqueItems = deduplicateDriveFiles(page.items)
                    _files.update {
                        it.copy(
                            items = uniqueItems,
                            total = page.total,
                            hasMore = page.hasMore && uniqueItems.isNotEmpty(),
                            loading = false,
                            page = 1,
                            error = null,
                        )
                    }
                }
                .onFailure { err ->
                    if (err is CancellationException) return@onFailure
                    if (handleApiError(err)) return@onFailure
                    if (seq != filesRequestSeq || capturedGen != repo.sessionGeneration || !repo.auth.value.loggedIn) {
                        return@onFailure
                    }
                    _files.update { it.copy(loading = false, error = err.message ?: "加载失败") }
                }
        }
    }

    fun refreshCurrentDirectory() {
        val state = _files.value
        if (state.isSearchMode && state.searchQuery.isNotBlank()) {
            search(state.searchQuery)
        } else {
            loadDirectory(state.currentFid)
            refreshProfileAndQuota()
        }
    }

    fun loadMoreFiles() {
        val state = _files.value
        if (state.loading || state.loadingMore || !state.hasMore) return
        val seq = filesRequestSeq
        val capturedGen = repo.sessionGeneration
        val nextPage = state.page + 1
        filesLoadMoreJob?.cancel()
        filesLoadMoreJob = viewModelScope.launch {
            _files.update { it.copy(loadingMore = true) }
            val result = runCatching {
                if (state.isSearchMode) repo.searchFiles(state.searchQuery, page = nextPage)
                else repo.listFiles(state.currentFid, page = nextPage, sort = state.sortSpec)
            }
            result.onSuccess { page ->
                if (seq != filesRequestSeq || capturedGen != repo.sessionGeneration || !repo.auth.value.loggedIn) {
                    return@onSuccess
                }
                _files.update { cur ->
                    val dedup = deduplicateDriveFiles(cur.items, page.items)
                    val added = dedup.size - cur.items.size
                    cur.copy(
                        items = dedup,
                        total = maxOf(page.total, dedup.size),
                        page = if (added > 0) nextPage else cur.page,
                        hasMore = page.hasMore && page.items.isNotEmpty() && added > 0,
                        loadingMore = false,
                    )
                }
            }.onFailure { err ->
                if (err is CancellationException) return@onFailure
                if (handleApiError(err)) return@onFailure
                if (seq != filesRequestSeq || capturedGen != repo.sessionGeneration || !repo.auth.value.loggedIn) {
                    return@onFailure
                }
                _files.update { it.copy(loadingMore = false) }
            }
        }
    }

    fun navigateUp(): Boolean {
        val state = _files.value
        if (state.selectionMode) {
            clearSelection()
            return true
        }
        if (state.isSearchMode) {
            leaveSearch()
            return true
        }
        if (state.breadcrumbs.size > 1) {
            val target = state.breadcrumbs[state.breadcrumbs.size - 2]
            loadDirectory(target.fid, target.name)
            return true
        }
        return false
    }

    fun search(query: String) {
        val trimmed = query.trim()
        if (trimmed.isEmpty()) {
            leaveSearch()
            return
        }
        val seq = ++filesRequestSeq
        filesLoadJob?.cancel()
        filesLoadMoreJob?.cancel()
        val capturedGen = repo.sessionGeneration
        _files.update {
            it.copy(
                searchQuery = trimmed,
                isSearchMode = true,
                items = emptyList(),
                total = 0,
                hasMore = false,
                loading = true,
                loadingMore = false,
                selectedFids = emptySet(),
                error = null,
                page = 1,
            )
        }
        filesLoadJob = viewModelScope.launch {
            runCatching { repo.searchFiles(trimmed, page = 1) }
                .onSuccess { page ->
                    if (seq != filesRequestSeq || capturedGen != repo.sessionGeneration || !repo.auth.value.loggedIn) {
                        return@onSuccess
                    }
                    val uniqueItems = deduplicateDriveFiles(page.items)
                    _files.update {
                        it.copy(
                            items = uniqueItems,
                            total = page.total,
                            hasMore = page.hasMore && uniqueItems.isNotEmpty(),
                            loading = false,
                            page = 1,
                            error = null,
                        )
                    }
                }
                .onFailure { err ->
                    if (err is CancellationException) return@onFailure
                    if (handleApiError(err)) return@onFailure
                    if (seq != filesRequestSeq || capturedGen != repo.sessionGeneration || !repo.auth.value.loggedIn) {
                        return@onFailure
                    }
                    _files.update { it.copy(loading = false, error = err.message ?: "搜索失败") }
                }
        }
    }

    fun leaveSearch() {
        _files.update { it.copy(searchQuery = "", isSearchMode = false) }
        loadDirectory(_files.value.currentFid)
    }

    fun toggleGridMode() {
        _files.update { it.copy(gridMode = !it.gridMode) }
    }

    fun setSortSpec(spec: String) {
        _files.update { it.copy(sortSpec = spec) }
        refreshCurrentDirectory()
    }

    fun toggleSelect(fid: String) {
        _files.update { cur ->
            val next = cur.selectedFids.toMutableSet()
            if (!next.add(fid)) next.remove(fid)
            cur.copy(selectedFids = next)
        }
    }

    fun selectAllVisible() {
        _files.update { cur -> cur.copy(selectedFids = cur.items.map { it.fid }.toSet()) }
    }

    fun clearSelection() {
        _files.update { it.copy(selectedFids = emptySet()) }
    }

    fun createFolder(name: String) {
        val clean = name.trim()
        if (clean.isEmpty()) return
        viewModelScope.launch {
            runCatching { repo.mkdir(_files.value.currentFid, clean) }
                .onSuccess {
                    toast("已创建文件夹「$clean」")
                    refreshCurrentDirectory()
                }
                .onFailure { err -> if (!handleApiError(err)) toast("创建失败：${err.message}") }
        }
    }

    fun renameFile(file: DriveFile, newName: String) {
        val clean = newName.trim()
        if (clean.isEmpty() || clean == file.name) return
        viewModelScope.launch {
            runCatching { repo.rename(file.fid, clean) }
                .onSuccess {
                    toast("已重命名为「$clean」")
                    clearSelection()
                    refreshCurrentDirectory()
                }
                .onFailure { err -> if (!handleApiError(err)) toast("重命名失败：${err.message}") }
        }
    }

    private suspend fun awaitCloudFileOp(
        res: JSONObject,
        capturedGen: Long?,
        pendingToast: String,
        successToast: String,
        unconfirmedToast: String,
        failurePrefix: String,
        onCompleted: (() -> Unit)? = null,
    ) {
        val finish: () -> Unit = onCompleted ?: {
            clearSelection()
            refreshCurrentDirectory()
        }
        val done = res.optBoolean("done", false)
        val taskIds = extractAsyncTaskIds(res)
        if (!done && taskIds.isNotEmpty()) {
            toast(pendingToast)
            runCatching { repo.waitTask(taskIds, expectedSessionGeneration = capturedGen) }
                .onSuccess {
                    if (capturedGen != repo.sessionGeneration || !repo.auth.value.loggedIn) return@onSuccess
                    toast(successToast)
                    finish()
                }
                .onFailure { err ->
                    if (handleApiError(err)) return@onFailure
                    if (capturedGen != repo.sessionGeneration || !repo.auth.value.loggedIn) return@onFailure
                    toast("$failurePrefix：${err.message ?: "云端任务执行失败"}")
                    refreshCurrentDirectory()
                }
        } else if (!done) {
            if (capturedGen != repo.sessionGeneration || !repo.auth.value.loggedIn) return
            toast(unconfirmedToast)
            refreshCurrentDirectory()
        } else {
            if (capturedGen != repo.sessionGeneration || !repo.auth.value.loggedIn) return
            toast(successToast)
            finish()
        }
    }

    fun deleteFiles(fids: List<String>) {
        if (fids.isEmpty()) return
        val capturedGen = repo.sessionGeneration
        viewModelScope.launch {
            runCatching { repo.deleteFiles(fids, expectedSessionGeneration = capturedGen) }
                .onSuccess { res ->
                    awaitCloudFileOp(
                        res = res,
                        capturedGen = capturedGen,
                        pendingToast = "已提交删除请求（${fids.size} 项），正在等待云端完成…",
                        successToast = "已移入回收站（${fids.size} 项）",
                        unconfirmedToast = "删除请求已提交，暂未确认完成，请稍后刷新核对",
                        failurePrefix = "删除失败",
                    )
                }
                .onFailure { err -> if (!handleApiError(err)) toast("删除失败：${err.message}") }
        }
    }

    fun moveFiles(fids: List<String>, toPdirFid: String) {
        if (fids.isEmpty()) return
        val capturedGen = repo.sessionGeneration
        viewModelScope.launch {
            runCatching { repo.move(fids, toPdirFid, expectedSessionGeneration = capturedGen) }
                .onSuccess { res ->
                    awaitCloudFileOp(
                        res = res,
                        capturedGen = capturedGen,
                        pendingToast = "已提交移动请求（${fids.size} 项），正在等待云端完成…",
                        successToast = "已移动 ${fids.size} 项",
                        unconfirmedToast = "移动请求已提交，暂未确认完成，请稍后刷新核对",
                        failurePrefix = "移动失败",
                    )
                }
                .onFailure { err -> if (!handleApiError(err)) toast("移动失败：${err.message}") }
        }
    }

    fun copyFiles(fids: List<String>, toPdirFid: String) {
        if (fids.isEmpty()) return
        val capturedGen = repo.sessionGeneration
        viewModelScope.launch {
            runCatching { repo.copy(fids, toPdirFid, expectedSessionGeneration = capturedGen) }
                .onSuccess { res ->
                    awaitCloudFileOp(
                        res = res,
                        capturedGen = capturedGen,
                        pendingToast = "已提交复制请求（${fids.size} 项），正在等待云端完成…",
                        successToast = "已复制 ${fids.size} 项",
                        unconfirmedToast = "复制请求已提交，暂未确认完成，请稍后刷新核对",
                        failurePrefix = "复制失败",
                    )
                }
                .onFailure { err -> if (!handleApiError(err)) toast("复制失败：${err.message}") }
        }
    }

    fun openFileDetail(file: DriveFile) {
        _fileDetail.value = file to null
        viewModelScope.launch {
            val detail = runCatching {
                if (file.isDir) repo.folderStats(file.fid) else repo.fileInfo(file.fid)
            }.getOrNull()
            if (_fileDetail.value?.first?.fid == file.fid) _fileDetail.value = file to detail
        }
    }

    fun closeFileDetail() {
        _fileDetail.value = null
    }

    // ---- Upload / Download / Transfers ----

    fun downloadFiles(files: List<DriveFile>) {
        if (files.isEmpty()) {
            toast("请先选择要下载的文件或文件夹")
            return
        }
        val capturedGen = repo.sessionGeneration
        val capturedLogoutEpoch = logoutEpoch
        val dirs = files.filter { it.isDir }
        viewModelScope.launch {
            if (dirs.isNotEmpty()) {
                toast("正在扫描所选的 ${dirs.size} 个文件夹…")
            }
            runCatching {
                val scanResult = scanDownloadTargets(
                    files = files,
                    checkSession = {
                        if (logoutEpoch != capturedLogoutEpoch || capturedGen != repo.sessionGeneration || !repo.auth.value.loggedIn) {
                            throw CancellationException("账号已切换")
                        }
                    },
                    listFiles = { fid, page, size -> repo.listFiles(fid, page = page, size = size) },
                )
                if (logoutEpoch != capturedLogoutEpoch || capturedGen != repo.sessionGeneration || !repo.auth.value.loggedIn) {
                    throw CancellationException("账号已切换")
                }
                if (!scanResult.isComplete) {
                    _pendingIncompleteDownload.value = PendingIncompleteDownload(
                        originalTargets = files,
                        discoveredEntries = scanResult.entries,
                        incompleteFolders = scanResult.incompleteFolders,
                    )
                    return@runCatching -1
                }
                if (scanResult.entries.isEmpty()) {
                    error("所选文件夹内暂无可下载文件")
                }
                enqueueScannedEntries(scanResult.entries, capturedGen)
            }.onSuccess { count ->
                if (count < 0) {
                    val pending = _pendingIncompleteDownload.value
                    val affected = pending?.incompleteFolders?.size ?: 1
                    val found = pending?.discoveredEntries?.size ?: 0
                    toast("文件夹扫描未完整（$affected 个目录缺页，仅发现 $found 项），请确认重试或仅下载已发现项")
                } else {
                    TransferForegroundService.ensureStarted(app)
                    toast("已添加 $count 个下载任务")
                    clearSelection()
                }
            }.onFailure { err ->
                if (err is CancellationException) return@onFailure
                if (handleApiError(err)) return@onFailure
                toast("添加下载失败：${err.message}")
            }
        }
    }

    private suspend fun enqueueScannedEntries(
        entries: List<Pair<DriveFile, String>>,
        capturedGen: Long?,
    ): Int {
        val targetFiles = entries.map { it.first }
        val relDirs = entries.map { it.second }
        repo.enqueueDownload(
            files = targetFiles,
            relDirs = if (relDirs.any { it.isNotBlank() }) relDirs else null,
            expectedSessionGeneration = capturedGen,
        )
        return targetFiles.size
    }

    fun dismissPendingIncompleteDownload() {
        _pendingIncompleteDownload.value = null
    }

    fun retryPendingIncompleteDownload() {
        val pending = _pendingIncompleteDownload.value ?: return
        _pendingIncompleteDownload.value = null
        downloadFiles(pending.originalTargets)
    }

    fun confirmDownloadDiscoveredOnly() {
        val pending = _pendingIncompleteDownload.value ?: return
        _pendingIncompleteDownload.value = null
        if (pending.discoveredEntries.isEmpty()) {
            toast("暂未发现可下载的文件，请重试扫描")
            return
        }
        val capturedGen = repo.sessionGeneration
        val capturedLogoutEpoch = logoutEpoch
        viewModelScope.launch {
            runCatching {
                if (logoutEpoch != capturedLogoutEpoch || capturedGen != repo.sessionGeneration || !repo.auth.value.loggedIn) {
                    throw CancellationException("账号已切换")
                }
                enqueueScannedEntries(pending.discoveredEntries, capturedGen)
            }.onSuccess { count ->
                TransferForegroundService.ensureStarted(app)
                toast("已添加 $count 个已发现文件的下载任务")
                clearSelection()
            }.onFailure { err ->
                if (err is CancellationException) return@onFailure
                if (handleApiError(err)) return@onFailure
                toast("添加下载失败：${err.message}")
            }
        }
    }

    fun uploadUris(uris: List<Uri>, targetPdirFid: String = _files.value.currentFid) {
        if (uris.isEmpty()) return
        val capturedGen = repo.sessionGeneration
        val capturedLogoutEpoch = logoutEpoch
        if (!repo.auth.value.loggedIn || capturedGen == null) {
            toast("请先登录网盘后再上传")
            return
        }
        lateinit var job: Job
        job = viewModelScope.launch(start = CoroutineStart.LAZY) {
            toast("正在准备上传 ${uris.size} 个文件…")
            val stagingRoot = File(appInfo.value.stagingDir.ifBlank { File(app.cacheRootDir, "upload-staging").absolutePath })
            try {
                val outcome = commitStagedUpload(
                    stageBatch = { storage.stageUrisForUploadBatch(uris, stagingRoot) },
                    isSessionValid = {
                        logoutEpoch == capturedLogoutEpoch &&
                            repo.sessionGeneration == capturedGen &&
                            repo.auth.value.loggedIn
                    },
                    enqueue = { batch ->
                        repo.enqueueUpload(batch.paths, targetPdirFid, expectedSessionGeneration = capturedGen)
                    },
                    postCommit = { batch ->
                        runCatching { repo.syncTransfers(force = true) }
                        TransferForegroundService.ensureStarted(app)
                        toast("已加入上传队列（${batch.fileCount} 个文件）")
                    },
                )
                if (outcome == StagedUploadOutcome.SESSION_MISMATCH) {
                    toast("账号已切换或已退出，已取消本次上传")
                }
            } catch (e: CancellationException) {
                throw e
            } catch (err: Throwable) {
                if (!handleApiError(err)) toast("准备上传失败：${err.message}")
            } finally {
                activeStagingJobs.remove(job)
            }
        }
        activeStagingJobs.add(job)
        job.start()
    }

    fun uploadDocumentTree(treeUri: Uri, targetPdirFid: String = _files.value.currentFid) {
        val capturedGen = repo.sessionGeneration
        val capturedLogoutEpoch = logoutEpoch
        if (!repo.auth.value.loggedIn || capturedGen == null) {
            toast("请先登录网盘后再上传")
            return
        }
        lateinit var job: Job
        job = viewModelScope.launch(start = CoroutineStart.LAZY) {
            toast("正在扫描文件夹准备上传…")
            val stagingRoot = File(appInfo.value.stagingDir.ifBlank { File(app.cacheRootDir, "upload-staging").absolutePath })
            try {
                val outcome = commitStagedUpload(
                    stageBatch = {
                        storage.stageDocumentTreeForUploadBatch(treeUri, stagingRoot)
                            ?: error("无法读取所选文件夹")
                    },
                    isSessionValid = {
                        logoutEpoch == capturedLogoutEpoch &&
                            repo.sessionGeneration == capturedGen &&
                            repo.auth.value.loggedIn
                    },
                    enqueue = { batch ->
                        repo.enqueueUpload(batch.paths, targetPdirFid, expectedSessionGeneration = capturedGen)
                    },
                    postCommit = { batch ->
                        runCatching { repo.syncTransfers(force = true) }
                        TransferForegroundService.ensureStarted(app)
                        toast("文件夹已加入上传队列（共 ${batch.fileCount} 个文件）")
                    },
                )
                if (outcome == StagedUploadOutcome.SESSION_MISMATCH) {
                    toast("账号已切换或已退出，已取消本次文件夹上传")
                }
            } catch (e: CancellationException) {
                throw e
            } catch (err: Throwable) {
                if (!handleApiError(err)) toast("文件夹上传失败：${err.message}")
            } finally {
                activeStagingJobs.remove(job)
            }
        }
        activeStagingJobs.add(job)
        job.start()
    }

    fun transferAction(action: String, id: String? = null, ids: List<String>? = null) {
        viewModelScope.launch {
            runCatching { repo.transferAction(action, id, ids) }
                .onSuccess { res ->
                    if (action == "transfer.remove" && res is JSONObject) {
                        val skipped = res.optInt("skipped", 0)
                        if (skipped > 0) {
                            toast("有 $skipped 个运行中任务未移除，请先暂停或取消")
                        }
                    }
                }
                .onFailure { toast("操作失败：${it.message}") }
        }
    }

    fun clearCompletedTransfers() {
        val doneIds = transfers.value.filter { it.status == "done" }.map { it.id }
        if (doneIds.isEmpty()) {
            toast("暂无已完成的传输记录")
            return
        }
        transferAction("transfer.clear", ids = doneIds)
    }

    fun cancelOrRemoveTask(task: TransferTask) {
        if (task.isActive) {
            transferAction("transfer.cancel", id = task.id)
        } else {
            transferAction("transfer.remove", ids = listOf(task.id))
        }
    }

    fun saveRestrictedShareTask(task: TransferTask, toPdirFid: String = "0") {
        if (!task.canSaveShare) {
            if (task.sharePwdId.isNotBlank()) {
                openShareFromLink("https://pan.quark.cn/s/${task.sharePwdId}")
            } else {
                toast("当前任务缺少分享链接信息，请重新导入分享链接")
            }
            return
        }
        val capturedGen = repo.sessionGeneration
        viewModelScope.launch {
            runCatching { repo.saveShareTask(task.id, toPdirFid, expectedSessionGeneration = capturedGen) }
                .onSuccess { res ->
                    val done = res.optBoolean("done", false)
                    val taskIds = extractAsyncTaskIds(res)
                    if (!done && taskIds.isNotEmpty()) {
                        toast("已提交转存到网盘请求，正在等待云端完成…")
                        runCatching { repo.waitTask(taskIds, expectedSessionGeneration = capturedGen) }
                            .onSuccess {
                                if (capturedGen == repo.sessionGeneration) {
                                    toast("已转存到网盘，请前往网盘目录下载")
                                    refreshCurrentDirectory()
                                }
                            }
                            .onFailure { err ->
                                toast("转存失败：${err.message}")
                            }
                    } else {
                        toast("已转存到网盘，请前往网盘目录下载")
                        refreshCurrentDirectory()
                    }
                }
                .onFailure { err ->
                    if (task.sharePwdId.isNotBlank()) {
                        toast("${err.message ?: "转存失败"}，正在打开分享链接以手动转存")
                        openShareFromLink("https://pan.quark.cn/s/${task.sharePwdId}")
                    } else {
                        toast("转存失败：${err.message}")
                    }
                }
        }
    }

    private val _requestLegacyStoragePermission = MutableSharedFlow<Unit>(extraBufferCapacity = 2)
    val requestLegacyStoragePermission: SharedFlow<Unit> = _requestLegacyStoragePermission.asSharedFlow()

    @Volatile
    private var pendingExportTask: TransferTask? = null

    fun onLegacyStoragePermissionResult(granted: Boolean) {
        val task = pendingExportTask
        pendingExportTask = null
        if (task == null) return
        if (granted) {
            exportTaskToDownloads(task)
        } else {
            toast("未授予存储权限，无法导出到系统「下载」目录（文件仍保存在应用下载目录）")
        }
    }

    fun dismissDownloadDirRecoveryPrompt() {
        _downloadDirRecoveryPrompt.value = null
    }

    fun resetAppDownloadDirToDefault() {
        val fallback = app.downloadDir.absolutePath
        viewModelScope.launch {
            runCatching { repo.updateSettings(JSONObject().put("downloadDir", fallback)) }
                .onSuccess { toast("已将默认下载目录重置为应用专属下载目录") }
                .onFailure { toast("重置下载目录失败：${it.message}") }
        }
    }

    fun exportTaskToDownloads(task: TransferTask) {
        viewModelScope.launch {
            val expectedSize = if (task.sizeKnown) task.size else null
            runCatching {
                storage.exportToPublicDownloadsResult(
                    localFilePath = task.localPath,
                    expectedSize = expectedSize,
                    sizeKnown = task.sizeKnown,
                )
            }
                .onSuccess { res ->
                    when (res) {
                        is PublicExportResult.Exported -> {
                            _downloadDirRecoveryPrompt.value = null
                            toast("已导出到系统「下载/QuarkDriveLite」目录")
                        }
                        PublicExportResult.NeedsLegacyStoragePermission -> {
                            pendingExportTask = task
                            _requestLegacyStoragePermission.tryEmit(Unit)
                            toast("请授予存储权限以导出到系统「下载/QuarkDriveLite」目录")
                        }
                        PublicExportResult.SourceMissing -> {
                            pendingExportTask = null
                            toast("本地文件不存在或已被移除，请重新下载")
                        }
                        is PublicExportResult.SourceCorrupted -> {
                            pendingExportTask = null
                            toast(
                                "本地文件不完整（预期 ${Formatters.bytes(res.expectedBytes)}，实际 ${Formatters.bytes(res.actualBytes)}），已取消导出，请重新下载",
                            )
                        }
                        is PublicExportResult.DirectoryUnavailable -> {
                            pendingExportTask = null
                            _downloadDirRecoveryPrompt.value = DownloadDirRecoveryPrompt(
                                task = task,
                                dirPath = res.dirPath,
                                reason = res.reason,
                            )
                        }
                    }
                }
                .onFailure { toast("导出失败：${it.message}") }
        }
    }

    // ---- Preview ----

    fun openPreview(file: DriveFile, quality: String? = null, closePreviousTicket: String? = null) {
        val seq = ++previewRequestSeq
        previewOpenJob?.cancel()
        if (file.secret) {
            secretPreviewActiveOrPending = true
        }
        val capturedGen = repo.sessionGeneration
        previewOpenJob = viewModelScope.launch {
            runCatching { repo.openPreview(file, quality) }
                .onSuccess { session ->
                    if (seq != previewRequestSeq || capturedGen != repo.sessionGeneration || !repo.auth.value.loggedIn) {
                        repo.closePreview(session.ticket)
                        return@onSuccess
                    }
                    val prevTicket = closePreviousTicket ?: _previewSession.value?.ticket
                    val siblingImages = if (!file.secret &&
                        session.kind == "image" &&
                        settings.value.optBoolean("imageGallery", true) &&
                        _files.value.items.any { it.fid == file.fid }
                    ) {
                        _files.value.items.filter { it.isImage && it.pdirFid == file.pdirFid }
                    } else {
                        emptyList()
                    }
                    val idx = siblingImages.indexOfFirst { it.fid == file.fid }.coerceAtLeast(0)
                    _previewSession.value = session.copy(
                        siblingImages = siblingImages,
                        currentImageIndex = idx,
                    )
                    if (!prevTicket.isNullOrBlank() && prevTicket != session.ticket) {
                        repo.closePreview(prevTicket)
                    }
                }
                .onFailure { err ->
                    if (err is CancellationException) return@onFailure
                    if (handleApiError(err)) {
                        if (file.secret && _previewSession.value?.secret != true) {
                            secretPreviewActiveOrPending = false
                        }
                        return@onFailure
                    }
                    if (seq != previewRequestSeq || capturedGen != repo.sessionGeneration || !repo.auth.value.loggedIn) {
                        return@onFailure
                    }
                    if (file.secret && _previewSession.value?.secret != true) {
                        secretPreviewActiveOrPending = false
                        repo.lockPrivacySpace()
                    }
                    if (err is QuarkApiException && err.code == "FEATURE_DISABLED") {
                        val (key, title) = when {
                            file.isImage -> "imagePreview" to "在线图片浏览"
                            file.isDocument -> "documentPreview" to "在线文档预览"
                            file.isText -> "textPreview" to "在线文本阅读"
                            else -> "mediaPlayback" to "在线音视频播放"
                        }
                        _featurePrompt.value = FeatureEnablePrompt(
                            featureKey = key,
                            featureTitle = title,
                            reason = "当前为极简模式，「$title」尚未开启。是否立即开启并打开「${file.name}」？",
                            onConfirm = {
                                enableFeatureAndRun(key) { openPreview(file, quality, closePreviousTicket) }
                            },
                        )
                    } else {
                        toast("无法预览：${err.message}")
                    }
                }
        }
    }

    fun switchPreviewQuality(quality: String) {
        val cur = _previewSession.value ?: return
        val file = DriveFile(cur.fid, "0", cur.name, false, cur.size, 0, 0, 0, cur.mime, "", secret = cur.secret)
        openPreview(file, quality, closePreviousTicket = cur.ticket)
    }

    fun switchPreviewImage(index: Int) {
        val cur = _previewSession.value ?: return
        val target = cur.siblingImages.getOrNull(index) ?: return
        openPreview(target, closePreviousTicket = cur.ticket)
    }

    fun playNextMediaInFolder() {
        val cur = _previewSession.value ?: return
        if (cur.secret) return
        if (cur.kind != "video" && cur.kind != "audio") return
        val current = _files.value.items.find { it.fid == cur.fid } ?: return
        val siblings = _files.value.items.filter { it.pdirFid == current.pdirFid && (if (cur.kind == "video") it.isVideo else it.isAudio) }
        val idx = siblings.indexOfFirst { it.fid == cur.fid }
        val next = if (idx >= 0) siblings.getOrNull(idx + 1) else null
        if (next != null) {
            toast("即将连播：${next.name}")
            val preferredQuality = cur.activeQuality.takeIf { it.isNotBlank() && !it.equals("origin", ignoreCase = true) }
            openPreview(next, preferredQuality, closePreviousTicket = cur.ticket)
        }
    }

    fun closePreview() {
        val wasSecret = secretPreviewActiveOrPending || _previewSession.value?.secret == true
        secretPreviewActiveOrPending = false
        previewRequestSeq++
        previewOpenJob?.cancel()
        previewOpenJob = null
        val cur = _previewSession.value
        _previewSession.value = null
        if (cur == null && !wasSecret) return
        viewModelScope.launch {
            if (cur != null) repo.closePreview(cur.ticket)
            if (wasSecret) repo.lockPrivacySpace()
        }
    }

    fun dismissFeaturePrompt() {
        _featurePrompt.value = null
    }

    fun enableFeatureAndRun(featureKey: String, action: () -> Unit) {
        _featurePrompt.value = null
        viewModelScope.launch {
            runCatching { repo.updateSettings(JSONObject().put(featureKey, true)) }
                .onSuccess {
                    toast("已开启该功能模块")
                    action()
                }
                .onFailure { toast("开启失败：${it.message}") }
        }
    }

    // ---- Share Links ----

    fun updateShareInputs(url: String? = null, passcode: String? = null) {
        val prev = _share.value
        val nextUrl = url ?: prev.inputUrl
        val nextPass = passcode ?: prev.passcode
        val changedMaterially = (nextUrl.trim() != prev.inspectedInputUrl || nextPass.trim() != prev.inspectedPasscode) &&
            (prev.inspected != null || prev.loading)
        if (changedMaterially) {
            shareRequestSeq++
            shareInspectJob?.cancel()
        }
        _share.update { cur ->
            if (changedMaterially) {
                cur.copy(
                    inputUrl = nextUrl,
                    passcode = nextPass,
                    inspectedInputUrl = "",
                    inspectedPasscode = "",
                    inspected = null,
                    shareBreadcrumbs = listOf(BreadcrumbItem("0", "分享根目录")),
                    selectedShareFids = emptySet(),
                    loading = false,
                    loadingMore = false,
                    error = null,
                )
            } else {
                cur.copy(
                    inputUrl = nextUrl,
                    passcode = nextPass,
                    error = null,
                )
            }
        }
    }

    fun inspectCurrentShare(pdirFid: String = "0", folderName: String? = null) {
        val raw = _share.value.inputUrl.trim()
        if (raw.isEmpty()) {
            toast("请先粘贴夸克网盘分享链接")
            return
        }
        val seq = ++shareRequestSeq
        shareInspectJob?.cancel()
        val capturedGen = repo.sessionGeneration
        val snapPass = _share.value.passcode.trim()
        val existingStoken = if (pdirFid != "0" && _share.value.inspectedInputUrl == raw) {
            _share.value.inspected?.stoken.orEmpty()
        } else {
            ""
        }
        _share.update {
            it.copy(
                loading = true,
                loadingMore = false,
                error = null,
                inspected = if (pdirFid == "0") null else it.inspected,
                inspectedInputUrl = if (pdirFid == "0") "" else it.inspectedInputUrl,
                inspectedPasscode = if (pdirFid == "0") "" else it.inspectedPasscode,
                selectedShareFids = emptySet(),
                shareBreadcrumbs = if (pdirFid == "0") listOf(BreadcrumbItem("0", "分享根目录")) else it.shareBreadcrumbs,
            )
        }
        shareInspectJob = viewModelScope.launch {
            runCatching {
                val parsed = repo.parseShare(raw)
                val effectivePass = snapPass.ifBlank { parsed.passcode }
                val result = repo.inspectSharePage(
                    pwdId = parsed.pwdId,
                    passcode = effectivePass,
                    pdirFid = pdirFid,
                    stoken = existingStoken,
                    page = 1,
                    size = 200,
                    expectedSessionGeneration = capturedGen,
                )
                Pair(result, effectivePass)
            }.onSuccess { (res, pass) ->
                if (seq != shareRequestSeq || capturedGen != repo.sessionGeneration || _share.value.inputUrl.trim() != raw) {
                    return@onSuccess
                }
                val crumbs = when {
                    pdirFid == "0" -> listOf(BreadcrumbItem("0", res.title.ifBlank { "分享根目录" }))
                    folderName != null -> {
                        val cur = _share.value.shareBreadcrumbs
                        val idx = cur.indexOfFirst { it.fid == pdirFid }
                        if (idx >= 0) cur.take(idx + 1) else cur + BreadcrumbItem(pdirFid, folderName)
                    }
                    else -> _share.value.shareBreadcrumbs
                }
                _share.update {
                    it.copy(
                        passcode = pass,
                        inspectedInputUrl = raw,
                        inspectedPasscode = pass,
                        inspected = res,
                        shareBreadcrumbs = crumbs,
                        selectedShareFids = emptySet(),
                        loading = false,
                        loadingMore = false,
                        error = null,
                    )
                }
            }.onFailure { err ->
                if (err is CancellationException) return@onFailure
                if (handleApiError(err)) return@onFailure
                if (seq != shareRequestSeq || capturedGen != repo.sessionGeneration) return@onFailure
                if (err is QuarkApiException && err.code == "FEATURE_DISABLED") {
                    _share.update {
                        it.copy(
                            loading = false,
                            inspected = if (pdirFid == "0") null else it.inspected,
                            inspectedInputUrl = if (pdirFid == "0") "" else it.inspectedInputUrl,
                        )
                    }
                    _featurePrompt.value = FeatureEnablePrompt(
                        featureKey = "shareLinksEnabled",
                        featureTitle = "外链导入与免转存直下",
                        reason = "当前尚未开启「外链导入」模块，是否立即开启并解析该分享链接？",
                        onConfirm = { enableFeatureAndRun("shareLinksEnabled") { inspectCurrentShare(pdirFid, folderName) } },
                    )
                } else {
                    _share.update {
                        it.copy(
                            loading = false,
                            inspected = if (pdirFid == "0" || it.inspectedInputUrl != raw) null else it.inspected,
                            inspectedInputUrl = if (pdirFid == "0" || it.inspectedInputUrl != raw) "" else it.inspectedInputUrl,
                            selectedShareFids = if (pdirFid == "0") emptySet() else it.selectedShareFids,
                            error = err.message ?: "解析分享链接失败",
                        )
                    }
                }
            }
        }
    }

    fun loadMoreShareFiles() {
        val state = _share.value
        val inspected = state.inspected ?: return
        if (state.loading || state.loadingMore || !inspected.hasMore) return
        val seq = shareRequestSeq
        val capturedGen = repo.sessionGeneration
        val nextPage = inspected.page + 1
        _share.update { it.copy(loadingMore = true, error = null) }
        viewModelScope.launch {
            runCatching {
                repo.inspectSharePage(
                    pwdId = inspected.pwdId,
                    passcode = state.inspectedPasscode,
                    pdirFid = inspected.pdirFid,
                    stoken = inspected.stoken,
                    page = nextPage,
                    size = 200,
                    expectedSessionGeneration = capturedGen,
                )
            }.onSuccess { more ->
                if (seq != shareRequestSeq || capturedGen != repo.sessionGeneration) return@onSuccess
                _share.update { cur ->
                    val currentInspected = cur.inspected ?: return@update cur.copy(loadingMore = false)
                    val byFid = LinkedHashMap<String, DriveFile>()
                    currentInspected.files.forEach { byFid[it.fid] = it }
                    val beforeCount = byFid.size
                    more.files.forEach { byFid[it.fid] = it }
                    val added = byFid.size - beforeCount
                    val noProgress = more.hasMore && added == 0
                    cur.copy(
                        inspected = currentInspected.copy(
                            files = byFid.values.toList(),
                            total = maxOf(more.total, byFid.size),
                            page = if (added > 0) nextPage else currentInspected.page,
                            hasMore = if (noProgress) false else more.hasMore,
                        ),
                        loadingMore = false,
                        error = if (noProgress) "分享分页未返回新增条目，可重试加载" else null,
                    )
                }
            }.onFailure { err ->
                if (seq != shareRequestSeq || capturedGen != repo.sessionGeneration) return@onFailure
                _share.update {
                    it.copy(
                        loadingMore = false,
                        error = "加载第 $nextPage 页失败：${err.message ?: "网络异常"}（已保留前 ${inspected.files.size} 项，可重试）",
                    )
                }
            }
        }
    }

    fun toggleShareSelect(fid: String) {
        _share.update { cur ->
            val next = cur.selectedShareFids.toMutableSet()
            if (!next.add(fid)) next.remove(fid)
            cur.copy(selectedShareFids = next)
        }
    }

    fun saveSelectedShareToDrive(toPdirFid: String) {
        val state = _share.value
        val inspected = state.inspected ?: return
        if (!state.canOperateOnInspected) {
            toast("分享链接已变更或正在解析，请先重新解析")
            return
        }
        val targets = if (state.selectedShareFids.isEmpty()) inspected.files
        else inspected.files.filter { it.fid in state.selectedShareFids }
        if (targets.isEmpty()) return
        val capturedGen = repo.sessionGeneration
        viewModelScope.launch {
            runCatching {
                repo.saveShareFiles(
                    pwdId = inspected.pwdId,
                    stoken = inspected.stoken,
                    files = targets,
                    toPdirFid = toPdirFid,
                    expectedSessionGeneration = capturedGen,
                )
            }
                .onSuccess { res ->
                    awaitCloudFileOp(
                        res = res,
                        capturedGen = capturedGen,
                        pendingToast = "已提交 ${targets.size} 项转存请求，正在等待云端完成…",
                        successToast = "已转存 ${targets.size} 项到网盘",
                        unconfirmedToast = "转存请求已提交，暂未确认完成，请稍后刷新核对",
                        failurePrefix = "转存失败",
                        onCompleted = { refreshCurrentDirectory() },
                    )
                }
                .onFailure { err ->
                    if (!handleApiError(err)) toast("转存失败：${err.message}")
                }
        }
    }

    fun directDownloadSelectedShare() {
        val state = _share.value
        val inspected = state.inspected ?: return
        if (!state.canOperateOnInspected) {
            toast("分享链接已变更或正在解析，请先重新解析")
            return
        }
        val targets = if (state.selectedShareFids.isEmpty()) inspected.files
        else inspected.files.filter { it.fid in state.selectedShareFids }
        if (targets.isEmpty()) return
        val capturedGen = repo.sessionGeneration
        viewModelScope.launch {
            runCatching {
                repo.directDownloadShareFiles(
                    pwdId = inspected.pwdId,
                    stoken = inspected.stoken,
                    files = targets,
                    expectedSessionGeneration = capturedGen,
                )
            }
                .onSuccess {
                    TransferForegroundService.ensureStarted(app)
                    toast("已添加 ${targets.size} 项免转存直连下载")
                    _activeTab.value = MainTab.TRANSFERS
                }
                .onFailure { toast("直连下载失败：${it.message}") }
        }
    }

    fun loadMyShares() {
        val capturedGen = repo.sessionGeneration
        viewModelScope.launch {
            _share.update { it.copy(loadingMyShares = true, loadingMoreMyShares = false, mySharesError = null) }
            runCatching { repo.listMySharesPage(page = 1) }
                .onSuccess { page ->
                    if (capturedGen != repo.sessionGeneration) return@onSuccess
                    _share.update {
                        it.copy(
                            myShares = page.items,
                            mySharesPage = page.page,
                            mySharesTotal = maxOf(page.total, page.items.size),
                            mySharesHasMore = page.hasMore,
                            loadingMyShares = false,
                            mySharesError = null,
                        )
                    }
                }
                .onFailure { err ->
                    if (handleApiError(err)) return@onFailure
                    if (capturedGen != repo.sessionGeneration) return@onFailure
                    _share.update { it.copy(loadingMyShares = false, mySharesError = err.message) }
                    if (err is QuarkApiException && err.code == "FEATURE_DISABLED") {
                        _featurePrompt.value = FeatureEnablePrompt(
                            featureKey = "myShares",
                            featureTitle = "我的分享",
                            reason = "查看「我的分享」需要开启我的分享，是否立即开启？",
                            onConfirm = { enableFeatureAndRun("myShares") { loadMyShares() } },
                        )
                    } else {
                        toast("读取我的分享失败：${err.message}")
                    }
                }
        }
    }

    fun loadMoreMyShares() {
        val state = _share.value
        if (state.loadingMyShares || state.loadingMoreMyShares || !state.mySharesHasMore) return
        val nextPage = state.mySharesPage + 1
        val capturedGen = repo.sessionGeneration
        _share.update { it.copy(loadingMoreMyShares = true, mySharesError = null) }
        viewModelScope.launch {
            runCatching { repo.listMySharesPage(page = nextPage) }
                .onSuccess { page ->
                    if (capturedGen != repo.sessionGeneration) return@onSuccess
                    _share.update { cur ->
                        val byKey = LinkedHashMap<String, MyShareRecord>()
                        cur.myShares.forEach { byKey[it.shareId.ifBlank { it.pwdId }] = it }
                        val before = byKey.size
                        page.items.forEach { byKey[it.shareId.ifBlank { it.pwdId }] = it }
                        val added = byKey.size - before
                        cur.copy(
                            myShares = byKey.values.toList(),
                            mySharesPage = if (added > 0) nextPage else cur.mySharesPage,
                            mySharesTotal = maxOf(page.total, byKey.size),
                            mySharesHasMore = page.hasMore && added > 0,
                            loadingMoreMyShares = false,
                        )
                    }
                }
                .onFailure { err ->
                    if (capturedGen != repo.sessionGeneration) return@onFailure
                    _share.update { it.copy(loadingMoreMyShares = false, mySharesError = err.message) }
                    toast("加载更多分享失败：${err.message}")
                }
        }
    }

    fun createShareForSelected(title: String, expiredType: Int, passcode: String) {
        createShareForFids(
            fids = _files.value.selectedFids.toList(),
            title = title,
            expiredType = expiredType,
            passcode = passcode,
            clearSelectionAfter = true,
        )
    }

    fun createShareForFids(
        fids: List<String>,
        title: String,
        expiredType: Int,
        passcode: String,
        clearSelectionAfter: Boolean = false,
    ) {
        if (fids.isEmpty()) return
        val capturedGen = repo.sessionGeneration
        viewModelScope.launch {
            runCatching { repo.createShareLink(fids, title, expiredType, passcode, expectedSessionGeneration = capturedGen) }
                .onSuccess { res ->
                    if (capturedGen != repo.sessionGeneration || !repo.auth.value.loggedIn) return@onSuccess
                    val url = res.optNonNullString("url")
                    if (url.isBlank()) {
                        toast("分享已提交，请到「我的分享」查看链接")
                        return@onSuccess
                    }
                    val pwd = res.optNonNullString("passcode").ifBlank { passcode }
                    val copyStr = if (pwd.isNotBlank()) "链接：$url 提取码：$pwd" else url
                    if (copyStr.isNotBlank()) {
                        storage.copyText("夸克分享链接", copyStr)
                        toast("分享创建成功，链接已复制到剪贴板")
                    } else {
                        toast("分享创建成功")
                    }
                    if (clearSelectionAfter) clearSelection()
                }
                .onFailure { err ->
                    if (handleApiError(err)) return@onFailure
                    if (err is QuarkApiException && err.code == "FEATURE_DISABLED") {
                        _featurePrompt.value = FeatureEnablePrompt(
                            featureKey = "myShares",
                            featureTitle = "我的分享",
                            reason = "需要先开启「我的分享」。开启后请重新确认分享内容。",
                            onConfirm = { enableFeatureAndRun("myShares") {} },
                        )
                    } else {
                        toast("创建分享失败：${err.message}")
                    }
                }
        }
    }

    // ---- Cloud Tools & Settings ----

    fun openStorageBreakdown() {
        val capturedGen = repo.sessionGeneration
        _cloudTools.value = CloudToolsUiState(activeModal = "storage", loading = true)
        viewModelScope.launch {
            runCatching { repo.storageBreakdown() }
                .onSuccess { list ->
                    if (capturedGen != repo.sessionGeneration || !repo.auth.value.loggedIn) return@onSuccess
                    _cloudTools.update { it.copy(storageCategories = list, loading = false) }
                }
                .onFailure { err ->
                    if (handleApiError(err)) return@onFailure
                    if (capturedGen != repo.sessionGeneration || !repo.auth.value.loggedIn) return@onFailure
                    if (err is QuarkApiException && err.code == "FEATURE_DISABLED") {
                        _cloudTools.value = CloudToolsUiState()
                        _featurePrompt.value = FeatureEnablePrompt(
                            featureKey = "storageBreakdownEnabled",
                            featureTitle = "空间占用分类明细",
                            reason = "是否开启「空间占用分类明细」查看各类文件容量分布？",
                            onConfirm = { enableFeatureAndRun("storageBreakdownEnabled") { openStorageBreakdown() } },
                        )
                    } else {
                        _cloudTools.update { it.copy(loading = false, error = err.message) }
                    }
                }
        }
    }

    fun openRecycleBin() {
        val capturedGen = repo.sessionGeneration
        _cloudTools.value = CloudToolsUiState(activeModal = "recycle", loading = true)
        viewModelScope.launch {
            runCatching { repo.listRecyclePage(page = 1, size = 100) }
                .onSuccess { page ->
                    if (capturedGen != repo.sessionGeneration) return@onSuccess
                    _cloudTools.update {
                        it.copy(
                            recycleItems = page.items,
                            recyclePage = page.page,
                            recycleTotal = maxOf(page.total, page.items.size),
                            recycleHasMore = page.hasMore,
                            loading = false,
                            error = null,
                        )
                    }
                }
                .onFailure { err ->
                    if (handleApiError(err)) return@onFailure
                    if (capturedGen != repo.sessionGeneration) return@onFailure
                    if (err is QuarkApiException && err.code == "FEATURE_DISABLED") {
                        _cloudTools.value = CloudToolsUiState()
                        _featurePrompt.value = FeatureEnablePrompt(
                            featureKey = "recycleBinEnabled",
                            featureTitle = "回收站管理",
                            reason = "是否开启「回收站管理」查看并恢复已删除文件？",
                            onConfirm = { enableFeatureAndRun("recycleBinEnabled") { openRecycleBin() } },
                        )
                    } else {
                        _cloudTools.update { it.copy(loading = false, error = err.message) }
                    }
                }
        }
    }

    fun loadMoreRecycleBin() {
        val st = _cloudTools.value
        if (st.activeModal != "recycle" || st.loading || st.loadingMoreRecycle || !st.recycleHasMore) return
        val nextPage = st.recyclePage + 1
        val capturedGen = repo.sessionGeneration
        _cloudTools.update { it.copy(loadingMoreRecycle = true) }
        viewModelScope.launch {
            runCatching { repo.listRecyclePage(page = nextPage, size = 100) }
                .onSuccess { page ->
                    if (capturedGen != repo.sessionGeneration) return@onSuccess
                    _cloudTools.update { cur ->
                        val byKey = LinkedHashMap<String, RecycleItem>()
                        cur.recycleItems.forEach { byKey[it.recordId.ifBlank { it.fid }] = it }
                        val before = byKey.size
                        page.items.forEach { byKey[it.recordId.ifBlank { it.fid }] = it }
                        val added = byKey.size - before
                        cur.copy(
                            recycleItems = byKey.values.toList(),
                            recyclePage = if (added > 0) nextPage else cur.recyclePage,
                            recycleTotal = maxOf(page.total, byKey.size),
                            recycleHasMore = page.hasMore && added > 0,
                            loadingMoreRecycle = false,
                        )
                    }
                }
                .onFailure { err ->
                    if (capturedGen != repo.sessionGeneration) return@onFailure
                    _cloudTools.update { it.copy(loadingMoreRecycle = false) }
                    toast("加载更多回收站记录失败：${err.message}")
                }
        }
    }

    fun restoreRecycleItems(recordIds: List<String>) {
        if (recordIds.isEmpty()) return
        val capturedGen = repo.sessionGeneration
        viewModelScope.launch {
            runCatching { repo.restoreRecycle(recordIds, expectedSessionGeneration = capturedGen) }
                .onSuccess { res ->
                    awaitCloudFileOp(
                        res = res,
                        capturedGen = capturedGen,
                        pendingToast = "已提交 ${recordIds.size} 项还原请求，正在等待云端完成…",
                        successToast = "已还原 ${recordIds.size} 项文件",
                        unconfirmedToast = "还原请求已提交，暂未确认完成，请稍后刷新核对",
                        failurePrefix = "还原失败",
                        onCompleted = {
                            openRecycleBin()
                            refreshCurrentDirectory()
                        },
                    )
                }
                .onFailure { err ->
                    if (!handleApiError(err)) toast("还原失败：${err.message}")
                }
        }
    }

    fun clearRecycleBin() {
        val capturedGen = repo.sessionGeneration
        viewModelScope.launch {
            runCatching { repo.clearRecycle(expectedSessionGeneration = capturedGen) }
                .onSuccess { res ->
                    awaitCloudFileOp(
                        res = res,
                        capturedGen = capturedGen,
                        pendingToast = "已提交清空请求，正在等待云端完成…",
                        successToast = "回收站已清空",
                        unconfirmedToast = "清空请求已提交，暂未确认完成，请稍后刷新核对",
                        failurePrefix = "清空失败",
                        onCompleted = { openRecycleBin() },
                    )
                }
                .onFailure { err ->
                    if (!handleApiError(err)) toast("清空失败：${err.message}")
                }
        }
    }

    fun updateArchivePassword(pwd: String) {
        _cloudTools.update { it.copy(archivePassword = pwd) }
    }

    fun openArchive(
        file: DriveFile,
        pwd: String = "",
        path: String = "/",
        pathName: String? = null,
        resetStack: Boolean = false,
    ) {
        val capturedGen = repo.sessionGeneration
        val prev = _cloudTools.value
        val nextStack = when {
            resetStack || prev.archiveFile?.fid != file.fid || path == "/" || path == "0" ->
                listOf("/" to "根目录")
            pathName != null -> {
                val existingIdx = prev.archivePathStack.indexOfFirst { it.first == path }
                if (existingIdx >= 0) prev.archivePathStack.take(existingIdx + 1)
                else prev.archivePathStack + (path to pathName)
            }
            else -> prev.archivePathStack
        }
        _cloudTools.value = CloudToolsUiState(
            activeModal = "archive",
            archiveFile = file,
            archivePassword = pwd,
            archivePath = path,
            archivePathStack = nextStack,
            loading = true,
        )
        viewModelScope.launch {
            runCatching { repo.listArchive(file.fid, pwd, path) }
                .onSuccess { list ->
                    if (capturedGen != repo.sessionGeneration || !repo.auth.value.loggedIn) return@onSuccess
                    _cloudTools.update { it.copy(archiveEntries = list, loading = false) }
                }
                .onFailure { err ->
                    if (handleApiError(err)) return@onFailure
                    if (capturedGen != repo.sessionGeneration || !repo.auth.value.loggedIn) return@onFailure
                    if (err is QuarkApiException && err.code == "FEATURE_DISABLED") {
                        _cloudTools.value = CloudToolsUiState()
                        _featurePrompt.value = FeatureEnablePrompt(
                            featureKey = "cloudArchiveEnabled",
                            featureTitle = "压缩包云解压",
                            reason = "是否开启「压缩包云解压」在线浏览并解压压缩包？",
                            onConfirm = { enableFeatureAndRun("cloudArchiveEnabled") { openArchive(file, pwd, path, pathName, resetStack) } },
                        )
                    } else {
                        _cloudTools.update { it.copy(loading = false, error = err.message) }
                    }
                }
        }
    }

    fun navigateArchiveUp(): Boolean {
        val st = _cloudTools.value
        val file = st.archiveFile ?: return false
        if (st.archivePathStack.size <= 1) return false
        val parentStack = st.archivePathStack.dropLast(1)
        val target = parentStack.last()
        openArchive(file, pwd = st.archivePassword, path = target.first, pathName = target.second)
        return true
    }

    fun navigateArchiveRoot() {
        val st = _cloudTools.value
        val file = st.archiveFile ?: return
        openArchive(file, pwd = st.archivePassword, path = "/", resetStack = true)
    }

    fun extractCurrentArchive(toPdirFid: String, passwordOverride: String? = null) {
        val st = _cloudTools.value
        val file = st.archiveFile ?: return
        val effectivePassword = passwordOverride ?: st.archivePassword
        if (passwordOverride != null && passwordOverride != st.archivePassword) {
            _cloudTools.update { it.copy(archivePassword = passwordOverride) }
        }
        val capturedGen = repo.sessionGeneration
        viewModelScope.launch {
            runCatching {
                repo.extractArchive(
                    fid = file.fid,
                    toPdirFid = toPdirFid,
                    pwd = effectivePassword,
                    expectedSessionGeneration = capturedGen,
                )
            }
                .onSuccess { res ->
                    if (capturedGen != repo.sessionGeneration || !repo.auth.value.loggedIn) return@onSuccess
                    val doneImmediately = res.optBoolean("done", false)
                    val taskId = extractAsyncTaskIds(res).firstOrNull().orEmpty()
                    if (doneImmediately || taskId.isBlank()) {
                        toast(if (doneImmediately) "云端解压已完成" else "已提交云端解压任务，请稍后刷新网盘查看")
                        if (_cloudTools.value.activeModal == "archive") closeCloudToolsModal()
                        refreshCurrentDirectory()
                        return@onSuccess
                    }
                    toast("已提交云端解压任务，正在等待云端完成…")
                    var finished = false
                    var failedMessage: String? = null
                    for (attempt in 0 until 60) {
                        if (capturedGen != repo.sessionGeneration || !repo.auth.value.loggedIn) return@onSuccess
                        delay(1000L)
                        val poll = runCatching {
                            repo.queryArchiveTask(taskId, expectedSessionGeneration = capturedGen)
                        }
                        val taskRes = poll.getOrNull()
                        if (taskRes != null) {
                            if (taskRes.optBoolean("done", false)) {
                                finished = true
                                break
                            }
                        } else {
                            val pollErr = poll.exceptionOrNull()
                            if (pollErr != null && handleApiError(pollErr)) return@onSuccess
                            if (pollErr is QuarkApiException && pollErr.code == "TASK_FAILED") {
                                failedMessage = pollErr.message ?: "云解压任务失败"
                                break
                            }
                        }
                    }
                    if (capturedGen != repo.sessionGeneration || !repo.auth.value.loggedIn) return@onSuccess
                    when {
                        failedMessage != null -> toast("云解压失败：$failedMessage")
                        finished -> {
                            toast("云端解压已完成")
                            if (_cloudTools.value.activeModal == "archive") closeCloudToolsModal()
                            refreshCurrentDirectory()
                        }
                        else -> {
                            toast("云端解压仍在进行中，请稍后刷新网盘目录查看")
                            if (_cloudTools.value.activeModal == "archive") closeCloudToolsModal()
                        }
                    }
                }
                .onFailure { err ->
                    if (!handleApiError(err)) toast("云解压失败：${err.message}")
                }
        }
    }

    fun openFeatureManager() {
        _cloudTools.value = CloudToolsUiState(activeModal = "features")
    }

    fun openDiagnostics() {
        _cloudTools.value = CloudToolsUiState(activeModal = "diagnostics", loading = true)
        viewModelScope.launch {
            runCatching { repo.diagnosticsLogs() }
                .onSuccess { logs -> _cloudTools.update { it.copy(diagLogs = logs, loading = false) } }
                .onFailure { err -> _cloudTools.update { it.copy(loading = false, error = err.message) } }
        }
    }

    fun closeCloudToolsModal() {
        _cloudTools.value = CloudToolsUiState()
    }

    fun openFeedbackCenter() {
        _cloudTools.value = CloudToolsUiState(activeModal = "feedback")
        refreshFeedback()
    }

    fun openAiAssistant() {
        if (!settings.value.optBoolean("aiBetaEnabled", false)) {
            _featurePrompt.value = FeatureEnablePrompt(
                featureKey = "aiBetaEnabled",
                featureTitle = "AI 网盘助手",
                reason = "当前尚未开启「AI 网盘助手」模块。开启后可配置自定义 OpenAI 兼容模型（仅启用此项，不修改其他功能设置）。",
                onConfirm = {
                    enableFeatureAndRun("aiBetaEnabled") {
                        _cloudTools.value = CloudToolsUiState(activeModal = "ai_chat")
                        refreshChatState()
                    }
                },
            )
            return
        }
        _cloudTools.value = CloudToolsUiState(activeModal = "ai_chat")
        refreshChatState()
    }

    // ---- Hub: Announcements, 1-Click Update & Feedback ----

    private fun refreshHubConfigAndCheckSilent() {
        viewModelScope.launch {
            val cfg = runCatching { repo.hubConfig() }.getOrElse { HubConfigInfo() }
            _hubUi.update { it.copy(config = cfg) }
            checkForUpdates(silent = true)
        }
    }

    fun setHubOptIn(optIn: Boolean, includeTelemetry: Boolean) {
        viewModelScope.launch {
            runCatching { repo.hubSetOptIn(optIn, includeTelemetry) }
                .onSuccess { cfg ->
                    _hubUi.update { it.copy(config = cfg) }
                    if (cfg.optIn) checkForUpdates(silent = true)
                }
                .onFailure { toast(it.message ?: "保存服务器连接设置失败") }
        }
    }

    fun checkForUpdates(silent: Boolean) {
        if (_hubUi.value.checking) return
        viewModelScope.launch {
            _hubUi.update { it.copy(checking = true) }
            val currentVer = appInfo.value.version.ifBlank { "1.6.0-beta.2" }
            val isBeta = currentVer.contains("beta", ignoreCase = true)

            var hubRes: HubUpdateCheck? = null
            val cfg = runCatching { repo.hubConfig() }.getOrElse { _hubUi.value.config }
            _hubUi.update { it.copy(config = cfg) }
            if (cfg.configured && cfg.optIn) {
                hubRes = runCatching { repo.hubCheckUpdate(background = silent) }.getOrNull()
            }

            // Also inspect GitHub Releases for Android-specific hotfix APKs so Android-only releases
            // can always be discovered & verified with SHA256SUMS.txt without touching Desktop Hub feeds.
            val ghRel = runCatching {
                ApkUpdater.fetchLatestGitHubAndroidRelease(includePrerelease = isBeta || cfg.channel == "beta")
            }.getOrNull()

            val merged = mergeAndroidUpdateResult(currentVer, hubRes, ghRel)
            if (merged != null) {
                val dismissedBannerId = hubPrefs.getString("dismissed_banner_id", "").orEmpty()
                val dismissedPopupId = hubPrefs.getString("dismissed_popup_id", "").orEmpty()
                val banner = merged.liveBanner?.takeIf { !it.dismissible || it.id != dismissedBannerId }
                val popup = merged.popup?.takeIf { !it.dismissible || it.id != dismissedPopupId }
                _hubUi.update {
                    it.copy(
                        checking = false,
                        updateCheck = merged,
                        activeBanner = banner,
                        activePopup = popup,
                        updateBannerDismissed = if (merged.hasUpdate && merged.latestVersion != it.updateCheck?.latestVersion) false else it.updateBannerDismissed,
                    )
                }
                if (!silent) {
                    if (merged.hasUpdate) {
                        toast("发现 Android 新版本 v${merged.latestVersion}，可一键下载并安装")
                    } else {
                        toast("当前 v$currentVer 已是最新 Android 版本")
                    }
                }
            } else {
                _hubUi.update { it.copy(checking = false) }
                if (!silent) toast("检查更新失败，请检查网络连接后重试")
            }
        }
    }

    fun downloadAndInstallUpdate() {
        val state = _hubUi.value
        val upd = state.updateCheck ?: run {
            checkForUpdates(silent = false)
            return
        }
        val asset = upd.recommendedAsset
        if (asset == null) {
            toast("未检测到可直链下载的 APK，请前往 GitHub Releases 获取")
            return
        }
        if (state.downloading) return
        viewModelScope.launch {
            // Reuse a previously downloaded & verified APK if it matches the target asset.
            val existingApk = withContext(Dispatchers.IO) {
                val cachedPath = state.downloadedApkPath
                if (cachedPath.isBlank()) return@withContext null
                val candidate = File(cachedPath)
                if (!candidate.isFile) return@withContext null
                val expectedName = AndroidStorageHelper.sanitizeFilename(asset.filename).let {
                    if (it.endsWith(".apk", ignoreCase = true)) it else "$it.apk"
                }
                val nameMatches = asset.filename.isBlank() || candidate.name == expectedName
                val shaMatches = asset.sha256.isBlank() || ApkUpdater.verifySha256(candidate, asset.sha256)
                if (nameMatches && shaMatches) candidate else null
            }
            if (existingApk != null) {
                ApkUpdater.launchInstall(app, existingApk)
                    .onFailure { err -> toast(err.message ?: "无法拉起系统安装器") }
                return@launch
            }
            _hubUi.update {
                it.copy(
                    downloading = true,
                    downloadPercent = 0,
                    downloadStatus = "正在准备下载 ${asset.filename}…",
                )
            }
            val updateDir = ApkUpdater.updateDir(app)
            val result = runCatching {
                if (asset.fromHub) {
                    val pollJob = viewModelScope.launch {
                        while (isActive) {
                            runCatching { repo.hubUpdateProgress() }.getOrNull()?.let { p ->
                                val pct = p.optInt("percent", 0).coerceIn(0, 100)
                                _hubUi.update { st ->
                                    st.copy(
                                        downloadPercent = pct,
                                        downloadStatus = "正在从作者服务器下载并验签 ($pct%)…",
                                    )
                                }
                            }
                            delay(250L)
                        }
                    }
                    try {
                        val res = repo.hubDownloadUpdate(asset.assetKey, updateDir.absolutePath)
                        val path = res.optNonNullString("path")
                        require(path.isNotBlank()) { "更新包下载返回路径为空" }
                        File(path)
                    } finally {
                        pollJob.cancel()
                    }
                } else {
                    ApkUpdater.downloadAndVerifyApk(
                        context = app,
                        downloadUrl = asset.url,
                        filename = asset.filename,
                        expectedSha256 = asset.sha256,
                    ) { downloaded, total, pct ->
                        val status = if (total > 0L) {
                            "正在下载 ${Formatters.bytes(downloaded)} / ${Formatters.bytes(total)} ($pct%)"
                        } else {
                            "正在下载 ${Formatters.bytes(downloaded)}…"
                        }
                        _hubUi.update { it.copy(downloadPercent = pct, downloadStatus = status) }
                    }
                }
            }
            result.onSuccess { apkFile ->
                _hubUi.update {
                    it.copy(
                        downloading = false,
                        downloadPercent = 100,
                        downloadStatus = "已通过 SHA-256 校验，正在拉起系统安装器…",
                        downloadedApkPath = apkFile.absolutePath,
                    )
                }
                ApkUpdater.launchInstall(app, apkFile)
                    .onFailure { err -> toast(err.message ?: "无法拉起系统安装器") }
            }.onFailure { err ->
                _hubUi.update {
                    it.copy(
                        downloading = false,
                        downloadPercent = 0,
                        downloadStatus = "下载失败：${err.message}",
                    )
                }
                toast("更新下载失败：${err.message}")
            }
        }
    }

    fun dismissLiveBanner(id: String) {
        hubPrefs.edit().putString("dismissed_banner_id", id).apply()
        _hubUi.update { it.copy(activeBanner = null) }
    }

    fun dismissPopup(id: String) {
        hubPrefs.edit().putString("dismissed_popup_id", id).apply()
        _hubUi.update { it.copy(activePopup = null) }
    }

    fun dismissUpdateBanner() {
        _hubUi.update { it.copy(updateBannerDismissed = true) }
    }

    fun refreshFeedback() {
        viewModelScope.launch {
            _hubUi.update { it.copy(feedbackLoading = true) }
            runCatching { repo.listFeedback() }
                .onSuccess { items -> _hubUi.update { it.copy(feedbackLoading = false, feedbackItems = items) } }
                .onFailure { err ->
                    _hubUi.update { it.copy(feedbackLoading = false) }
                    toast(err.message ?: "加载反馈记录失败")
                }
        }
    }

    fun submitFeedback(
        category: String,
        message: String,
        contact: String,
        includeLogs: Boolean,
        onSubmitted: () -> Unit,
    ) {
        viewModelScope.launch {
            _hubUi.update { it.copy(feedbackSubmitting = true) }
            runCatching { repo.submitFeedback(category, message, contact, includeLogs) }
                .onSuccess { res ->
                    _hubUi.update { it.copy(feedbackSubmitting = false) }
                    val id = res.optNonNullString("id")
                    toast(if (id.isNotBlank()) "反馈已加密送达（编号 #$id）" else "反馈已加密送达")
                    onSubmitted()
                    refreshFeedback()
                }
                .onFailure { err ->
                    _hubUi.update { it.copy(feedbackSubmitting = false) }
                    toast("提交反馈失败：${err.message}")
                }
        }
    }

    fun replyFeedback(feedbackId: String, message: String) {
        viewModelScope.launch {
            runCatching { repo.replyFeedback(feedbackId, message) }
                .onSuccess {
                    toast("已发送追加回复")
                    refreshFeedback()
                }
                .onFailure { toast("回复失败：${it.message}") }
        }
    }

    // ---- AI Assistant ----

    fun refreshChatState() {
        val capturedGen = repo.sessionGeneration
        viewModelScope.launch {
            runCatching {
                val st = repo.chatStatus()
                val hist = repo.chatHistory()
                st to hist
            }.onSuccess { (st, hist) ->
                if (capturedGen != repo.sessionGeneration || !repo.auth.value.loggedIn) return@onSuccess
                _chatUi.update { it.copy(status = st, messages = hist, error = null) }
            }.onFailure { err ->
                if (handleApiError(err)) return@onFailure
                if (capturedGen != repo.sessionGeneration || !repo.auth.value.loggedIn) return@onFailure
                if (err is QuarkApiException && err.code == "FEATURE_DISABLED") {
                    if (_cloudTools.value.activeModal == "ai_chat") {
                        _cloudTools.value = CloudToolsUiState()
                    }
                    _featurePrompt.value = FeatureEnablePrompt(
                        featureKey = "aiBetaEnabled",
                        featureTitle = "AI 网盘助手",
                        reason = "AI 网盘助手尚未开启。是否单独开启此功能并进入配置？",
                        onConfirm = {
                            enableFeatureAndRun("aiBetaEnabled") {
                                _cloudTools.value = CloudToolsUiState(activeModal = "ai_chat")
                                refreshChatState()
                            }
                        },
                    )
                } else {
                    _chatUi.update { it.copy(error = err.message) }
                }
            }
        }
    }

    fun saveChatConfig(baseUrl: String, apiKey: String, model: String, onSaved: () -> Unit) {
        viewModelScope.launch {
            runCatching { repo.chatSaveConfig(baseUrl, apiKey, model) }
                .onSuccess { st ->
                    _chatUi.update { it.copy(status = st, error = null) }
                    toast("AI 助手配置已加密保存")
                    onSaved()
                }
                .onFailure { err ->
                    if (err is QuarkApiException && err.code == "FEATURE_DISABLED") {
                        _featurePrompt.value = FeatureEnablePrompt(
                            featureKey = "aiBetaEnabled",
                            featureTitle = "AI 网盘助手",
                            reason = "保存 AI 配置前需开启「AI 网盘助手」，是否立即开启并重试保存？",
                            onConfirm = {
                                enableFeatureAndRun("aiBetaEnabled") {
                                    saveChatConfig(baseUrl, apiKey, model, onSaved)
                                }
                            },
                        )
                    } else {
                        toast("保存配置失败：${err.message}")
                    }
                }
        }
    }

    fun testChatConfig(baseUrl: String, apiKey: String, model: String) {
        viewModelScope.launch {
            toast("正在测试模型连接…")
            runCatching { repo.chatTestConnection(baseUrl, apiKey, model) }
                .onSuccess { toast("模型连接测试通过") }
                .onFailure { toast("连接失败：${it.message}") }
        }
    }

    fun sendChatMessage(text: String) {
        if (_chatUi.value.sending) return
        val capturedGen = repo.sessionGeneration
        viewModelScope.launch {
            _chatUi.update {
                it.copy(
                    sending = true,
                    messages = it.messages + ChatHistoryEntry("user", text),
                )
            }
            runCatching { repo.chatSend(text) }
                .onSuccess {
                    if (capturedGen != repo.sessionGeneration || !repo.auth.value.loggedIn) return@onSuccess
                    val hist = runCatching { repo.chatHistory() }.getOrElse { _chatUi.value.messages }
                    val st = runCatching { repo.chatStatus() }.getOrElse { _chatUi.value.status }
                    if (capturedGen != repo.sessionGeneration || !repo.auth.value.loggedIn) return@onSuccess
                    _chatUi.update { it.copy(sending = false, status = st, messages = hist) }
                }
                .onFailure { err ->
                    if (handleApiError(err)) return@onFailure
                    if (capturedGen != repo.sessionGeneration || !repo.auth.value.loggedIn) return@onFailure
                    _chatUi.update { it.copy(sending = false) }
                    toast("助手回复失败：${err.message}")
                    refreshChatState()
                }
        }
    }

    fun clearChatHistory() {
        viewModelScope.launch {
            runCatching { repo.chatClear() }
                .onSuccess {
                    _chatUi.update { it.copy(messages = emptyList()) }
                    toast("已清空对话记录")
                }
                .onFailure { toast("清空失败：${it.message}") }
        }
    }

    fun cancelChat() {
        viewModelScope.launch {
            runCatching { repo.chatCancel() }
            _chatUi.update { it.copy(sending = false) }
        }
    }

    // ---- Download Accel Coupon ----

    fun refreshCoupon() {
        val capturedGen = repo.sessionGeneration
        viewModelScope.launch {
            runCatching { repo.checkCoupon() }
                .onSuccess { c ->
                    if (capturedGen != repo.sessionGeneration || !repo.auth.value.loggedIn) return@onSuccess
                    _hubUi.update { it.copy(coupon = c) }
                }
                .onFailure { err ->
                    handleApiError(err)
                }
        }
    }

    fun consumeCoupon() {
        val c = _hubUi.value.coupon
        viewModelScope.launch {
            runCatching { repo.consumeCoupon(productId = c.productId, durationSec = c.durationSec) }
                .onSuccess {
                    toast("极速下载券已激活，正在加速当前下载")
                    refreshCoupon()
                }
                .onFailure { toast("使用加速券失败：${it.message}") }
        }
    }

    fun selectDownloadChannel(fast: Boolean) {
        if (fast && !auth.value.loggedIn) return toast("请先登录网盘")
        val patch = JSONObject().put("downloadChannel", if (fast) "fast" else "standard")
        repo.sessionGeneration?.let { patch.put("channelGeneration", it) }
        viewModelScope.launch {
            runCatching { repo.updateSettings(patch) }
                .onSuccess {
                    toast(
                        if (fast) "已开启快传优先（新添加的 >2 MB 个人网盘下载将优先走快传）"
                        else "已切换为普通下载通道",
                    )
                }
                .onFailure { toast(it.message ?: "无法切换下载通道") }
        }
    }

    fun setDownloadStrategy(strategy: String, parallel: Int? = null) {
        val patch = JSONObject().put("downloadStrategy", strategy)
        if (parallel != null) {
            patch.put("downloadParallel", parallel.coerceIn(1, 24))
        }
        viewModelScope.launch {
            runCatching { repo.updateSettings(patch) }
                .onFailure { toast("保存下载策略失败：${it.message}") }
        }
    }

    fun updateSetting(key: String, value: Any) {
        viewModelScope.launch {
            runCatching { repo.updateSettings(JSONObject().put(key, value)) }
                .onSuccess { saved ->
                    if (value is Boolean && !saved.has(key)) {
                        toast("当前内核不支持持久化「$key」设置")
                    }
                }
                .onFailure { toast("保存设置失败：${it.message}") }
        }
    }

    fun applyFeaturePreset(mode: String) {
        viewModelScope.launch {
            runCatching { repo.applyFeaturePreset(mode) }
                .onSuccess { toast("已应用功能预设") }
                .onFailure { toast("应用预设失败：${it.message}") }
        }
    }

    override fun onCleared() {
        qrStartJob?.cancel()
        qrPollJob?.cancel()
        transferSyncJob?.cancel()
        filesLoadJob?.cancel()
        filesLoadMoreJob?.cancel()
        shareInspectJob?.cancel()
        previewOpenJob?.cancel()
        synchronized(activeStagingJobs) {
            activeStagingJobs.toList().forEach { it.cancel() }
            activeStagingJobs.clear()
        }
        super.onCleared()
    }
}
