package cn.quarkdrive.lite.data

import cn.quarkdrive.lite.bridge.QuarkNativeBridge
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock
import kotlinx.coroutines.delay
import org.json.JSONArray
import org.json.JSONObject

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
    return ShareParseResult(entry.getString("pwdId"), entry.optString("passcode"), input)
}

internal fun sharedDownload(files: List<DriveFile>, pwdId: String, stoken: String, destination: String): JSONObject {
    require(files.isNotEmpty() && files.none { it.isDir }) { "请进入文件夹选择要下载的文件，或将文件夹转存到网盘" }
    require(files.all { it.shareFidToken.isNotBlank() }) { "请刷新分享列表后重试" }
    return JSONObject().put("fids", JSONArray(files.map { it.fid }))
        .put("names", JSONArray(files.map { it.name })).put("sizes", JSONArray(files.map { it.size }))
        .put("fidTokens", JSONArray(files.map { it.shareFidToken }))
        .put("share", JSONObject().put("pwdId", pwdId).put("stoken", stoken))
        .put("localDir", destination)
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
            runCatching {
                val info = QuarkNativeBridge.callObject("auth.getUserInfo", JSONObject().put("background", true))
                val quota = QuarkNativeBridge.callObject("auth.quota", JSONObject().put("background", true))
                val merged = JSONObject(statusObj.toString())
                if (info.has("nickname")) merged.put("nickname", info.optString("nickname"))
                if (info.has("avatar")) merged.put("avatar", info.optString("avatar"))
                if (info.has("memberTier")) merged.put("memberTier", info.optString("memberTier"))
                if (info.has("memberLabel")) merged.put("memberLabel", info.optString("memberLabel"))
                merged.put("quota", quota)
                status = AuthStatus.fromJson(merged)
            }
        }
        _auth.value = status
        return status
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
        val flowId = res.optLong("flowId", res.optString("flowId").toLongOrNull() ?: 0L)
        return QrSession(
            flowId = flowId,
            token = res.optString("token", ""),
            requestId = res.optString("requestId", ""),
            qrSvg = res.optString("qrSvg"),
            qrUrl = res.optString("qrUrl", res.optString("url", "")),
        )
    }

    suspend fun pollQrLogin(session: QrSession): JSONObject {
        val params = buildQrPollPayload(session)
        val res = QuarkNativeBridge.callObject("auth.qrPoll", params)
        if (res.optString("state") == "ok") {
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
    ): Pair<List<DriveFile>, Int> {
        val params = JSONObject()
            .put("pdirFid", pdirFid)
            .put("page", page)
            .put("size", size)
            .put("sort", sort)
        val res = QuarkNativeBridge.callObject("fs.list", params)
        val items = DriveFile.listFromJson(res.optJSONArray("list"))
        val total = res.optInt("total", -1).takeIf { it >= 0 }
            ?: ((page - 1) * size + items.size + if (res.optBoolean("hasMore")) 1 else 0)
        return items to total
    }

    suspend fun searchFiles(query: String, page: Int = 1, size: Int = 80): Pair<List<DriveFile>, Int> {
        val params = JSONObject()
            .put("keyword", query)
            .put("page", page)
            .put("size", size)
        val res = QuarkNativeBridge.callObject("fs.search", params)
        val items = DriveFile.listFromJson(res.optJSONArray("list"))
        val total = res.optInt("total", -1).takeIf { it >= 0 }
            ?: ((page - 1) * size + items.size + if (res.optBoolean("hasMore")) 1 else 0)
        return items to total
    }

    private fun withSessionGen(params: JSONObject): JSONObject {
        sessionGeneration?.let { params.put("_expectedSessionGeneration", it) }
        return params
    }

    suspend fun mkdir(pdirFid: String, name: String): JSONObject =
        QuarkNativeBridge.callObject("fs.mkdir", withSessionGen(JSONObject().put("pdirFid", pdirFid).put("name", name)))

    suspend fun rename(fid: String, newName: String): JSONObject =
        QuarkNativeBridge.callObject("fs.rename", withSessionGen(JSONObject().put("fid", fid).put("name", newName)))

    suspend fun move(fids: List<String>, toPdirFid: String): JSONObject =
        QuarkNativeBridge.callObject(
            "fs.move",
            withSessionGen(JSONObject().put("fids", JSONArray(fids)).put("toFid", toPdirFid)),
        )

    suspend fun copy(fids: List<String>, toPdirFid: String): JSONObject =
        QuarkNativeBridge.callObject(
            "fs.copy",
            withSessionGen(JSONObject().put("fids", JSONArray(fids)).put("toFid", toPdirFid)),
        )

    suspend fun deleteFiles(fids: List<String>): JSONObject =
        QuarkNativeBridge.callObject("fs.remove", withSessionGen(JSONObject().put("fids", JSONArray(fids))))

    suspend fun fileInfo(fid: String): JSONObject =
        QuarkNativeBridge.callObject("fs.info", JSONObject().put("fid", fid))

    suspend fun folderStats(fid: String): JSONObject =
        QuarkNativeBridge.callObject("fs.dirDetail", JSONObject().put("fid", fid))

    suspend fun openPreview(file: DriveFile, quality: String? = null): PreviewSession {
        val params = JSONObject()
            .put("fid", file.fid)
            .put("name", file.name)
            .put("size", file.size)
        if (!quality.isNullOrBlank()) params.put("quality", quality)
        val res = QuarkNativeBridge.callObject("preview.open", params)
        val mime = res.optString("mime", "")
        val hls = res.optBoolean("hls", false)
        val pages = res.optInt("pages", 0)
        val qualitiesArr = res.optJSONArray("qualities")
        val qualities = if (qualitiesArr != null) {
            List(qualitiesArr.length()) { idx ->
                val q = qualitiesArr.getJSONObject(idx)
                VideoQuality(
                    resolution = q.optString("resolution", q.optString("id", "")),
                    label = q.optString("label", q.optString("name", q.optString("resolution", ""))),
                    locked = q.optBoolean("locked", false),
                )
            }
        } else emptyList()

        val kind = when {
            pages > 0 || mime == "application/x-quark-pages" -> "document"
            res.has("text") -> "text"
            mime.startsWith("image/") -> "image"
            mime.startsWith("audio/") -> "audio"
            else -> "video"
        }

        return PreviewSession(
            fid = file.fid,
            name = file.name,
            kind = kind,
            ticket = res.optString("ticket", ""),
            mime = mime,
            mediaUrl = res.optString("mediaUrl", ""),
            mediaBaseUrl = res.optString("mediaBaseUrl", ""),
            hls = hls,
            size = res.optLong("size", file.size),
            pageCount = pages,
            textContent = res.optString("text", ""),
            textTruncated = res.optBoolean("truncated", false),
            qualities = qualities,
            activeQuality = res.optString("quality", quality.orEmpty()),
        )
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

    suspend fun enqueueDownload(files: List<DriveFile>, localDir: String? = null) {
        val dir = localDir ?: _appInfo.value.downloadDir
        val fastEnabled = _settings.value.optString("downloadChannel") == "fast"
        val params = buildDownloadPayload(
            files = files,
            localDir = dir,
            fastChannelEnabled = fastEnabled,
            expectedSessionGeneration = sessionGeneration,
        )
        QuarkNativeBridge.callAny("transfer.download", params)
        syncTransfers(force = true)
    }

    suspend fun enqueueUpload(localPaths: List<String>, pdirFid: String) {
        val params = withSessionGen(
            JSONObject()
                .put("localPaths", JSONArray(localPaths))
                .put("pdirFid", pdirFid),
        )
        QuarkNativeBridge.callAny("transfer.upload", params)
        syncTransfers(force = true)
    }

    suspend fun transferAction(action: String, id: String? = null, ids: List<String>? = null) {
        val params = JSONObject()
        if (!id.isNullOrBlank()) params.put("id", id)
        if (!ids.isNullOrEmpty()) params.put("ids", JSONArray(ids))
        QuarkNativeBridge.callAny(action, params)
        syncTransfers(force = true)
    }

    suspend fun parseShare(rawText: String): ShareParseResult {
        val res = QuarkNativeBridge.callObject("share.parse", JSONObject().put("text", rawText).put("url", rawText))
        return firstShare(res, rawText)
    }

    suspend fun inspectShare(
        pwdId: String,
        passcode: String = "",
        pdirFid: String = "0",
        stoken: String = "",
    ): ShareInspectResult {
        val generation = sessionGeneration
        val token = if (stoken.isBlank()) QuarkNativeBridge.callObject("share.token", JSONObject()
            .put("pwdId", pwdId).put("passcode", passcode).put("_expectedSessionGeneration", generation)) else null
        val access = token?.getString("stoken") ?: stoken
        val params = JSONObject().put("pwdId", pwdId).put("stoken", access).put("pdirFid", pdirFid)
            .put("size", 200).put("_expectedSessionGeneration", generation)
        var page = 0
        val files = linkedMapOf<String, DriveFile>()
        var detail: JSONObject
        do {
            check(page < 100) { "目录超过 100 页，请分批转存" }
            detail = QuarkNativeBridge.callObject("share.detail", params.put("page", ++page))
            val before = files.size
            DriveFile.listFromJson(detail.getJSONArray("items")).forEach { files[it.fid] = it }
            check(files.size > before || !detail.optBoolean("hasMore")) { "分享分页未更新，请重试" }
        } while (detail.optBoolean("hasMore"))
        return ShareInspectResult(
            pwdId = pwdId, stoken = access,
            title = token?.optString("title").orEmpty().ifBlank {
                detail.optJSONObject("share")?.optString("title").orEmpty().ifBlank { "夸克网盘分享" }
            },
            pdirFid = pdirFid, files = files.values.toList(), total = files.size,
        )
    }

    suspend fun saveShareFiles(
        pwdId: String,
        stoken: String,
        files: List<DriveFile>,
        toPdirFid: String,
    ): JSONObject {
        val params = JSONObject()
            .put("pwdId", pwdId)
            .put("stoken", stoken)
            .put("fidList", JSONArray(files.map { it.fid }))
            .put("fidTokenList", JSONArray(files.map { it.shareFidToken }))
            .put("pdirFid", files.firstOrNull()?.pdirFid ?: "0")
            .put("_expectedSessionGeneration", sessionGeneration)
            .put("toPdirFid", toPdirFid)
        return QuarkNativeBridge.callObject("share.save", params)
    }

    suspend fun directDownloadShareFiles(
        pwdId: String,
        stoken: String,
        files: List<DriveFile>,
        localDir: String? = null,
    ) {
        val params = sharedDownload(files, pwdId, stoken, localDir ?: _appInfo.value.downloadDir)
            .put("_expectedSessionGeneration", sessionGeneration)
        QuarkNativeBridge.callAny("transfer.download", params)
        syncTransfers(force = true)
    }

    suspend fun createShareLink(
        fids: List<String>,
        title: String,
        expiredType: Int = 1,
        passcode: String = "",
    ): JSONObject {
        val params = JSONObject()
            .put("fids", JSONArray(fids))
            .put("title", title)
            .put("expiredType", expiredType)
        if (passcode.isNotBlank()) params.put("passcode", passcode)
        require(fids.size in 1..500) { "每次可分享 1 到 500 项" }
        return QuarkNativeBridge.callObject("fs.library", params.put("action", "shareCreate")).getJSONObject("share")
    }

    suspend fun listMyShares(): List<MyShareRecord> {
        val res = QuarkNativeBridge.callObject("fs.library", JSONObject().put("action", "shares"))
        val arr = res.optJSONArray("list") ?: return emptyList()
        return List(arr.length()) { i ->
            val o = arr.getJSONObject(i)
            MyShareRecord(
                shareId = o.optString("shareId", o.optString("share_id", "")),
                pwdId = o.optString("pwdId", o.optString("pwd_id", "")),
                title = o.optString("name").ifBlank { "未命名分享" },
                shareUrl = if (o.isNull("url")) "" else o.optString("url"),
                passcode = o.optString("passcode", ""),
                expiredAt = o.optLong("expires", 0L),
                clickCount = o.optInt("visits", 0),
                saveCount = o.optInt("savePv", o.optInt("save_pv", 0)),
                status = o.optInt("status", 1),
            )
        }
    }

    suspend fun listRecycle(): List<RecycleItem> {
        val res = QuarkNativeBridge.callObject("recycle.list", JSONObject().put("page", 1).put("size", 100))
        val arr = res.optJSONArray("list") ?: return emptyList()
        return List(arr.length()) { i ->
            val o = arr.getJSONObject(i)
            RecycleItem(
                recordId = o.optString("recordId", o.optString("record_id", "")),
                fid = o.optString("fid", ""),
                name = o.optString("name", o.optString("file_name", "(未命名)")),
                isDir = o.optBoolean("dir", false),
                size = o.optLong("size", 0L),
                deletedAt = o.optLong("deletedAt", o.optLong("deleted_at", 0L)),
            )
        }
    }

    suspend fun restoreRecycle(recordIds: List<String>) {
        require(recordIds.isNotEmpty() && recordIds.none { it.isBlank() })
        QuarkNativeBridge.callAny("recycle.recover", JSONObject().put("recordIds", JSONArray(recordIds))
            .put("_expectedSessionGeneration", sessionGeneration))
    }

    suspend fun clearRecycle() {
        QuarkNativeBridge.callAny("recycle.remove", JSONObject().put("clearAll", true)
            .put("_expectedSessionGeneration", sessionGeneration))
    }

    suspend fun storageBreakdown(): List<StorageCategoryItem> {
        val res = QuarkNativeBridge.callObject("fs.storageDetail", JSONObject())
        val arr = res.optJSONArray("items") ?: res.optJSONArray("categories") ?: res.optJSONArray("list") ?: return emptyList()
        return List(arr.length()) { i ->
            val o = arr.getJSONObject(i)
            StorageCategoryItem(
                key = o.optString("key", o.optString("type", "$i")),
                label = o.optString("label", o.optString("name", "其他")),
                size = o.optLong("size", 0L),
                count = o.optInt("count", 0),
            )
        }
    }

    suspend fun listArchive(fid: String, pwd: String = "", path: String = "/"): List<ArchiveEntry> {
        val params = JSONObject().put("fid", fid).put("pathNo", path.toLongOrNull() ?: 0L)
            .put("size", 200).put("_expectedSessionGeneration", sessionGeneration)
        if (pwd.isNotBlank()) params.put("pwd", pwd)
        val arr = JSONArray()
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
            for (index in 0 until batch.length()) arr.put(batch.getJSONObject(index))
            if (!res.optBoolean("hasMore")) break
            check(batch.length() > 0) { "未能读取完整目录" }
            page++
        }
        return List(arr.length()) { i ->
            val o = arr.getJSONObject(i)
            ArchiveEntry(
                path = o.optLong("pathNo").toString(),
                name = o.optString("name", ""),
                isDir = o.optBoolean("dir", o.optBoolean("isDir", false)),
                size = o.optLong("size", 0L),
            )
        }
    }

    suspend fun extractArchive(fid: String, toPdirFid: String, pwd: String = ""): JSONObject {
        val params = withSessionGen(JSONObject().put("fid", fid).put("toFid", toPdirFid))
        if (pwd.isNotBlank()) params.put("pwd", pwd)
        return QuarkNativeBridge.callObject("archive.unarchive", params)
    }

    suspend fun diagnosticsLogs(): List<DiagLogEntry> {
        val res = QuarkNativeBridge.callObject("hub.logPreview")
        val arr = res.optJSONArray("logs") ?: return emptyList()
        return List(arr.length()) { i ->
            val o = arr.getJSONObject(i)
            DiagLogEntry(
                ts = o.optLong("ts", 0L),
                level = o.optString("level", "info"),
                category = o.optString("category", ""),
                code = o.optString("code", ""),
                msg = o.optString("msg", ""),
            )
        }
    }

    // ---- Hub: Config, Announcements, Updates & Feedback ----

    suspend fun hubConfig(): HubConfigInfo =
        HubConfigInfo.fromJson(QuarkNativeBridge.callObject("hub.config"))

    suspend fun hubSetOptIn(optIn: Boolean, includeTelemetry: Boolean): HubConfigInfo =
        HubConfigInfo.fromJson(
            QuarkNativeBridge.callObject(
                "hub.setOptIn",
                JSONObject().put("optIn", optIn).put("includeTelemetry", includeTelemetry),
            ),
        )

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
    ): JSONObject = QuarkNativeBridge.callObject(
        "hub.submitFeedback",
        JSONObject()
            .put("category", category)
            .put("message", message)
            .put("contact", contact)
            .put("includeLogs", includeLogs),
    )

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
        ): JSONObject {
            val fids = JSONArray()
            val names = JSONArray()
            val sizes = JSONArray()
            val sizeKnowns = JSONArray()
            for (f in files) {
                fids.put(f.fid)
                names.put(f.name)
                sizes.put(f.size)
                sizeKnowns.put(f.size > 0L)
            }
            val params = JSONObject()
                .put("fids", fids)
                .put("names", names)
                .put("sizes", sizes)
                .put("sizeKnowns", sizeKnowns)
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

