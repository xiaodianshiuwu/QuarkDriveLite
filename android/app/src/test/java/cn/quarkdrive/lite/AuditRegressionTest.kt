package cn.quarkdrive.lite

import cn.quarkdrive.lite.bridge.QuarkApiException
import cn.quarkdrive.lite.data.DriveFile
import cn.quarkdrive.lite.data.FilesPage
import cn.quarkdrive.lite.data.TransferTask
import cn.quarkdrive.lite.data.deduplicateDriveFiles
import cn.quarkdrive.lite.service.PauseAllOutcome
import cn.quarkdrive.lite.service.executePauseAllAndVerify
import cn.quarkdrive.lite.service.notificationSpecForPauseOutcome
import cn.quarkdrive.lite.storage.AndroidStorageHelper
import cn.quarkdrive.lite.storage.ShareLinkDetector
import cn.quarkdrive.lite.storage.StagedUploadBatch
import cn.quarkdrive.lite.storage.StagingTreeNode
import cn.quarkdrive.lite.ui.StagedUploadOutcome
import cn.quarkdrive.lite.ui.commitStagedUpload
import cn.quarkdrive.lite.ui.scanDownloadTargets
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.async
import kotlinx.coroutines.launch
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.withContext
import org.json.JSONObject
import org.junit.Assert.*
import org.junit.Test
import java.io.ByteArrayInputStream
import java.io.File
import java.io.IOException
import java.nio.file.Files
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicInteger

class AuditRegressionTest {

    private fun makeDriveFile(
        fid: String,
        name: String = "file_$fid.txt",
        isDir: Boolean = false,
        size: Long = if (isDir) 0L else 42L,
    ) = DriveFile(
        fid = fid,
        pdirFid = "0",
        name = name,
        isDir = isDir,
        size = size,
        updatedAt = 0L,
        createdAt = 0L,
        category = 0,
        mimeType = "",
        thumbnail = "",
    )

    private fun makeBatch(root: File, filename: String = "payload.bin"): StagedUploadBatch {
        val batchDir = File(root, "batch-${System.nanoTime()}").apply { mkdirs() }
        val file = File(batchDir, filename).apply { writeText("content-$filename") }
        return StagedUploadBatch(batchDir = batchDir, paths = listOf(file.absolutePath), fileCount = 1)
    }

    // ---- A-01: Upload staging commit/handoff vs logout cancellation ----

    @Test
    fun a01StagingBatchSurvivesCancelDuringEnqueueCommit(): Unit = runBlocking {
        val root = Files.createTempDirectory("qdl-a01-during").toFile()
        try {
            val batch = makeBatch(root)
            val stagedFile = File(batch.paths.first())
            val enteredEnqueue = CompletableDeferred<Unit>()
            val allowEnqueueFinish = CompletableDeferred<Unit>()
            val sessionValid = AtomicBoolean(true)
            val postCommitRan = AtomicBoolean(false)

            val job = launch(Dispatchers.Default) {
                commitStagedUpload(
                    stageBatch = { batch },
                    isSessionValid = { sessionValid.get() },
                    enqueue = {
                        // Simulate QuarkNativeBridge.callAny's withContext(Dispatchers.IO) JNI call
                        withContext(Dispatchers.IO) {
                            enteredEnqueue.complete(Unit)
                            allowEnqueueFinish.await()
                        }
                    },
                    postCommit = { postCommitRan.set(true) },
                )
            }

            enteredEnqueue.await()
            // Logout arrives while transfer.upload JNI is in flight
            sessionValid.set(false)
            job.cancel()
            allowEnqueueFinish.complete(Unit)
            job.join()

            assertTrue("Staged batch directory must remain for queued upload", batch.batchDir.exists())
            assertTrue("Staged file must remain for queued upload", stagedFile.exists())
            assertFalse("Post-commit sync/toast should not run after logout cancel", postCommitRan.get())
        } finally {
            root.deleteRecursively()
        }
    }

    @Test
    fun a01StagingBatchDeletedWhenCancelledBeforeEnqueue(): Unit = runBlocking {
        val root = Files.createTempDirectory("qdl-a01-before").toFile()
        try {
            val batch = makeBatch(root)
            val stagingDone = CompletableDeferred<Unit>()
            val releaseStage = CompletableDeferred<Unit>()
            val enqueueCalled = AtomicBoolean(false)

            val job = launch(Dispatchers.Default) {
                commitStagedUpload(
                    stageBatch = {
                        // Return the staged batch just as cancellation arrives, before commit starts
                        withContext(kotlinx.coroutines.NonCancellable) {
                            stagingDone.complete(Unit)
                            releaseStage.await()
                            batch
                        }
                    },
                    isSessionValid = { true },
                    enqueue = { enqueueCalled.set(true) },
                    postCommit = {},
                )
            }

            stagingDone.await()
            job.cancel()
            releaseStage.complete(Unit)
            job.join()

            assertFalse("Enqueue must not run when cancelled before commit", enqueueCalled.get())
            assertFalse("Uncommitted staging batch must be cleaned up", batch.batchDir.exists())
        } finally {
            root.deleteRecursively()
        }
    }

    @Test
    fun a01StagingBatchDeletedOnExplicitEnqueueRejectionAndSessionMismatch(): Unit = runBlocking {
        val root = Files.createTempDirectory("qdl-a01-reject").toFile()
        try {
            // 1. Explicit rejection from Rust before queueing -> must delete staging batch
            val rejectedBatch = makeBatch(root, "rejected.bin")
            val rejected = runCatching {
                commitStagedUpload(
                    stageBatch = { rejectedBatch },
                    isSessionValid = { true },
                    enqueue = { throw QuarkApiException("INVALID_ARG", "invalid target") },
                    postCommit = {},
                )
            }
            assertTrue(rejected.exceptionOrNull() is QuarkApiException)
            assertFalse("Explicitly rejected upload batch must be cleaned up", rejectedBatch.batchDir.exists())

            // 2. Session mismatch before enqueue -> must not call enqueue and must delete staging batch
            val mismatchBatch = makeBatch(root, "mismatch.bin")
            val enqueueCalls = AtomicInteger(0)
            val outcome = commitStagedUpload(
                stageBatch = { mismatchBatch },
                isSessionValid = { false },
                enqueue = { enqueueCalls.incrementAndGet() },
                postCommit = {},
            )
            assertEquals(StagedUploadOutcome.SESSION_MISMATCH, outcome)
            assertEquals(0, enqueueCalls.get())
            assertFalse("Session-mismatched staging batch must be cleaned up", mismatchBatch.batchDir.exists())

            // 3. Post-commit sync failure -> staged batch MUST survive
            val syncFailBatch = makeBatch(root, "syncfail.bin")
            val syncOutcome = commitStagedUpload(
                stageBatch = { syncFailBatch },
                isSessionValid = { true },
                enqueue = { /* committed */ },
                postCommit = { throw IOException("simulated sync failure") },
            )
            assertEquals(StagedUploadOutcome.COMMITTED, syncOutcome)
            assertTrue("Staged batch must remain when post-commit sync fails", syncFailBatch.batchDir.exists())

            // 4. Uncertain commit error -> preserve staged batch to avoid deleting files owned by queue
            val uncertainBatch = makeBatch(root, "uncertain.bin")
            val uncertainRes = runCatching {
                commitStagedUpload(
                    stageBatch = { uncertainBatch },
                    isSessionValid = { true },
                    enqueue = { throw QuarkApiException("COMMIT_UNCERTAIN", "ambiguous result") },
                    postCommit = {},
                )
            }
            assertTrue(uncertainRes.exceptionOrNull() is QuarkApiException)
            assertTrue("Uncertain commit must preserve staged batch", uncertainBatch.batchDir.exists())
        } finally {
            root.deleteRecursively()
        }
    }

    // ---- A-02: Single-page, cross-page, and blank-fid deduplication ----

    @Test
    fun a02DeduplicatesSinglePageCrossPageAndBlankFidsPreservingOrder() {
        val page1 = listOf(
            makeDriveFile("100", "First-100"),
            makeDriveFile("100", "Duplicate-100"),
            makeDriveFile("", "Blank-Fid"),
            makeDriveFile("   ", "Whitespace-Fid"),
            makeDriveFile("101", "File-101"),
        )
        val firstDedup = deduplicateDriveFiles(page1)
        assertEquals(listOf("100", "101"), firstDedup.map { it.fid })
        assertEquals("First-100", firstDedup.first().name)

        // Page 2 contains both a cross-page duplicate ("100") and an intra-page duplicate ("200", "200")
        val page2 = listOf(
            makeDriveFile("100", "CrossPage-Dup-100"),
            makeDriveFile("200", "First-200"),
            makeDriveFile("200", "IntraPage-Dup-200"),
            makeDriveFile("", "Blank-Page2"),
            makeDriveFile("201", "File-201"),
        )
        val merged = deduplicateDriveFiles(firstDedup, page2)
        assertEquals(listOf("100", "101", "200", "201"), merged.map { it.fid })
        assertEquals("First-100", merged[0].name)
        assertEquals("First-200", merged[2].name)

        // Original page metadata (total/hasMore) stays intact independently of deduplicated items
        val pageMeta = FilesPage(items = firstDedup, total = 401, hasMore = true)
        assertEquals(401, pageMeta.total)
        assertTrue(pageMeta.hasMore)
    }

    // ---- A-03: Recursive folder download scan pagination state machine ----

    @Test
    fun a03FolderDownloadScanDetectsCompleteRepeatedAndEmptyStalledPages(): Unit = runBlocking {
        val folder = makeDriveFile("100", "Examples", isDir = true)

        // 1. Normal 401 items across 3 pages (200 + 200 + 1) -> complete
        val complete = scanDownloadTargets(listOf(folder)) { _, page, _ ->
            val count = if (page < 3) 200 else 1
            val offset = (page - 1) * 200
            val items = List(count) { idx -> makeDriveFile("f_${offset + idx}", "item_${offset + idx}.txt") }
            FilesPage(items = items, total = 401, hasMore = page < 3)
        }
        assertTrue(complete.isComplete)
        assertEquals(401, complete.entries.size)
        assertTrue(complete.incompleteFolders.isEmpty())

        // 2. Repeated page 2 with hasMore=true -> incomplete (discovered=200, expected=401)
        val repeated = scanDownloadTargets(listOf(folder)) { _, page, _ ->
            val items = List(200) { idx -> makeDriveFile("f_$idx", "item_$idx.txt") }
            FilesPage(items = items, total = 401, hasMore = page < 3)
        }
        assertFalse(repeated.isComplete)
        assertEquals(200, repeated.entries.size)
        assertEquals(1, repeated.incompleteFolders.size)
        assertEquals("Examples", repeated.incompleteFolders[0].folderName)
        assertEquals(200, repeated.incompleteFolders[0].discoveredCount)
        assertEquals(401, repeated.incompleteFolders[0].expectedTotal)

        // 3. Empty page 2 with hasMore=true -> incomplete
        val emptyStall = scanDownloadTargets(listOf(folder)) { _, page, _ ->
            if (page == 1) {
                val items = List(200) { idx -> makeDriveFile("e_$idx", "item_$idx.txt") }
                FilesPage(items = items, total = 401, hasMore = true)
            } else {
                FilesPage(items = emptyList(), total = 401, hasMore = true)
            }
        }
        assertFalse(emptyStall.isComplete)
        assertEquals(200, emptyStall.entries.size)
        assertEquals(1, emptyStall.incompleteFolders.size)
        assertEquals(200, emptyStall.incompleteFolders[0].discoveredCount)
        assertEquals(401, emptyStall.incompleteFolders[0].expectedTotal)

        // 4. Multi-subdir where subdir A is complete (3 files) and subdir B stalls (2 / 50)
        val subA = makeDriveFile("subA", "GoodSub", isDir = true)
        val subB = makeDriveFile("subB", "BrokenSub", isDir = true)
        val mixed = scanDownloadTargets(listOf(subA, subB)) { fid, page, _ ->
            when (fid) {
                "subA" -> FilesPage(
                    items = List(3) { makeDriveFile("a_$it") },
                    total = 3,
                    hasMore = false,
                )
                "subB" -> FilesPage(
                    items = List(2) { makeDriveFile("b_$it") },
                    total = 50,
                    hasMore = page < 3,
                )
                else -> FilesPage(emptyList(), 0, false)
            }
        }
        assertFalse(mixed.isComplete)
        assertEquals(5, mixed.entries.size)
        assertEquals(1, mixed.incompleteFolders.size)
        assertEquals("BrokenSub", mixed.incompleteFolders[0].folderName)
        assertEquals(2, mixed.incompleteFolders[0].discoveredCount)
        assertEquals(50, mixed.incompleteFolders[0].expectedTotal)

        // 5. Normal empty directory -> complete
        val emptyNormal = scanDownloadTargets(listOf(folder)) { _, _, _ ->
            FilesPage(items = emptyList(), total = 0, hasMore = false)
        }
        assertTrue(emptyNormal.isComplete)
        assertTrue(emptyNormal.entries.isEmpty())
    }

    // ---- A-04: Unclassified SAF document node handling ----

    private class FakeNode(
        override val name: String,
        override val isDirectory: Boolean = false,
        override val isFile: Boolean = false,
        val children: List<StagingTreeNode> = emptyList(),
        val readable: Boolean = true,
    ) : StagingTreeNode {
        override val id: String = name
        override fun listChildren(): List<StagingTreeNode> = children
        override fun openInputStream() = if (readable) ByteArrayInputStream(name.toByteArray()) else null
    }

    @Test
    fun a04UnknownDocumentNeverSilentlySkipped(): Unit = runBlocking {
        val dir = Files.createTempDirectory("qdl-a04-saf").toFile()
        try {
            val valid = FakeNode("valid.txt", isFile = true)

            // 1. Unreadable known file -> IOException & full rollback
            val unreadableFile = FakeNode("unreadable.txt", isFile = true, readable = false)
            val brokenKnown = FakeNode("root", isDirectory = true, children = listOf(valid, unreadableFile))
            val resKnown = runCatching { AndroidStorageHelper.stageTreeNodeForUpload(brokenKnown, dir) }
            assertTrue(resKnown.exceptionOrNull() is IOException)
            assertTrue("Staging dir must be empty after rollback", dir.listFiles()!!.isEmpty())

            // 2. Readable unknown node (!isFile && !isDirectory) -> probed as file, fileCount == 2
            val unknownReadable = FakeNode("unknown_file.dat", isDirectory = false, isFile = false, readable = true)
            val folderReadable = FakeNode("root", isDirectory = true, children = listOf(valid, unknownReadable))
            val staged = AndroidStorageHelper.stageTreeNodeForUpload(folderReadable, dir)
            assertEquals("valid + readable unclassified document must both be staged", 2, staged.fileCount)
            staged.batchDir.deleteRecursively()

            // 3. Unreadable unknown node (!isFile && !isDirectory && no stream && no children) -> IOException & rollback
            val unknownUnreadable = FakeNode("unknown_ghost", isDirectory = false, isFile = false, readable = false)
            val folderBroken = FakeNode("root", isDirectory = true, children = listOf(valid, unknownUnreadable))
            val resUnknown = runCatching { AndroidStorageHelper.stageTreeNodeForUpload(folderBroken, dir) }
            assertTrue(resUnknown.exceptionOrNull() is IOException)
            assertTrue(
                "Error message should mention relative path",
                resUnknown.exceptionOrNull()?.message?.contains("root/unknown_ghost") == true,
            )
            assertTrue("Staging dir must be completely empty after rollback", dir.listFiles()!!.isEmpty())

            // 4. Directory-like unknown node (!isFile && !isDirectory && non-empty children) -> traversed as folder
            val nested = FakeNode("nested.txt", isFile = true)
            val unknownDir = FakeNode(
                "unknown_dir",
                isDirectory = false,
                isFile = false,
                readable = false,
                children = listOf(nested),
            )
            val folderNested = FakeNode("root", isDirectory = true, children = listOf(valid, unknownDir))
            val stagedNested = AndroidStorageHelper.stageTreeNodeForUpload(folderNested, dir)
            assertEquals(2, stagedNested.fileCount)
            stagedNested.batchDir.deleteRecursively()
            Unit
        } finally {
            dir.deleteRecursively()
        }
    }

    // ---- A-05: TransferForegroundService pause-all outcome verification ----

    private fun makeTask(id: String, status: String) = TransferTask.fromJson(
        JSONObject().put("id", id).put("kind", "download").put("name", "$id.bin").put("status", status),
    )

    @Test
    fun a05PauseAllOutcomeDistinguishesErrorSyncErrorActiveAndConfirmed(): Unit = runBlocking {
        // 1. pauseAll fails -> PauseFailed, never says "传输已全部暂停", keeps FGS monitoring alive
        val pauseFail = executePauseAllAndVerify(
            pauseAll = { throw IOException("simulated pause error") },
            syncTransfers = { emptyList() },
        )
        assertTrue(pauseFail is PauseAllOutcome.PauseFailed)
        val failSpec = notificationSpecForPauseOutcome(pauseFail, fromTimeout = false)
        assertEquals("暂停全部传输失败", failSpec.title)
        assertFalse(failSpec.title.contains("已全部暂停"))
        assertTrue(failSpec.withRetryPauseAction)
        assertFalse(failSpec.stopForeground)

        val failTimeoutSpec = notificationSpecForPauseOutcome(pauseFail, fromTimeout = true)
        assertTrue(failTimeoutSpec.title.contains("暂停传输失败"))
        assertFalse(failTimeoutSpec.title.contains("已暂停"))

        // 2. pauseAll succeeds, syncTransfers fails -> SyncFailedAfterPause
        val syncFail = executePauseAllAndVerify(
            pauseAll = { /* ok */ },
            syncTransfers = { throw IOException("sync timeout") },
        )
        assertTrue(syncFail is PauseAllOutcome.SyncFailedAfterPause)
        val syncFailSpec = notificationSpecForPauseOutcome(syncFail, fromTimeout = false)
        assertEquals("已发送暂停请求，状态待同步", syncFailSpec.title)
        assertFalse(syncFailSpec.stopForeground)

        // 3. pauseAll succeeds, but an active task remains -> StillActiveAfterPause
        val stillActive = executePauseAllAndVerify(
            pauseAll = { /* ok */ },
            syncTransfers = { listOf(makeTask("t1", "running"), makeTask("t2", "paused")) },
        )
        assertEquals(PauseAllOutcome.StillActiveAfterPause(1), stillActive)
        val activeSpec = notificationSpecForPauseOutcome(stillActive, fromTimeout = false)
        assertFalse(activeSpec.stopForeground)
        assertTrue(activeSpec.withRetryPauseAction)

        // 4. pauseAll succeeds AND confirmed paused -> ConfirmedPaused, stops FGS cleanly
        val confirmed = executePauseAllAndVerify(
            pauseAll = { /* ok */ },
            syncTransfers = { listOf(makeTask("t1", "paused")) },
        )
        assertEquals(PauseAllOutcome.ConfirmedPaused, confirmed)
        val okSpec = notificationSpecForPauseOutcome(confirmed, fromTimeout = false)
        assertEquals("传输已全部暂停", okSpec.title)
        assertTrue(okSpec.withResumeAction)
        assertFalse(okSpec.withRetryPauseAction)
        assertTrue(okSpec.stopForeground)

        val okTimeoutSpec = notificationSpecForPauseOutcome(confirmed, fromTimeout = true)
        assertEquals("已达系统后台时长上限，传输已暂停", okTimeoutSpec.title)
        assertTrue(okTimeoutSpec.stopForeground)
    }

    // ---- A-06: ShareLinkDetector preserves query params & extracts pwd ----

    @Test
    fun a06ShareLinkDetectorPreservesQueryParamsAndExtractsPasscode() {
        // 1. ?pwd=...&entry=...
        val raw1 = "https://pan.quark.cn/s/xy98ZW76ab12?pwd=Q1w2&entry=fun"
        val d1 = requireNotNull(ShareLinkDetector.detect(raw1))
        assertEquals(raw1, d1.url)
        assertEquals("Q1w2", d1.passcode)

        // 2. &pwd=... as second parameter
        val raw2 = "https://pan.quark.cn/s/xy98ZW76ab12?entry=fun&pwd=Ab12"
        val d2 = requireNotNull(ShareLinkDetector.detect(raw2))
        assertEquals(raw2, d2.url)
        assertEquals("Ab12", d2.passcode)

        // 3. Embedded in Chinese share text with trailing punctuation
        val raw3 = "我用夸克网盘分享了「资料」，链接：https://pan.quark.cn/s/xy98ZW76ab12?pwd=Q1w2&entry=fun，快来保存！"
        val d3 = requireNotNull(ShareLinkDetector.detect(raw3))
        assertEquals("https://pan.quark.cn/s/xy98ZW76ab12?pwd=Q1w2&entry=fun", d3.url)
        assertEquals("Q1w2", d3.passcode)

        // 4. Chinese 提取码 without query param
        val raw4 = "分享链接 https://pan.quark.cn/s/xy98ZW76ab12 提取码：9x8Y"
        val d4 = requireNotNull(ShareLinkDetector.detect(raw4))
        assertEquals("https://pan.quark.cn/s/xy98ZW76ab12", d4.url)
        assertEquals("9x8Y", d4.passcode)

        // 5. Explicit Chinese 提取码 takes precedence over URL ?pwd=, while URL query remains intact
        val raw5 = "https://pan.quark.cn/s/xy98ZW76ab12?pwd=Q1w2&entry=fun 提取码：9x8Y"
        val d5 = requireNotNull(ShareLinkDetector.detect(raw5))
        assertEquals("https://pan.quark.cn/s/xy98ZW76ab12?pwd=Q1w2&entry=fun", d5.url)
        assertEquals("9x8Y", d5.passcode)
    }
}
