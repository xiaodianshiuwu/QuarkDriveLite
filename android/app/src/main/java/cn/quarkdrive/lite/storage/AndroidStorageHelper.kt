package cn.quarkdrive.lite.storage

import android.Manifest
import android.content.ClipData
import android.content.ClipboardManager
import android.content.ContentValues
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.net.Uri
import android.os.Build
import android.os.Environment
import android.provider.MediaStore
import android.provider.OpenableColumns
import android.webkit.MimeTypeMap
import androidx.core.content.ContextCompat
import androidx.core.content.FileProvider
import androidx.documentfile.provider.DocumentFile
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.currentCoroutineContext
import kotlinx.coroutines.ensureActive
import kotlinx.coroutines.withContext
import java.io.File
import java.io.FileInputStream
import java.io.IOException
import java.io.InputStream
import java.io.OutputStream
import java.util.UUID

object ShareLinkDetector {
    private val SHARE_URL_REGEX =
        Regex("""https?://pan\.quark\.cn/s/[A-Za-z0-9_-]{6,64}(?:[/?#][^\s"'<>()\[\]{}，。！？；：、（）【】「」《》]*)?""")
    private val PASSCODE_REGEX =
        Regex("""(?:提取码|访问码|密码|口令)\s*[:：=为是【\[(\（]?\s*([A-Za-z0-9]{4})(?![A-Za-z0-9])""")
    private val URL_PWD_REGEX =
        Regex("""[?&]pwd=([A-Za-z0-9]{4})(?![A-Za-z0-9])""", RegexOption.IGNORE_CASE)

    data class DetectedShare(val url: String, val passcode: String, val rawText: String)

    fun detect(raw: String?): DetectedShare? {
        if (raw.isNullOrBlank()) return null
        val bounded = if (raw.length > 4096) raw.substring(0, 4096) else raw
        val match = SHARE_URL_REGEX.find(bounded) ?: return null
        val url = match.value.trimEnd('.', ',', ';', ':', '!', '?')
        val explicitCode = PASSCODE_REGEX.find(bounded)?.groupValues?.getOrNull(1).orEmpty()
        val queryCode = URL_PWD_REGEX.find(url)?.groupValues?.getOrNull(1).orEmpty()
        val code = explicitCode.ifBlank { queryCode }
        return DetectedShare(url = url, passcode = code, rawText = bounded)
    }
}

sealed class PublicExportResult {
    data class Exported(val uri: Uri) : PublicExportResult()
    data object NeedsLegacyStoragePermission : PublicExportResult()
    data object SourceMissing : PublicExportResult()
    data class SourceCorrupted(val expectedBytes: Long, val actualBytes: Long) : PublicExportResult()
    data class DirectoryUnavailable(val dirPath: String, val reason: String) : PublicExportResult()
}

data class StagedUploadBatch(
    val batchDir: File,
    val paths: List<String>,
    val fileCount: Int,
)

/** Abstraction used for iterative tree staging so JVM unit tests can exercise deep trees and failure rollback. */
internal interface StagingTreeNode {
    val id: String
    val name: String?
    val isDirectory: Boolean
    val isFile: Boolean
    fun listChildren(): List<StagingTreeNode>
    fun openInputStream(): InputStream?
}

class AndroidStorageHelper(private val context: Context) {
    fun needsLegacyPublicStoragePermission(): Boolean =
        needsLegacyPublicStoragePermission(context)

    fun readClipboardShare(): ShareLinkDetector.DetectedShare? {
        val cm = context.getSystemService(Context.CLIPBOARD_SERVICE) as? ClipboardManager ?: return null
        val clip = cm.primaryClip ?: return null
        if (clip.itemCount <= 0) return null
        val text = clip.getItemAt(0).coerceToText(context)?.toString()
        return ShareLinkDetector.detect(text)
    }

    fun copyText(label: String, text: String) {
        val cm = context.getSystemService(Context.CLIPBOARD_SERVICE) as? ClipboardManager ?: return
        cm.setPrimaryClip(ClipData.newPlainText(label, text))
    }

    fun resolveDisplayName(uri: Uri): String {
        if (uri.scheme == "file") {
            return File(uri.path.orEmpty()).name.ifBlank { "file_${System.currentTimeMillis()}" }
        }
        context.contentResolver.query(uri, arrayOf(OpenableColumns.DISPLAY_NAME), null, null, null)?.use { c ->
            if (c.moveToFirst()) {
                val idx = c.getColumnIndex(OpenableColumns.DISPLAY_NAME)
                if (idx >= 0) {
                    val name = c.getString(idx)
                    if (!name.isNullOrBlank()) return sanitizeFilename(name)
                }
            }
        }
        return sanitizeFilename(uri.lastPathSegment?.substringAfterLast('/') ?: "upload_${System.currentTimeMillis()}")
    }

    suspend fun stageUrisForUploadBatch(uris: List<Uri>, stagingRoot: File): StagedUploadBatch = withContext(Dispatchers.IO) {
        val batchDir = File(stagingRoot, UUID.randomUUID().toString()).apply {
            if (!mkdirs() && !isDirectory) {
                throw IOException("无法创建上传暂存目录：$absolutePath")
            }
        }
        val stagedPaths = mutableListOf<String>()
        try {
            for (uri in uris) {
                currentCoroutineContext().ensureActive()
                val name = resolveDisplayName(uri)
                val target = uniqueFile(batchDir, name)
                val stream = context.contentResolver.openInputStream(uri)
                    ?: throw IOException("无法读取所选文件「$name」（系统返回空流）")
                stream.use { input ->
                    target.outputStream().use { output ->
                        copyStreamCancellable(input, output)
                    }
                }
                stagedPaths.add(target.absolutePath)
            }
            if (stagedPaths.isEmpty()) {
                throw IOException("未读取到有效文件内容")
            }
            StagedUploadBatch(batchDir = batchDir, paths = stagedPaths, fileCount = stagedPaths.size)
        } catch (t: Throwable) {
            runCatching { batchDir.deleteRecursively() }
            throw t
        }
    }

    suspend fun stageUrisForUpload(uris: List<Uri>, stagingRoot: File): List<String> =
        stageUrisForUploadBatch(uris, stagingRoot).paths

    suspend fun stageDocumentTreeForUploadBatch(treeUri: Uri, stagingRoot: File): StagedUploadBatch? = withContext(Dispatchers.IO) {
        val docRoot = DocumentFile.fromTreeUri(context, treeUri) ?: return@withContext null
        val rootAdapter = DocumentFileNode(docRoot, context)
        stageTreeNodeForUpload(rootAdapter, stagingRoot)
    }

    suspend fun stageDocumentTreeForUpload(treeUri: Uri, stagingRoot: File): String? =
        stageDocumentTreeForUploadBatch(treeUri, stagingRoot)?.paths?.firstOrNull()

    private class DocumentFileNode(
        private val doc: DocumentFile,
        private val context: Context,
    ) : StagingTreeNode {
        override val id: String get() = doc.uri.toString()
        override val name: String? get() = doc.name
        override val isDirectory: Boolean get() = doc.isDirectory
        override val isFile: Boolean get() = doc.isFile
        override fun listChildren(): List<StagingTreeNode> = doc.listFiles().map { DocumentFileNode(it, context) }
        override fun openInputStream(): InputStream? = context.contentResolver.openInputStream(doc.uri)
    }

    suspend fun exportToPublicDownloadsResult(
        localFilePath: String,
        expectedSize: Long? = null,
        sizeKnown: Boolean = expectedSize != null && expectedSize >= 0L,
    ): PublicExportResult = withContext(Dispatchers.IO) {
        val src = File(localFilePath)
        if (!src.isFile) return@withContext PublicExportResult.SourceMissing
        val checkSize = sizeKnown && expectedSize != null && expectedSize >= 0L
        val mime = guessMime(src.name)

        FileInputStream(src).use { input ->
            val initialSize = runCatching { input.channel.size() }.getOrElse { src.length() }
            if (checkSize && initialSize != expectedSize) {
                return@withContext PublicExportResult.SourceCorrupted(expectedSize!!, initialSize)
            }

            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
                val values = ContentValues().apply {
                    put(MediaStore.Downloads.DISPLAY_NAME, src.name)
                    put(MediaStore.Downloads.MIME_TYPE, mime)
                    put(MediaStore.Downloads.RELATIVE_PATH, "${Environment.DIRECTORY_DOWNLOADS}/QuarkDriveLite")
                    put(MediaStore.Downloads.IS_PENDING, 1)
                }
                val resolver = context.contentResolver
                val uri = resolver.insert(MediaStore.Downloads.EXTERNAL_CONTENT_URI, values)
                    ?: throw IllegalStateException("系统下载目录写入接口返回空句柄")
                try {
                    val copied = resolver.openOutputStream(uri)?.use { out ->
                        copyStreamCounting(input, out)
                    } ?: throw IllegalStateException("无法打开系统下载目录输出流")
                    if (checkSize && copied != expectedSize) {
                        runCatching { resolver.delete(uri, null, null) }
                        return@withContext PublicExportResult.SourceCorrupted(expectedSize!!, copied)
                    }
                    val done = ContentValues().apply { put(MediaStore.Downloads.IS_PENDING, 0) }
                    val updatedRows = resolver.update(uri, done, null, null)
                    if (updatedRows <= 0) {
                        val stillPendingOrMissing = runCatching {
                            resolver.query(uri, arrayOf(MediaStore.Downloads.IS_PENDING), null, null, null)?.use { c ->
                                !c.moveToFirst() || c.getInt(0) != 0
                            } ?: true
                        }.getOrDefault(true)
                        if (stillPendingOrMissing) {
                            runCatching { resolver.delete(uri, null, null) }
                            throw IllegalStateException("系统下载目录发布失败（更新 0 行），请重试")
                        }
                    }
                    PublicExportResult.Exported(uri)
                } catch (t: Throwable) {
                    runCatching { resolver.delete(uri, null, null) }
                    throw t
                }
            } else {
                if (needsLegacyPublicStoragePermission()) {
                    return@withContext PublicExportResult.NeedsLegacyStoragePermission
                }
                val storageState = Environment.getExternalStorageState()
                if (storageState != Environment.MEDIA_MOUNTED) {
                    return@withContext PublicExportResult.DirectoryUnavailable(
                        dirPath = Environment.DIRECTORY_DOWNLOADS,
                        reason = "外部存储当前不可用（状态：$storageState）",
                    )
                }
                @Suppress("DEPRECATION")
                val pubDir = File(Environment.getExternalStoragePublicDirectory(Environment.DIRECTORY_DOWNLOADS), "QuarkDriveLite")
                if (pubDir.exists() && !pubDir.isDirectory) {
                    return@withContext PublicExportResult.DirectoryUnavailable(
                        dirPath = pubDir.absolutePath,
                        reason = "目标路径已被同名文件占用，无法创建下载目录",
                    )
                }
                val dirReady = runCatching { (pubDir.isDirectory || pubDir.mkdirs()) && pubDir.isDirectory && pubDir.canWrite() }.getOrDefault(false)
                if (!dirReady) {
                    return@withContext PublicExportResult.DirectoryUnavailable(
                        dirPath = pubDir.absolutePath,
                        reason = "系统下载目录不可写，请检查存储空间或选择其他导出方式",
                    )
                }
                val target = uniqueFile(pubDir, src.name)
                try {
                    val copied = target.outputStream().use { out ->
                        copyStreamCounting(input, out)
                    }
                    if (checkSize && copied != expectedSize) {
                        runCatching { target.delete() }
                        return@withContext PublicExportResult.SourceCorrupted(expectedSize!!, copied)
                    }
                } catch (t: Throwable) {
                    runCatching { target.delete() }
                    throw t
                }
                val uri = runCatching {
                    FileProvider.getUriForFile(context, "${context.packageName}.fileprovider", target.canonicalFile)
                }.getOrElse { Uri.fromFile(target) }
                PublicExportResult.Exported(uri)
            }
        }
    }

    suspend fun exportToPublicDownloads(
        localFilePath: String,
        expectedSize: Long? = null,
        sizeKnown: Boolean = expectedSize != null && expectedSize >= 0L,
    ): Uri? =
        when (val res = exportToPublicDownloadsResult(localFilePath, expectedSize, sizeKnown)) {
            is PublicExportResult.Exported -> res.uri
            PublicExportResult.NeedsLegacyStoragePermission,
            PublicExportResult.SourceMissing,
            is PublicExportResult.SourceCorrupted,
            is PublicExportResult.DirectoryUnavailable,
            -> null
        }

    fun openLocalFile(localFilePath: String): Boolean {
        val file = File(localFilePath)
        if (!file.isFile) return false
        return runCatching {
            val uri = FileProvider.getUriForFile(context, "${context.packageName}.fileprovider", file.canonicalFile)
            val intent = Intent(Intent.ACTION_VIEW).apply {
                setDataAndType(uri, guessMime(file.name))
                clipData = ClipData.newRawUri(file.name, uri)
                addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION or Intent.FLAG_ACTIVITY_NEW_TASK)
            }
            val chooser = Intent.createChooser(intent, "打开文件").apply {
                addFlags(Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_GRANT_READ_URI_PERMISSION)
            }
            context.startActivity(chooser)
            true
        }.getOrDefault(false)
    }

    fun shareLocalFile(localFilePath: String): Boolean {
        val file = File(localFilePath)
        if (!file.isFile) return false
        return runCatching {
            val uri = FileProvider.getUriForFile(context, "${context.packageName}.fileprovider", file.canonicalFile)
            val intent = Intent(Intent.ACTION_SEND).apply {
                type = guessMime(file.name)
                putExtra(Intent.EXTRA_STREAM, uri)
                clipData = ClipData.newRawUri(file.name, uri)
                addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION)
            }
            val chooser = Intent.createChooser(intent, "分享文件").apply {
                addFlags(Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_GRANT_READ_URI_PERMISSION)
            }
            context.startActivity(chooser)
            true
        }.getOrDefault(false)
    }

    companion object {
        fun requiresLegacyWriteExternalStorage(sdkInt: Int): Boolean =
            sdkInt in Build.VERSION_CODES.O..Build.VERSION_CODES.P

        fun needsLegacyPublicStoragePermission(context: Context): Boolean {
            if (!requiresLegacyWriteExternalStorage(Build.VERSION.SDK_INT)) return false
            return ContextCompat.checkSelfPermission(
                context,
                Manifest.permission.WRITE_EXTERNAL_STORAGE,
            ) != PackageManager.PERMISSION_GRANTED
        }

        fun sanitizeFilename(name: String): String {
            val cleaned = name
                .replace(Regex("""[/\\:*?"<>|\u0000-\u001F]"""), "_")
                .trim()
            return if (cleaned.isBlank() || cleaned == "." || cleaned == ".." || cleaned.all { it == '.' }) {
                "file"
            } else {
                cleaned
            }
        }

        fun guessMime(filename: String): String {
            val ext = filename.substringAfterLast('.', "").lowercase()
            return MimeTypeMap.getSingleton().getMimeTypeFromExtension(ext) ?: "application/octet-stream"
        }

        internal suspend fun stageTreeNodeForUpload(
            root: StagingTreeNode,
            stagingRoot: File,
        ): StagedUploadBatch {
            val rootName = sanitizeFilename(root.name ?: "folder_${System.currentTimeMillis()}")
            val batchDir = File(stagingRoot, UUID.randomUUID().toString())
            val targetRoot = File(batchDir, rootName)
            if (!targetRoot.mkdirs() && !targetRoot.isDirectory) {
                throw IOException("无法创建文件夹暂存目录：${targetRoot.absolutePath}")
            }
            var copiedFiles = 0
            val visitedDirs = HashSet<String>()
            val queue = ArrayDeque<Triple<StagingTreeNode, File, String>>()
            visitedDirs.add(root.id)
            queue.addLast(Triple(root, targetRoot, rootName))

            try {
                while (queue.isNotEmpty()) {
                    currentCoroutineContext().ensureActive()
                    val (dirNode, destDir, relPrefix) = queue.removeFirst()
                    val children = try {
                        dirNode.listChildren()
                    } catch (e: Throwable) {
                        throw IOException("无法读取子目录「$relPrefix」：${e.message ?: "权限不足或目录不可用"}", e)
                    }
                    val allocatedDirNames = HashSet<String>()
                    for (child in children) {
                        currentCoroutineContext().ensureActive()
                        val rawName = child.name
                        if (rawName.isNullOrBlank()) {
                            throw IOException("目录「$relPrefix」中存在无名称条目，已中止上传以避免漏传")
                        }
                        val safeName = sanitizeFilename(rawName)
                        val childRel = "$relPrefix/$safeName"
                        if (child.isDirectory) {
                            if (!visitedDirs.add(child.id)) {
                                // Skip cyclic symlink / document provider loop safely without infinite recursion
                                continue
                            }
                            val subDir = uniqueDir(destDir, safeName, allocatedDirNames)
                            if (!subDir.mkdirs() && !subDir.isDirectory) {
                                throw IOException("无法创建暂存子目录「$childRel」")
                            }
                            queue.addLast(Triple(child, subDir, childRel))
                        } else if (child.isFile) {
                            val outFile = uniqueFile(destDir, safeName)
                            val stream = child.openInputStream()
                                ?: throw IOException("无法读取文件「$childRel」（文件不可读或权限已失效）")
                            stream.use { input ->
                                outFile.outputStream().use { output ->
                                    copyStreamCancellable(input, output)
                                }
                            }
                            copiedFiles++
                        } else {
                            // Unclassified SAF document node (!isDirectory && !isFile):
                            // probe file stream first, then child listing, else fail and roll back batch.
                            val probedStream = runCatching { child.openInputStream() }.getOrNull()
                            if (probedStream != null) {
                                val outFile = uniqueFile(destDir, safeName)
                                probedStream.use { input ->
                                    outFile.outputStream().use { output ->
                                        copyStreamCancellable(input, output)
                                    }
                                }
                                copiedFiles++
                            } else {
                                val probedChildren = runCatching { child.listChildren() }.getOrNull()
                                if (!probedChildren.isNullOrEmpty()) {
                                    if (!visitedDirs.add(child.id)) {
                                        continue
                                    }
                                    val subDir = uniqueDir(destDir, safeName, allocatedDirNames)
                                    if (!subDir.mkdirs() && !subDir.isDirectory) {
                                        throw IOException("无法创建暂存子目录「$childRel」")
                                    }
                                    queue.addLast(Triple(child, subDir, childRel))
                                } else {
                                    throw IOException("无法识别节点类型或无法读取: $childRel")
                                }
                            }
                        }
                    }
                }
                return StagedUploadBatch(
                    batchDir = batchDir,
                    paths = listOf(targetRoot.absolutePath),
                    fileCount = copiedFiles,
                )
            } catch (t: Throwable) {
                runCatching { batchDir.deleteRecursively() }
                throw t
            }
        }

        private suspend fun copyStreamCancellable(input: InputStream, output: OutputStream): Long {
            val buf = ByteArray(64 * 1024)
            var total = 0L
            while (true) {
                currentCoroutineContext().ensureActive()
                val n = input.read(buf)
                if (n < 0) break
                if (n > 0) {
                    output.write(buf, 0, n)
                    total += n
                }
            }
            return total
        }

        internal fun copyStreamCounting(input: InputStream, output: OutputStream): Long {
            val buf = ByteArray(64 * 1024)
            var total = 0L
            while (true) {
                val n = input.read(buf)
                if (n < 0) break
                if (n > 0) {
                    output.write(buf, 0, n)
                    total += n
                }
            }
            return total
        }

        internal fun uniqueDir(parent: File, name: String, allocated: MutableSet<String>): File {
            var candidateName = name
            var candidate = File(parent, candidateName)
            var i = 1
            while (candidate.exists() || !allocated.add(candidateName.lowercase())) {
                candidateName = "${name}_$i"
                candidate = File(parent, candidateName)
                i++
            }
            return candidate
        }

        internal fun uniqueFile(dir: File, name: String): File {
            var candidate = File(dir, name)
            if (!candidate.exists()) return candidate
            val dotIdx = name.lastIndexOf('.')
            val base = if (dotIdx > 0) name.substring(0, dotIdx) else name
            val ext = if (dotIdx > 0) name.substring(dotIdx) else ""
            var i = 1
            while (candidate.exists()) {
                candidate = File(dir, "${base}_$i$ext")
                i++
            }
            return candidate
        }
    }
}
