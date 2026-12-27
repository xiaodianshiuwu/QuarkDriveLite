package cn.quarkdrive.lite

import cn.quarkdrive.lite.data.TransferSummary
import cn.quarkdrive.lite.data.TransferTask
import cn.quarkdrive.lite.service.TransferNotificationFormatter
import cn.quarkdrive.lite.storage.BackgroundKeepAliveHelper
import cn.quarkdrive.lite.storage.BackgroundKeepAliveHelper.OemFamily
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class BackgroundKeepAliveAndNotificationTest {

    @Test
    fun detectOemFamilyRecognizesChineseAndStockBrands() {
        assertEquals(OemFamily.XIAOMI_HYPEROS, BackgroundKeepAliveHelper.detectOemFamily("Xiaomi", "Redmi", "OS2.0.1"))
        assertEquals(OemFamily.HUAWEI_HARMONY, BackgroundKeepAliveHelper.detectOemFamily("HUAWEI", "HUAWEI", "HarmonyOS 4.2"))
        assertEquals(OemFamily.HONOR_MAGICOS, BackgroundKeepAliveHelper.detectOemFamily("HONOR", "HONOR", "MagicOS 8.0"))
        assertEquals(OemFamily.OPPO_COLOROS, BackgroundKeepAliveHelper.detectOemFamily("OPPO", "OPPO", "ColorOS 15"))
        assertEquals(OemFamily.ONEPLUS, BackgroundKeepAliveHelper.detectOemFamily("OnePlus", "OnePlus", ""))
        assertEquals(OemFamily.REALME, BackgroundKeepAliveHelper.detectOemFamily("realme", "realme", ""))
        assertEquals(OemFamily.VIVO_ORIGINOS, BackgroundKeepAliveHelper.detectOemFamily("vivo", "iQOO", "OriginOS 5"))
        assertEquals(OemFamily.SAMSUNG_ONEUI, BackgroundKeepAliveHelper.detectOemFamily("samsung", "samsung", ""))
        assertEquals(OemFamily.MEIZU_FLYME, BackgroundKeepAliveHelper.detectOemFamily("Meizu", "meizu", "Flyme 11"))
        assertEquals(OemFamily.LENOVO_ZUI, BackgroundKeepAliveHelper.detectOemFamily("motorola", "motorola", ""))
        assertEquals(OemFamily.NUBIA_REDMAGIC, BackgroundKeepAliveHelper.detectOemFamily("nubia", "redmagic", ""))
        assertEquals(OemFamily.STOCK_ANDROID, BackgroundKeepAliveHelper.detectOemFamily("Google", "google", "Pixel 9"))
    }

    @Test
    fun oemAutostartComponentsCoverMajorVendorsAndGuidesStayNonEmpty() {
        for (oem in OemFamily.entries) {
            val guide = BackgroundKeepAliveHelper.buildGuide(
                oem = oem,
                batteryExempt = false,
                notificationsEnabled = true,
                sdkInt = 35,
            )
            assertTrue("lock steps non-empty for $oem", guide.lockTaskSteps.isNotEmpty())
            assertTrue("background steps non-empty for $oem", guide.backgroundSteps.isNotEmpty())
            assertTrue("rom label mentions API", guide.romLabel.contains("API 35"))
            if (oem != OemFamily.STOCK_ANDROID) {
                assertTrue("vendor components non-empty for $oem", BackgroundKeepAliveHelper.oemAutostartComponents(oem).isNotEmpty())
            }
        }
    }

    @Test
    fun notificationFormatterComputesDirectionProgressEtaAndExpandedLines() {
        val tasks = listOf(
            TransferTask(
                id = "t1",
                kind = "download",
                name = "电影.mkv",
                size = 1000L * 1024L * 1024L,
                transferred = 500L * 1024L * 1024L,
                status = "running",
                speed = 10L * 1024L * 1024L,
                localPath = "/tmp/movie.mkv",
                fid = "f1",
                error = "",
                errorCode = "",
                channel = "fast",
                pauseReason = "",
                sharePwdId = "",
                shareStoken = "",
                updatedAt = 0L,
            ),
            TransferTask(
                id = "t2",
                kind = "upload",
                name = "备份.zip",
                size = 200L * 1024L * 1024L,
                transferred = 100L * 1024L * 1024L,
                status = "running",
                speed = 5L * 1024L * 1024L,
                localPath = "/tmp/backup.zip",
                fid = "f2",
                error = "",
                errorCode = "",
                channel = "",
                pauseReason = "",
                sharePwdId = "",
                shareStoken = "",
                updatedAt = 0L,
            ),
        )
        val summary = TransferSummary(
            total = 2,
            active = 2,
            paused = 0,
            failed = 0,
            finished = 0,
            downSpeed = 10L * 1024L * 1024L,
            upSpeed = 5L * 1024L * 1024L,
        )
        val snap = TransferNotificationFormatter.formatActive(tasks, summary)
        assertEquals(50, snap.progress)
        assertFalse(snap.indeterminate)
        assertFalse(snap.isUploadOnly)
        assertTrue(snap.title.contains("↓1 · ↑1"))
        assertTrue(snap.title.contains("50%"))
        assertTrue(snap.contentText.contains("电影.mkv"))
        assertTrue(snap.contentText.contains("等 2 项"))
        assertTrue(snap.subText?.contains("剩余") == true)
        assertEquals(2, snap.expandedLines.size)

        val uploadOnly = TransferNotificationFormatter.formatActive(
            listOf(tasks[1]),
            summary.copy(active = 1, downSpeed = 0L),
        )
        assertTrue(uploadOnly.isUploadOnly)
        assertTrue(uploadOnly.title.contains("上传中 50%"))
    }
}
