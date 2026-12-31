package cn.quarkdrive.lite.service

import android.app.Notification
import android.app.NotificationManager
import android.app.PendingIntent
import android.app.Service
import android.content.Context
import android.content.Intent
import android.content.pm.ServiceInfo
import android.net.wifi.WifiManager
import android.os.Build
import android.os.IBinder
import android.os.PowerManager
import android.os.SystemClock
import androidx.core.app.NotificationCompat
import cn.quarkdrive.lite.MainActivity
import cn.quarkdrive.lite.QuarkApplication
import cn.quarkdrive.lite.data.Formatters
import cn.quarkdrive.lite.data.QuarkRepository
import cn.quarkdrive.lite.data.TransferSummary
import cn.quarkdrive.lite.data.TransferTask
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.cancel
import kotlinx.coroutines.delay
import kotlinx.coroutines.isActive
import kotlinx.coroutines.launch
import kotlinx.coroutines.withTimeoutOrNull

/**
 * Pure formatting snapshot for transfer notifications, kept separate so JVM tests
 * can verify progress bar math, direction badges, ETA and multi-task expansion cleanly.
 */
data class TransferNotificationSnapshot(
    val title: String,
    val contentText: String,
    val subText: String?,
    val expandedLines: List<String>,
    val progress: Int,
    val indeterminate: Boolean,
    val isUploadOnly: Boolean,
)

sealed class PauseAllOutcome {
    data object ConfirmedPaused : PauseAllOutcome()
    data class PauseFailed(val message: String) : PauseAllOutcome()
    data class SyncFailedAfterPause(val message: String) : PauseAllOutcome()
    data class StillActiveAfterPause(val activeCount: Int) : PauseAllOutcome()
}

internal data class PauseNotificationSpec(
    val title: String,
    val text: String,
    val withResumeAction: Boolean,
    val withRetryPauseAction: Boolean,
    val stopForeground: Boolean,
)

internal suspend fun executePauseAllAndVerify(
    pauseAll: suspend () -> Unit,
    syncTransfers: suspend () -> List<TransferTask>,
): PauseAllOutcome {
    val pauseResult = runCatching { pauseAll() }
    if (pauseResult.isFailure) {
        val msg = pauseResult.exceptionOrNull()?.message?.takeIf { it.isNotBlank() } ?: "请打开应用重试"
        return PauseAllOutcome.PauseFailed(msg)
    }
    val syncResult = runCatching { syncTransfers() }
    if (syncResult.isFailure) {
        val msg = syncResult.exceptionOrNull()?.message?.takeIf { it.isNotBlank() } ?: "请打开应用核对传输状态"
        return PauseAllOutcome.SyncFailedAfterPause(msg)
    }
    val remainingActive = syncResult.getOrThrow().count { it.isActive }
    return if (remainingActive == 0) {
        PauseAllOutcome.ConfirmedPaused
    } else {
        PauseAllOutcome.StillActiveAfterPause(remainingActive)
    }
}

internal fun notificationSpecForPauseOutcome(
    outcome: PauseAllOutcome,
    fromTimeout: Boolean = false,
): PauseNotificationSpec = when (outcome) {
    PauseAllOutcome.ConfirmedPaused -> if (fromTimeout) {
        PauseNotificationSpec(
            title = "已达系统后台时长上限，传输已暂停",
            text = "点此回到应用一键续传（已保存断点进度）",
            withResumeAction = true,
            withRetryPauseAction = false,
            stopForeground = true,
        )
    } else {
        PauseNotificationSpec(
            title = "传输已全部暂停",
            text = "点击打开应用或直接恢复传输",
            withResumeAction = true,
            withRetryPauseAction = false,
            stopForeground = true,
        )
    }
    is PauseAllOutcome.PauseFailed -> if (fromTimeout) {
        PauseNotificationSpec(
            title = "已达系统后台时长上限，暂停传输失败",
            text = "错误：${outcome.message}（点此打开应用核对）",
            withResumeAction = false,
            withRetryPauseAction = false,
            stopForeground = true,
        )
    } else {
        PauseNotificationSpec(
            title = "暂停全部传输失败",
            text = "${outcome.message}（可点击重试或打开应用）",
            withResumeAction = false,
            withRetryPauseAction = true,
            stopForeground = false,
        )
    }
    is PauseAllOutcome.SyncFailedAfterPause -> if (fromTimeout) {
        PauseNotificationSpec(
            title = "已达系统后台时长上限，已发送暂停请求",
            text = "状态待同步（${outcome.message}），请打开应用确认",
            withResumeAction = true,
            withRetryPauseAction = false,
            stopForeground = true,
        )
    } else {
        PauseNotificationSpec(
            title = "已发送暂停请求，状态待同步",
            text = "${outcome.message}（点击打开应用核对队列）",
            withResumeAction = false,
            withRetryPauseAction = true,
            stopForeground = false,
        )
    }
    is PauseAllOutcome.StillActiveAfterPause -> if (fromTimeout) {
        PauseNotificationSpec(
            title = "已达系统后台时长上限，仍有 ${outcome.activeCount} 项未暂停",
            text = "请打开应用查看并手动暂停",
            withResumeAction = false,
            withRetryPauseAction = false,
            stopForeground = true,
        )
    } else {
        PauseNotificationSpec(
            title = "部分任务未能暂停（仍有 ${outcome.activeCount} 项运行中）",
            text = "请点击重试或打开应用处理",
            withResumeAction = false,
            withRetryPauseAction = true,
            stopForeground = false,
        )
    }
}

object TransferNotificationFormatter {
    fun formatActive(activeTasks: List<TransferTask>, summary: TransferSummary): TransferNotificationSnapshot {
        val downloads = activeTasks.count { !it.isUpload }
        val uploads = activeTasks.count { it.isUpload }
        val totalSize = activeTasks.sumOf { it.size.coerceAtLeast(0L) }
        val totalDone = activeTasks.sumOf { it.transferred.coerceAtLeast(0L) }
        val pct = if (totalSize > 0L) ((totalDone * 100L) / totalSize).toInt().coerceIn(0, 100) else 0
        val totalSpeed = (summary.downSpeed + summary.upSpeed).coerceAtLeast(0L)
        val remainingBytes = (totalSize - totalDone).coerceAtLeast(0L)
        val etaLabel = if (totalSpeed > 0L && remainingBytes > 0L) {
            Formatters.eta(remainingBytes, totalSpeed).takeIf { it.isNotBlank() && it != "--" }
        } else {
            null
        }

        val dirTag = when {
            downloads > 0 && uploads > 0 -> "↓$downloads · ↑$uploads"
            uploads > 0 -> if (uploads == 1) "上传中" else "上传 $uploads 项"
            else -> if (downloads == 1) "下载中" else "下载 $downloads 项"
        }

        val speedParts = buildList {
            if (summary.downSpeed > 0) add("↓ ${Formatters.speed(summary.downSpeed)}")
            if (summary.upSpeed > 0) add("↑ ${Formatters.speed(summary.upSpeed)}")
        }.joinToString(" · ").ifBlank { "连接中…" }

        val title = if (totalSize > 0L) "$dirTag $pct% · $speedParts" else "$dirTag · $speedParts"

        val primary = activeTasks.firstOrNull { it.status == "running" } ?: activeTasks.firstOrNull()
        val contentText = buildString {
            val headName = primary?.name.orEmpty()
            if (headName.isNotBlank()) {
                append(headName)
                if (activeTasks.size > 1) append(" 等 ${activeTasks.size} 项")
            } else {
                append("总进度 $pct%")
            }
        }

        val subParts = buildList {
            if (totalSize > 0L) {
                add("${Formatters.bytes(totalDone)} / ${Formatters.bytes(totalSize)}")
            }
            if (etaLabel != null) {
                add("剩余 $etaLabel")
            }
        }
        val subText = subParts.takeIf { it.isNotEmpty() }?.joinToString(" · ")

        val expandedLines = activeTasks.take(4).map { task ->
            val arrow = if (task.isUpload) "↑" else "↓"
            val itemPct = (task.progress * 100f).toInt().coerceIn(0, 100)
            val spd = if (task.speed > 0L) " · ${Formatters.speed(task.speed)}" else ""
            val stateLabel = if (task.status == "pending") "排队中" else "$itemPct%$spd"
            "$arrow ${task.name.ifBlank { task.id }}  ($stateLabel)"
        } + if (activeTasks.size > 4) listOf("… 还有 ${activeTasks.size - 4} 项任务") else emptyList()

        return TransferNotificationSnapshot(
            title = title,
            contentText = contentText,
            subText = subText,
            expandedLines = expandedLines,
            progress = pct,
            indeterminate = totalSize <= 0L,
            isUploadOnly = uploads > 0 && downloads == 0,
        )
    }
}

class TransferForegroundService : Service() {
    private val serviceScope = CoroutineScope(SupervisorJob() + Dispatchers.IO)
    private var monitorJob: Job? = null
    private var resumeJob: Job? = null
    private var wakeLock: PowerManager.WakeLock? = null
    private var wifiLock: WifiManager.WifiLock? = null
    @Volatile
    private var latestStartId: Int = 0

    override fun onBind(intent: Intent?): IBinder? = null

    override fun onCreate() {
        super.onCreate()
        isRunning = true
        acquireLocks()
    }

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        latestStartId = startId
        val app = application as QuarkApplication
        val repo = app.repository

        if (!isInForeground) {
            val initialNotification = buildActiveNotification(
                TransferNotificationSnapshot(
                    title = "夸克网盘后台传输中",
                    contentText = "正在同步传输队列…",
                    subText = null,
                    expandedLines = emptyList(),
                    progress = 0,
                    indeterminate = true,
                    isUploadOnly = false,
                ),
            )
            val startedForeground = runCatching {
                if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
                    startForeground(
                        NOTIFICATION_ID,
                        initialNotification,
                        ServiceInfo.FOREGROUND_SERVICE_TYPE_DATA_SYNC,
                    )
                } else {
                    startForeground(NOTIFICATION_ID, initialNotification)
                }
                true
            }.getOrDefault(false)

            if (!startedForeground) {
                // Android 12+ may reject background FGS start; avoid crashing and stop cleanly.
                stopSelf(startId)
                return START_NOT_STICKY
            }
            isInForeground = true
        }

        when (intent?.action) {
            ACTION_PAUSE_ALL -> {
                val pauseStartId = startId
                resumeJob?.cancel()
                resumeJob = null
                monitorJob?.cancel()
                monitorJob = null
                serviceScope.launch {
                    val outcome = executePauseAllAndVerify(
                        pauseAll = {
                            app.ensureCoreInitialized()
                            repo.transferActionRaw("transfer.pauseAll")
                        },
                        syncTransfers = {
                            repo.syncTransfers(force = true)
                        },
                    )
                    if (latestStartId != pauseStartId) {
                        // A newer start/resume request superseded this pause request.
                        return@launch
                    }
                    val spec = notificationSpecForPauseOutcome(outcome, fromTimeout = false)
                    val nm = getSystemService(Context.NOTIFICATION_SERVICE) as NotificationManager
                    nm.notify(
                        DONE_NOTIFICATION_ID,
                        buildStatusNotification(
                            title = spec.title,
                            text = spec.text,
                            withResumeAction = spec.withResumeAction,
                            withRetryPauseAction = spec.withRetryPauseAction,
                        ),
                    )
                    if (spec.stopForeground) {
                        isInForeground = false
                        stopForeground(STOP_FOREGROUND_REMOVE)
                        stopSelf(pauseStartId)
                    } else {
                        ensureMonitorRunning(app, repo)
                    }
                }
                return START_NOT_STICKY
            }
            ACTION_RESUME_ALL -> {
                resumeJob?.cancel()
                resumeJob = serviceScope.launch {
                    runCatching {
                        app.ensureCoreInitialized()
                        repo.transferAction("transfer.resumeAll")
                    }
                }
            }
        }

        ensureMonitorRunning(app, repo)
        return START_NOT_STICKY
    }

    private fun ensureMonitorRunning(app: QuarkApplication, repo: QuarkRepository) {
        if (monitorJob?.isActive == true) return
        monitorJob = serviceScope.launch {
            runCatching { app.ensureCoreInitialized() }
            val nm = getSystemService(Context.NOTIFICATION_SERVICE) as NotificationManager
            var idleTicks = 0
            var lastWakeRenewAt = SystemClock.elapsedRealtime()
            val trackedActiveIds = LinkedHashSet<String>()
            while (isActive) {
                // Wait for any in-flight ACTION_RESUME_ALL dispatch before counting idle ticks.
                resumeJob?.join()
                val tasks = runCatching { repo.syncTransfers(force = false) }.getOrElse { repo.transfers.value }
                val summary = repo.transferSummary.value
                val activeTasks = tasks.filter { it.isActive }
                activeTasks.forEach { trackedActiveIds.add(it.id) }

                if (activeTasks.isEmpty()) {
                    idleTicks++
                    if (idleTicks >= 3) {
                        if (trackedActiveIds.isNotEmpty()) {
                            val doneInSession = tasks.count { it.id in trackedActiveIds && it.status == "done" }
                            val failedInSession = tasks.count { it.id in trackedActiveIds && it.status == "error" }
                            if (doneInSession > 0 || failedInSession > 0) {
                                val title = if (failedInSession > 0 && doneInSession == 0) {
                                    "传输未全部完成"
                                } else {
                                    "后台传输已完成"
                                }
                                val msg = buildList {
                                    if (doneInSession > 0) add("成功 $doneInSession 项")
                                    if (failedInSession > 0) add("失败 $failedInSession 项（点此重试）")
                                }.joinToString(" · ")
                                nm.notify(
                                    DONE_NOTIFICATION_ID,
                                    buildStatusNotification(title, msg, withResumeAction = false),
                                )
                            }
                        }
                        isInForeground = false
                        stopForeground(STOP_FOREGROUND_REMOVE)
                        stopSelf(latestStartId)
                        break
                    }
                } else {
                    idleTicks = 0
                    val now = SystemClock.elapsedRealtime()
                    if (now - lastWakeRenewAt >= WAKE_LOCK_RENEW_INTERVAL_MS) {
                        renewWakeLock()
                        lastWakeRenewAt = now
                    }
                    val snapshot = TransferNotificationFormatter.formatActive(activeTasks, summary)
                    nm.notify(NOTIFICATION_ID, buildActiveNotification(snapshot))
                }
                delay(1000L)
            }
        }
    }

    // Android 15 (API 35) enforces a 6h/24h quota on dataSync foreground services; pause & notify gracefully.
    override fun onTimeout(startId: Int, fgsType: Int) {
        resumeJob?.cancel()
        resumeJob = null
        monitorJob?.cancel()
        monitorJob = null
        val app = application as QuarkApplication
        val repo = app.repository
        val nm = getSystemService(Context.NOTIFICATION_SERVICE) as NotificationManager
        // Dispatch pause asynchronously on an independent IO scope so Main thread never blocks
        // and stopSelf()/onDestroy() does not cancel the pause call prematurely.
        CoroutineScope(SupervisorJob() + Dispatchers.IO).launch {
            val outcome = withTimeoutOrNull(3000L) {
                executePauseAllAndVerify(
                    pauseAll = {
                        app.ensureCoreInitialized()
                        repo.transferActionRaw("transfer.pauseAll")
                    },
                    syncTransfers = {
                        repo.syncTransfers(force = true)
                    },
                )
            }
            val spec = if (outcome != null) {
                notificationSpecForPauseOutcome(outcome, fromTimeout = true)
            } else {
                PauseNotificationSpec(
                    title = "已达系统后台时长上限，后台服务已停止",
                    text = "暂停请求超时，请打开应用确认传输状态",
                    withResumeAction = false,
                    withRetryPauseAction = false,
                    stopForeground = true,
                )
            }
            runCatching {
                nm.notify(
                    DONE_NOTIFICATION_ID,
                    buildStatusNotification(
                        title = spec.title,
                        text = spec.text,
                        withResumeAction = spec.withResumeAction,
                        withRetryPauseAction = spec.withRetryPauseAction,
                    ),
                )
            }
        }
        isInForeground = false
        stopForeground(STOP_FOREGROUND_REMOVE)
        stopSelf(startId)
    }

    override fun onDestroy() {
        isRunning = false
        isInForeground = false
        serviceScope.cancel()
        releaseLocks()
        super.onDestroy()
    }

    private fun acquireLocks() {
        runCatching {
            val pm = getSystemService(Context.POWER_SERVICE) as PowerManager
            wakeLock = pm.newWakeLock(PowerManager.PARTIAL_WAKE_LOCK, "QuarkDriveLite:TransferWake").apply {
                setReferenceCounted(false)
                acquire(WAKE_LOCK_TIMEOUT_MS)
            }
            val wm = applicationContext.getSystemService(Context.WIFI_SERVICE) as WifiManager
            @Suppress("DEPRECATION")
            val mode = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
                WifiManager.WIFI_MODE_FULL_LOW_LATENCY
            } else {
                WifiManager.WIFI_MODE_FULL_HIGH_PERF
            }
            wifiLock = wm.createWifiLock(mode, "QuarkDriveLite:TransferWifi").apply {
                setReferenceCounted(false)
                acquire()
            }
        }
    }

    private fun renewWakeLock() {
        runCatching {
            wakeLock?.acquire(WAKE_LOCK_TIMEOUT_MS)
        }
    }

    private fun releaseLocks() {
        runCatching { wakeLock?.takeIf { it.isHeld }?.release() }
        runCatching { wifiLock?.takeIf { it.isHeld }?.release() }
        wakeLock = null
        wifiLock = null
    }

    private fun buildActiveNotification(snapshot: TransferNotificationSnapshot): Notification {
        val openIntent = PendingIntent.getActivity(
            this,
            0,
            Intent(this, MainActivity::class.java).apply {
                flags = Intent.FLAG_ACTIVITY_SINGLE_TOP or Intent.FLAG_ACTIVITY_CLEAR_TOP
                putExtra(MainActivity.EXTRA_OPEN_TAB, "transfers")
            },
            PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE,
        )
        val pauseIntent = PendingIntent.getService(
            this,
            1,
            Intent(this, TransferForegroundService::class.java).setAction(ACTION_PAUSE_ALL),
            PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE,
        )

        val smallIcon = if (snapshot.isUploadOnly) {
            android.R.drawable.stat_sys_upload
        } else {
            android.R.drawable.stat_sys_download
        }

        val builder = NotificationCompat.Builder(this, QuarkApplication.CHANNEL_TRANSFERS_ACTIVE)
            .setSmallIcon(smallIcon)
            .setContentTitle(snapshot.title)
            .setContentText(snapshot.contentText)
            .setOnlyAlertOnce(true)
            .setOngoing(true)
            .setSilent(true)
            .setCategory(NotificationCompat.CATEGORY_PROGRESS)
            .setForegroundServiceBehavior(NotificationCompat.FOREGROUND_SERVICE_IMMEDIATE)
            .setProgress(100, snapshot.progress, snapshot.indeterminate)
            .setContentIntent(openIntent)
            .addAction(android.R.drawable.ic_media_pause, "全部暂停", pauseIntent)

        snapshot.subText?.let { builder.setSubText(it) }
        if (snapshot.expandedLines.isNotEmpty()) {
            val inbox = NotificationCompat.InboxStyle().setBigContentTitle(snapshot.title)
            snapshot.expandedLines.forEach { inbox.addLine(it) }
            snapshot.subText?.let { inbox.setSummaryText(it) }
            builder.setStyle(inbox)
        }
        return builder.build()
    }

    private fun buildStatusNotification(
        title: String,
        text: String,
        withResumeAction: Boolean,
        withRetryPauseAction: Boolean = false,
    ): Notification {
        val openIntent = PendingIntent.getActivity(
            this,
            2,
            Intent(this, MainActivity::class.java).apply {
                flags = Intent.FLAG_ACTIVITY_SINGLE_TOP or Intent.FLAG_ACTIVITY_CLEAR_TOP
                putExtra(MainActivity.EXTRA_OPEN_TAB, "transfers")
            },
            PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE,
        )
        val builder = NotificationCompat.Builder(this, QuarkApplication.CHANNEL_TRANSFERS_DONE)
            .setSmallIcon(android.R.drawable.stat_sys_download_done)
            .setContentTitle(title)
            .setContentText(text)
            .setAutoCancel(true)
            .setContentIntent(openIntent)
        if (withResumeAction) {
            // Open MainActivity in foreground to resume transfers so Android 15+ never rejects FGS starts.
            val resumeIntent = PendingIntent.getActivity(
                this,
                3,
                Intent(this, MainActivity::class.java).apply {
                    flags = Intent.FLAG_ACTIVITY_SINGLE_TOP or Intent.FLAG_ACTIVITY_CLEAR_TOP
                    putExtra(MainActivity.EXTRA_OPEN_TAB, "transfers")
                    putExtra(MainActivity.EXTRA_RESUME_TRANSFERS, true)
                },
                PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE,
            )
            builder.addAction(android.R.drawable.ic_media_play, "继续传输", resumeIntent)
        }
        if (withRetryPauseAction) {
            val retryPauseIntent = PendingIntent.getService(
                this,
                4,
                Intent(this, TransferForegroundService::class.java).setAction(ACTION_PAUSE_ALL),
                PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE,
            )
            builder.addAction(android.R.drawable.ic_media_pause, "重试暂停", retryPauseIntent)
        }
        return builder.build()
    }

    companion object {
        const val NOTIFICATION_ID = 4101
        const val DONE_NOTIFICATION_ID = 4102
        const val ACTION_START = "cn.quarkdrive.lite.action.TRANSFER_START"
        const val ACTION_PAUSE_ALL = "cn.quarkdrive.lite.action.TRANSFER_PAUSE_ALL"
        const val ACTION_RESUME_ALL = "cn.quarkdrive.lite.action.TRANSFER_RESUME_ALL"
        private const val WAKE_LOCK_TIMEOUT_MS = 4 * 60 * 60 * 1000L
        private const val WAKE_LOCK_RENEW_INTERVAL_MS = 30 * 60 * 1000L

        @Volatile
        var isRunning: Boolean = false
            private set

        @Volatile
        private var isInForeground: Boolean = false

        fun ensureStarted(context: Context) {
            if (isRunning && isInForeground) return
            val intent = Intent(context, TransferForegroundService::class.java).setAction(ACTION_START)
            runCatching {
                if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
                    context.startForegroundService(intent)
                } else {
                    context.startService(intent)
                }
            }
        }
    }
}
