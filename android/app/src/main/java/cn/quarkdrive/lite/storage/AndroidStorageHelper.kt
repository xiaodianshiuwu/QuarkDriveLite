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
import kotlinx.coroutines.withContext
import java.io.File
import java.io.FileInputStream
import java.util.UUID

object ShareLinkDetector {
    private val SHARE_URL_REGEX = Regex("""https?://pan\.quark\.cn/s/[A-Za-z0-9_-]{6,64}""")
    private val PASSCODE_REGEX = Regex("""(?:提取码|密码|口令)\s*[:：]?\s*([A-Za-z0-9]{4})""")

    data class DetectedShare(val url: String, val passcode: String, val rawText: String)

    fun detect(raw: String?): DetectedShare? {
        if (raw.isNullOrBlank()) return null
        val bounded = if (raw.length > 4096) raw.substring(0, 4096) else raw
        val match = SHARE_URL_REGEX.find(bounded) ?: return null
        val code = PASSCODE_REGEX.find(bounded)?.groupValues?.getOrNull(1).orEmpty()
        return DetectedShare(url = match.value, passcode = code, rawText = bounded)
    }
}

sealed class PublicExportResult {
    data class Exported(val uri: Uri) : PublicExportResult()
    data object NeedsLegacyStoragePermission : PublicExportResult()
    data object SourceMissing : PublicExportResult()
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

    suspend fun stageUrisForUpload(uris: List<Uri>, stagingRoot: File): List<String> = withContext(Dispatchers.IO) {
        val batchDir = File(stagingRoot, UUID.randomUUID().toString()).apply { mkdirs() }
        val stagedPaths = mutableListOf<String>()
        for (uri in uris) {
            val name = resolveDisplayName(uri)
            val target = uniqueFile(batchDir, name)
            context.contentResolver.openInputStream(uri)?.use { input ->
                target.outputStream().use { output ->
                    input.copyTo(output, bufferSize = 64 * 1024)
                }
                stagedPaths.add(target.absolutePath)
            }
        }
        stagedPaths
    }

    suspend fun stageDocumentTreeForUpload(treeUri: Uri, stagingRoot: File): String? = withContext(Dispatchers.IO) {
        val docRoot = DocumentFile.fromTreeUri(context, treeUri) ?: return@withContext null
        val rootName = sanitizeFilename(docRoot.name ?: "folder_${System.currentTimeMillis()}")
        val batchDir = File(stagingRoot, UUID.randomUUID().toString())
        val targetRoot = File(batchDir, rootName).apply { mkdirs() }
        copyDocumentRecursive(docRoot, targetRoot)
        targetRoot.absolutePath
    }

    private fun copyDocumentRecursive(node: DocumentFile, destDir: File, depth: Int = 0) {
        if (depth >= 32) return
        for (child in node.listFiles()) {
            val safeName = sanitizeFilename(child.name ?: continue)
            if (child.isDirectory) {
                val sub = File(destDir, safeName).apply { mkdirs() }
                copyDocumentRecursive(child, sub, depth + 1)
            } else if (child.isFile) {
                val outFile = uniqueFile(destDir, safeName)
                context.contentResolver.openInputStream(child.uri)?.use { input ->
                    outFile.outputStream().use { output ->
                        input.copyTo(output, bufferSize = 64 * 1024)
                    }
                }
            }
        }
    }

    suspend fun exportToPublicDownloadsResult(localFilePath: String): PublicExportResult = withContext(Dispatchers.IO) {
        val src = File(localFilePath)
        if (!src.isFile) return@withContext PublicExportResult.SourceMissing
        val mime = guessMime(src.name)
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
                resolver.openOutputStream(uri)?.use { out ->
                    FileInputStream(src).use { input -> input.copyTo(out, bufferSize = 64 * 1024) }
                } ?: throw IllegalStateException("无法打开系统下载目录输出流")
                val done = ContentValues().apply { put(MediaStore.Downloads.IS_PENDING, 0) }
                resolver.update(uri, done, null, null)
                PublicExportResult.Exported(uri)
            } catch (t: Throwable) {
                resolver.delete(uri, null, null)
                throw t
            }
        } else {
            if (needsLegacyPublicStoragePermission()) {
                return@withContext PublicExportResult.NeedsLegacyStoragePermission
            }
            @Suppress("DEPRECATION")
            val pubDir = File(Environment.getExternalStoragePublicDirectory(Environment.DIRECTORY_DOWNLOADS), "QuarkDriveLite")
            val canWritePublic = runCatching { pubDir.mkdirs() || pubDir.exists() }.getOrDefault(false) && pubDir.canWrite()
            if (!canWritePublic) {
                return@withContext PublicExportResult.NeedsLegacyStoragePermission
            }
            val target = uniqueFile(pubDir, src.name)
            src.copyTo(target, overwrite = false)
            val uri = runCatching {
                FileProvider.getUriForFile(context, "${context.packageName}.fileprovider", target)
            }.getOrElse { Uri.fromFile(target) }
            PublicExportResult.Exported(uri)
        }
    }

    suspend fun exportToPublicDownloads(localFilePath: String): Uri? =
        when (val res = exportToPublicDownloadsResult(localFilePath)) {
            is PublicExportResult.Exported -> res.uri
            PublicExportResult.NeedsLegacyStoragePermission,
            PublicExportResult.SourceMissing,
            -> null
        }

    fun openLocalFile(localFilePath: String): Boolean {
        val file = File(localFilePath)
        if (!file.isFile) return false
        val uri = FileProvider.getUriForFile(context, "${context.packageName}.fileprovider", file)
        val intent = Intent(Intent.ACTION_VIEW).apply {
            setDataAndType(uri, guessMime(file.name))
            addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION or Intent.FLAG_ACTIVITY_NEW_TASK)
        }
        return runCatching {
            context.startActivity(Intent.createChooser(intent, "打开文件").addFlags(Intent.FLAG_ACTIVITY_NEW_TASK))
            true
        }.getOrDefault(false)
    }

    fun shareLocalFile(localFilePath: String): Boolean {
        val file = File(localFilePath)
        if (!file.isFile) return false
        val uri = FileProvider.getUriForFile(context, "${context.packageName}.fileprovider", file)
        val intent = Intent(Intent.ACTION_SEND).apply {
            type = guessMime(file.name)
            putExtra(Intent.EXTRA_STREAM, uri)
            addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION)
        }
        return runCatching {
            context.startActivity(Intent.createChooser(intent, "分享文件").addFlags(Intent.FLAG_ACTIVITY_NEW_TASK))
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
                .trimStart('.')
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

        private fun uniqueFile(dir: File, name: String): File {
            var candidate = File(dir, name)
            if (!candidate.exists()) return candidate
            val base = name.substringBeforeLast('.', name)
            val ext = if (name.contains('.')) ".${name.substringAfterLast('.')}" else ""
            var i = 1
            while (candidate.exists()) {
                candidate = File(dir, "${base}_$i$ext")
                i++
            }
            return candidate
        }
    }
}
