package cn.quarkdrive.lite.ui.screens

import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.*
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.rounded.OpenInNew
import androidx.compose.material.icons.rounded.*
import androidx.compose.material3.*
import androidx.compose.runtime.Composable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import cn.quarkdrive.lite.data.Formatters
import cn.quarkdrive.lite.data.TransferTask

internal fun TransferTask.matchesQueue(filter: Int, query: String): Boolean {
    if (!name.contains(query.trim(), ignoreCase = true)) return false
    return when (filter) {
        1 -> isActive
        2 -> status == "paused"
        3 -> status == "error"
        4 -> status == "done"
        5 -> status == "canceled"
        else -> true
    }
}

@Composable
internal fun CompactTask(
    task: TransferTask, expanded: Boolean, toggle: () -> Unit,
    pause: () -> Unit, resume: () -> Unit, retry: () -> Unit, open: () -> Unit,
) {
    val colors = MaterialTheme.colorScheme
    val tone = if (task.status == "error") colors.error else colors.primary
    val channel = when {
        task.channel.equals("fast", ignoreCase = true) -> "快传"
        task.isFastFallback -> "已回退"
        else -> if (task.isUpload) "上传" else "下载"
    }
    val subtitle = when (task.status) {
        "running" -> "${(task.progress * 100).toInt()}% · ${Formatters.speed(task.speed)} · 剩余 ${Formatters.eta((task.size - task.transferred).coerceAtLeast(0L), task.speed)}"
        "pending" -> "等待中 · ${Formatters.bytes(task.size)}"
        "paused" -> if (task.isShareRestricted41020) "分享直下受限 · 展开后转存" else "暂停 · ${Formatters.bytes(task.transferred)} / ${Formatters.bytes(task.size)}"
        "done" -> "已完成 · ${Formatters.bytes(task.size)}"
        "canceled" -> "已取消"
        "error" -> if (task.isShareRestricted41020) "受限 · 展开后转存" else "失败 · " + task.error.ifBlank { task.errorCode }
        else -> task.status
    }
    Surface {
        Row(Modifier.fillMaxWidth().heightIn(min = 66.dp).clickable(
            onClickLabel = if (expanded) "收起详情" else "任务详情与更多操作", onClick = toggle,
        ).padding(start = 12.dp), verticalAlignment = Alignment.CenterVertically) {
            Icon(if (task.isUpload) Icons.Rounded.ArrowUpward else Icons.Rounded.ArrowDownward,
                null, Modifier.size(18.dp), tint = tone)
            Spacer(Modifier.width(8.dp))
            Column(Modifier.weight(1f).padding(vertical = 7.dp), verticalArrangement = Arrangement.spacedBy(3.dp)) {
                Text(task.name.ifBlank { "传输任务" }, maxLines = 1, overflow = TextOverflow.Ellipsis,
                    style = MaterialTheme.typography.bodyMedium, fontWeight = FontWeight.SemiBold)
                Text("$channel · $subtitle", style = MaterialTheme.typography.labelSmall,
                    color = if (task.status == "error") tone else colors.onSurfaceVariant,
                    maxLines = 1, overflow = TextOverflow.Ellipsis)
                if (task.status != "done" && task.status != "canceled") LinearProgressIndicator(
                    progress = { task.progress }, modifier = Modifier.fillMaxWidth().height(3.dp),
                    color = tone, trackColor = colors.surfaceVariant, drawStopIndicator = {},
                )
            }
            when {
                task.isActive -> IconButton(onClick = pause) { Icon(Icons.Rounded.Pause, "暂停") }
                task.status == "paused" -> IconButton(onClick = resume) { Icon(Icons.Rounded.PlayArrow, "继续") }
                task.status == "error" && !task.isShareRestricted41020 ->
                    IconButton(onClick = retry) { Icon(Icons.Rounded.Refresh, "重试") }
                task.status == "done" && !task.isUpload && task.localPath.isNotBlank() ->
                    IconButton(onClick = open) { Icon(Icons.AutoMirrored.Rounded.OpenInNew, "打开文件") }
            }
            IconButton(onClick = toggle) {
                Icon(if (expanded) Icons.Rounded.ExpandLess else Icons.Rounded.MoreHoriz,
                    if (expanded) "收起" else "更多操作")
            }
        }
    }
    HorizontalDivider(color = colors.surfaceVariant)
}
