package cn.quarkdrive.lite.data

import org.json.JSONArray
import org.json.JSONObject
import java.util.Locale

data class AppInfo(
    val version: String = "1.5.1",
    val runtime: String = "Android + Kotlin Compose + Rust",
    val platform: String = "android",
    val arch: String = "aarch64",
    val engineKind: String = "public-stub",
    val mediaProxyPort: Int = 0,
    val mediaProxyBaseUrl: String = "",
    val profileDir: String = "",
    val downloadDir: String = "",
    val stagingDir: String = "",
) {
    val isProprietaryEngine: Boolean get() = engineKind != "public-stub"

    companion object {
        fun fromJson(o: JSONObject) = AppInfo(
            version = o.optString("version", "1.5.1"),
            runtime = o.optString("runtime", "Android + Kotlin Compose + Rust"),
            platform = o.optString("platform", "android"),
            arch = o.optString("arch", "aarch64"),
            engineKind = o.optString("engineKind", "public-stub"),
            mediaProxyPort = o.optInt("mediaProxyPort", 0),
            mediaProxyBaseUrl = o.optString("mediaProxyBaseUrl", ""),
            profileDir = o.optString("profileDir", ""),
            downloadDir = o.optString("downloadDir", ""),
            stagingDir = o.optString("stagingDir", ""),
        )
    }
}

data class AuthStatus(
    val loggedIn: Boolean = false,
    val nickname: String = "",
    val avatar: String = "",
    val memberTier: String = "NORMAL",
    val memberLabel: String = "",
    val totalCapacity: Long = 0L,
    val usedCapacity: Long = 0L,
    val fastCapable: Boolean = false,
) {
    val usageRatio: Float
        get() = if (totalCapacity > 0L) (usedCapacity.toDouble() / totalCapacity.toDouble()).toFloat().coerceIn(0f, 1f) else 0f

    companion object {
        fun fromJson(o: JSONObject): AuthStatus {
            val user = o.optJSONObject("user") ?: o.optJSONObject("profile") ?: JSONObject()
            val quota = o.optJSONObject("quota") ?: JSONObject()
            val tier = o.optString("memberTier").ifBlank { user.optString("memberTier", "NORMAL") }
            val label = o.optString("memberLabel").ifBlank {
                when (tier.uppercase(Locale.ROOT)) {
                    "88VIP" -> "88VIP"
                    "EXP_SVIP" -> "体验 SVIP"
                    "SVIP", "SUPER_VIP" -> "SVIP"
                    "VIP" -> "VIP"
                    else -> "普通会员"
                }
            }
            return AuthStatus(
                loggedIn = o.optBoolean("loggedIn", false),
                nickname = o.optString("nickname").ifBlank { user.optString("nickname", "") },
                avatar = o.optString("avatar").ifBlank { user.optString("avatarUri", "") },
                memberTier = tier,
                memberLabel = label,
                totalCapacity = quota.optLong("total", o.optLong("totalCapacity", 0L)),
                usedCapacity = quota.optLong("used", o.optLong("usedCapacity", 0L)),
                fastCapable = o.optBoolean("fastCapable", o.optBoolean("hasFastCookie", false)),
            )
        }
    }
}

data class DriveFile(
    val fid: String,
    val pdirFid: String,
    val name: String,
    val isDir: Boolean,
    val size: Long,
    val updatedAt: Long,
    val createdAt: Long,
    val category: Int,
    val mimeType: String,
    val thumbnail: String,
    val shareFidToken: String = "",
) {
    val ext: String
        get() = if (isDir) "" else name.substringAfterLast('.', "").lowercase(Locale.ROOT)

    val isVideo: Boolean get() = !isDir && ext in VIDEO_EXTS
    val isAudio: Boolean get() = !isDir && ext in AUDIO_EXTS
    val isImage: Boolean get() = !isDir && ext in IMAGE_EXTS
    val isDocument: Boolean get() = !isDir && ext in DOC_EXTS
    val isText: Boolean get() = !isDir && ext in TEXT_EXTS
    val isArchive: Boolean get() = !isDir && ext in ARCHIVE_EXTS
    val isPreviewable: Boolean get() = isVideo || isAudio || isImage || isDocument || isText

    companion object {
        val VIDEO_EXTS = setOf("mp4", "m4v", "mov", "webm", "mkv", "avi", "ts", "flv")
        val AUDIO_EXTS = setOf("mp3", "m4a", "wav", "flac", "aac", "ogg", "oga")
        val IMAGE_EXTS = setOf("png", "jpg", "jpeg", "webp", "gif", "avif", "bmp")
        val DOC_EXTS = setOf("pdf", "doc", "docx", "ppt", "pptx", "xls", "xlsx")
        val TEXT_EXTS = setOf("txt", "log", "md", "json", "csv", "srt", "vtt", "lrc", "xml", "yaml", "yml")
        val ARCHIVE_EXTS = setOf("zip", "rar", "7z", "tar", "gz", "tgz")

        fun fromJson(o: JSONObject): DriveFile = DriveFile(
            fid = o.optString("fid"),
            pdirFid = o.optString("pdirFid").ifBlank { o.optString("pdir_fid", "0") },
            name = o.optString("name").ifBlank { o.optString("file_name", "(未命名)") },
            isDir = o.optBoolean("dir", o.optBoolean("isDir", o.optInt("file_type", 1) == 0)),
            size = o.optLong("size", 0L),
            updatedAt = o.optLong("updatedAt", o.optLong("updated_at", o.optLong("l_updated_at", 0L))),
            createdAt = o.optLong("createdAt", o.optLong("created_at", 0L)),
            category = o.optInt("category", 0),
            mimeType = o.optString("mime", o.optString("format_type", "")),
            thumbnail = o.optString("thumbnail", o.optString("preview_url", "")),
            shareFidToken = o.optString("shareFidToken", o.optString("share_fid_token", "")),
        )

        fun listFromJson(arr: JSONArray?): List<DriveFile> {
            if (arr == null) return emptyList()
            return List(arr.length()) { i -> fromJson(arr.getJSONObject(i)) }
        }
    }
}

data class TransferSummary(
    val total: Int = 0,
    val active: Int = 0,
    val running: Int = 0,
    val pending: Int = 0,
    val paused: Int = 0,
    val failed: Int = 0,
    val finished: Int = 0,
    val downSpeed: Long = 0L,
    val upSpeed: Long = 0L,
) {
    companion object {
        fun fromJson(o: JSONObject?) = if (o == null) TransferSummary() else TransferSummary(
            total = o.optInt("total", 0),
            active = o.optInt("active", 0),
            running = o.optInt("running", 0),
            pending = o.optInt("pending", 0),
            paused = o.optInt("paused", 0),
            failed = o.optInt("failed", 0),
            finished = o.optInt("finished", 0),
            downSpeed = o.optLong("downSpeed", 0L),
            upSpeed = o.optLong("upSpeed", 0L),
        )
    }
}

data class TransferTask(
    val id: String,
    val kind: String, // "download" | "upload"
    val name: String,
    val status: String, // "pending" | "running" | "paused" | "done" | "error" | "canceled"
    val size: Long,
    val transferred: Long,
    val speed: Long,
    val localPath: String,
    val fid: String,
    val error: String,
    val errorCode: String,
    val channel: String, // "fast" | "normal" | "fallback" | ""
    val pauseReason: String,
    val sharePwdId: String,
    val shareStoken: String,
    val updatedAt: Long,
) {
    val progress: Float
        get() = when {
            status == "done" -> 1f
            size > 0L -> (transferred.toDouble() / size.toDouble()).toFloat().coerceIn(0f, 1f)
            else -> 0f
        }

    val isActive: Boolean get() = status == "running" || status == "pending"
    val isUpload: Boolean get() = kind == "upload"
    val isShareRestricted41020: Boolean
        get() = status == "error" && (errorCode.contains("41020") || errorCode.contains("41060") || error.contains("41020") || error.contains("41060")) && sharePwdId.isNotBlank()

    companion object {
        fun fromJson(o: JSONObject): TransferTask = TransferTask(
            id = o.optString("id"),
            kind = o.optString("kind", "download"),
            name = o.optString("name", ""),
            status = o.optString("status", "pending"),
            size = o.optLong("size", 0L),
            transferred = o.optLong("transferred", 0L),
            speed = o.optLong("speed", 0L),
            localPath = o.optString("localPath", ""),
            fid = o.optString("fid", ""),
            error = o.optString("error", ""),
            errorCode = o.optString("errorCode", ""),
            channel = o.optString("channel", o.optString("downloadChannel", "")),
            pauseReason = o.optString("pauseReason", ""),
            sharePwdId = o.optString("sharePwdId", ""),
            shareStoken = o.optString("shareStoken", ""),
            updatedAt = o.optLong("updatedAt", 0L),
        )

        fun listFromJson(arr: JSONArray?): List<TransferTask> {
            if (arr == null) return emptyList()
            return List(arr.length()) { i -> fromJson(arr.getJSONObject(i)) }
        }
    }
}

data class VideoQuality(
    val resolution: String,
    val label: String,
    val locked: Boolean,
)

data class PreviewSession(
    val fid: String,
    val name: String,
    val kind: String, // "video" | "audio" | "image" | "document" | "text"
    val ticket: String,
    val mime: String,
    val mediaUrl: String,
    val mediaBaseUrl: String,
    val hls: Boolean,
    val size: Long,
    val pageCount: Int,
    val textContent: String,
    val textTruncated: Boolean,
    val qualities: List<VideoQuality>,
    val activeQuality: String,
    val siblingImages: List<DriveFile> = emptyList(),
    val currentImageIndex: Int = 0,
) {
    fun documentPageUrl(index: Int): String = "$mediaBaseUrl/$index"
}

data class ShareParseResult(
    val pwdId: String,
    val passcode: String,
    val rawUrl: String,
)

data class ShareInspectResult(
    val pwdId: String,
    val stoken: String,
    val title: String,
    val pdirFid: String,
    val files: List<DriveFile>,
    val total: Int,
)

data class MyShareRecord(
    val shareId: String,
    val pwdId: String,
    val title: String,
    val shareUrl: String,
    val passcode: String,
    val expiredAt: Long,
    val clickCount: Int,
    val saveCount: Int,
    val status: Int,
)

data class StorageCategoryItem(
    val key: String,
    val label: String,
    val size: Long,
    val count: Int,
)

data class RecycleItem(
    val recordId: String,
    val fid: String,
    val name: String,
    val isDir: Boolean,
    val size: Long,
    val deletedAt: Long,
)

data class ArchiveEntry(
    val path: String,
    val name: String,
    val isDir: Boolean,
    val size: Long,
)

data class QrSession(
    val flowId: Long,
    val token: String,
    val requestId: String = "",
    val qrSvg: String,
    val qrUrl: String,
    val statusText: String = "请使用夸克 App / 夸克网盘 App 扫码",
)

data class DiagLogEntry(
    val ts: Long,
    val level: String,
    val category: String,
    val code: String,
    val msg: String,
)

data class FeatureSwitchDef(
    val key: String,
    val title: String,
    val subtitle: String,
    val category: String,
)

object FeatureCatalog {
    val a1: List<FeatureSwitchDef> by lazy {
        all.filterNot { it.key in setOf("storageBreakdownEnabled", "fileHistoryEnabled", "recycleBinEnabled",
            "folderStatsEnabled", "speedCouponEnabled", "previewSubtitlesEnabled") } + listOf(
            FeatureSwitchDef("folderLayout", "目录视图", "为当前目录单独保存或取回排序和布局", "文件管理"),
            FeatureSwitchDef("duplicateFinder", "排查重复文件", "按大小分组查看当前目录中的候选文件", "文件管理"),
            FeatureSwitchDef("expiryNotice", "过期提醒", "进入回收站时查看即将过期的项目数", "文件管理"),
            FeatureSwitchDef("externalSubtitles", "外挂字幕", "视频播放时选择当前目录已加载的 SRT 或 VTT", "在线预览"),
            FeatureSwitchDef("imageGallery", "同目录相册", "切换同一目录的图片", "在线预览"),
            FeatureSwitchDef("resumePlayback", "记住播放进度", "在本机继续上次的音视频播放", "在线预览"),
            FeatureSwitchDef("continuousPlay", "连续播放", "播放完成后自动打开同目录的下一项", "在线预览"),
            FeatureSwitchDef("favoriteFolders", "常用与星标", "固定目录，查看云端星标与常用文件", "文件管理"),
            FeatureSwitchDef("recentFiles", "最近使用", "打开云端最近访问的项目", "文件管理"),
            FeatureSwitchDef("recentSaved", "最近保存", "查找最近转存或新建的文件", "文件管理"),
            FeatureSwitchDef("contentSearch", "内容搜索", "按正文关键字查找云端文件", "文件管理"),
            FeatureSwitchDef("myShares", "我的分享", "在外链页查看已创建的分享", "分享与传输"),
            FeatureSwitchDef("privacySpace", "隐私空间", "验证后浏览，退出或切到后台即锁定", "云端工具"),
            FeatureSwitchDef("offlineDownload", "离线下载", "解析链接，确认后提交到云端", "云端工具"),
            FeatureSwitchDef("deepRecycle", "深度回收站", "查看与找回已深度回收的项目", "云端工具"),
            FeatureSwitchDef("seriesView", "剧集与合集", "查看合集并播放首集", "在线预览"),
            FeatureSwitchDef("deviceBackup", "设备与备份", "查看设备、用量与备份记录", "云端工具"),
            FeatureSwitchDef("docConvert", "文档转换", "转换 PDF 和 Office 文档", "云端工具"),
        )
    }
    val all: List<FeatureSwitchDef> = listOf(
        FeatureSwitchDef("mediaPlayback", "在线音视频播放", "原生 Media3 硬件解码、画质切换、倍速与全屏沉浸播放", "在线预览"),
        FeatureSwitchDef("imagePreview", "在线图片浏览", "支持双指缩放、图库滑动浏览与原图保存", "在线预览"),
        FeatureSwitchDef("documentPreview", "在线文档预览", "PDF / Word / PPT / Excel 服务端分页高清预览", "在线预览"),
        FeatureSwitchDef("textPreview", "在线文本阅读", "UTF-8 文本、日志、代码、Markdown 直接阅读", "在线预览"),
        FeatureSwitchDef("previewSubtitlesEnabled", "外挂字幕加载", "视频播放加载同目录 SRT / VTT 字幕", "在线预览"),
        FeatureSwitchDef("shareLinksEnabled", "外链导入与免转存直下", "解析夸克分享链接，支持浏览、转存或免转存直连下载", "分享与传输"),
        FeatureSwitchDef("clipboardShareDetect", "剪贴板外链本地探测", "纯本地识别剪贴板中的夸克分享口令，绝不上传原文", "分享与传输"),
        FeatureSwitchDef("downloadChannel", "快传优先通道", "开启后个人网盘大于 2 MiB 下载优先走快传，失败自动回退普通通道", "分享与传输"),
        FeatureSwitchDef("speedCouponEnabled", "免费加速券提示", "普通会员下载大文件时检测并使用官方限时加速券", "分享与传输"),
        FeatureSwitchDef("cloudArchiveEnabled", "压缩包云解压", "在线浏览 zip/rar/7z 目录、输入密码并云端解压", "云端工具"),
        FeatureSwitchDef("storageBreakdownEnabled", "空间占用分类明细", "查看视频/图片/音频/文档/其他分类存储占比", "云端工具"),
        FeatureSwitchDef("folderStatsEnabled", "文件夹真实大小统计", "查看文件夹包含的文件数与总占用容量", "云端工具"),
        FeatureSwitchDef("fileHistoryEnabled", "文件历史版本", "查看和恢复云端文件的历史修改版本", "云端工具"),
        FeatureSwitchDef("globalCategories", "分类媒体库视图", "按视频、图片、音频、文档和压缩包浏览网盘", "云端工具"),
        FeatureSwitchDef("recycleBinEnabled", "回收站管理", "查看、批量还原或清空已删除的网盘文件", "云端工具"),
        FeatureSwitchDef("sessionKeepalive", "后台会话保活", "自动在关键 Cookie 临近过期前温和续期", "系统与网络"),
    )
}

object Formatters {
    fun bytes(size: Long): String {
        if (size <= 0L) return "0 B"
        val units = arrayOf("B", "KB", "MB", "GB", "TB")
        var v = size.toDouble()
        var idx = 0
        while (v >= 1024.0 && idx < units.lastIndex) {
            v /= 1024.0
            idx++
        }
        return if (idx == 0) "${size} B" else String.format(Locale.US, "%.2f %s", v, units[idx])
    }

    fun speed(bps: Long): String = if (bps <= 0L) "0 B/s" else "${bytes(bps)}/s"

    fun eta(remainingBytes: Long, bps: Long): String {
        if (remainingBytes <= 0L || bps <= 0L) return "--"
        val sec = remainingBytes / bps
        return when {
            sec < 60 -> "${sec}s"
            sec < 3600 -> "${sec / 60}m ${sec % 60}s"
            else -> "${sec / 3600}h ${(sec % 3600) / 60}m"
        }
    }

    fun timestamp(ms: Long): String {
        if (ms <= 0L) return ""
        val millis = if (ms < 10_000_000_000L) ms * 1000L else ms
        val fmt = java.text.SimpleDateFormat("yyyy-MM-dd HH:mm", Locale.CHINA)
        return fmt.format(java.util.Date(millis))
    }

    fun durationMs(ms: Long): String {
        if (ms <= 0L) return "00:00"
        val totalSec = ms / 1000L
        val h = totalSec / 3600
        val m = (totalSec % 3600) / 60
        val s = totalSec % 60
        return if (h > 0) String.format(Locale.US, "%d:%02d:%02d", h, m, s)
        else String.format(Locale.US, "%02d:%02d", m, s)
    }
}

data class HubConfigInfo(
    val configured: Boolean = false,
    val optIn: Boolean = false,
    val includeTelemetry: Boolean = false,
    val telemetryRequired: Boolean = false,
    val channel: String = "beta",
    val hubUrl: String = "",
) {
    companion object {
        fun fromJson(obj: JSONObject): HubConfigInfo = HubConfigInfo(
            configured = obj.optBoolean("configured", false),
            optIn = obj.optBoolean("optIn", false),
            includeTelemetry = obj.optBoolean("includeTelemetry", false),
            telemetryRequired = obj.optBoolean("telemetryRequired", false),
            channel = obj.optString("channel", "beta"),
            hubUrl = obj.optString("hubUrl", ""),
        )
    }
}

data class HubLiveBanner(
    val id: String,
    val level: String,
    val text: String,
    val dismissible: Boolean,
    val ctaLabel: String = "",
    val ctaUrl: String = "",
    val ctaAction: String = "",
) {
    companion object {
        fun fromUpdateJson(obj: JSONObject): HubLiveBanner? {
            val lb = obj.optJSONObject("liveBanner")
            if (lb != null && lb.optBoolean("enabled", false)) {
                val txt = lb.optString("text", "").trim()
                if (txt.isNotEmpty()) {
                    return HubLiveBanner(
                        id = lb.optString("id", txt).take(80),
                        level = lb.optString("level", "info"),
                        text = txt,
                        dismissible = lb.optBoolean("dismissible", true),
                        ctaLabel = lb.optString("ctaLabel", "").take(24),
                        ctaUrl = lb.optString("ctaUrl", ""),
                        ctaAction = lb.optString("ctaAction", ""),
                    )
                }
            }
            val notice = obj.optString("notice", "").trim()
            if (notice.isNotEmpty()) {
                return HubLiveBanner(
                    id = "notice:${notice.take(64)}",
                    level = "info",
                    text = notice,
                    dismissible = true,
                )
            }
            return null
        }
    }
}

data class HubPopup(
    val id: String,
    val level: String,
    val title: String,
    val body: String,
    val dismissible: Boolean,
    val ctaLabel: String = "",
    val ctaUrl: String = "",
    val ctaAction: String = "",
) {
    companion object {
        fun fromUpdateJson(obj: JSONObject): HubPopup? {
            val p = obj.optJSONObject("popup") ?: return null
            if (!p.optBoolean("enabled", false)) return null
            val title = p.optString("title", "").trim()
            val body = p.optString("body", "").trim()
            if (title.isEmpty() && body.isEmpty()) return null
            return HubPopup(
                id = p.optString("id", "$title:$body").take(80),
                level = p.optString("level", "info"),
                title = title.ifEmpty { "系统通知" },
                body = body,
                dismissible = p.optBoolean("dismissible", true),
                ctaLabel = p.optString("ctaLabel", "").take(24),
                ctaUrl = p.optString("ctaUrl", ""),
                ctaAction = p.optString("ctaAction", ""),
            )
        }
    }
}

data class HubUpdateAsset(
    val assetKey: String,
    val filename: String,
    val url: String,
    val sha256: String,
    val size: Long,
    val fromHub: Boolean,
)

data class HubUpdateCheck(
    val currentVersion: String = "",
    val latestVersion: String = "",
    val hasUpdate: Boolean = false,
    val forceUpgrade: Boolean = false,
    val changelog: String = "",
    val releaseUrl: String = "https://github.com/xiaodianshiuwu/QuarkDriveLite/releases",
    val recommendedAsset: HubUpdateAsset? = null,
    val liveBanner: HubLiveBanner? = null,
    val popup: HubPopup? = null,
    val verifiedByHub: Boolean = false,
) {
    companion object {
        fun fromHubJson(obj: JSONObject, currentVer: String): HubUpdateCheck {
            val recObj = obj.optJSONObject("recommendedAsset")
            val recKey = obj.optString("recommendedAssetKey", "android-arm64-apk")
            val asset = if (recObj != null && recObj.optString("filename", "").isNotBlank()) {
                HubUpdateAsset(
                    assetKey = recKey,
                    filename = recObj.optString("filename", ""),
                    url = recObj.optString("url", ""),
                    sha256 = recObj.optString("sha256", ""),
                    size = recObj.optLong("size", 0L),
                    fromHub = true,
                )
            } else {
                null
            }
            return HubUpdateCheck(
                currentVersion = obj.optString("currentVersion", currentVer),
                latestVersion = obj.optString("latestVersion", ""),
                hasUpdate = obj.optBoolean("hasUpdate", false),
                forceUpgrade = obj.optBoolean("forceUpgrade", false),
                changelog = obj.optString("changelog", ""),
                releaseUrl = obj.optString("releaseUrl", "https://github.com/xiaodianshiuwu/QuarkDriveLite/releases")
                    .ifBlank { "https://github.com/xiaodianshiuwu/QuarkDriveLite/releases" },
                recommendedAsset = asset,
                liveBanner = HubLiveBanner.fromUpdateJson(obj),
                popup = HubPopup.fromUpdateJson(obj),
                verifiedByHub = true,
            )
        }
    }
}

data class FeedbackReply(
    val id: String,
    val role: String,
    val message: String,
    val createdAt: String,
)

data class FeedbackItem(
    val id: String,
    val category: String,
    val status: String,
    val message: String,
    val adminReply: String,
    val createdAt: String,
    val updatedAt: String,
    val replies: List<FeedbackReply>,
) {
    companion object {
        fun listFromJson(arr: JSONArray?): List<FeedbackItem> {
            if (arr == null) return emptyList()
            return List(arr.length()) { i ->
                val o = arr.getJSONObject(i)
                val repArr = o.optJSONArray("replies")
                val reps = if (repArr != null) {
                    List(repArr.length()) { j ->
                        val r = repArr.getJSONObject(j)
                        FeedbackReply(
                            id = r.optString("id", "$j"),
                            role = r.optString("role", r.optString("sender", "user")),
                            message = r.optString("message", r.optString("body", "")),
                            createdAt = r.optString("createdAt", r.optString("created_at", "")),
                        )
                    }
                } else {
                    emptyList()
                }
                FeedbackItem(
                    id = o.optString("id", ""),
                    category = o.optString("category", "other"),
                    status = o.optString("status", "open"),
                    message = o.optString("message", ""),
                    adminReply = o.optString("adminReply", o.optString("admin_reply", "")),
                    createdAt = o.optString("createdAt", o.optString("created_at", "")),
                    updatedAt = o.optString("updatedAt", o.optString("updated_at", "")),
                    replies = reps,
                )
            }
        }
    }
}

data class ChatConfigStatus(
    val configured: Boolean = false,
    val baseUrl: String = "",
    val model: String = "",
    val running: Boolean = false,
    val lastError: String = "",
) {
    companion object {
        fun fromJson(obj: JSONObject): ChatConfigStatus = ChatConfigStatus(
            configured = obj.optBoolean("configured", false),
            baseUrl = obj.optString("baseUrl", ""),
            model = obj.optString("model", ""),
            running = obj.optBoolean("running", false),
            lastError = obj.optString("lastError", ""),
        )
    }
}

data class ChatHistoryEntry(
    val role: String,
    val content: String,
) {
    companion object {
        fun listFromJson(arr: JSONArray?): List<ChatHistoryEntry> {
            if (arr == null) return emptyList()
            val out = mutableListOf<ChatHistoryEntry>()
            for (i in 0 until arr.length()) {
                val o = arr.optJSONObject(i) ?: continue
                val role = o.optString("role", "")
                val content = o.optString("content", o.optString("text", "")).trim()
                if (role in setOf("user", "assistant") && content.isNotEmpty()) {
                    out.add(ChatHistoryEntry(role = role, content = content))
                }
            }
            return out
        }
    }
}

data class CouponInfo(
    val qualified: Boolean = false,
    val active: Boolean = false,
    val productId: String = "",
    val durationSec: Long = 30L,
    val accelRatio: Double = 0.0,
    val remainingSec: Long = 0L,
    val label: String = "",
) {
    companion object {
        fun fromJson(obj: JSONObject): CouponInfo {
            val status = obj.optString("status", "")
            val available = obj.optBoolean("available", obj.optBoolean("qualified", false))
            val effective = obj.optBoolean("effective", obj.optBoolean("active", false))
            return CouponInfo(
                qualified = available,
                active = effective,
                productId = obj.optString("productId", obj.optString("product_id", "")),
                durationSec = obj.optLong("durationSec", obj.optLong("product_last", 30L)),
                accelRatio = obj.optDouble("accelRatio", obj.optDouble("accel_ratio", 0.0)),
                remainingSec = obj.optLong("remainingSec", obj.optLong("remaining_sec", 0L)),
                label = obj.optString("label", status),
            )
        }
    }
}

