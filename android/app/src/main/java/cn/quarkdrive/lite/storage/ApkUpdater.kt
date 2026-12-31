package cn.quarkdrive.lite.storage

import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.net.Uri
import android.os.Build
import android.provider.Settings
import androidx.core.content.FileProvider
import cn.quarkdrive.lite.data.optNonNullString
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.currentCoroutineContext
import kotlinx.coroutines.ensureActive
import kotlinx.coroutines.withContext
import org.json.JSONArray
import java.io.File
import java.io.FileOutputStream
import java.net.HttpURLConnection
import java.net.URL
import java.security.MessageDigest

data class GitHubAndroidRelease(
    val version: String,
    val tag: String,
    val title: String,
    val changelog: String,
    val htmlUrl: String,
    val apkFilename: String,
    val apkDownloadUrl: String,
    val apkSize: Long,
    val expectedSha256: String,
)

/**
 * Clean 1-click APK installer & verified downloader for Android:
 * - Verifies SHA-256 of any downloaded APK before invoking the system package installer.
 * - Supports both official Hub Ed25519-verified packages and GitHub Releases fallback with SHA256SUMS.txt check.
 * - Automatically prompts for unknown-source install permission if not yet granted.
 * - Cleans up stale update APKs in `cacheDir/updates` on app launch so no old packages linger.
 */
object ApkUpdater {
    private const val UPDATE_CACHE_DIR = "updates"
    private const val GITHUB_RELEASES_API = "https://api.github.com/repos/xiaodianshiuwu/QuarkDriveLite/releases?per_page=10"
    private const val ALLOWED_GITHUB_HOST = "github.com"
    private const val ALLOWED_GITHUB_API_HOST = "api.github.com"
    private const val ALLOWED_GITHUB_OBJECTS_SUFFIX = ".githubusercontent.com"

    fun updateDir(context: Context): File = File(context.cacheDir, UPDATE_CACHE_DIR).apply {
        if (!exists()) mkdirs()
    }

    fun pruneOldUpdateApks(context: Context) {
        val dir = File(context.cacheDir, UPDATE_CACHE_DIR)
        if (!dir.isDirectory) return
        dir.listFiles()?.forEach { file ->
            if (file.isFile && (file.name.endsWith(".apk", ignoreCase = true) || file.name.endsWith(".part", ignoreCase = true))) {
                runCatching { file.delete() }
            }
        }
    }

    /**
     * SemVer comparison supporting pre-release tags such as `1.6.0-beta.2 > 1.6.0-beta.1` and `1.6.0 > 1.6.0-beta.2`.
     */
    fun isNewerVersion(remote: String, current: String): Boolean {
        val r = parseSemVer(remote) ?: return false
        val c = parseSemVer(current) ?: return false
        if (r.major != c.major) return r.major > c.major
        if (r.minor != c.minor) return r.minor > c.minor
        if (r.patch != c.patch) return r.patch > c.patch
        if (r.pre.isEmpty() && c.pre.isEmpty()) return false
        if (r.pre.isEmpty()) return true
        if (c.pre.isEmpty()) return false
        val maxLen = maxOf(r.pre.size, c.pre.size)
        for (i in 0 until maxLen) {
            val rp = r.pre.getOrNull(i) ?: return false
            val cp = c.pre.getOrNull(i) ?: return true
            val ri = rp.toLongOrNull()
            val ci = cp.toLongOrNull()
            val cmp = when {
                ri != null && ci != null -> ri.compareTo(ci)
                ri != null -> -1
                ci != null -> 1
                else -> rp.compareTo(cp)
            }
            if (cmp != 0) return cmp > 0
        }
        return false
    }

    private data class SemVer(val major: Int, val minor: Int, val patch: Int, val pre: List<String>)

    private fun parseSemVer(raw: String): SemVer? {
        val cleaned = raw.trim().removePrefix("v").removePrefix("V")
        if (cleaned.isEmpty()) return null
        val withoutBuild = cleaned.substringBefore('+')
        val core = withoutBuild.substringBefore('-')
        val preStr = withoutBuild.substringAfter('-', "")
        val nums = core.split('.')
        if (nums.size < 2) return null
        val major = nums[0].toIntOrNull() ?: return null
        val minor = nums[1].toIntOrNull() ?: return null
        val patch = nums.getOrNull(2)?.toIntOrNull() ?: 0
        val pre = if (preStr.isBlank()) emptyList() else preStr.split('.').filter { it.isNotBlank() }
        return SemVer(major, minor, patch, pre)
    }

    fun parseSha256Sums(content: String, targetFilename: String): String {
        val want = targetFilename.trim()
        for (line in content.lineSequence()) {
            val trimmed = line.trim()
            if (trimmed.isEmpty() || trimmed.startsWith('#')) continue
            val parts = trimmed.split(Regex("\\s+"), limit = 2)
            if (parts.size == 2) {
                val hex = parts[0].trim().lowercase()
                val name = parts[1].trim().removePrefix("*").substringAfterLast('/')
                if (hex.length == 64 && hex.all { it in '0'..'9' || it in 'a'..'f' } && name == want) {
                    return hex
                }
            }
        }
        return ""
    }

    fun extractVersionFromApkFilename(filename: String): String {
        val m = Regex("""QuarkDriveLite-([0-9]+\.[0-9]+\.[0-9]+(?:-[A-Za-z0-9.]+)?)-Android""", RegexOption.IGNORE_CASE)
            .find(filename)
        return m?.groupValues?.getOrNull(1).orEmpty()
    }

    suspend fun fetchLatestGitHubAndroidRelease(includePrerelease: Boolean): GitHubAndroidRelease? = withContext(Dispatchers.IO) {
        val raw = httpGetString(GITHUB_RELEASES_API) ?: return@withContext null
        val arr = JSONArray(raw)
        var best: GitHubAndroidRelease? = null
        for (i in 0 until arr.length()) {
            val rel = arr.optJSONObject(i) ?: continue
            if (rel.optBoolean("draft", false)) continue
            if (!includePrerelease && rel.optBoolean("prerelease", false)) continue
            val assets = rel.optJSONArray("assets") ?: continue
            var apkName = ""
            var apkUrl = ""
            var apkSize = 0L
            var sumsUrl = ""
            for (j in 0 until assets.length()) {
                val a = assets.optJSONObject(j) ?: continue
                val name = a.optNonNullString("name")
                val dl = a.optNonNullString("browser_download_url")
                if (name.endsWith("-Android-universal.apk", ignoreCase = true) && isTrustedDownloadUrl(dl)) {
                    apkName = name
                    apkUrl = dl
                    apkSize = a.optLong("size", 0L)
                } else if (name == "SHA256SUMS.txt" && isTrustedDownloadUrl(dl)) {
                    sumsUrl = dl
                }
            }
            if (apkUrl.isEmpty()) continue
            val tag = rel.optNonNullString("tag_name")
            val ver = extractVersionFromApkFilename(apkName).ifBlank { tag.removePrefix("v") }
            if (ver.isBlank()) continue
            if (best == null || isNewerVersion(ver, best.version)) {
                val sha = if (sumsUrl.isNotEmpty()) {
                    runCatching { httpGetString(sumsUrl)?.let { parseSha256Sums(it, apkName) }.orEmpty() }
                        .getOrDefault("")
                } else {
                    ""
                }
                best = GitHubAndroidRelease(
                    version = ver,
                    tag = tag,
                    title = rel.optNonNullString("name").ifBlank { "v$ver" },
                    changelog = rel.optNonNullString("body"),
                    htmlUrl = rel.optNonNullString("html_url").ifBlank { "https://github.com/xiaodianshiuwu/QuarkDriveLite/releases" },
                    apkFilename = apkName,
                    apkDownloadUrl = apkUrl,
                    apkSize = apkSize,
                    expectedSha256 = sha,
                )
            }
        }
        best
    }

    suspend fun downloadAndVerifyApk(
        context: Context,
        downloadUrl: String,
        filename: String,
        expectedSha256: String,
        onProgress: (downloaded: Long, total: Long, percent: Int) -> Unit,
    ): File = withContext(Dispatchers.IO) {
        require(isTrustedDownloadUrl(downloadUrl)) { "不受信任的更新包下载地址" }
        val expected = expectedSha256.trim().lowercase()
        require(expected.length == 64 && expected.all { it in '0'..'9' || it in 'a'..'f' }) {
            "缺少有效 SHA-256 校验值，已拒绝下载未验签安装包"
        }
        val safeName = AndroidStorageHelper.sanitizeFilename(filename).let {
            if (it.endsWith(".apk", ignoreCase = true)) it else "$it.apk"
        }
        val dir = updateDir(context)
        val finalFile = File(dir, safeName)
        if (finalFile.isFile && verifySha256(finalFile, expected)) {
            onProgress(finalFile.length(), finalFile.length(), 100)
            return@withContext finalFile
        }
        val partFile = File(dir, "$safeName.part")
        if (partFile.exists()) partFile.delete()

        val conn = openRedirectedHttps(downloadUrl)
        try {
            val code = conn.responseCode
            if (code !in 200..299) error("下载更新包失败（HTTP $code）")
            val total = conn.contentLengthLong
            val digest = MessageDigest.getInstance("SHA-256")
            var downloaded = 0L
            var lastEmit = 0L
            conn.inputStream.buffered(64 * 1024).use { input ->
                FileOutputStream(partFile).use { output ->
                    val buf = ByteArray(64 * 1024)
                    while (true) {
                        currentCoroutineContext().ensureActive()
                        val n = input.read(buf)
                        if (n <= 0) break
                        output.write(buf, 0, n)
                        digest.update(buf, 0, n)
                        downloaded += n
                        val now = System.currentTimeMillis()
                        if (now - lastEmit >= 120L) {
                            val pct = if (total > 0L) ((downloaded * 100L) / total).toInt().coerceIn(0, 99) else 0
                            onProgress(downloaded, total, pct)
                            lastEmit = now
                        }
                    }
                    output.fd.sync()
                }
            }
            val actual = digest.digest().joinToString("") { "%02x".format(it) }
            if (actual != expected) {
                partFile.delete()
                error("更新包 SHA-256 校验失败，已自动丢弃")
            }
            if (finalFile.exists()) finalFile.delete()
            if (!partFile.renameTo(finalFile)) {
                partFile.copyTo(finalFile, overwrite = true)
                partFile.delete()
            }
            onProgress(downloaded, if (total > 0L) total else downloaded, 100)
            finalFile
        } catch (t: Throwable) {
            runCatching { partFile.delete() }
            throw t
        } finally {
            conn.disconnect()
        }
    }

    private val REDIRECT_STATUS_CODES = setOf(301, 302, 303, 307, 308)

    internal fun isRedirectStatus(code: Int): Boolean = code in REDIRECT_STATUS_CODES

    internal fun resolveHttpsRedirect(currentUrl: String, locationHeader: String): String {
        val loc = locationHeader.trim()
        require(loc.isNotEmpty()) { "更新跳转地址为空" }
        val resolved = URL(URL(currentUrl), loc)
        require(resolved.protocol.equals("https", ignoreCase = true)) { "更新跳转链接非 HTTPS" }
        return resolved.toString()
    }

    internal fun isTrustedDownloadUrl(rawUrl: String): Boolean {
        val u = runCatching { URL(rawUrl) }.getOrNull() ?: return false
        if (!u.protocol.equals("https", ignoreCase = true)) return false
        val host = u.host.lowercase()
        return host == ALLOWED_GITHUB_HOST || host.endsWith(ALLOWED_GITHUB_OBJECTS_SUFFIX)
    }

    private fun isTrustedGitHubApiUrl(rawUrl: String): Boolean {
        val u = runCatching { URL(rawUrl) }.getOrNull() ?: return false
        if (!u.protocol.equals("https", ignoreCase = true)) return false
        return u.host.lowercase() == ALLOWED_GITHUB_API_HOST
    }

    internal fun resolveTrustedHttpsRedirect(
        currentUrl: String,
        locationHeader: String,
        allowApiHost: Boolean = false,
    ): String {
        val next = resolveHttpsRedirect(currentUrl, locationHeader)
        val trusted = isTrustedDownloadUrl(next) || (allowApiHost && isTrustedGitHubApiUrl(next))
        require(trusted) { "更新跳转地址不受信任" }
        return next
    }

    private fun openRedirectedHttps(initialUrl: String, allowApiHost: Boolean = false): HttpURLConnection {
        var current = initialUrl
        val initialTrusted = isTrustedDownloadUrl(current) || (allowApiHost && isTrustedGitHubApiUrl(current))
        require(initialTrusted) { "不受信任的更新包下载地址" }
        repeat(5) {
            val conn = (URL(current).openConnection() as HttpURLConnection).apply {
                instanceFollowRedirects = false
                connectTimeout = 15_000
                readTimeout = 30_000
                setRequestProperty("User-Agent", "QuarkDriveLite-Android")
                setRequestProperty("Accept", "application/vnd.github+json, application/octet-stream, */*")
            }
            val code = conn.responseCode
            if (isRedirectStatus(code)) {
                val loc = conn.getHeaderField("Location").orEmpty()
                conn.disconnect()
                current = resolveTrustedHttpsRedirect(current, loc, allowApiHost = allowApiHost)
            } else {
                return conn
            }
        }
        error("更新下载跳转次数过多")
    }

    private fun httpGetString(url: String): String? {
        val conn = openRedirectedHttps(url, allowApiHost = true)
        return try {
            if (conn.responseCode !in 200..299) return null
            conn.inputStream.bufferedReader(Charsets.UTF_8).use { it.readText() }
        } finally {
            conn.disconnect()
        }
    }

    fun verifySha256(apkFile: File, expectedHex: String): Boolean {
        if (!apkFile.isFile) return false
        val normalized = expectedHex.trim().lowercase()
        if (normalized.length != 64) return false
        val digest = MessageDigest.getInstance("SHA-256")
        apkFile.inputStream().buffered().use { input ->
            val buf = ByteArray(64 * 1024)
            while (true) {
                val n = input.read(buf)
                if (n <= 0) break
                digest.update(buf, 0, n)
            }
        }
        val actual = digest.digest().joinToString("") { "%02x".format(it) }
        return actual == normalized
    }

    fun canInstallPackages(context: Context): Boolean {
        return if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
            context.packageManager.canRequestPackageInstalls()
        } else {
            true
        }
    }

    private fun signingDigests(pkgInfo: android.content.pm.PackageInfo?): Set<String> {
        if (pkgInfo == null) return emptySet()
        val sigs = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.P) {
            val info = pkgInfo.signingInfo ?: return emptySet()
            if (info.hasMultipleSigners()) info.apkContentsSigners else info.signingCertificateHistory
        } else {
            @Suppress("DEPRECATION")
            pkgInfo.signatures
        } ?: return emptySet()
        val md = MessageDigest.getInstance("SHA-256")
        return sigs.map { sig ->
            md.reset()
            md.digest(sig.toByteArray()).joinToString("") { "%02x".format(it) }
        }.toSet()
    }

    /**
     * Checks whether the downloaded APK shares a signing certificate with the installed app.
     * Returns false only when both signing sets are readable and disjoint.
     */
    fun isApkSignatureCompatible(context: Context, apkFile: File): Boolean {
        return runCatching {
            val pm = context.packageManager
            val flags = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.P) {
                PackageManager.GET_SIGNING_CERTIFICATES
            } else {
                @Suppress("DEPRECATION")
                PackageManager.GET_SIGNATURES
            }
            val installed = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
                pm.getPackageInfo(context.packageName, PackageManager.PackageInfoFlags.of(flags.toLong()))
            } else {
                @Suppress("DEPRECATION")
                pm.getPackageInfo(context.packageName, flags)
            }
            val archive = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
                pm.getPackageArchiveInfo(apkFile.absolutePath, PackageManager.PackageInfoFlags.of(flags.toLong()))
            } else {
                @Suppress("DEPRECATION")
                pm.getPackageArchiveInfo(apkFile.absolutePath, flags)
            }
            val installedDigests = signingDigests(installed)
            val archiveDigests = signingDigests(archive)
            if (installedDigests.isEmpty() || archiveDigests.isEmpty()) return@runCatching true
            installedDigests.intersect(archiveDigests).isNotEmpty()
        }.getOrDefault(true)
    }

    fun launchInstall(context: Context, apkFile: File): Result<Unit> = runCatching {
        require(apkFile.isFile) { "更新安装包不存在" }
        if (!isApkSignatureCompatible(context, apkFile)) {
            error("检测到安装包签名证书与当前已安装版本不一致（例如早期测试包迁移到正式签名）。请先将已下载文件导出到系统「下载」目录并记录设置，再卸载旧版后安装新 APK。")
        }
        if (!canInstallPackages(context) && Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
            val settingsIntent = Intent(
                Settings.ACTION_MANAGE_UNKNOWN_APP_SOURCES,
                Uri.parse("package:${context.packageName}"),
            ).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
            context.startActivity(settingsIntent)
            error("请先允许安装来自此应用的更新包，返回后再次点击即可一键升级")
        }
        val authority = "${context.packageName}.fileprovider"
        val uri = FileProvider.getUriForFile(context, authority, apkFile.canonicalFile)
        val intent = Intent(Intent.ACTION_VIEW).apply {
            setDataAndType(uri, "application/vnd.android.package-archive")
            addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
            addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION)
        }
        context.startActivity(intent)
    }
}

