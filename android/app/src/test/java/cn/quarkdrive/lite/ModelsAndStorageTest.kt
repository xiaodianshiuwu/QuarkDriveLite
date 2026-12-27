package cn.quarkdrive.lite

import cn.quarkdrive.lite.bridge.QuarkApiException
import cn.quarkdrive.lite.bridge.QuarkNativeBridge
import cn.quarkdrive.lite.data.AuthStatus
import cn.quarkdrive.lite.data.ChatConfigStatus
import cn.quarkdrive.lite.data.ChatHistoryEntry
import cn.quarkdrive.lite.data.CouponInfo
import cn.quarkdrive.lite.data.DriveFile
import cn.quarkdrive.lite.data.FeedbackItem
import cn.quarkdrive.lite.data.Formatters
import cn.quarkdrive.lite.data.HubLiveBanner
import cn.quarkdrive.lite.data.HubPopup
import cn.quarkdrive.lite.data.HubUpdateCheck
import cn.quarkdrive.lite.data.PreviewSession
import cn.quarkdrive.lite.data.QrSession
import cn.quarkdrive.lite.data.QuarkRepository
import cn.quarkdrive.lite.data.TransferTask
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
}
