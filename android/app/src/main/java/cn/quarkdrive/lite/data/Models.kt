package cn.quarkdrive.lite.data

import org.json.JSONArray
import org.json.JSONObject
import java.util.Locale

fun JSONObject.optNonNullString(key: String, fallback: String = ""): String =
    if (isNull(key)) fallback else optString(key, fallback)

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
            version = o.optNonNullString("version", "1.5.1"),
            runtime = o.optNonNullString("runtime", "Android + Kotlin Compose + Rust"),
            platform = o.optNonNullString("platform", "android"),
            arch = o.optNonNullString("arch", "aarch64"),
            engineKind = o.optNonNullString("engineKind", "public-stub"),
            mediaProxyPort = o.optInt("mediaProxyPort", 0),
            mediaProxyBaseUrl = o.optNonNullString("mediaProxyBaseUrl", ""),
            profileDir = o.optNonNullString("profileDir", ""),
            downloadDir = o.optNonNullString("downloadDir", ""),
            stagingDir = o.optNonNullString("stagingDir", ""),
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
            val tier = o.optNonNullString("memberTier").ifBlank { user.optNonNullString("memberTier", "NORMAL") }
            val label = o.optNonNullString("memberLabel").ifBlank {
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
                nickname = o.optNonNullString("nickname").ifBlank { user.optNonNullString("nickname", "") },
                avatar = o.optNonNullString("avatar").ifBlank { user.optNonNullString("avatarUri", "") },
                memberTier = tier,
                memberLabel = label,
                totalCapacity = quota.optLong("total", o.optLong("totalCapacity", 0L)),
                usedCapacity = quota.optLong("used", o.optLong("usedCapacity", 0L)),
                fastCapable = if (o.has("fastCredReady") && !o.isNull("fastCredReady")) {
                    o.optBoolean("fastCredReady", false)
                } else {
                    o.optBoolean("fastCapable", o.optBoolean("hasFastCookie", false))
                },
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
    val sizeKnown: Boolean = true,
    val secret: Boolean = false,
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
        // Aligned with crates/quark-core/src/preview.rs:format()
        val VIDEO_EXTS = setOf("mp4", "m4v", "mov", "webm", "mkv", "avi", "flv", "ts", "wmv", "rmvb", "3gp", "m2ts", "mpg", "mpeg")
        val AUDIO_EXTS = setOf("mp3", "m4a", "wav", "flac", "aac", "ogg", "oga")
        val IMAGE_EXTS = setOf("png", "jpg", "jpeg", "webp", "gif", "avif")
        val DOC_EXTS = setOf("pdf", "doc", "docx", "ppt", "pptx", "xls", "xlsx")
        val TEXT_EXTS = setOf("txt", "log", "md", "json", "csv", "srt", "vtt", "lrc")
        val ARCHIVE_EXTS = setOf("zip", "rar", "7z", "tar", "gz", "tgz")

        fun fromJson(o: JSONObject): DriveFile {
            val sizeVal = o.optLong("size", 0L)
            val known = if (o.has("sizeKnown") && !o.isNull("sizeKnown")) {
                o.optBoolean("sizeKnown", false)
            } else {
                sizeVal > 0L
            }
            return DriveFile(
                fid = o.optNonNullString("fid"),
                pdirFid = o.optNonNullString("pdirFid").ifBlank { o.optNonNullString("pdir_fid", "0") },
                name = o.optNonNullString("name").ifBlank { o.optNonNullString("file_name", "(未命名)") },
                isDir = o.optBoolean("dir", o.optBoolean("isDir", o.optInt("file_type", 1) == 0)),
                size = sizeVal,
                updatedAt = o.optLong("updatedAt", o.optLong("updated_at", o.optLong("l_updated_at", 0L))),
                createdAt = o.optLong("createdAt", o.optLong("created_at", 0L)),
                category = o.optInt("category", 0),
                mimeType = o.optNonNullString("mime").ifBlank { o.optNonNullString("format_type") },
                thumbnail = o.optNonNullString("thumbnail").ifBlank { o.optNonNullString("preview_url") },
                shareFidToken = o.optNonNullString("shareFidToken").ifBlank { o.optNonNullString("share_fid_token") },
                sizeKnown = known,
                secret = o.optBoolean("secret", false),
            )
        }

        fun listFromJson(arr: JSONArray?): List<DriveFile> {
            if (arr == null) return emptyList()
            return List(arr.length()) { i -> fromJson(arr.getJSONObject(i)) }
        }
    }
}

fun deduplicateDriveFiles(
    existing: List<DriveFile>,
    incoming: List<DriveFile>,
): List<DriveFile> {
    val seen = LinkedHashSet<String>(existing.size + incoming.size)
    val out = ArrayList<DriveFile>(existing.size + incoming.size)
    for (item in existing) {
        if (item.fid.isNotBlank() && seen.add(item.fid)) {
            out.add(item)
        }
    }
    for (item in incoming) {
        if (item.fid.isNotBlank() && seen.add(item.fid)) {
            out.add(item)
        }
    }
    return out
}

fun deduplicateDriveFiles(items: List<DriveFile>): List<DriveFile> =
    deduplicateDriveFiles(emptyList(), items)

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
    val channel: String, // "fast" | "standard" | "normal" | "fallback" | ""
    val pauseReason: String,
    val sharePwdId: String,
    val shareStoken: String,
    val updatedAt: Long,
    val fallbackReason: String = "",
    val bizCode: Long? = null,
    val isShare: Boolean = false,
    val canSaveShare: Boolean = false,
    val sizeKnown: Boolean = size > 0L,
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
        get() {
            if (status != "error" && status != "paused") return false
            if (sharePwdId.isBlank()) return false
            if (bizCode == 41020L || bizCode == 41060L) return true
            if (errorCode.equals("SHARE_DIRECT_FORBIDDEN", ignoreCase = true)) return true
            if (errorCode.contains("41020") || errorCode.contains("41060") ||
                error.contains("41020") || error.contains("41060")
            ) {
                return true
            }
            if (errorCode.equals("SHARE_FORBIDDEN", ignoreCase = true) &&
                (canSaveShare || error.contains("转存") || error.contains("直接下载") || pauseReason.contains("转存"))
            ) {
                return true
            }
            return false
        }

    val shareSaveGuidanceLabel: String
        get() = if (canSaveShare) "转存到网盘" else "打开分享转存"

    val isFastFallback: Boolean
        get() = channel.equals("fallback", ignoreCase = true) ||
            (!channel.equals("fast", ignoreCase = true) &&
                fallbackReason.isNotBlank() &&
                fallbackReason !in NON_FALLBACK_REASONS)

    val channelBadgeLabel: String
        get() = when {
            channel.equals("fast", ignoreCase = true) -> "快传"
            isFastFallback -> "已回退普通"
            channel.equals("standard", ignoreCase = true) || channel.equals("normal", ignoreCase = true) -> "普通"
            channel.isNotBlank() -> channel
            else -> ""
        }

    val fallbackReasonLabel: String
        get() = when (fallbackReason.lowercase(Locale.ROOT)) {
            "" -> ""
            "user_standard" -> "普通通道下载"
            "share_direct" -> "分享直下（普通通道）"
            "small_file_direct" -> "≤2 MiB 小文件直连（普通通道）"
            "ft_disabled" -> "快传服务暂未开启（普通通道）"
            "fast_delivery_other" -> "快传调度未命中，已回退普通通道"
            "fast_link_failed", "get_link_failed" -> "快传取链失败，已回退普通通道"
            "fast_probe_failed", "probe_failed" -> "快传探测失败，已回退普通通道"
            "fast_timeout", "timeout" -> "快传连接超时，已回退普通通道"
            "fast_rate_limit", "rate_limit" -> "快传触发限流，已回退普通通道"
            "fast_midstream_error", "midstream_error" -> "快传传输中断，已回退普通通道"
            else -> "快传回退普通通道（$fallbackReason）"
        }

    companion object {
        private val NON_FALLBACK_REASONS = setOf(
            "user_standard",
            "share_direct",
            "small_file_direct",
            "ft_disabled",
        )

        fun fromJson(o: JSONObject): TransferTask {
            val sizeVal = o.optLong("size", 0L)
            val known = if (o.has("sizeKnown") && !o.isNull("sizeKnown")) {
                o.optBoolean("sizeKnown", false)
            } else {
                sizeVal > 0L || (o.optNonNullString("status") == "done" && o.has("size") && !o.isNull("size"))
            }
            val biz = if (o.has("bizCode") && !o.isNull("bizCode")) o.optLong("bizCode") else null
            return TransferTask(
                id = o.optNonNullString("id"),
                kind = o.optNonNullString("kind", "download"),
                name = o.optNonNullString("name"),
                status = o.optNonNullString("status", "pending"),
                size = sizeVal,
                transferred = o.optLong("transferred", 0L),
                speed = o.optLong("speed", 0L),
                localPath = o.optNonNullString("localPath"),
                fid = o.optNonNullString("fid"),
                error = o.optNonNullString("error"),
                errorCode = o.optNonNullString("errorCode"),
                channel = o.optNonNullString("channel").ifBlank { o.optNonNullString("downloadChannel") },
                pauseReason = o.optNonNullString("pauseReason"),
                sharePwdId = o.optNonNullString("sharePwdId"),
                shareStoken = o.optNonNullString("shareStoken"),
                updatedAt = o.optLong("updatedAt", 0L),
                fallbackReason = o.optNonNullString("fallbackReason"),
                bizCode = biz,
                isShare = o.optBoolean("isShare", false),
                canSaveShare = o.optBoolean("canSaveShare", false),
                sizeKnown = known,
            )
        }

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
    val secret: Boolean = false,
) {
    fun documentPageUrl(index: Int): String = "$mediaBaseUrl/$index"
}

data class FilesPage(
    val items: List<DriveFile>,
    val total: Int,
    val hasMore: Boolean,
)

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
    val page: Int = 1,
    val hasMore: Boolean = false,
)

data class MySharesPage(
    val items: List<MyShareRecord>,
    val page: Int,
    val total: Int,
    val hasMore: Boolean,
)

data class RecyclePage(
    val items: List<RecycleItem>,
    val page: Int,
    val total: Int,
    val hasMore: Boolean,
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

data class QrLoginUiState(
    val loading: Boolean = false,
    val session: QrSession? = null,
    val error: String? = null,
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
            "folderStatsEnabled", "speedCouponEnabled", "externalSubtitles") } + listOf(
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
        FeatureSwitchDef("externalSubtitles", "外挂字幕加载", "视频播放加载同目录 SRT / VTT 字幕", "在线预览"),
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
        FeatureSwitchDef("aiBetaEnabled", "AI 网盘助手", "配置自定义 OpenAI 兼容模型，对话检索、统计与整理网盘文件", "云端工具"),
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
        fun fromJson(obj: JSONObject, fallbackChannel: String = "beta"): HubConfigInfo = HubConfigInfo(
            configured = if (obj.has("configured") && !obj.isNull("configured")) {
                obj.optBoolean("configured", false)
            } else {
                obj.optBoolean("available", false)
            },
            optIn = obj.optBoolean("optIn", false),
            includeTelemetry = if (obj.has("includeTelemetry") && !obj.isNull("includeTelemetry")) {
                obj.optBoolean("includeTelemetry", false)
            } else {
                obj.optBoolean("telemetryOptIn", false)
            },
            telemetryRequired = obj.optBoolean("telemetryRequired", false),
            channel = obj.optNonNullString("channel").ifBlank {
                obj.optNonNullString("updateChannel").ifBlank { fallbackChannel }
            },
            hubUrl = obj.optNonNullString("hubUrl").ifBlank { obj.optNonNullString("baseUrl") },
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
                val txt = lb.optNonNullString("text").trim()
                if (txt.isNotEmpty()) {
                    return HubLiveBanner(
                        id = lb.optNonNullString("id", txt).ifBlank { txt }.take(80),
                        level = lb.optNonNullString("level", "info"),
                        text = txt,
                        dismissible = lb.optBoolean("dismissible", true),
                        ctaLabel = lb.optNonNullString("ctaLabel").take(24),
                        ctaUrl = lb.optNonNullString("ctaUrl"),
                        ctaAction = lb.optNonNullString("ctaAction"),
                    )
                }
            }
            val notice = obj.optNonNullString("notice").trim()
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
            val title = p.optNonNullString("title").trim()
            val body = p.optNonNullString("body").trim()
            if (title.isEmpty() && body.isEmpty()) return null
            return HubPopup(
                id = p.optNonNullString("id", "$title:$body").ifBlank { "$title:$body" }.take(80),
                level = p.optNonNullString("level", "info"),
                title = title.ifEmpty { "系统通知" },
                body = body,
                dismissible = p.optBoolean("dismissible", true),
                ctaLabel = p.optNonNullString("ctaLabel").take(24),
                ctaUrl = p.optNonNullString("ctaUrl"),
                ctaAction = p.optNonNullString("ctaAction"),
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
            val recKey = obj.optNonNullString("recommendedAssetKey", "android-arm64-apk")
            val asset = if (recObj != null && recObj.optNonNullString("filename").isNotBlank()) {
                HubUpdateAsset(
                    assetKey = recKey,
                    filename = recObj.optNonNullString("filename"),
                    url = recObj.optNonNullString("url"),
                    sha256 = recObj.optNonNullString("sha256"),
                    size = recObj.optLong("size", 0L),
                    fromHub = true,
                )
            } else {
                null
            }
            val releaseUrl = obj.optNonNullString("releaseUrl")
                .ifBlank { obj.optNonNullString("releasePageUrl") }
                .ifBlank { "https://github.com/xiaodianshiuwu/QuarkDriveLite/releases" }
            return HubUpdateCheck(
                currentVersion = obj.optNonNullString("currentVersion", currentVer).ifBlank { currentVer },
                latestVersion = obj.optNonNullString("latestVersion"),
                hasUpdate = obj.optBoolean("hasUpdate", false),
                forceUpgrade = obj.optBoolean("forceUpgrade", false),
                changelog = obj.optNonNullString("changelog"),
                releaseUrl = releaseUrl,
                recommendedAsset = asset,
                liveBanner = HubLiveBanner.fromUpdateJson(obj),
                popup = HubPopup.fromUpdateJson(obj),
                verifiedByHub = true,
            )
        }
    }
}

object FeedbackCategoryMapper {
    val supportedHubCategories = setOf("bug", "feature", "performance", "ui", "other")

    fun toHubSubmission(uiCategory: String, rawMessage: String): Pair<String, String> {
        val clean = uiCategory.trim().lowercase(Locale.ROOT)
        if (clean in supportedHubCategories) return clean to rawMessage
        val (hubCat, prefix) = when (clean) {
            "download" -> "bug" to "[下载问题] "
            "upload" -> "bug" to "[上传问题] "
            "preview" -> "bug" to "[在线预览] "
            "login" -> "bug" to "[登录异常] "
            else -> "other" to ""
        }
        val msg = if (prefix.isNotEmpty() && !rawMessage.startsWith(prefix)) "$prefix$rawMessage" else rawMessage
        return hubCat to msg
    }

    fun displayLabel(category: String): String = when (category.trim().lowercase(Locale.ROOT)) {
        "bug" -> "问题反馈"
        "feature" -> "功能建议"
        "performance" -> "速度与性能"
        "ui" -> "界面与交互"
        "download" -> "下载问题"
        "upload" -> "上传问题"
        "preview" -> "在线预览"
        "login" -> "登录异常"
        "other" -> "其他"
        else -> category.ifBlank { "其他" }
    }
}

data class FeedbackReply(
    val id: String,
    val role: String,
    val message: String,
    val createdAt: String,
) {
    val isAdmin: Boolean
        get() = role.lowercase(Locale.ROOT) in setOf("admin", "author", "staff", "developer", "official")
}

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
        private fun parseReplyArray(arr: JSONArray?, out: MutableList<FeedbackReply>, seen: MutableSet<String>) {
            if (arr == null) return
            for (j in 0 until arr.length()) {
                val r = arr.optJSONObject(j) ?: continue
                val msg = r.optNonNullString("message")
                    .ifBlank { r.optNonNullString("body") }
                    .ifBlank { r.optNonNullString("content") }
                    .trim()
                if (msg.isEmpty()) continue
                val role = r.optNonNullString("role")
                    .ifBlank { r.optNonNullString("sender") }
                    .ifBlank { r.optNonNullString("author") }
                    .ifBlank { "user" }
                val createdAt = r.optNonNullString("createdAt")
                    .ifBlank { r.optNonNullString("created_at") }
                val rawId = r.optNonNullString("id")
                val dedupKey = if (rawId.isNotBlank()) "id:$rawId" else "body:$role|$msg|$createdAt"
                if (seen.add(dedupKey)) {
                    out.add(
                        FeedbackReply(
                            id = rawId.ifBlank { "${out.size}" },
                            role = role,
                            message = msg,
                            createdAt = createdAt,
                        ),
                    )
                }
            }
        }

        fun listFromJson(arr: JSONArray?): List<FeedbackItem> {
            if (arr == null) return emptyList()
            return List(arr.length()) { i ->
                val o = arr.getJSONObject(i)
                val reps = mutableListOf<FeedbackReply>()
                val seen = LinkedHashSet<String>()
                parseReplyArray(o.optJSONArray("messages"), reps, seen)
                parseReplyArray(o.optJSONArray("replies"), reps, seen)
                val adminReply = o.optNonNullString("adminReply")
                    .ifBlank { o.optNonNullString("admin_reply") }
                    .ifBlank { o.optNonNullString("adminNote") }
                    .ifBlank { o.optNonNullString("admin_note") }
                    .trim()
                FeedbackItem(
                    id = o.optNonNullString("id"),
                    category = o.optNonNullString("category", "other").ifBlank { "other" },
                    status = o.optNonNullString("status", "open").ifBlank { "open" },
                    message = o.optNonNullString("message"),
                    adminReply = adminReply,
                    createdAt = o.optNonNullString("createdAt").ifBlank { o.optNonNullString("created_at") },
                    updatedAt = o.optNonNullString("updatedAt").ifBlank { o.optNonNullString("updated_at") },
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
            baseUrl = obj.optNonNullString("baseUrl"),
            model = obj.optNonNullString("model"),
            running = obj.optBoolean("running", false),
            lastError = obj.optNonNullString("lastError"),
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
                val role = o.optNonNullString("role")
                val content = o.optNonNullString("content").ifBlank { o.optNonNullString("text") }.trim()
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
            val status = obj.optNonNullString("status")
            val available = obj.optBoolean("available", obj.optBoolean("qualified", false))
            val effective = obj.optBoolean("effective", obj.optBoolean("active", false))
            return CouponInfo(
                qualified = available,
                active = effective,
                productId = obj.optNonNullString("productId").ifBlank { obj.optNonNullString("product_id") },
                durationSec = obj.optLong("durationSec", obj.optLong("product_last", 30L)),
                accelRatio = obj.optDouble("accelRatio", obj.optDouble("accel_ratio", 0.0)),
                remainingSec = obj.optLong("remainingSec", obj.optLong("remaining_sec", 0L)),
                label = obj.optNonNullString("label").ifBlank { status },
            )
        }
    }
}

