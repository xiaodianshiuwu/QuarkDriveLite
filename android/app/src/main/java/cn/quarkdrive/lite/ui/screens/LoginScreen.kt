package cn.quarkdrive.lite.ui.screens

import android.annotation.SuppressLint
import android.graphics.Bitmap
import android.webkit.CookieManager
import android.webkit.WebResourceRequest
import android.webkit.WebSettings
import android.webkit.WebStorage
import android.webkit.WebView
import android.webkit.WebViewClient
import androidx.compose.foundation.Canvas
import androidx.compose.foundation.background
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.rounded.*
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.unit.dp
import androidx.compose.ui.viewinterop.AndroidView
import cn.quarkdrive.lite.data.QrLoginUiState
import cn.quarkdrive.lite.ui.MainViewModel
import cn.quarkdrive.lite.ui.theme.QuarkRed
import kotlinx.coroutines.delay
import org.json.JSONArray
import org.json.JSONObject

private const val DESKTOP_CHROME_UA =
    "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36"

@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun LoginScreen(vm: MainViewModel) {
    var selectedTab by remember { mutableIntStateOf(0) }
    val qrState by vm.qrState.collectAsState()
    val appInfo by vm.appInfo.collectAsState()

    LaunchedEffect(selectedTab) {
        if (selectedTab == 1 && qrState.session == null && !qrState.loading && qrState.error == null) {
            vm.startQrLogin()
        } else if (selectedTab != 1 && (qrState.session != null || qrState.loading)) {
            vm.cancelQrLogin()
        }
    }

    DisposableEffect(Unit) {
        onDispose { vm.cancelQrLogin() }
    }

    Scaffold(
        topBar = {
            CenterAlignedTopAppBar(
                title = {
                    Column(horizontalAlignment = Alignment.CenterHorizontally) {
                        Text("夸克网盘极简版", fontWeight = FontWeight.Bold)
                        Text(
                            "v${appInfo.version} · Rust 原生内核",
                            style = MaterialTheme.typography.labelSmall,
                            color = MaterialTheme.colorScheme.onSurfaceVariant,
                        )
                    }
                },
            )
        },
    ) { padding ->
        Column(
            modifier = Modifier
                .fillMaxSize()
                .padding(padding),
        ) {
            PrimaryTabRow(selectedTabIndex = selectedTab) {
                Tab(
                    selected = selectedTab == 0,
                    onClick = { selectedTab = 0 },
                    text = { Text("网页/手机登录") },
                    icon = { Icon(Icons.Rounded.PhoneAndroid, contentDescription = null) },
                )
                Tab(
                    selected = selectedTab == 1,
                    onClick = { selectedTab = 1 },
                    text = { Text("二维码扫码") },
                    icon = { Icon(Icons.Rounded.QrCode2, contentDescription = null) },
                )
                Tab(
                    selected = selectedTab == 2,
                    onClick = { selectedTab = 2 },
                    text = { Text("手动 Cookie") },
                    icon = { Icon(Icons.Rounded.Key, contentDescription = null) },
                )
            }

            when (selectedTab) {
                0 -> DesktopUaWebLoginTab(vm)
                1 -> QrLoginTab(qrState = qrState, onRefresh = { vm.startQrLogin() })
                2 -> ManualCookieTab(vm)
            }
        }
    }
}

@SuppressLint("SetJavaScriptEnabled")
@Composable
private fun DesktopUaWebLoginTab(vm: MainViewModel) {
    var webViewRef by remember { mutableStateOf<WebView?>(null) }
    var loading by remember { mutableStateOf(true) }
    var syncing by remember { mutableStateOf(false) }
    var lastFailedFingerprint by remember { mutableStateOf<String?>(null) }
    var statusBanner by remember { mutableStateOf("已启用桌面站点模式：支持手机号短信验证码、微信或扫码直接在本机完成登录") }

    fun clearAllWebViewCookies() {
        runCatching {
            val cm = CookieManager.getInstance()
            cm.removeAllCookies { runCatching { cm.flush() } }
            WebStorage.getInstance().deleteAllData()
        }
    }

    fun extractQuarkCookies(): Pair<JSONArray, String>? {
        val cm = CookieManager.getInstance()
        cm.flush()
        val urls = listOf(
            "https://pan.quark.cn/" to ".quark.cn",
            "https://drive-pc.quark.cn/" to "drive-pc.quark.cn",
            "https://uop.quark.cn/" to ".quark.cn",
        )
        val seen = linkedMapOf<String, JSONObject>()
        var hasCritical = false
        for ((url, domain) in urls) {
            val raw = cm.getCookie(url).orEmpty()
            for (part in raw.split(';')) {
                val eq = part.indexOf('=')
                if (eq <= 0) continue
                val name = part.substring(0, eq).trim()
                val value = part.substring(eq + 1).trim()
                if (name.isEmpty() || value.isEmpty()) continue
                if (name == "__pus" || name == "__puus") hasCritical = true
                // Preserve pan.quark.cn cookies as primary so uop.quark.cn never overwrites them.
                val key = "$domain|$name"
                if (seen.containsKey(key)) continue
                seen[key] = JSONObject()
                    .put("name", name)
                    .put("value", value)
                    .put("domain", domain)
                    .put("path", "/")
                    .put("secure", true)
            }
        }
        if (!hasCritical) return null
        val fp = seen.entries.sortedBy { it.key }
            .joinToString(";") { "${it.key}=${it.value.optString("value")}" }
        return JSONArray(seen.values.toList()) to fp
    }

    LaunchedEffect(Unit) {
        while (true) {
            delay(1500L)
            if (syncing) continue
            val extracted = extractQuarkCookies() ?: continue
            val (cookies, fingerprint) = extracted
            if (fingerprint == lastFailedFingerprint) continue
            if (cookies.length() >= 2) {
                syncing = true
                statusBanner = "检测到有效登录 Cookie，正在校验并加密保存…"
                vm.loginWithWebViewCookies(cookies) { ok ->
                    if (!ok) {
                        lastFailedFingerprint = fingerprint
                        syncing = false
                        statusBanner = "Cookie 校验未通过，请完成页面登录验证后点击右上角「同步」"
                    } else {
                        lastFailedFingerprint = null
                        clearAllWebViewCookies()
                    }
                }
            }
        }
    }

    Column(modifier = Modifier.fillMaxSize()) {
        Surface(
            color = MaterialTheme.colorScheme.primaryContainer.copy(alpha = 0.55f),
            modifier = Modifier.fillMaxWidth(),
        ) {
            Row(
                modifier = Modifier.padding(horizontal = 12.dp, vertical = 8.dp),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(8.dp),
            ) {
                Icon(
                    Icons.Rounded.VerifiedUser,
                    contentDescription = null,
                    tint = MaterialTheme.colorScheme.primary,
                    modifier = Modifier.size(18.dp),
                )
                Text(
                    statusBanner,
                    style = MaterialTheme.typography.bodySmall,
                    modifier = Modifier.weight(1f),
                )
                FilledTonalButton(
                    onClick = {
                        val extracted = extractQuarkCookies()
                        if (extracted == null) {
                            vm.toast("尚未检测到登录态，请先在下方网页完成登录")
                        } else {
                            val (cookies, fingerprint) = extracted
                            lastFailedFingerprint = null
                            syncing = true
                            vm.loginWithWebViewCookies(cookies) { ok ->
                                if (!ok) {
                                    lastFailedFingerprint = fingerprint
                                    syncing = false
                                } else {
                                    clearAllWebViewCookies()
                                }
                            }
                        }
                    },
                    enabled = !syncing,
                    contentPadding = PaddingValues(horizontal = 10.dp, vertical = 4.dp),
                ) {
                    Text("同步", style = MaterialTheme.typography.labelMedium)
                }
                IconButton(onClick = { webViewRef?.reload() }) {
                    Icon(Icons.Rounded.Refresh, contentDescription = "刷新")
                }
            }
        }

        if (loading || syncing) {
            LinearProgressIndicator(modifier = Modifier.fillMaxWidth())
        }

        AndroidView(
            modifier = Modifier.fillMaxSize(),
            factory = { ctx ->
                WebView(ctx).apply {
                    webViewRef = this
                    settings.javaScriptEnabled = true
                    settings.domStorageEnabled = true
                    settings.userAgentString = DESKTOP_CHROME_UA
                    settings.useWideViewPort = true
                    settings.loadWithOverviewMode = true
                    settings.builtInZoomControls = true
                    settings.displayZoomControls = false
                    settings.allowFileAccess = false
                    settings.allowContentAccess = false
                    settings.setSupportMultipleWindows(false)
                    settings.mixedContentMode = WebSettings.MIXED_CONTENT_NEVER_ALLOW
                    CookieManager.getInstance().setAcceptCookie(true)
                    CookieManager.getInstance().setAcceptThirdPartyCookies(this, true)
                    webViewClient = object : WebViewClient() {
                        override fun onPageStarted(view: WebView?, url: String?, favicon: Bitmap?) {
                            loading = true
                        }

                        override fun onPageFinished(view: WebView?, url: String?) {
                            loading = false
                        }

                        override fun shouldOverrideUrlLoading(view: WebView?, request: WebResourceRequest?): Boolean {
                            val scheme = request?.url?.scheme.orEmpty()
                            return scheme != "https" && scheme != "http"
                        }
                    }
                    loadUrl("https://pan.quark.cn/")
                }
            },
            onRelease = { view ->
                view.stopLoading()
                view.destroy()
            },
        )
    }
}

@Composable
private fun QrLoginTab(qrState: QrLoginUiState, onRefresh: () -> Unit) {
    val qrSession = qrState.session
    Column(
        modifier = Modifier
            .fillMaxSize()
            .verticalScroll(rememberScrollState())
            .padding(24.dp),
        horizontalAlignment = Alignment.CenterHorizontally,
        verticalArrangement = Arrangement.spacedBy(16.dp),
    ) {
        Spacer(Modifier.height(8.dp))
        Text(
            "离线矢量二维码 · 一步打通网盘与快传",
            style = MaterialTheme.typography.titleMedium,
            fontWeight = FontWeight.SemiBold,
        )
        Card(
            shape = RoundedCornerShape(20.dp),
            colors = CardDefaults.cardColors(containerColor = Color.White),
            elevation = CardDefaults.cardElevation(defaultElevation = 2.dp),
        ) {
            Box(
                modifier = Modifier
                    .size(240.dp)
                    .padding(16.dp),
                contentAlignment = Alignment.Center,
            ) {
                when {
                    qrState.loading -> CircularProgressIndicator()
                    qrSession != null -> SvgQrCanvas(
                        svg = qrSession.qrSvg,
                        modifier = Modifier.fillMaxSize(),
                    )
                    qrState.error != null -> Column(
                        horizontalAlignment = Alignment.CenterHorizontally,
                        verticalArrangement = Arrangement.spacedBy(8.dp),
                    ) {
                        Icon(
                            Icons.Rounded.CloudOff,
                            contentDescription = null,
                            tint = QuarkRed,
                            modifier = Modifier.size(44.dp),
                        )
                        Text(
                            "二维码生成失败",
                            style = MaterialTheme.typography.labelLarge,
                            color = QuarkRed,
                            fontWeight = FontWeight.SemiBold,
                        )
                    }
                    else -> CircularProgressIndicator()
                }
            }
        }
        val statusMessage = when {
            qrState.loading -> "正在生成安全登录二维码…"
            qrState.error != null && qrSession == null -> qrState.error
            qrSession != null -> qrSession.statusText
            else -> "点击下方按钮生成安全登录二维码"
        }
        Text(
            statusMessage,
            style = MaterialTheme.typography.bodyMedium,
            textAlign = TextAlign.Center,
            color = if (qrState.error != null && qrSession == null) QuarkRed else MaterialTheme.colorScheme.onSurfaceVariant,
        )
        FilledTonalButton(onClick = onRefresh, enabled = !qrState.loading) {
            Icon(Icons.Rounded.Refresh, contentDescription = null)
            Spacer(Modifier.width(8.dp))
            Text(if (qrState.error != null) "重试生成二维码" else "刷新二维码")
        }
        Text(
            "提示：如果正在单台手机上直接登录，切换到左侧「网页/手机登录」即可使用手机号验证码一键登录，无需另一台设备扫码。",
            style = MaterialTheme.typography.bodySmall,
            textAlign = TextAlign.Center,
            color = MaterialTheme.colorScheme.onSurfaceVariant,
        )
    }
}

/**
 * Renders Rust's offline QR SVG (`<svg viewBox="0 0 N N"> ... <rect .../> or <path d="M..."/>`)
 * directly on a crisp Compose Canvas with zero third-party SVG/QR dependencies.
 */
@Composable
private fun SvgQrCanvas(svg: String, modifier: Modifier = Modifier) {
    val rects = remember(svg) { parseSvgQrGeometry(svg) }
    Canvas(modifier = modifier.background(Color.White)) {
        val (gridSize, boxes) = rects
        if (gridSize <= 0f || boxes.isEmpty()) return@Canvas
        val scale = minOf(size.width, size.height) / gridSize
        val ox = (size.width - gridSize * scale) / 2f
        val oy = (size.height - gridSize * scale) / 2f
        for (b in boxes) {
            drawRect(
                color = Color.Black,
                topLeft = Offset(ox + b.x * scale, oy + b.y * scale),
                size = Size(b.w * scale + 0.4f, b.h * scale + 0.4f),
            )
        }
    }
}

private data class QrRect(val x: Float, val y: Float, val w: Float, val h: Float)

private fun parseSvgQrGeometry(svg: String): Pair<Float, List<QrRect>> {
    val vbMatch = Regex("""viewBox="0 0 ([0-9.]+) ([0-9.]+)"""").find(svg)
    val grid = vbMatch?.groupValues?.getOrNull(1)?.toFloatOrNull() ?: 33f
    val out = mutableListOf<QrRect>()

    val rectRegex = Regex("""<rect\s+[^>]*x="([0-9.]+)"[^>]*y="([0-9.]+)"[^>]*width="([0-9.]+)"[^>]*height="([0-9.]+)"[^>]*/>""")
    for (m in rectRegex.findAll(svg)) {
        val x = m.groupValues[1].toFloatOrNull() ?: continue
        val y = m.groupValues[2].toFloatOrNull() ?: continue
        val w = m.groupValues[3].toFloatOrNull() ?: continue
        val h = m.groupValues[4].toFloatOrNull() ?: continue
        // Skip full-canvas white background rect
        if (x == 0f && y == 0f && w >= grid - 0.1f && h >= grid - 0.1f) continue
        out.add(QrRect(x, y, w, h))
    }

    if (out.isEmpty()) {
        // Fallback for compact <path d="Mx y h1 v1 h-1 z ..."> format used by Rust qrcode SVG emitter
        val cellRegex = Regex("""M([0-9.]+)[,\s]+([0-9.]+)h([0-9.]+)v([0-9.]+)""")
        for (m in cellRegex.findAll(svg)) {
            val x = m.groupValues[1].toFloatOrNull() ?: continue
            val y = m.groupValues[2].toFloatOrNull() ?: continue
            val w = m.groupValues[3].toFloatOrNull() ?: 1f
            val h = m.groupValues[4].toFloatOrNull() ?: 1f
            out.add(QrRect(x, y, w, h))
        }
    }
    return grid to out
}

@Composable
private fun ManualCookieTab(vm: MainViewModel) {
    var cookieInput by remember { mutableStateOf("") }
    var submitting by remember { mutableStateOf(false) }

    Column(
        modifier = Modifier
            .fillMaxSize()
            .verticalScroll(rememberScrollState())
            .padding(20.dp),
        verticalArrangement = Arrangement.spacedBy(14.dp),
    ) {
        Text(
            "手动导入夸克 Cookie",
            style = MaterialTheme.typography.titleMedium,
            fontWeight = FontWeight.SemiBold,
        )
        Text(
            "支持粘贴浏览器请求头格式的 Cookie 字符串（例如 __pus=...; __puus=...）或 JSON 数组。登录凭据将使用 QCK2 AES-256-GCM 加密保存在本机私有目录。",
            style = MaterialTheme.typography.bodySmall,
            color = MaterialTheme.colorScheme.onSurfaceVariant,
        )
        OutlinedTextField(
            value = cookieInput,
            onValueChange = { cookieInput = it },
            label = { Text("Cookie 字符串或 JSON 数组") },
            minLines = 5,
            maxLines = 8,
            modifier = Modifier.fillMaxWidth(),
        )
        Button(
            onClick = {
                if (cookieInput.isBlank()) {
                    vm.toast("请先输入 Cookie")
                    return@Button
                }
                submitting = true
                vm.loginWithCookie(cookieInput) {
                    submitting = false
                }
            },
            enabled = !submitting,
            modifier = Modifier.fillMaxWidth(),
        ) {
            if (submitting) {
                CircularProgressIndicator(modifier = Modifier.size(18.dp), strokeWidth = 2.dp)
                Spacer(Modifier.width(8.dp))
            }
            Text("校验并登录")
        }
    }
}
