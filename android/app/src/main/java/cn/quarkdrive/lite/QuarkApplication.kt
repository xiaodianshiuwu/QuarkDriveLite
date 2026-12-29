package cn.quarkdrive.lite

import android.app.Application
import android.app.NotificationChannel
import android.app.NotificationManager
import android.content.Context
import android.os.Environment
import cn.quarkdrive.lite.data.AppInfo
import cn.quarkdrive.lite.data.QuarkRepository
import cn.quarkdrive.lite.storage.AndroidStorageHelper
import cn.quarkdrive.lite.storage.ApkUpdater
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock
import java.io.File

class QuarkApplication : Application() {
    val repository: QuarkRepository by lazy { QuarkRepository() }
    val storageHelper: AndroidStorageHelper by lazy { AndroidStorageHelper(this) }

    private val coreInitMutex = Mutex()

    @Volatile
    var isCoreInitialized: Boolean = false
        private set

    val profileDir: File
        get() = File(filesDir, "profile")

    val downloadDir: File
        get() = getExternalFilesDir(Environment.DIRECTORY_DOWNLOADS) ?: File(filesDir, "downloads")

    val cacheRootDir: File
        get() = cacheDir

    /**
     * Idempotent, mutex-guarded Rust core bootstrap safe to call from both UI (`MainViewModel`)
     * and background entrypoints (`TransferForegroundService`) after process death.
     */
    suspend fun ensureCoreInitialized(): AppInfo {
        if (isCoreInitialized) return repository.appInfo.value
        return coreInitMutex.withLock {
            if (isCoreInitialized) return@withLock repository.appInfo.value
            val info = repository.initialize(
                profileDir = profileDir.absolutePath,
                downloadDir = downloadDir.absolutePath,
                cacheDir = cacheRootDir.absolutePath,
            )
            isCoreInitialized = true
            info
        }
    }

    override fun onCreate() {
        super.onCreate()
        ApkUpdater.pruneOldUpdateApks(this)
        registerNotificationChannels()
    }

    private fun registerNotificationChannels() {
        val nm = getSystemService(Context.NOTIFICATION_SERVICE) as NotificationManager
        nm.createNotificationChannel(
            NotificationChannel(
                CHANNEL_TRANSFERS_ACTIVE,
                "后台传输进度",
                NotificationManager.IMPORTANCE_LOW,
            ).apply {
                description = "显示正在进行的上传与下载进度及实时速率"
                setShowBadge(false)
            },
        )
        nm.createNotificationChannel(
            NotificationChannel(
                CHANNEL_TRANSFERS_DONE,
                "传输完成通知",
                NotificationManager.IMPORTANCE_DEFAULT,
            ).apply {
                description = "上传或下载任务完成时提醒"
            },
        )
    }

    companion object {
        const val CHANNEL_TRANSFERS_ACTIVE = "qdl_transfers_active"
        const val CHANNEL_TRANSFERS_DONE = "qdl_transfers_done"
    }
}
