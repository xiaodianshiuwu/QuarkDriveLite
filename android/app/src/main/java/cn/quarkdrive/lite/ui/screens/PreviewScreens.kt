package cn.quarkdrive.lite.ui.screens

import android.app.Activity
import android.content.Context
import android.content.pm.ActivityInfo
import android.net.Uri
import android.view.ViewGroup
import android.view.WindowManager
import android.widget.FrameLayout
import androidx.activity.compose.BackHandler
import androidx.annotation.OptIn
import androidx.compose.foundation.background
import androidx.compose.foundation.gestures.detectTapGestures
import androidx.compose.foundation.gestures.rememberTransformableState
import androidx.compose.foundation.gestures.transformable
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.text.selection.SelectionContainer
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.rounded.ArrowBack
import androidx.compose.material.icons.rounded.*
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.layout.ContentScale
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.viewinterop.AndroidView
import androidx.core.view.WindowCompat
import androidx.core.view.WindowInsetsCompat
import androidx.core.view.WindowInsetsControllerCompat
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.LifecycleEventObserver
import androidx.lifecycle.compose.LocalLifecycleOwner
import androidx.media3.common.AudioAttributes
import androidx.media3.common.MediaItem
import androidx.media3.common.PlaybackException
import androidx.media3.common.PlaybackParameters
import androidx.media3.common.Player
import androidx.media3.common.util.UnstableApi
import androidx.media3.exoplayer.ExoPlayer
import androidx.media3.ui.PlayerView
import cn.quarkdrive.lite.data.PreviewSession
import cn.quarkdrive.lite.ui.MainViewModel
import coil.compose.AsyncImage
import coil.request.ImageRequest
import kotlinx.coroutines.delay
import kotlinx.coroutines.CancellationException
import androidx.media3.common.C
import androidx.media3.common.MimeTypes
import cn.quarkdrive.lite.bridge.QuarkNativeBridge
import cn.quarkdrive.lite.data.DriveFile
import org.json.JSONObject

@Composable
fun PreviewOverlay(
    session: PreviewSession,
    vm: MainViewModel,
    isInPip: Boolean = false,
    onEnterPip: () -> Unit,
) {
    val context = LocalContext.current
    val activity = context as? Activity
    val lifecycleOwner = LocalLifecycleOwner.current

    if (session.secret) {
        DisposableEffect(activity, lifecycleOwner) {
            activity?.window?.addFlags(WindowManager.LayoutParams.FLAG_SECURE)
            val observer = LifecycleEventObserver { _, event ->
                if (event == Lifecycle.Event.ON_STOP) {
                    vm.closePreview()
                }
            }
            lifecycleOwner.lifecycle.addObserver(observer)
            onDispose {
                lifecycleOwner.lifecycle.removeObserver(observer)
                activity?.window?.clearFlags(WindowManager.LayoutParams.FLAG_SECURE)
            }
        }
    }

    BackHandler { vm.closePreview() }

    val safeEnterPip: () -> Unit = if (session.secret) ({}) else onEnterPip

    when (session.kind) {
        "video", "audio" -> Media3PlayerScreen(session = session, vm = vm, isInPip = isInPip, onEnterPip = safeEnterPip)
        "image" -> ImageViewerScreen(session = session, vm = vm)
        "document" -> DocumentPagesScreen(session = session, vm = vm)
        else -> TextViewerScreen(session = session, vm = vm)
    }
}

@OptIn(UnstableApi::class)
@Composable
private fun Media3PlayerScreen(
    session: PreviewSession,
    vm: MainViewModel,
    isInPip: Boolean,
    onEnterPip: () -> Unit,
) {
    val context = LocalContext.current
    val activity = context as? Activity
    val lifecycleOwner = LocalLifecycleOwner.current
    var fullscreen by remember { mutableStateOf(false) }
    var speed by remember { mutableFloatStateOf(1.0f) }
    var showSpeedMenu by remember { mutableStateOf(false) }
    var showQualityMenu by remember { mutableStateOf(false) }
    var playbackError by remember(session.mediaUrl) { mutableStateOf<String?>(null) }
    var qualitySwitchSeekMs by remember(session.fid) { mutableLongStateOf(0L) }
    var qualitySwitchPlayWhenReady by remember(session.fid) { mutableStateOf<Boolean?>(null) }

    BackHandler(enabled = fullscreen) {
        fullscreen = false
    }

    val prefs = remember(context) { context.getSharedPreferences("qdl_media_progress", Context.MODE_PRIVATE) }

    val allowResume = !session.secret && vm.settings.value.optBoolean("resumePlayback", true)
    val exoPlayer = remember(session.fid, session.mediaUrl) {
        val pendingSwitchPos = qualitySwitchSeekMs
        val pendingPlayWhenReady = qualitySwitchPlayWhenReady
        val initialSeekMs = when {
            pendingSwitchPos > 0L -> pendingSwitchPos
            allowResume -> prefs.getLong("pos_${session.fid}", 0L).takeIf { it > 3000L } ?: 0L
            else -> 0L
        }
        val initialPlayWhenReady = pendingPlayWhenReady ?: true
        if (pendingSwitchPos > 0L) qualitySwitchSeekMs = 0L
        if (pendingPlayWhenReady != null) qualitySwitchPlayWhenReady = null

        val audioAttributes = AudioAttributes.Builder()
            .setUsage(C.USAGE_MEDIA)
            .setContentType(C.AUDIO_CONTENT_TYPE_MOVIE)
            .build()

        ExoPlayer.Builder(context)
            .setAudioAttributes(audioAttributes, true)
            .setHandleAudioBecomingNoisy(true)
            .build()
            .apply {
                setMediaItem(MediaItem.fromUri(Uri.parse(session.mediaUrl)))
                if (initialSeekMs > 0L) {
                    seekTo(initialSeekMs)
                }
                prepare()
                playWhenReady = initialPlayWhenReady
                addListener(object : Player.Listener {
                    override fun onPlaybackStateChanged(playbackState: Int) {
                        if (playbackState == Player.STATE_READY) {
                            playbackError = null
                        } else if (playbackState == Player.STATE_ENDED) {
                            if (!session.secret) {
                                prefs.edit().remove("pos_${session.fid}").apply()
                            }
                            if (!session.secret && vm.settings.value.optBoolean("continuousPlay", true)) {
                                vm.playNextMediaInFolder()
                            }
                        }
                    }

                    override fun onPlayerError(error: PlaybackException) {
                        playbackError = error.localizedMessage ?: "媒体播放失败（${error.errorCodeName}）"
                    }
                })
            }
    }

    val currentPlayer by rememberUpdatedState(exoPlayer)
    val currentInPip by rememberUpdatedState(isInPip)
    val currentKind by rememberUpdatedState(session.kind)

    DisposableEffect(lifecycleOwner) {
        val observer = LifecycleEventObserver { _, event ->
            when (event) {
                Lifecycle.Event.ON_STOP -> currentPlayer.pause()
                Lifecycle.Event.ON_PAUSE -> {
                    if (!currentInPip && currentKind == "video") {
                        currentPlayer.pause()
                    }
                }
                else -> Unit
            }
        }
        lifecycleOwner.lifecycle.addObserver(observer)
        onDispose {
            lifecycleOwner.lifecycle.removeObserver(observer)
        }
    }

    val directory by vm.files.collectAsState()
    val settings by vm.settings.collectAsState()
    val showSubs = !session.secret && LocalA1.current.enabled && session.kind == "video" && settings.optBoolean("externalSubtitles")
    val candidates = remember(showSubs, directory.items, session.fid) {
        val parent = directory.items.firstOrNull { it.fid == session.fid }?.pdirFid
        if (!showSubs || parent == null) emptyList()
        else directory.items.filter { it.pdirFid == parent && it.ext in setOf("srt", "vtt") }
    }
    var subtitle by remember(session.fid) { mutableStateOf<DriveFile?>(null) }
    var applied by remember(exoPlayer) { mutableStateOf(false) }
    LaunchedEffect(exoPlayer, subtitle, showSubs) {
        val selected = subtitle?.takeIf { showSubs }
        if (selected == null && !applied) return@LaunchedEffect
        try {
            val media = MediaItem.Builder().setUri(session.mediaUrl)
            if (selected != null) {
                val reply = QuarkNativeBridge.callObject("preview.open", JSONObject()
                    .put("fid", selected.fid).put("name", selected.name).put("size", selected.size).put("subtitle", true))
                val mime = if (selected.ext == "srt") MimeTypes.APPLICATION_SUBRIP else MimeTypes.TEXT_VTT
                val uri = Uri.parse("data:$mime;base64," + reply.getString("encoded"))
                val track = MediaItem.SubtitleConfiguration.Builder(uri).setMimeType(mime)
                    .setSelectionFlags(C.SELECTION_FLAG_DEFAULT).setLabel(selected.name).build()
                media.setSubtitleConfigurations(listOf(track))
            }
            val pos = exoPlayer.currentPosition.coerceAtLeast(0L)
            exoPlayer.setMediaItem(media.build(), pos)
            exoPlayer.prepare()
            applied = selected != null
        } catch (e: CancellationException) {
            throw e
        } catch (_: Exception) {
            subtitle = null
            android.widget.Toast.makeText(context, "无法加载该字幕", android.widget.Toast.LENGTH_SHORT).show()
        }
    }

    LaunchedEffect(exoPlayer, session.fid) {
        while (true) {
            delay(5000L)
            val pos = exoPlayer.currentPosition
            val dur = exoPlayer.duration
            if (allowResume && pos > 2000L && (dur <= 0L || pos < dur - 3000L)) {
                prefs.edit().putLong("pos_${session.fid}", pos).apply()
            }
        }
    }

    LaunchedEffect(exoPlayer, speed) {
        exoPlayer.playbackParameters = PlaybackParameters(speed)
    }

    LaunchedEffect(fullscreen) {
        val act = activity ?: return@LaunchedEffect
        val controller = WindowCompat.getInsetsController(act.window, act.window.decorView)
        if (fullscreen) {
            act.requestedOrientation = ActivityInfo.SCREEN_ORIENTATION_SENSOR_LANDSCAPE
            controller.systemBarsBehavior = WindowInsetsControllerCompat.BEHAVIOR_SHOW_TRANSIENT_BARS_BY_SWIPE
            controller.hide(WindowInsetsCompat.Type.systemBars())
        } else {
            act.requestedOrientation = ActivityInfo.SCREEN_ORIENTATION_UNSPECIFIED
            controller.show(WindowInsetsCompat.Type.systemBars())
        }
    }

    DisposableEffect(exoPlayer) {
        onDispose {
            val pos = exoPlayer.currentPosition
            val dur = exoPlayer.duration
            if (allowResume && pos > 2000L && (dur <= 0L || pos < dur - 3000L)) {
                prefs.edit().putLong("pos_${session.fid}", pos).apply()
            }
            exoPlayer.release()
        }
    }

    DisposableEffect(Unit) {
        onDispose {
            activity?.let { act ->
                act.requestedOrientation = ActivityInfo.SCREEN_ORIENTATION_UNSPECIFIED
                WindowCompat.getInsetsController(act.window, act.window.decorView)
                    .show(WindowInsetsCompat.Type.systemBars())
            }
        }
    }

    Surface(
        modifier = Modifier.fillMaxSize(),
        color = Color.Black,
    ) {
        Column(modifier = Modifier.fillMaxSize()) {
            if (!fullscreen && !isInPip) {
                Row(
                    modifier = Modifier
                        .fillMaxWidth()
                        .statusBarsPadding()
                        .padding(horizontal = 8.dp, vertical = 6.dp),
                    verticalAlignment = Alignment.CenterVertically,
                ) {
                    IconButton(onClick = { vm.closePreview() }) {
                        Icon(Icons.AutoMirrored.Rounded.ArrowBack, contentDescription = "关闭", tint = Color.White)
                    }
                    Text(
                        session.name,
                        color = Color.White,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                        style = MaterialTheme.typography.titleMedium,
                        modifier = Modifier.weight(1f),
                    )
                    if (session.qualities.isNotEmpty()) {
                        Box {
                            TextButton(onClick = { showQualityMenu = true }) {
                                Text(session.activeQuality.ifBlank { "画质" }, color = Color.White)
                            }
                            DropdownMenu(expanded = showQualityMenu, onDismissRequest = { showQualityMenu = false }) {
                                session.qualities.forEach { q ->
                                    DropdownMenuItem(
                                        text = { Text(q.label) },
                                        enabled = !q.locked,
                                        onClick = {
                                            showQualityMenu = false
                                            qualitySwitchSeekMs = exoPlayer.currentPosition.coerceAtLeast(0L)
                                            qualitySwitchPlayWhenReady = exoPlayer.playWhenReady
                                            vm.switchPreviewQuality(q.resolution)
                                        },
                                    )
                                }
                            }
                        }
                    }
                    Box {
                        TextButton(onClick = { showSpeedMenu = true }) {
                            Text(if (showSubs) "${speed}x · 字幕" else "${speed}x", color = Color.White)
                        }
                        DropdownMenu(expanded = showSpeedMenu, onDismissRequest = { showSpeedMenu = false }) {
                            if (showSubs) {
                                DropdownMenuItem(
                                    text = { Text(if (candidates.isEmpty()) "当前列表无同目录字幕" else "关闭外挂字幕") },
                                    enabled = subtitle != null,
                                    onClick = { subtitle = null; showSpeedMenu = false },
                                )
                                candidates.forEach { file ->
                                    DropdownMenuItem(
                                        text = { Text((if (subtitle == file) "✓ " else "") + file.name, maxLines = 2) },
                                        onClick = { subtitle = file; showSpeedMenu = false },
                                    )
                                }
                                HorizontalDivider()
                            }
                            listOf(0.5f, 0.75f, 1.0f, 1.25f, 1.5f, 2.0f, 3.0f).forEach { rate ->
                                DropdownMenuItem(
                                    text = { Text("${rate}x") },
                                    onClick = {
                                        speed = rate
                                        showSpeedMenu = false
                                    },
                                )
                            }
                        }
                    }
                    if (session.kind == "video") {
                        if (!session.secret) {
                            IconButton(onClick = onEnterPip) {
                                Icon(Icons.Rounded.PictureInPictureAlt, contentDescription = "画中画", tint = Color.White)
                            }
                        }
                        IconButton(onClick = { fullscreen = true }) {
                            Icon(Icons.Rounded.Fullscreen, contentDescription = "全屏", tint = Color.White)
                        }
                    }
                }
            }

            Box(
                modifier = Modifier
                    .weight(1f)
                    .fillMaxWidth(),
                contentAlignment = Alignment.Center,
            ) {
                AndroidView(
                    modifier = Modifier.fillMaxSize(),
                    factory = { ctx ->
                        PlayerView(ctx).apply {
                            player = exoPlayer
                            useController = true
                            keepScreenOn = true
                            layoutParams = FrameLayout.LayoutParams(
                                ViewGroup.LayoutParams.MATCH_PARENT,
                                ViewGroup.LayoutParams.MATCH_PARENT,
                            )
                            setFullscreenButtonClickListener { isFull ->
                                fullscreen = isFull
                            }
                        }
                    },
                    update = { view ->
                        if (view.player !== exoPlayer) view.player = exoPlayer
                        view.useController = !isInPip
                        if (isInPip) {
                            view.hideController()
                        }
                    },
                )
                if (playbackError != null && !isInPip) {
                    Surface(
                        color = Color.Black.copy(alpha = 0.78f),
                        shape = MaterialTheme.shapes.medium,
                        modifier = Modifier.padding(24.dp),
                    ) {
                        Column(
                            modifier = Modifier.padding(20.dp),
                            horizontalAlignment = Alignment.CenterHorizontally,
                            verticalArrangement = Arrangement.spacedBy(10.dp),
                        ) {
                            Icon(Icons.Rounded.ErrorOutline, contentDescription = null, tint = Color(0xFFFF8A80))
                            Text(
                                playbackError.orEmpty(),
                                color = Color.White,
                                style = MaterialTheme.typography.bodyMedium,
                            )
                            Button(
                                onClick = {
                                    playbackError = null
                                    exoPlayer.prepare()
                                    exoPlayer.playWhenReady = true
                                },
                            ) {
                                Text("重试播放")
                            }
                        }
                    }
                }
                if (fullscreen && !isInPip) {
                    Row(
                        modifier = Modifier
                            .align(Alignment.TopEnd)
                            .padding(16.dp),
                        horizontalArrangement = Arrangement.spacedBy(8.dp),
                    ) {
                        if (session.kind == "video" && !session.secret) {
                            IconButton(onClick = onEnterPip) {
                                Icon(
                                    Icons.Rounded.PictureInPictureAlt,
                                    contentDescription = "画中画",
                                    tint = Color.White.copy(alpha = 0.85f),
                                )
                            }
                        }
                        IconButton(onClick = { fullscreen = false }) {
                            Icon(
                                Icons.Rounded.FullscreenExit,
                                contentDescription = "退出全屏",
                                tint = Color.White.copy(alpha = 0.85f),
                            )
                        }
                    }
                }
            }
        }
    }
}

@Composable
private fun ImageViewerScreen(session: PreviewSession, vm: MainViewModel) {
    val a1 = LocalA1.current.enabled
    val hostContext = LocalContext.current
    var controls by remember(session.mediaUrl, a1) { mutableStateOf(true) }
    LaunchedEffect(a1, session.mediaUrl, controls) {
        if (a1 && controls && androidx.core.content.ContextCompat.getSystemService(
                // Keep controls reachable when assistive touch exploration is in use.
                hostContext, android.view.accessibility.AccessibilityManager::class.java
            )?.isTouchExplorationEnabled != true) {
            delay(3100)
            controls = false
        }
    }
    var scale by remember(session.mediaUrl) { mutableFloatStateOf(1f) }
    var offset by remember(session.mediaUrl) { mutableStateOf(Offset.Zero) }
    val transformState = rememberTransformableState { zoomChange, panChange, _ ->
        val nextScale = (scale * zoomChange).coerceIn(1f, 5f)
        scale = nextScale
        offset = if (nextScale > 1f) offset + panChange else Offset.Zero
    }

    Surface(modifier = Modifier.fillMaxSize(), color = if (LocalA1.current.enabled) Color(0xFF15171C) else Color.Black) {
        Box(modifier = Modifier.fillMaxSize()) {
            AsyncImage(
                model = ImageRequest.Builder(LocalContext.current)
                    .data(session.mediaUrl)
                    .crossfade(true)
                    .build(),
                contentDescription = session.name,
                contentScale = ContentScale.Fit,
                modifier = Modifier
                    .fillMaxSize()
                    .graphicsLayer(
                        scaleX = scale,
                        scaleY = scale,
                        translationX = offset.x,
                        translationY = offset.y,
                    )
                    .transformable(transformState)
                    .pointerInput(session.mediaUrl) {
                        detectTapGestures(
                            onTap = { if (a1) controls = !controls },
                            onDoubleTap = {
                                if (scale > 1.2f) {
                                    scale = 1f
                                    offset = Offset.Zero
                                } else {
                                    scale = 2.5f
                                }
                            },
                        )
                    },
            )

            if (controls) Row(
                modifier = Modifier
                    .fillMaxWidth()
                    .statusBarsPadding()
                    .background(Color.Black.copy(alpha = if (LocalA1.current.enabled) 0.32f else 0.45f))
                    .padding(horizontal = 8.dp, vertical = 6.dp),
                verticalAlignment = Alignment.CenterVertically,
            ) {
                IconButton(onClick = { vm.closePreview() }) {
                    Icon(Icons.AutoMirrored.Rounded.ArrowBack, contentDescription = "关闭", tint = Color.White)
                }
                Text(
                    session.name,
                    color = Color.White,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                    modifier = Modifier.weight(1f),
                )
                if (session.siblingImages.size > 1) {
                    Text(
                        "${session.currentImageIndex + 1} / ${session.siblingImages.size}",
                        color = Color.White.copy(alpha = 0.85f),
                        style = MaterialTheme.typography.labelMedium,
                    )
                }
            }

            if (controls && session.siblingImages.size > 1) {
                Row(
                    modifier = Modifier
                        .align(Alignment.BottomCenter)
                        .navigationBarsPadding()
                        .padding(16.dp),
                    horizontalArrangement = Arrangement.spacedBy(24.dp),
                ) {
                    FilledTonalIconButton(
                        onClick = { vm.switchPreviewImage(session.currentImageIndex - 1) },
                        enabled = session.currentImageIndex > 0,
                    ) {
                        Icon(Icons.Rounded.ChevronLeft, contentDescription = "上一张")
                    }
                    FilledTonalIconButton(
                        onClick = { vm.switchPreviewImage(session.currentImageIndex + 1) },
                        enabled = session.currentImageIndex < session.siblingImages.lastIndex,
                    ) {
                        Icon(Icons.Rounded.ChevronRight, contentDescription = "下一张")
                    }
                }
            }
        }
    }
}

@kotlin.OptIn(ExperimentalMaterial3Api::class)
@Composable
private fun DocumentPagesScreen(session: PreviewSession, vm: MainViewModel) {
    Scaffold(
        topBar = {
            TopAppBar(
                title = {
                    Column {
                        Text(session.name, maxLines = 1, overflow = TextOverflow.Ellipsis)
                        Text("共 ${session.pageCount} 页", style = MaterialTheme.typography.labelSmall)
                    }
                },
                navigationIcon = {
                    IconButton(onClick = { vm.closePreview() }) {
                        Icon(Icons.AutoMirrored.Rounded.ArrowBack, contentDescription = "返回")
                    }
                },
            )
        },
    ) { padding ->
        LazyColumn(
            modifier = Modifier
                .fillMaxSize()
                .padding(padding),
            contentPadding = PaddingValues(12.dp),
            verticalArrangement = Arrangement.spacedBy(12.dp),
        ) {
            items(session.pageCount) { pageIdx ->
                Card(modifier = Modifier.fillMaxWidth()) {
                    Column {
                        AsyncImage(
                            model = session.documentPageUrl(pageIdx),
                            contentDescription = "第 ${pageIdx + 1} 页",
                            contentScale = ContentScale.FillWidth,
                            modifier = Modifier.fillMaxWidth(),
                        )
                        Text(
                            "第 ${pageIdx + 1} / ${session.pageCount} 页",
                            style = MaterialTheme.typography.labelSmall,
                            modifier = Modifier
                                .align(Alignment.End)
                                .padding(8.dp),
                        )
                    }
                }
            }
        }
    }
}

@kotlin.OptIn(ExperimentalMaterial3Api::class)
@Composable
private fun TextViewerScreen(session: PreviewSession, vm: MainViewModel) {
    var mono by remember { mutableStateOf(true) }
    Scaffold(
        topBar = {
            TopAppBar(
                title = { Text(session.name, maxLines = 1, overflow = TextOverflow.Ellipsis) },
                navigationIcon = {
                    IconButton(onClick = { vm.closePreview() }) {
                        Icon(Icons.AutoMirrored.Rounded.ArrowBack, contentDescription = "返回")
                    }
                },
                actions = {
                    IconButton(onClick = { mono = !mono }) {
                        Icon(Icons.Rounded.Code, contentDescription = "等宽字体")
                    }
                    IconButton(onClick = {
                        vm.storage.copyText(session.name, session.textContent)
                        vm.toast("已复制文本内容")
                    }) {
                        Icon(Icons.Rounded.ContentCopy, contentDescription = "复制")
                    }
                },
            )
        },
    ) { padding ->
        Column(
            modifier = Modifier
                .fillMaxSize()
                .padding(padding)
                .verticalScroll(rememberScrollState())
                .padding(16.dp),
        ) {
            if (session.textTruncated) {
                Surface(
                    color = MaterialTheme.colorScheme.secondaryContainer,
                    modifier = Modifier
                        .fillMaxWidth()
                        .padding(bottom = 12.dp),
                ) {
                    Text(
                        "文本超过 256 KiB，仅展示开头片段；查看完整内容请下载原文件。",
                        style = MaterialTheme.typography.bodySmall,
                        modifier = Modifier.padding(10.dp),
                    )
                }
            }
            SelectionContainer {
                Text(
                    session.textContent,
                    fontFamily = if (mono) FontFamily.Monospace else FontFamily.Default,
                    style = MaterialTheme.typography.bodyMedium,
                )
            }
        }
    }
}
