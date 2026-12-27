package cn.quarkdrive.lite.storage

import android.content.Context
import android.content.Intent
import android.net.Uri
import android.os.Build
import android.provider.Settings
import androidx.core.content.FileProvider
import java.io.File
import java.security.MessageDigest

/**
 * Clean 1-click APK installer helper for Android:
 * - Verifies SHA-256 of any downloaded APK before invoking the system package installer.
 * - Automatically prompts for unknown-source install permission if not yet granted.
 * - Cleans up stale update APKs in `cacheDir/updates` on app launch so no old packages linger.
 */
object ApkUpdater {
    private const val UPDATE_CACHE_DIR = "updates"

    fun updateDir(context: Context): File = File(context.cacheDir, UPDATE_CACHE_DIR).apply {
        if (!exists()) mkdirs()
    }

    fun pruneOldUpdateApks(context: Context) {
        val dir = File(context.cacheDir, UPDATE_CACHE_DIR)
        if (!dir.isDirectory) return
        dir.listFiles()?.forEach { file ->
            if (file.isFile && file.name.endsWith(".apk", ignoreCase = true)) {
                runCatching { file.delete() }
            }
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

    fun launchInstall(context: Context, apkFile: File): Result<Unit> = runCatching {
        require(apkFile.isFile) { "更新安装包不存在" }
        if (!canInstallPackages(context) && Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
            val settingsIntent = Intent(
                Settings.ACTION_MANAGE_UNKNOWN_APP_SOURCES,
                Uri.parse("package:${context.packageName}"),
            ).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
            context.startActivity(settingsIntent)
            error("请先允许安装来自此应用的更新包，返回后再次点击即可一键升级")
        }
        val authority = "${context.packageName}.fileprovider"
        val uri = FileProvider.getUriForFile(context, authority, apkFile)
        val intent = Intent(Intent.ACTION_VIEW).apply {
            setDataAndType(uri, "application/vnd.android.package-archive")
            addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
            addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION)
        }
        context.startActivity(intent)
    }
}
