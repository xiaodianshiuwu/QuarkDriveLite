package cn.quarkdrive.lite

import cn.quarkdrive.lite.bridge.QuarkApiException
import cn.quarkdrive.lite.bridge.QuarkNativeBridge
import cn.quarkdrive.lite.data.ArchiveEntry
import cn.quarkdrive.lite.data.AuthStatus
import cn.quarkdrive.lite.data.ChatConfigStatus
import cn.quarkdrive.lite.data.ChatHistoryEntry
import cn.quarkdrive.lite.data.CouponInfo
import cn.quarkdrive.lite.data.DriveFile
import cn.quarkdrive.lite.data.FeatureCatalog
import cn.quarkdrive.lite.data.FeedbackCategoryMapper
import cn.quarkdrive.lite.data.FeedbackItem
import cn.quarkdrive.lite.data.Formatters
import cn.quarkdrive.lite.data.HubLiveBanner
import cn.quarkdrive.lite.data.HubPopup
import cn.quarkdrive.lite.data.HubUpdateCheck
import cn.quarkdrive.lite.data.PreviewSession
import cn.quarkdrive.lite.data.QrSession
import cn.quarkdrive.lite.data.QuarkRepository
import cn.quarkdrive.lite.data.TransferTask
import cn.quarkdrive.lite.data.extractAsyncTaskIds
import cn.quarkdrive.lite.data.mergeArchiveBatch
import cn.quarkdrive.lite.data.optNonNullString
import cn.quarkdrive.lite.data.parsePreviewSession
import cn.quarkdrive.lite.storage.AndroidStorageHelper
import cn.quarkdrive.lite.storage.ApkUpdater
import cn.quarkdrive.lite.storage.ShareLinkDetector
import org.json.JSONArray
import org.json.JSONObject
import org.junit.Assert.*
import org.junit.Test

class ModelsAndStorageTest {

    @Test
    fun shareLinkDetectorExtractsUrlAndPasscode() {
        val sample = "我用夸克网盘分享了「测试合集」，链接：https://pan.quark.cn/s/AbCd1234EfGh 提取码：9xK2 快来保存"
        val detected = ShareLinkDetector.detect(sample)
        assertNotNull(detected)
        assertEquals("https://pan.quark.cn/s/AbCd1234EfGh", detected!!.url)
        assertEquals("9xK2", detected.passcode)
    }

    @Test
    fun shareLinkDetectorIgnoresNonQuarkText() {
        assertNull(ShareLinkDetector.detect("https://example.com/s/12345678"))
        assertNull(ShareLinkDetector.detect(""))
        assertNull(ShareLinkDetector.detect(null))
    }

    @Test
    fun nativeBridgeUnwrapSuccessAndError() {
        val ok = QuarkNativeBridge.unwrapAny("""{"ok":true,"result":{"loggedIn":false}}""") as JSONObject
        assertFalse(ok.getBoolean("loggedIn"))

        try {
            QuarkNativeBridge.unwrapAny("""{"ok":false,"error":{"code":"FEATURE_DISABLED","message":"模块未开启","httpStatus":403}}""")
            fail("Expected QuarkApiException")
        } catch (ex: QuarkApiException) {
            assertEquals("FEATURE_DISABLED", ex.code)
            assertEquals("模块未开启", ex.message)
            assertEquals(403, ex.httpStatus)
        }
    }

    @Test
    fun authStatusRecognizes88VipAndQuota() {
        val json = JSONObject(
            """
            {
              "loggedIn": true,
              "nickname": "小电狮",
              "memberTier": "88VIP",
              "quota": { "used": 536870912, "total": 1073741824 }
            }
            """.trimIndent(),
        )
        val auth = AuthStatus.fromJson(json)
        assertTrue(auth.loggedIn)
        assertEquals("88VIP", auth.memberLabel)
        assertEquals(0.5f, auth.usageRatio, 0.001f)
    }

    @Test
    fun driveFileClassifiesTypesAndExtensions() {
        val video = DriveFile.fromJson(JSONObject("""{"fid":"1","name":"movie.MKV","dir":false,"size":1024}"""))
        assertTrue(video.isVideo)
        assertTrue(video.isPreviewable)
        assertFalse(video.isArchive)

        val zip = DriveFile.fromJson(JSONObject("""{"fid":"2","name":"backup.7z","dir":false,"size":2048}"""))
        assertTrue(zip.isArchive)
        assertFalse(zip.isPreviewable)
    }

    @Test
    fun transferTaskDetects41020ShareRestriction() {
        val task = TransferTask.fromJson(
            JSONObject(
                """
                {
                  "id": "t1",
                  "kind": "download",
                  "name": "demo.mp4",
                  "status": "error",
                  "errorCode": "SHARE_41020",
                  "sharePwdId": "abc123456"
                }
                """.trimIndent(),
            ),
        )
        assertTrue(task.isShareRestricted41020)
    }

    @Test
    fun formattersAndFilenameSanitizerWork() {
        assertEquals("1.00 MB", Formatters.bytes(1024 * 1024))
        assertEquals("0 B/s", Formatters.speed(0))
        assertEquals("2m 5s", Formatters.eta(125_000, 1000))
        assertEquals("a_b_c.txt", AndroidStorageHelper.sanitizeFilename("a/b:c.txt"))
        assertTrue(AndroidStorageHelper.requiresLegacyWriteExternalStorage(26))
        assertTrue(AndroidStorageHelper.requiresLegacyWriteExternalStorage(28))
        assertFalse(AndroidStorageHelper.requiresLegacyWriteExternalStorage(29))
        assertFalse(AndroidStorageHelper.requiresLegacyWriteExternalStorage(35))
    }

    @Test
    fun nativeBridgeUnwrapHandlesNullResultAndBizCode() {
        assertNull(QuarkNativeBridge.unwrapAny("""{"ok":true,"result":null}"""))
        try {
            QuarkNativeBridge.unwrapAny("""{"ok":false,"error":{"code":"SHARE_FORBIDDEN","message":"需要转存","bizCode":41020}}""")
            fail("Expected QuarkApiException")
        } catch (ex: QuarkApiException) {
            assertEquals("SHARE_FORBIDDEN", ex.code)
            assertEquals(41020L, ex.bizCode)
        }
    }

    @Test
    fun previewSessionDocumentPageUrlAndTransferListParsing() {
        val preview = PreviewSession(
            fid = "f1",
            name = "spec.pdf",
            kind = "document",
            ticket = "tk1",
            mime = "application/x-quark-pages",
            mediaUrl = "http://127.0.0.1:41234/preview/tok/tk1",
            mediaBaseUrl = "http://127.0.0.1:41234/preview/tok/tk1",
            hls = false,
            size = 4096L,
            pageCount = 12,
            textContent = "",
            textTruncated = false,
            qualities = emptyList(),
            activeQuality = "",
        )
        assertEquals("http://127.0.0.1:41234/preview/tok/tk1/3", preview.documentPageUrl(3))

        val list = TransferTask.listFromJson(
            JSONArray("""[{"id":"a","kind":"upload","name":"x.bin","status":"running","size":100,"transferred":50}]"""),
        )
        assertEquals(1, list.size)
        assertTrue(list[0].isActive)
        assertEquals(0.5f, list[0].progress, 0.001f)
    }

    @Test
    fun apkUpdaterSemVerAndSha256SumsWork() {
        assertTrue(ApkUpdater.isNewerVersion("1.6.0-beta.2", "1.6.0-beta.1"))
        assertTrue(ApkUpdater.isNewerVersion("1.6.0", "1.6.0-beta.2"))
        assertTrue(ApkUpdater.isNewerVersion("1.6.1", "1.6.0"))
        assertFalse(ApkUpdater.isNewerVersion("1.6.0-beta.1", "1.6.0-beta.1"))
        assertFalse(ApkUpdater.isNewerVersion("1.6.0-beta.1", "1.6.0-beta.2"))
        assertEquals(
            "1.6.0-beta.2",
            ApkUpdater.extractVersionFromApkFilename("QuarkDriveLite-1.6.0-beta.2-Android-universal.apk"),
        )
        val hex = "a".repeat(64)
        val sums = "$hex  QuarkDriveLite-1.6.0-beta.2-Android-universal.apk\n"
        assertEquals(hex, ApkUpdater.parseSha256Sums(sums, "QuarkDriveLite-1.6.0-beta.2-Android-universal.apk"))
        assertEquals("", ApkUpdater.parseSha256Sums(sums, "other.apk"))
    }

    @Test
    fun hubBannerPopupFeedbackAndChatModelsParseCleanly() {
        val updJson = JSONObject(
            """
            {
              "currentVersion": "1.6.0-beta.1",
              "latestVersion": "1.6.0-beta.2",
              "hasUpdate": true,
              "liveBanner": { "enabled": true, "id": "b1", "level": "warn", "text": "测试公告", "dismissible": true, "ctaLabel": "查看", "ctaAction": "update" },
              "popup": { "enabled": true, "id": "p1", "title": "重要提醒", "body": "请升级", "dismissible": true }
            }
            """.trimIndent(),
        )
        val chk = HubUpdateCheck.fromHubJson(updJson, "1.6.0-beta.1")
        assertTrue(chk.hasUpdate)
        assertEquals("测试公告", HubLiveBanner.fromUpdateJson(updJson)?.text)
        assertEquals("重要提醒", HubPopup.fromUpdateJson(updJson)?.title)

        val fbs = FeedbackItem.listFromJson(
            JSONArray("""[{"id":"42","category":"download","status":"replied","message":"下载慢","adminReply":"已修复","replies":[{"id":"1","role":"admin","message":"请升级"}]}]"""),
        )
        assertEquals(1, fbs.size)
        assertEquals("42", fbs[0].id)
        assertEquals(1, fbs[0].replies.size)

        val chat = ChatConfigStatus.fromJson(JSONObject("""{"configured":true,"baseUrl":"https://api.deepseek.com/v1","model":"deepseek-chat"}"""))
        assertTrue(chat.configured)
        val hist = ChatHistoryEntry.listFromJson(JSONArray("""[{"role":"user","content":"找大文件"},{"role":"tool","content":"ignored"},{"role":"assistant","content":"已找到"}]"""))
        assertEquals(2, hist.size)
    }

    @Test
    fun fastDownloadPayloadQrPollAndCouponContractsMatchRustBackend() {
        val sampleFile = DriveFile.fromJson(JSONObject("""{"fid":"f123","name":"big.zip","dir":false,"size":10485760}"""))
        val fastPayload = QuarkRepository.buildDownloadPayload(
            files = listOf(sampleFile),
            localDir = "/storage/emulated/0/Android/data/cn.quarkdrive.lite/files/Download",
            fastChannelEnabled = true,
            expectedSessionGeneration = 7L,
        )
        assertTrue(fastPayload.optBoolean("sendToSelf", false))
        assertEquals(7L, fastPayload.optLong("_expectedSessionGeneration", -1L))

        val stdPayload = QuarkRepository.buildDownloadPayload(
            files = listOf(sampleFile),
            localDir = "/tmp/dl",
            fastChannelEnabled = false,
            expectedSessionGeneration = null,
        )
        assertFalse(stdPayload.has("sendToSelf"))

        val qr = QrSession(flowId = 42L, token = "tok-abc", requestId = "req-1", qrSvg = "<svg/>", qrUrl = "https://su.quark.cn/x")
        val qrPoll = QuarkRepository.buildQrPollPayload(qr)
        assertEquals("tok-abc", qrPoll.getString("token"))
        assertEquals(42L, qrPoll.getLong("flowId"))
        assertEquals("req-1", qrPoll.getString("requestId"))

        val coupon = CouponInfo.fromJson(
            JSONObject("""{"available":true,"effective":false,"status":"QUALIFIED","productId":"prod-9","durationSec":30,"accelRatio":2.5}"""),
        )
        assertTrue(coupon.qualified)
        assertFalse(coupon.active)
        assertEquals("prod-9", coupon.productId)
        assertEquals(30L, coupon.durationSec)
    }

    @Test
    fun g30JsonNullNeverBecomesLiteralNullString() {
        val obj = JSONObject("""{"text":null,"title":null,"adminReply":null,"ok":"real"}""")
        assertEquals("", obj.optNonNullString("text"))
        assertEquals("fallback", obj.optNonNullString("title", "fallback"))
        assertEquals("real", obj.optNonNullString("ok"))

        val updWithNulls = JSONObject(
            """
            {
              "latestVersion": null,
              "changelog": null,
              "liveBanner": { "enabled": true, "id": "b-null", "text": null },
              "popup": { "enabled": true, "id": "p-null", "title": null, "body": null }
            }
            """.trimIndent(),
        )
        val chk = HubUpdateCheck.fromHubJson(updWithNulls, "1.6.0-beta.3")
        assertEquals("", chk.latestVersion)
        assertEquals("", chk.changelog)
        assertNull(HubLiveBanner.fromUpdateJson(updWithNulls))
        assertNull(HubPopup.fromUpdateJson(updWithNulls))

        val fb = FeedbackItem.listFromJson(
            JSONArray("""[{"id":"9","category":"bug","status":"open","message":"hi","adminReply":null}]"""),
        )
        assertEquals(1, fb.size)
        assertEquals("", fb[0].adminReply)
    }

    @Test
    fun a25DotfilesPreservedWhileDotAndDotDotRejected() {
        assertEquals(".env", AndroidStorageHelper.sanitizeFilename(".env"))
        assertEquals(".gitignore", AndroidStorageHelper.sanitizeFilename(".gitignore"))
        assertEquals(".config", AndroidStorageHelper.sanitizeFilename(".config"))
        assertNotEquals(".", AndroidStorageHelper.sanitizeFilename("."))
        assertNotEquals("..", AndroidStorageHelper.sanitizeFilename(".."))
        assertNotEquals("", AndroidStorageHelper.sanitizeFilename("   "))
    }

    @Test
    fun g24G25PreviewSessionParsesSourceHlsRustQualitiesAndRejectsUnavailable() {
        val file = DriveFile.fromJson(JSONObject("""{"fid":"v1","name":"demo.mp4","dir":false,"size":2048}"""))
        val okRes = JSONObject(
            """
            {
              "ticket": "tk-hls",
              "source": "hls",
              "mime": "video/mp4",
              "mediaUrl": "http://127.0.0.1:41234/preview/tok/tk-hls/play.m3u8",
              "quality": "high",
              "qualities": [
                {"code":"high","enabled":true,"height":720,"member":"普通","reason":""},
                {"code":"4k","enabled":false,"height":2160,"member":"SVIP","reason":"需相应权益"}
              ]
            }
            """.trimIndent(),
        )
        val session = parsePreviewSession(file, "high", okRes)
        assertTrue(session.hls)
        assertEquals(2, session.qualities.size)
        assertEquals("high", session.qualities[0].resolution)
        assertFalse(session.qualities[0].locked)
        assertEquals("4k", session.qualities[1].resolution)
        assertTrue(session.qualities[1].locked)
        assertTrue(session.qualities[1].label.contains("需相应权益"))

        val unavailable = JSONObject(
            """{"mime":"video/mp4","unavailable":true,"qualities":[{"code":"high","enabled":false,"reason":"转码中"}]}""",
        )
        try {
            parsePreviewSession(file, null, unavailable)
            fail("Expected PREVIEW_UNAVAILABLE")
        } catch (ex: QuarkApiException) {
            assertEquals("PREVIEW_UNAVAILABLE", ex.code)
        }

        val blankUrl = JSONObject("""{"ticket":"tk-empty","mime":"video/mp4","mediaUrl":""}""")
        try {
            parsePreviewSession(file, null, blankUrl)
            fail("Expected PREVIEW_UNAVAILABLE for blank mediaUrl")
        } catch (ex: QuarkApiException) {
            assertEquals("PREVIEW_UNAVAILABLE", ex.code)
        }
    }

    @Test
    fun a06A10A13A24G39HelpersWorkCleanly() {
        // A06: multi-task extraction deduplicates taskIds + taskId
        val ids = extractAsyncTaskIds(JSONObject("""{"taskIds":["t1","t2","t1"],"taskId":"t3"}"""))
        assertEquals(listOf("t1", "t2", "t3"), ids)

        // A10: fallbackReason preserved and mapped
        val task = TransferTask.fromJson(
            JSONObject("""{"id":"t1","kind":"download","name":"a.bin","status":"running","channel":"fallback","fallbackReason":"fast_403"}"""),
        )
        assertEquals("fast_403", task.fallbackReason)
        assertTrue(task.fallbackReasonLabel.isNotBlank())

        // A13: feedback category mapper maps UI categories to Hub-supported categories
        val (cat, msg) = FeedbackCategoryMapper.toHubSubmission("download", "速度慢")
        assertEquals("bug", cat)
        assertTrue(msg.contains("[下载问题]"))
        assertEquals("bug" to "崩溃", FeedbackCategoryMapper.toHubSubmission("bug", "崩溃"))

        // A24: archive page dedup ignores duplicate entries
        val seen = mutableSetOf<String>()
        val entries = mutableListOf<ArchiveEntry>()
        val batch = JSONArray("""[{"pathNo":1,"name":"a.txt","size":10,"dir":false},{"pathNo":1,"name":"a.txt","size":10,"dir":false},{"pathNo":2,"name":"b.txt","size":20,"dir":false}]""")
        assertEquals(2, mergeArchiveBatch(seen, entries, batch))
        assertEquals(0, mergeArchiveBatch(seen, entries, batch))
        assertEquals(2, entries.size)

        // G39 + Issue #14: DriveFile.isPreviewable aligns with Rust preview.rs extensions
        for (name in listOf("pic.avif", "clip.m4v", "movie.avi", "stream.ts", "clip.flv", "song.oga", "sub.lrc", "sheet.xlsx")) {
            val f = DriveFile.fromJson(JSONObject("""{"fid":"x","name":"$name","dir":false,"size":10}"""))
            assertTrue("Expected $name to be previewable", f.isPreviewable)
        }
        val bmp = DriveFile.fromJson(JSONObject("""{"fid":"x","name":"raw.bmp","dir":false,"size":10}"""))
        assertFalse("bmp is not in Rust preview.rs whitelist", bmp.isPreviewable)
    }

    @Test
    fun aud05Aud22Aud33ContractsSecretFastCredSubtitlesAndRedirectTrust() {
        // AUD-05: DriveFile.secret & PreviewSession.secret
        val secretVideo = DriveFile.fromJson(
            JSONObject("""{"fid":"sv1","name":"vault_clip.mp4","dir":false,"size":4096,"secret":true}"""),
        )
        assertTrue(secretVideo.secret)
        val regularVideo = DriveFile.fromJson(
            JSONObject("""{"fid":"rv1","name":"normal.mp4","dir":false,"size":4096}"""),
        )
        assertFalse(regularVideo.secret)
        val previewRes = JSONObject(
            """{"ticket":"tk-sec","mime":"video/mp4","mediaUrl":"http://127.0.0.1:41234/preview/tok/tk-sec"}""",
        )
        val secretSession = parsePreviewSession(secretVideo, null, previewRes)
        assertTrue(secretSession.secret)
        val regularSession = parsePreviewSession(regularVideo, null, previewRes)
        assertFalse(regularSession.secret)

        // AUD-33: AuthStatus.fastCredReady takes precedence over legacy fastCapable / hasFastCookie
        val authFastCred = AuthStatus.fromJson(JSONObject("""{"loggedIn":true,"fastCredReady":true}"""))
        assertTrue(authFastCred.fastCapable)
        val authFastCredFalse = AuthStatus.fromJson(
            JSONObject("""{"loggedIn":true,"fastCredReady":false,"fastCapable":true,"hasFastCookie":true}"""),
        )
        assertFalse(authFastCredFalse.fastCapable)
        val authLegacyFast = AuthStatus.fromJson(JSONObject("""{"loggedIn":true,"fastCapable":true}"""))
        assertTrue(authLegacyFast.fastCapable)

        // AUD-33: FeatureCatalog uses Rust's canonical "externalSubtitles" key in both Legacy & A1 catalogs
        assertTrue(FeatureCatalog.all.any { it.key == "externalSubtitles" })
        assertFalse(FeatureCatalog.all.any { it.key == "previewSubtitlesEnabled" })
        assertEquals(1, FeatureCatalog.a1.count { it.key == "externalSubtitles" })

        // AUD-22(f): ApkUpdater validates trusted hosts on every redirect hop
        assertTrue(ApkUpdater.isTrustedDownloadUrl("https://github.com/xiaodianshiuwu/QuarkDriveLite/releases/download/v1.6.0/app.apk"))
        assertTrue(ApkUpdater.isTrustedDownloadUrl("https://objects.githubusercontent.com/github-production-release-asset/app.apk"))
        assertFalse(ApkUpdater.isTrustedDownloadUrl("https://evil.example.com/app.apk"))
        assertFalse(ApkUpdater.isTrustedDownloadUrl("https://evil-githubusercontent.com/app.apk"))
        assertFalse(ApkUpdater.isTrustedDownloadUrl("http://objects.githubusercontent.com/app.apk"))

        val trustedHop = ApkUpdater.resolveTrustedHttpsRedirect(
            "https://github.com/xiaodianshiuwu/QuarkDriveLite/releases/download/v1.6.0/app.apk",
            "https://objects.githubusercontent.com/asset/app.apk",
        )
        assertEquals("https://objects.githubusercontent.com/asset/app.apk", trustedHop)

        try {
            ApkUpdater.resolveTrustedHttpsRedirect(
                "https://github.com/xiaodianshiuwu/QuarkDriveLite/releases/download/v1.6.0/app.apk",
                "https://evil.example.com/hijack.apk",
            )
            fail("Expected untrusted redirect host to be rejected")
        } catch (_: IllegalArgumentException) {
            // expected
        }

        try {
            ApkUpdater.resolveTrustedHttpsRedirect(
                "https://github.com/xiaodianshiuwu/QuarkDriveLite/releases/download/v1.6.0/app.apk",
                "http://objects.githubusercontent.com/downgrade.apk",
            )
            fail("Expected non-HTTPS redirect to be rejected")
        } catch (_: IllegalArgumentException) {
            // expected
        }
    }
}
