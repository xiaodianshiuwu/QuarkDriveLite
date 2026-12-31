package cn.quarkdrive.lite

import cn.quarkdrive.lite.data.FeatureCatalog
import cn.quarkdrive.lite.data.TransferTask
import cn.quarkdrive.lite.ui.screens.a1Tools
import cn.quarkdrive.lite.ui.screens.documentSource
import cn.quarkdrive.lite.ui.screens.duplicateCandidates
import cn.quarkdrive.lite.ui.screens.matchesQueue
import org.json.JSONObject
import org.junit.Assert.*
import org.junit.Test

class A1FrontendTest {
    private fun task(status: String, extras: JSONObject = JSONObject()) =
        TransferTask.fromJson(extras.put("name", "进度 Report.PDF").put("status", status))

    @Test fun queueMatchesExactlyOneStatusPlusAll() {
        val statuses = listOf("running", "pending", "paused", "error", "done", "canceled")
        val positions = listOf(1, 1, 2, 3, 4, 5)
        statuses.forEachIndexed { index, status ->
            val row = task(status)
            assertEquals(listOf(0, positions[index]), (0..5).filter { row.matchesQueue(it, " rEpOrT ") })
            assertTrue(row.matchesQueue(0, "  "))
            assertFalse(row.matchesQueue(0, "missing"))
        }
    }

    @Test fun unknownSizesAndOverflowCannotBreakProgress() {
        assertEquals(0f, task("running").progress, 0f)
        assertEquals(1f, task("done").progress, 0f)
        assertEquals(1f, task("running", JSONObject().put("size", 3L).put("transferred", 8L)).progress, 0f)
    }

    @Test fun restrictedSharesAreNeverOrdinaryRetries() {
        for (code in listOf("41020", "41060")) {
            val data = JSONObject().put("errorCode", code)
            assertFalse(task("error", data).isShareRestricted41020)
            assertTrue(task("error", data.put("sharePwdId", "sample")).isShareRestricted41020)
        }
    }

    @Test fun channelAcceptsBothTaskPayloads() {
        assertEquals("fast", task("pending", JSONObject().put("downloadChannel", "fast")).channel)
        assertEquals("fallback", task("running", JSONObject().put("channel", "fallback")
            .put("downloadChannel", "fast")).channel)
    }

    @Test fun newToolsAreGatedAndHaveNoDuplicateKeys() {
        val keys = FeatureCatalog.a1.map { it.key }
        assertEquals(29, keys.size)
        assertEquals(keys.size, keys.distinct().size)
        assertTrue(keys.contains("aiBetaEnabled"))
        val links = a1Tools.map { it.key }
        assertTrue(keys.containsAll(links))
        assertTrue(links.containsAll(listOf("privacySpace", "offlineDownload", "deepRecycle",
            "seriesView", "deviceBackup", "docConvert")))
        assertFalse(keys.contains("previewSubtitlesEnabled"))
        assertTrue(keys.contains("externalSubtitles"))
        assertFalse(FeatureCatalog.all.any { it.key == "previewSubtitlesEnabled" })
        assertTrue(FeatureCatalog.all.any { it.key == "externalSubtitles" })
    }

    @Test fun conversionWhitelist() {
        assertEquals("WORD", documentSource("DOCX"))
        assertEquals("EXCEL", documentSource("xls"))
        assertEquals("PPT", documentSource("PptX"))
        assertEquals("PDF", documentSource("pdf"))
        assertNull(documentSource("zip"))
        assertNull(documentSource(""))
    }

    @Test fun duplicatesExcludeDirectoriesEmptyFilesAndRepeatedIds() {
        fun row(id: String, size: Int = 8) = JSONObject().put("fid", id).put("size", size)
        val result = duplicateCandidates(listOf(row("a"), row("a"), row("b"), row("c", 10),
            row("folder").put("dir", true), row("d", 0), row("e", 0), row("")))
        assertEquals(listOf("a", "b"), result.map { it.getString("fid") })
    }
}
