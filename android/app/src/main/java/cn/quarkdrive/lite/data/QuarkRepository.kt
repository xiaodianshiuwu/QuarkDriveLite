package cn.quarkdrive.lite.data

import cn.quarkdrive.lite.bridge.QuarkApiException
import cn.quarkdrive.lite.bridge.QuarkNativeBridge
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock
import kotlinx.coroutines.delay
import org.json.JSONArray
import org.json.JSONObject
import java.util.Locale

/** The native queue sends changes only, except after removals or a full sync. */
internal fun mergeTaskRows(previous: List<TransferTask>, incoming: List<TransferTask>, full: Boolean): List<TransferTask> {
    val byId = LinkedHashMap<String, TransferTask>()
    if (!full) previous.forEach { byId[it.id] = it }
    incoming.forEach { if (it.id.isNotBlank()) byId[it.id] = it }
    return byId.values.toList()
}

internal fun firstShare(response: JSONObject, input: String): ShareParseResult {
    val items = response.optJSONArray("items") ?: error("未识别到夸克分享链接")
    require(items.length() == 1) { "请一次输入一个夸克分享链接" }
    val entry = items.getJSONObject(0)
    return ShareParseResult(entry.getString("pwdId"), entry.optNonNullString("passcode"), input)
}

internal fun sharedDownload(files: List<DriveFile>, pwdId: String, stoken: String, destination: String): JSONObject {
    require(files.isNotEmpty() && files.none { it.isDir }) { "请进入文件夹选择要下载的文件，或将文件夹转存到网盘" }
    require(files.all { it.shareFidToken.isNotBlank() }) { "请刷新分享列表后重试" }
    return JSONObject().put("fids", JSONArray(files.map { it.fid }))
        .put("names", JSONArray(files.map { it.name })).put("sizes", JSONArray(files.map { it.size }))
        .put("sizeKnowns", JSONArray(files.map { it.sizeKnown }))
        .put("fidTokens", JSONArray(files.map { it.shareFidToken }))
        .put("share", JSONObject().put("pwdId", pwdId).put("stoken", stoken))
        .put("localDir", destination)
}

internal fun buildQualityLabel(
    code: String,
    height: Int,
    member: String,
    reason: String,
    locked: Boolean,
): String {
    val base = when (code.lowercase(Locale.ROOT)) {
        "origin" -> "原画"
        "4k" -> "4K"
        "2k" -> "2K"
        "super" -> "超清"
        "high" -> "高清"
        "normal" -> "标清"
        "low" -> "流畅"
        else -> code.uppercase(Locale.ROOT).ifBlank { "默认" }
    }
    val withHeight = if (height > 0 && !base.contains("${height}p", ignoreCase = true) && code.lowercase(Locale.ROOT) !in setOf("4k", "2k")) {
        "$base ${height}p"
    } else {
        base
    }
    if (!locked) return withHeight
    val suffix = when {
        reason.isNotBlank() -> reason
        member.isNotBlank() && member != "普通" -> member
        else -> "不可用"
    }
    return "$withHeight ($suffix)"
}

internal fun parsePreviewSession(
    file: DriveFile,
    requestedQuality: String?,
    res: JSONObject,
): PreviewSession {
    val mime = res.optNonNullString("mime")
    val hls = res.optBoolean("hls", false) ||
        res.optNonNullString("source").equals("hls", ignoreCase = true)
    val pages = res.optInt("pages", 0)
    val qualitiesArr = res.optJSONArray("qualities")
    val qualities = if (qualitiesArr != null) {
        List(qualitiesArr.length()) { idx ->
            val q = qualitiesArr.getJSONObject(idx)
            val code = q.optNonNullString("code")
                .ifBlank { q.optNonNullString("resolution") }
                .ifBlank { q.optNonNullString("id") }
            val locked = if (q.has("enabled") && !q.isNull("enabled")) {
                !q.optBoolean("enabled", false)
            } else {
                q.optBoolean("locked", false)
            }
            val height = q.optInt("height", 0)
            val member = q.optNonNullString("member")
            val reason = q.optNonNullString("reason")
            val explicitLabel = q.optNonNullString("label").ifBlank { q.optNonNullString("name") }
            val label = explicitLabel.ifBlank { buildQualityLabel(code, height, member, reason, locked) }
            VideoQuality(
                resolution = code,
                label = label,
                locked = locked,
            )
        }
    } else {
        emptyList()
    }

    if (res.optBoolean("unavailable", false)) {
        val hint = qualities.firstOrNull { it.label.contains("转码") }?.label
            ?: qualities.firstOrNull()?.label
        val msg = if (!hint.isNullOrBlank()) {
            "该视频当前无法在线播放（$hint），请尝试切换清晰度或下载后观看"
        } else {
            "该视频当前暂无可播放画质（可能仍在转码或需相应权益），请下载原文件观看"
        }
        throw QuarkApiException("PREVIEW_UNAVAILABLE", msg)
    }

    val kind = when {
        pages > 0 || mime == "application/x-quark-pages" -> "document"
        res.has("text") && !res.isNull("text") -> "text"
        mime.startsWith("image/") -> "image"
        mime.startsWith("audio/") -> "audio"
        else -> "video"
    }

    val mediaUrl = res.optNonNullString("mediaUrl")
    val mediaBaseUrl = res.optNonNullString("mediaBaseUrl")
    if (kind in setOf("video", "audio", "image") && mediaUrl.isBlank()) {
        throw QuarkApiException("PREVIEW_UNAVAILABLE", "未能获取有效媒体流地址，请稍后重试或下载查看")
    }
    if (kind == "document" && (mediaBaseUrl.isBlank() || pages <= 0)) {
        throw QuarkApiException("PREVIEW_UNAVAILABLE", "文档预览页面暂不可用，请稍后重试或下载查看")
    }

    return PreviewSession(
        fid = file.fid,
        name = file.name,
        kind = kind,
        ticket = res.optNonNullString("ticket"),
        mime = mime,
        mediaUrl = mediaUrl,
        mediaBaseUrl = mediaBaseUrl,
        hls = hls,
        size = res.optLong("size", file.size),
        pageCount = pages,
        textContent = res.optNonNullString("text"),
        textTruncated = res.optBoolean("truncated", false),
        qualities = qualities,
        activeQuality = res.optNonNullString("quality").ifBlank { requestedQuality.orEmpty() },
        secret = file.secret,
    )
}

internal fun extractAsyncTaskIds(res: JSONObject): List<String> {
    val out = LinkedHashSet<String>()
    res.optJSONArray("taskIds")?.let { arr ->
        for (i in 0 until arr.length()) {
            val id = arr.optString(i, "").trim()
            if (id.isNotEmpty() && id != "null") out.add(id)
        }
    }
    val single = res.optNonNullString("taskId").trim()
    if (single.isNotEmpty()) out.add(single)
    return out.toList()
}

internal fun mergeArchiveBatch(
    seenKeys: MutableSet<String>,
    existing: MutableList<ArchiveEntry>,
    batch: JSONArray,
): Int {
    var added = 0
    for (i in 0 until batch.length()) {
        val o = batch.optJSONObject(i) ?: continue
        val hasPathNo = o.has("pathNo") && !o.isNull("pathNo")
        val pathNo = if (hasPathNo) o.optLong("pathNo", 0L) else 0L
        val rawPath = o.optNonNullString("path")
        val name = o.optNonNullString("name")
        val isDir = o.optBoolean("dir", o.optBoolean("isDir", false))
        val dedupKey = if (hasPathNo) {
            "pathNo:$pathNo"
        } else {
            "entry:$rawPath|$name|$isDir"
        }
        if (seenKeys.add(dedupKey)) {
            existing.add(
                ArchiveEntry(
                    path = if (hasPathNo) pathNo.toString() else rawPath,
                    name = name,
                    isDir = isDir,
                    size = o.optLong("size", 0L),
                ),
            )
            added++
        }
    }
    return added
}

class QuarkRepository {
    private val queueLock = Mutex()
    private val _appInfo = MutableStateFlow(AppInfo())
    val appInfo: StateFlow<AppInfo> = _appInfo.asStateFlow()

    private val _auth = MutableStateFlow(AuthStatus())
    val auth: StateFlow<AuthStatus> = _auth.asStateFlow()

    private val _settings = MutableStateFlow(JSONObject())
    val settings: StateFlow<JSONObject> = _settings.asStateFlow()

    private val _transfers = MutableStateFlow<List<TransferTask>>(emptyList())
    val transfers: StateFlow<List<TransferTask>> = _transfers.asStateFlow()

    private val _transferSummary = MutableStateFlow(TransferSummary())
    val transferSummary: StateFlow<TransferSummary> = _transferSummary.asStateFlow()

    @Volatile
    private var lastTransferRevision: Long = -1L

    suspend fun initialize(profileDir: String, downloadDir: String, cacheDir: String): AppInfo {
        val infoObj = QuarkNativeBridge.init(profileDir, downloadDir, cacheDir)
        val info = AppInfo.fromJson(infoObj)
        _appInfo.value = info
        refreshSettings()
        refreshAuth(withProfileAndQuota = true)
        syncTransfers(force = true)
        return info
    }

    var sessionGeneration: Long? = null
        private set

    suspend fun refreshAuth(withProfileAndQuota: Boolean = false): AuthStatus {
        val statusObj = QuarkNativeBridge.callObject("auth.status")
        sessionGeneration = if (statusObj.has("sessionGeneration")) statusObj.optLong("sessionGeneration") else null
        var status = AuthStatus.fromJson(statusObj)
        if (status.loggedIn && withProfileAndQuota) {
            var needLogin = false
            val merged = JSONObject(statusObj.toString())
            runCatching {
                QuarkNativeBridge.callObject("auth.getUserInfo", JSONObject().put("background", true))
            }.onSuccess { info ->
                if (info.has("nickname") && !info.isNull("nickname")) merged.put("nickname", info.optNonNullString("nickname"))
                if (info.has("avatar") && !info.isNull("avatar")) merged.put("avatar", info.optNonNullString("avatar"))
                if (info.has("memberTier") && !info.isNull("memberTier")) merged.put("memberTier", info.optNonNullString("memberTier"))
                if (info.has("memberLabel") && !info.isNull("memberLabel")) merged.put("memberLabel", info.optNonNullString("memberLabel"))
            }.onFailure { err ->
                if (err is QuarkApiException && err.code == "NEED_LOGIN") {
                    needLogin = true
                }
            }
            if (!needLogin) {
                runCatching {
                    QuarkNativeBridge.callObject("auth.quota", JSONObject().put("background", true))
                }.onSuccess { quota ->
                    merged.put("quota", quota)
                }.onFailure { err ->
                    if (err is QuarkApiException && err.code == "NEED_LOGIN") {
                        needLogin = true
                    }
                }
            }
            status = if (needLogin) {
                val refreshed = runCatching { QuarkNativeBridge.callObject("auth.status") }.getOrNull()
                if (refreshed != null) {
                    sessionGeneration = if (refreshed.has("sessionGeneration")) {
                        refreshed.optLong("sessionGeneration")
                    } else {
                        null
                    }
                    AuthStatus.fromJson(refreshed)
                } else {
                    AuthStatus(loggedIn = false)
                }
            } else {
                AuthStatus.fromJson(merged)
            }
        }
        _auth.value = status
        return status
    }

    suspend fun handleAuthExpiredIfNeeded(err: Throwable): Boolean {
        if (err is QuarkApiException && err.code == "NEED_LOGIN") {
            runCatching { refreshAuth(withProfileAndQuota = false) }
            return true
        }
        return false
    }

    suspend fun lockPrivacySpace() {
        runCatching { QuarkNativeBridge.callObject("secret.lock") }
    }

    suspend fun loginWithCookieString(cookie: String, domain: String = "quark.cn"): AuthStatus {
        val params = JSONObject().put("cookie", cookie).put("domain", domain)
        QuarkNativeBridge.callObject("auth.login", params)
        return refreshAuth(withProfileAndQuota = true)
    }

    suspend fun loginWithCookiesJson(cookies: JSONArray): AuthStatus {
        val params = JSONObject().put("cookies", cookies)
        QuarkNativeBridge.callObject("auth.login", params)
        return refreshAuth(withProfileAndQuota = true)
    }

    suspend fun startQrLogin(): QrSession {
        val res = QuarkNativeBridge.callObject("auth.qrStart")
        val flowId = res.optLong("flowId", res.optNonNullString("flowId").toLongOrNull() ?: 0L)
        return QrSession(
            flowId = flowId,
            token = res.optNonNullString("token"),
            requestId = res.optNonNullString("requestId"),
            qrSvg = res.optNonNullString("qrSvg"),
            qrUrl = res.optNonNullString("qrUrl").ifBlank { res.optNonNullString("url") },
        )
    }

    suspend fun pollQrLogin(session: QrSession): JSONObject {
        val params = buildQrPollPayload(session)
        val res = QuarkNativeBridge.callObject("auth.qrPoll", params)
        if (res.optNonNullString("state") == "ok") {
            refreshAuth(withProfileAndQuota = true)
            refreshSettings()
            syncTransfers(force = true)
        }
        return res
    }

    suspend fun cancelQrLogin(session: QrSession) {
        runCatching {
            val params = JSONObject().put("flowId", session.flowId)
            if (session.token.isNotBlank()) params.put("token", session.token)
            QuarkNativeBridge.callObject("auth.qrCancel", params)
        }
    }

    suspend fun logout() {
        QuarkNativeBridge.callAny("auth.logout")
        sessionGeneration = null
        _auth.value = AuthStatus(loggedIn = false)
        syncTransfers(force = true)
    }

    suspend fun refreshSettings(): JSONObject {
        val s = QuarkNativeBridge.callObject("settings.get")
        _settings.value = s
        return s
    }

    suspend fun updateSettings(patch: JSONObject): JSONObject {
        val saved = QuarkNativeBridge.callObject("settings.set", patch)
        _settings.value = saved
        return saved
    }

    suspend fun applyFeaturePreset(mode: String): JSONObject {
        val saved = QuarkNativeBridge.callObject("features.applyPreset", JSONObject().put("mode", mode))
        _settings.value = saved
        return saved
    }

    suspend fun listFiles(
        pdirFid: String,
        page: Int = 1,
        size: Int = 80,
        sort: String = "file_type:asc,file_name:asc",
    ): FilesPage {
        val params = JSONObject()
            .put("pdirFid", pdirFid)
            .put("page", page)
            .put("size", size)
            .put("sort", sort)
        val res = QuarkNativeBridge.callObject("fs.list", params)
        val rawItems = DriveFile.listFromJson(res.optJSONArray("list"))
        val items = deduplicateDriveFiles(rawItems)
        val reportedTotal = res.optInt("total", -1)
        val hasMore = if (res.has("hasMore") && !res.isNull("hasMore")) {
            res.optBoolean("hasMore", false)
        } else {
            reportedTotal >= 0 && ((page - 1) * size + rawItems.size) < reportedTotal
        }
        val total = reportedTotal.takeIf { it >= 0 }
            ?: ((page - 1) * size + rawItems.size + if (hasMore) 1 else 0)
        return FilesPage(items = items, total = total, hasMore = hasMore)
    }

    suspend fun searchFiles(query: String, page: Int = 1, size: Int = 80): FilesPage {
        val params = JSONObject()
            .put("keyword", query)
            .put("page", page)
            .put("size", size)
        val res = QuarkNativeBridge.callObject("fs.search", params)
        val rawItems = DriveFile.listFromJson(res.optJSONArray("list"))
        val items = deduplicateDriveFiles(rawItems)
        val reportedTotal = res.optInt("total", -1)
        val hasMore = if (res.has("hasMore") && !res.isNull("hasMore")) {
            res.optBoolean("hasMore", false)
        } else {
            reportedTotal >= 0 && ((page - 1) * size + rawItems.size) < reportedTotal
        }
        val total = reportedTotal.takeIf { it >= 0 }
            ?: ((page - 1) * size + rawItems.size + if (hasMore) 1 else 0)
        return FilesPage(items = items, total = total, hasMore = hasMore)
    }

    private fun withSessionGen(params: JSONObject, expectedGeneration: Long? = sessionGeneration): JSONObject {
        expectedGeneration?.let { params.put("_expectedSessionGeneration", it) }
        return params
    }

    suspend fun mkdir(pdirFid: String, name: String, expectedSessionGeneration: Long? = sessionGeneration): JSONObject =
        QuarkNativeBridge.callObject(
            "fs.mkdir",
            withSessionGen(JSONObject().put("pdirFid", pdirFid).put("name", name), expectedSessionGeneration),
        )

    suspend fun rename(fid: String, newName: String, expectedSessionGeneration: Long? = sessionGeneration): JSONObject =
        QuarkNativeBridge.callObject(
            "fs.rename",
            withSessionGen(JSONObject().put("fid", fid).put("name", newName), expectedSessionGeneration),
        )

    suspend fun move(fids: List<String>, toPdirFid: String, expectedSessionGeneration: Long? = sessionGeneration): JSONObject =
        QuarkNativeBridge.callObject(
            "fs.move",
            withSessionGen(JSONObject().put("fids", JSONArray(fids)).put("toFid", toPdirFid), expectedSessionGeneration),
        )

    suspend fun copy(fids: List<String>, toPdirFid: String, expectedSessionGeneration: Long? = sessionGeneration): JSONObject =
        QuarkNativeBridge.callObject(
            "fs.copy",
            withSessionGen(JSONObject().put("fids", JSONArray(fids)).put("toFid", toPdirFid), expectedSessionGeneration),
        )

    suspend fun deleteFiles(fids: List<String>, expectedSessionGeneration: Long? = sessionGeneration): JSONObject =
        QuarkNativeBridge.callObject(
            "fs.remove",
            withSessionGen(JSONObject().put("fids", JSONArray(fids)), expectedSessionGeneration),
        )

    suspend fun waitTask(
        taskIds: List<String>,
        timeoutMs: Long = 60_000L,
        intervalMs: Long = 800L,
        expectedSessionGeneration: Long? = sessionGeneration,
    ): JSONObject {
        require(taskIds.isNotEmpty()) { "缺少异步任务编号" }
        val params = withSessionGen(
            JSONObject()
                .put("taskIds", JSONArray(taskIds))
                .put("timeout", timeoutMs)
                .put("interval", intervalMs),
            expectedSessionGeneration,
        )
        return QuarkNativeBridge.callObject("fs.waitTask", params)
    }

    suspend fun fileInfo(fid: String): JSONObject =
        QuarkNativeBridge.callObject("fs.info", JSONObject().put("fid", fid))

    suspend fun folderStats(fid: String): JSONObject =
        QuarkNativeBridge.callObject("fs.dirDetail", JSONObject().put("fid", fid))

    suspend fun openPreview(file: DriveFile, quality: String? = null): PreviewSession {
        val params = JSONObject()
            .put("fid", file.fid)
            .put("name", file.name)
            .put("size", file.size)
        if (file.secret) params.put("secret", true)
        if (!quality.isNullOrBlank()) params.put("quality", quality)
        val res = QuarkNativeBridge.callObject("preview.open", params)
        return parsePreviewSession(file, quality, res)
    }

    suspend fun closePreview(ticket: String) {
        if (ticket.isBlank()) return
        runCatching {
            QuarkNativeBridge.callAny("preview.close", JSONObject().put("ticket", ticket))
        }
    }

    suspend fun syncTransfers(force: Boolean = false): List<TransferTask> = queueLock.withLock {
        val params = JSONObject()
        if (!force && lastTransferRevision >= 0L) {
            params.put("after", lastTransferRevision)
        }
        val res = QuarkNativeBridge.callObject("transfer.sync", params)
        val rev = res.optLong("revision", lastTransferRevision)
        // An unchanged revision has no tasks or summary.
        res.optJSONArray("tasks")?.let { rows ->
            _transfers.value = mergeTaskRows(_transfers.value, TransferTask.listFromJson(rows),
                res.optBoolean("full", force))
            res.optJSONObject("summary")?.let { _transferSummary.value = TransferSummary.fromJson(it) }
            lastTransferRevision = rev
        }
        _transfers.value
    }

    suspend fun enqueueDownload(
        files: List<DriveFile>,
        localDir: String? = null,
        relDirs: List<String>? = null,
        expectedSessionGeneration: Long? = sessionGeneration,
    ) {
        val dir = localDir ?: _appInfo.value.downloadDir
        val fastEnabled = _settings.value.optNonNullString("downloadChannel") == "fast"
        val params = buildDownloadPayload(
            files = files,
            localDir = dir,
            fastChannelEnabled = fastEnabled,
            expectedSessionGeneration = expectedSessionGeneration,
            relDirs = relDirs,
        )
        QuarkNativeBridge.callAny("transfer.download", params)
        syncTransfers(force = true)
    }

    suspend fun enqueueUpload(
        localPaths: List<String>,
        pdirFid: String,
        expectedSessionGeneration: Long? = sessionGeneration,
    ) {
        val params = withSessionGen(
            JSONObject()
                .put("localPaths", JSONArray(localPaths))
                .put("pdirFid", pdirFid),
            expectedSessionGeneration,
        )
        QuarkNativeBridge.callAny("transfer.upload", params)
    }

    suspend fun transferActionRaw(action: String, id: String? = null, ids: List<String>? = null): Any? {
        val params = JSONObject()
        if (!id.isNullOrBlank()) params.put("id", id)
        if (!ids.isNullOrEmpty()) params.put("ids", JSONArray(ids))
        return QuarkNativeBridge.callAny(action, params)
    }

    suspend fun transferAction(action: String, id: String? = null, ids: List<String>? = null): Any? {
        val res = transferActionRaw(action, id, ids)
        syncTransfers(force = true)
        return res
    }

    suspend fun saveShareTask(
        taskId: String,
        toPdirFid: String = "0",
        expectedSessionGeneration: Long? = sessionGeneration,
    ): JSONObject {
        val params = withSessionGen(
            JSONObject()
                .put("id", taskId)
                .put("toPdirFid", toPdirFid),
            expectedSessionGeneration,
        )
        val res = QuarkNativeBridge.callObject("transfer.saveShare", params)
        syncTransfers(force = true)
        return res
    }

    suspend fun parseShare(rawText: String): ShareParseResult {
        val res = QuarkNativeBridge.callObject("share.parse", JSONObject().put("text", rawText).put("url", rawText))
        return firstShare(res, rawText)
    }

    suspend fun inspectSharePage(
        pwdId: String,
        passcode: String = "",
        pdirFid: String = "0",
        stoken: String = "",
        page: Int = 1,
        size: Int = 200,
        expectedSessionGeneration: Long? = sessionGeneration,
    ): ShareInspectResult {
        val token = if (stoken.isBlank()) {
            QuarkNativeBridge.callObject(
                "share.token",
                withSessionGen(
                    JSONObject().put("pwdId", pwdId).put("passcode", passcode),
                    expectedSessionGeneration,
                ),
            )
        } else {
            null
        }
        val access = token?.getString("stoken") ?: stoken
        val params = withSessionGen(
            JSONObject()
                .put("pwdId", pwdId)
                .put("stoken", access)
                .put("pdirFid", pdirFid)
                .put("page", page.coerceAtLeast(1))
                .put("size", size.coerceIn(1, 200)),
            expectedSessionGeneration,
        )
        val detail = QuarkNativeBridge.callObject("share.detail", params)
        val itemsArr = detail.optJSONArray("items")
            ?: throw QuarkApiException("SERVER", "分享响应缺少文件列表，请刷新重试")
        val rawItems = DriveFile.listFromJson(itemsArr)
        val items = deduplicateDriveFiles(rawItems)
        val hasMore = detail.optBoolean("hasMore", false)
        val reportedTotal = detail.optInt("total", -1)
        val total = if (reportedTotal >= 0) reportedTotal else rawItems.size
        val title = token?.optNonNullString("title").orEmpty().ifBlank {
            detail.optJSONObject("share")?.optNonNullString("title").orEmpty().ifBlank { "夸克网盘分享" }
        }
        return ShareInspectResult(
            pwdId = pwdId,
            stoken = access,
            title = title,
            pdirFid = pdirFid,
            files = items,
            total = total,
            page = page.coerceAtLeast(1),
            hasMore = hasMore,
        )
    }

    suspend fun inspectShare(
        pwdId: String,
        passcode: String = "",
        pdirFid: String = "0",
        stoken: String = "",
    ): ShareInspectResult = inspectSharePage(
        pwdId = pwdId,
        passcode = passcode,
        pdirFid = pdirFid,
        stoken = stoken,
        page = 1,
        size = 200,
        expectedSessionGeneration = sessionGeneration,
    )

    suspend fun saveShareFiles(
        pwdId: String,
        stoken: String,
        files: List<DriveFile>,
        toPdirFid: String,
        expectedSessionGeneration: Long? = sessionGeneration,
    ): JSONObject {
        val params = withSessionGen(
            JSONObject()
                .put("pwdId", pwdId)
                .put("stoken", stoken)
                .put("fidList", JSONArray(files.map { it.fid }))
                .put("fidTokenList", JSONArray(files.map { it.shareFidToken }))
                .put("pdirFid", files.firstOrNull()?.pdirFid ?: "0")
                .put("toPdirFid", toPdirFid),
            expectedSessionGeneration,
        )
        return QuarkNativeBridge.callObject("share.save", params)
    }

    suspend fun directDownloadShareFiles(
        pwdId: String,
        stoken: String,
        files: List<DriveFile>,
        localDir: String? = null,
        expectedSessionGeneration: Long? = sessionGeneration,
    ) {
        val params = withSessionGen(
            sharedDownload(files, pwdId, stoken, localDir ?: _appInfo.value.downloadDir),
            expectedSessionGeneration,
        )
        QuarkNativeBridge.callAny("transfer.download", params)
        syncTransfers(force = true)
    }

    suspend fun createShareLink(
        fids: List<String>,
        title: String,
        expiredType: Int = 1,
        passcode: String = "",
        expectedSessionGeneration: Long? = sessionGeneration,
    ): JSONObject {
        val params = withSessionGen(
            JSONObject()
                .put("fids", JSONArray(fids))
                .put("title", title)
                .put("expiredType", expiredType),
            expectedSessionGeneration,
        )
        if (passcode.isNotBlank()) params.put("passcode", passcode)
        require(fids.size in 1..500) { "每次可分享 1 到 500 项" }
        return QuarkNativeBridge.callObject("fs.library", params.put("action", "shareCreate")).getJSONObject("share")
    }

    suspend fun listMySharesPage(page: Int = 1): MySharesPage {
        val safePage = page.coerceAtLeast(1)
        val res = QuarkNativeBridge.callObject(
            "fs.library",
            withSessionGen(JSONObject().put("action", "shares").put("page", safePage)),
        )
        val arr = res.optJSONArray("list")
        val items = if (arr == null) {
            emptyList()
        } else {
            List(arr.length()) { i ->
                val o = arr.getJSONObject(i)
                MyShareRecord(
                    shareId = o.optNonNullString("shareId").ifBlank { o.optNonNullString("share_id") },
                    pwdId = o.optNonNullString("pwdId").ifBlank { o.optNonNullString("pwd_id") },
                    title = o.optNonNullString("name").ifBlank { "未命名分享" },
                    shareUrl = o.optNonNullString("url"),
                    passcode = o.optNonNullString("passcode"),
                    expiredAt = o.optLong("expires", 0L),
                    clickCount = o.optInt("visits", 0),
                    saveCount = o.optInt("savePv", o.optInt("save_pv", 0)),
                    status = o.optInt("status", 1),
                )
            }
        }
        val hasMore = res.optBoolean("hasMore", false)
        val reportedTotal = res.optInt("total", -1)
        val total = if (reportedTotal >= 0) reportedTotal else items.size
        return MySharesPage(items = items, page = safePage, total = total, hasMore = hasMore)
    }

    suspend fun listMyShares(): List<MyShareRecord> = listMySharesPage(1).items

    suspend fun listRecyclePage(page: Int = 1, size: Int = 100): RecyclePage {
        val safePage = page.coerceAtLeast(1)
        val safeSize = size.coerceIn(1, 200)
        val res = QuarkNativeBridge.callObject(
            "recycle.list",
            JSONObject().put("page", safePage).put("size", safeSize),
        )
        val arr = res.optJSONArray("list")
        val items = if (arr == null) {
            emptyList()
        } else {
            List(arr.length()) { i ->
                val o = arr.getJSONObject(i)
                RecycleItem(
                    recordId = o.optNonNullString("recordId").ifBlank { o.optNonNullString("record_id") },
                    fid = o.optNonNullString("fid"),
                    name = o.optNonNullString("name").ifBlank { o.optNonNullString("file_name", "(未命名)") },
                    isDir = o.optBoolean("dir", false),
                    size = o.optLong("size", 0L),
                    deletedAt = o.optLong("deletedAt", o.optLong("deleted_at", 0L)),
                )
            }
        }
        val hasMore = res.optBoolean("hasMore", false)
        val reportedTotal = res.optInt("total", -1)
        val total = if (reportedTotal >= 0) reportedTotal else items.size
        return RecyclePage(items = items, page = safePage, total = total, hasMore = hasMore)
    }

    suspend fun listRecycle(): List<RecycleItem> = listRecyclePage(1, 100).items

    suspend fun restoreRecycle(recordIds: List<String>, expectedSessionGeneration: Long? = sessionGeneration): JSONObject {
        require(recordIds.isNotEmpty() && recordIds.none { it.isBlank() })
        return QuarkNativeBridge.callObject(
            "recycle.recover",
            withSessionGen(JSONObject().put("recordIds", JSONArray(recordIds)), expectedSessionGeneration),
        )
    }

    suspend fun clearRecycle(expectedSessionGeneration: Long? = sessionGeneration): JSONObject =
        QuarkNativeBridge.callObject(
            "recycle.remove",
            withSessionGen(JSONObject().put("clearAll", true), expectedSessionGeneration),
        )

    suspend fun storageBreakdown(): List<StorageCategoryItem> {
        val res = QuarkNativeBridge.callObject("fs.storageDetail", JSONObject())
        val arr = res.optJSONArray("items") ?: res.optJSONArray("categories") ?: res.optJSONArray("list") ?: return emptyList()
        return List(arr.length()) { i ->
            val o = arr.getJSONObject(i)
            StorageCategoryItem(
                key = o.optNonNullString("key").ifBlank { o.optNonNullString("type", "$i") },
                label = o.optNonNullString("label").ifBlank { o.optNonNullString("name", "其他") },
                size = o.optLong("size", 0L),
                count = o.optInt("count", 0),
            )
        }
    }

    suspend fun listArchive(fid: String, pwd: String = "", path: String = "/"): List<ArchiveEntry> {
        val params = withSessionGen(
            JSONObject()
                .put("fid", fid)
                .put("pathNo", path.toLongOrNull() ?: 0L)
                .put("size", 200),
        )
        if (pwd.isNotEmpty()) params.put("pwd", pwd)
        val entries = mutableListOf<ArchiveEntry>()
        val seenKeys = LinkedHashSet<String>()
        var page = 1
        var retries = 0
        while (true) {
            check(page <= 100) { "该压缩包目录超过 100 页，请下载后查看" }
            val res = QuarkNativeBridge.callObject("archive.preview", params.put("page", page))
            if (!res.optBoolean("finish")) {
                check(++retries <= 15) { "云端正在准备预览，请稍后重试" }
                delay(res.optLong("tqGap", 500L).coerceIn(300L, 3000L))
                continue
            }
            val batch = res.getJSONArray("list")
            val added = mergeArchiveBatch(seenKeys, entries, batch)
            if (!res.optBoolean("hasMore")) break
            check(added > 0) { "压缩包分页重复且无新增条目，请重试" }
            page++
        }
        return entries
    }

    suspend fun extractArchive(
        fid: String,
        toPdirFid: String,
        pwd: String = "",
        currPathNo: Long = 0L,
        pathNos: List<Long> = emptyList(),
        expectedSessionGeneration: Long? = sessionGeneration,
    ): JSONObject {
        val params = withSessionGen(
            JSONObject().put("fid", fid).put("toFid", toPdirFid),
            expectedSessionGeneration,
        )
        if (pwd.isNotEmpty()) params.put("pwd", pwd)
        if (pathNos.isNotEmpty()) {
            params.put("currPathNo", currPathNo.coerceAtLeast(0L))
            params.put("onlySelected", true)
            params.put("pathNos", JSONArray(pathNos))
        }
        return QuarkNativeBridge.callObject("archive.unarchive", params)
    }

    suspend fun queryArchiveTask(
        taskId: String,
        expectedSessionGeneration: Long? = sessionGeneration,
    ): JSONObject = QuarkNativeBridge.callObject(
        "archive.queryTask",
        withSessionGen(JSONObject().put("taskId", taskId), expectedSessionGeneration),
    )

    suspend fun diagnosticsLogs(): List<DiagLogEntry> {
        val res = QuarkNativeBridge.callObject("hub.logPreview")
        val arr = res.optJSONArray("logs") ?: return emptyList()
        return List(arr.length()) { i ->
            val o = arr.getJSONObject(i)
            DiagLogEntry(
                ts = o.optLong("ts", 0L),
                level = o.optNonNullString("level", "info"),
                category = o.optNonNullString("category"),
                code = o.optNonNullString("code"),
                msg = o.optNonNullString("msg"),
            )
        }
    }

    // ---- Hub: Config, Announcements, Updates & Feedback ----

    suspend fun hubConfig(): HubConfigInfo {
        val fallbackChannel = _settings.value.optNonNullString("updateChannel")
            .ifBlank { if (_appInfo.value.version.contains("beta", ignoreCase = true)) "beta" else "stable" }
        return HubConfigInfo.fromJson(QuarkNativeBridge.callObject("hub.config"), fallbackChannel)
    }

    suspend fun hubSetOptIn(optIn: Boolean, includeTelemetry: Boolean): HubConfigInfo {
        val fallbackChannel = _settings.value.optNonNullString("updateChannel")
            .ifBlank { if (_appInfo.value.version.contains("beta", ignoreCase = true)) "beta" else "stable" }
        return HubConfigInfo.fromJson(
            QuarkNativeBridge.callObject(
                "hub.setOptIn",
                JSONObject().put("optIn", optIn).put("includeTelemetry", includeTelemetry),
            ),
            fallbackChannel,
        )
    }

    suspend fun hubCheckUpdate(background: Boolean = false): HubUpdateCheck =
        HubUpdateCheck.fromHubJson(
            QuarkNativeBridge.callObject("hub.checkUpdate", JSONObject().put("background", background)),
            _appInfo.value.version,
        )

    suspend fun hubDownloadUpdate(assetKey: String?, localDir: String): JSONObject {
        val params = JSONObject().put("localDir", localDir)
        if (!assetKey.isNullOrBlank()) params.put("assetKey", assetKey)
        return QuarkNativeBridge.callObject("hub.downloadUpdate", params)
    }

    suspend fun hubUpdateProgress(): JSONObject =
        QuarkNativeBridge.callObject("hub.updateProgress")

    suspend fun listFeedback(limit: Int = 20): List<FeedbackItem> {
        val res = QuarkNativeBridge.callObject("hub.listFeedback", JSONObject().put("limit", limit))
        return FeedbackItem.listFromJson(res.optJSONArray("items"))
    }

    suspend fun submitFeedback(
        category: String,
        message: String,
        contact: String,
        includeLogs: Boolean,
    ): JSONObject {
        val (mappedCategory, mappedMessage) = FeedbackCategoryMapper.toHubSubmission(category, message)
        return QuarkNativeBridge.callObject(
            "hub.submitFeedback",
            JSONObject()
                .put("category", mappedCategory)
                .put("message", mappedMessage)
                .put("contact", contact)
                .put("includeLogs", includeLogs),
        )
    }

    suspend fun replyFeedback(feedbackId: String, message: String): JSONObject =
        QuarkNativeBridge.callObject(
            "hub.replyFeedback",
            JSONObject().put("feedbackId", feedbackId).put("message", message),
        )

    // ---- AI Assistant (quark-agent) ----

    suspend fun chatStatus(): ChatConfigStatus =
        ChatConfigStatus.fromJson(QuarkNativeBridge.callObject("chat.status"))

    suspend fun chatSaveConfig(baseUrl: String, apiKey: String, model: String): ChatConfigStatus {
        val params = JSONObject()
            .put("baseUrl", baseUrl.trim())
            .put("model", model.trim())
        if (apiKey.isNotBlank()) params.put("apiKey", apiKey.trim())
        return ChatConfigStatus.fromJson(QuarkNativeBridge.callObject("chat.saveConfig", params))
    }

    suspend fun chatClearConfig(): ChatConfigStatus =
        ChatConfigStatus.fromJson(QuarkNativeBridge.callObject("chat.clearConfig"))

    suspend fun chatTestConnection(baseUrl: String, apiKey: String, model: String): JSONObject {
        val params = JSONObject()
            .put("baseUrl", baseUrl.trim())
            .put("model", model.trim())
        if (apiKey.isNotBlank()) params.put("apiKey", apiKey.trim())
        return QuarkNativeBridge.callObject("chat.test", params)
    }

    suspend fun chatHistory(limit: Int = 60): List<ChatHistoryEntry> {
        val res = QuarkNativeBridge.callAny("chat.history", JSONObject().put("limit", limit))
        val arr = when (res) {
            is JSONArray -> res
            is JSONObject -> res.optJSONArray("items") ?: res.optJSONArray("messages")
            else -> null
        }
        return ChatHistoryEntry.listFromJson(arr)
    }

    suspend fun chatSend(text: String): JSONObject =
        QuarkNativeBridge.callObject("chat.send", JSONObject().put("text", text))

    suspend fun chatClear() {
        QuarkNativeBridge.callAny("chat.clear")
    }

    suspend fun chatCancel() {
        QuarkNativeBridge.callAny("chat.cancel")
    }

    // ---- Download Accel Coupon ----

    suspend fun checkCoupon(): CouponInfo =
        CouponInfo.fromJson(QuarkNativeBridge.callObject("coupon.check"))

    suspend fun consumeCoupon(productId: String = "", durationSec: Long = 30L, taskId: String = ""): JSONObject {
        val params = withSessionGen(JSONObject())
        if (productId.isNotBlank()) params.put("productId", productId)
        if (durationSec > 0L) params.put("durationSec", durationSec)
        if (taskId.isNotBlank()) params.put("taskId", taskId)
        return QuarkNativeBridge.callObject("coupon.consume", params)
    }

    companion object {
        internal fun buildDownloadPayload(
            files: List<DriveFile>,
            localDir: String,
            fastChannelEnabled: Boolean,
            expectedSessionGeneration: Long?,
            relDirs: List<String>? = null,
        ): JSONObject {
            val fids = JSONArray()
            val names = JSONArray()
            val sizes = JSONArray()
            val sizeKnowns = JSONArray()
            for (f in files) {
                fids.put(f.fid)
                names.put(f.name)
                sizes.put(f.size)
                sizeKnowns.put(f.sizeKnown)
            }
            val params = JSONObject()
                .put("fids", fids)
                .put("names", names)
                .put("sizes", sizes)
                .put("sizeKnowns", sizeKnowns)
            if (relDirs != null && relDirs.size == files.size && relDirs.any { it.isNotBlank() }) {
                params.put("relDirs", JSONArray(relDirs))
            }
            if (localDir.isNotBlank()) params.put("localDir", localDir)
            if (fastChannelEnabled) params.put("sendToSelf", true)
            expectedSessionGeneration?.let { params.put("_expectedSessionGeneration", it) }
            return params
        }

        internal fun buildQrPollPayload(session: QrSession): JSONObject {
            val params = JSONObject()
                .put("token", session.token)
                .put("flowId", session.flowId)
            if (session.requestId.isNotBlank()) params.put("requestId", session.requestId)
            return params
        }
    }
}

