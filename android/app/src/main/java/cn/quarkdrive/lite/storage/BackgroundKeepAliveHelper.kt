package cn.quarkdrive.lite.storage

import android.content.ComponentName
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.net.Uri
import android.os.Build
import android.os.PowerManager
import android.provider.Settings
import androidx.core.app.NotificationManagerCompat

/**
 * OEM-aware background keep-alive & battery exemption helper.
 *
 * Covers major Chinese Android ROMs (HyperOS/MIUI, HarmonyOS/EMUI, MagicOS,
 * ColorOS/OnePlus/realme, OriginOS/FuntouchOS, Flyme, ZUI, RedMagic) as well as
 * Samsung One UI and stock Android (API 26–35+). Every jump uses safe fallback
 * chains so missing or unexported vendor activities never crash.
 */
object BackgroundKeepAliveHelper {

    enum class OemFamily(val displayName: String) {
        XIAOMI_HYPEROS("小米 / Redmi / HyperOS (MIUI)"),
        HUAWEI_HARMONY("华为 / HarmonyOS (EMUI)"),
        HONOR_MAGICOS("荣耀 / MagicOS"),
        OPPO_COLOROS("OPPO / ColorOS"),
        ONEPLUS("一加 / ColorOS (OxygenOS)"),
        REALME("真我 / realme UI"),
        VIVO_ORIGINOS("vivo / iQOO / OriginOS"),
        SAMSUNG_ONEUI("三星 / One UI"),
        MEIZU_FLYME("魅族 / Flyme"),
        LENOVO_ZUI("联想 / 摩托罗拉 / ZUI"),
        NUBIA_REDMAGIC("努比亚 / 红魔 / RedMagic OS"),
        STOCK_ANDROID("原生 Android / 其他机型"),
    }

    data class KeepAliveGuide(
        val oem: OemFamily,
        val romLabel: String,
        val batteryExempt: Boolean,
        val notificationsEnabled: Boolean,
        val lockTaskSteps: List<String>,
        val backgroundSteps: List<String>,
        val supportsOemAutostartShortcut: Boolean,
    )

    fun detectOemFamily(
        manufacturer: String = Build.MANUFACTURER.orEmpty(),
        brand: String = Build.BRAND.orEmpty(),
        display: String = Build.DISPLAY.orEmpty(),
    ): OemFamily {
        val m = manufacturer.trim().lowercase()
        val b = brand.trim().lowercase()
        val d = display.trim().lowercase()
        val joined = "$m $b $d"

        return when {
            m.contains("xiaomi") || b.contains("xiaomi") || b.contains("redmi") || b.contains("poco") || joined.contains("miui") || joined.contains("hyperos") ->
                OemFamily.XIAOMI_HYPEROS
            m.contains("honor") || b.contains("honor") || joined.contains("magicos") ->
                OemFamily.HONOR_MAGICOS
            m.contains("huawei") || b.contains("huawei") || joined.contains("harmony") || joined.contains("emui") ->
                OemFamily.HUAWEI_HARMONY
            m.contains("oneplus") || b.contains("oneplus") ->
                OemFamily.ONEPLUS
            m.contains("realme") || b.contains("realme") ->
                OemFamily.REALME
            m.contains("oppo") || b.contains("oppo") || joined.contains("coloros") ->
                OemFamily.OPPO_COLOROS
            m.contains("vivo") || b.contains("vivo") || b.contains("iqoo") || joined.contains("originos") || joined.contains("funtouch") ->
                OemFamily.VIVO_ORIGINOS
            m.contains("samsung") || b.contains("samsung") ->
                OemFamily.SAMSUNG_ONEUI
            m.contains("meizu") || b.contains("meizu") || joined.contains("flyme") ->
                OemFamily.MEIZU_FLYME
            m.contains("lenovo") || m.contains("motorola") || b.contains("lenovo") || b.contains("motorola") ->
                OemFamily.LENOVO_ZUI
            m.contains("nubia") || b.contains("nubia") || b.contains("redmagic") ->
                OemFamily.NUBIA_REDMAGIC
            else -> OemFamily.STOCK_ANDROID
        }
    }

    fun isIgnoringBatteryOptimizations(context: Context): Boolean {
        val pm = context.getSystemService(Context.POWER_SERVICE) as? PowerManager ?: return false
        return runCatching { pm.isIgnoringBatteryOptimizations(context.packageName) }.getOrDefault(false)
    }

    fun areNotificationsEnabled(context: Context): Boolean {
        return runCatching {
            NotificationManagerCompat.from(context).areNotificationsEnabled()
        }.getOrDefault(true)
    }

    fun buildGuide(
        oem: OemFamily,
        batteryExempt: Boolean,
        notificationsEnabled: Boolean,
        sdkInt: Int = Build.VERSION.SDK_INT,
    ): KeepAliveGuide {
        val lockSteps = when (oem) {
            OemFamily.XIAOMI_HYPEROS -> listOf(
                "底部上滑悬停进入「最近任务」",
                "长按「夸克网盘极简版」卡片，点击「锁定」图标",
            )
            OemFamily.HUAWEI_HARMONY, OemFamily.HONOR_MAGICOS -> listOf(
                "底部上滑悬停进入「最近任务」",
                "按住「夸克网盘极简版」卡片向下轻拉，直到右上角出现锁图标",
            )
            OemFamily.OPPO_COLOROS, OemFamily.ONEPLUS, OemFamily.REALME -> listOf(
                "底部上滑悬停进入「最近任务」",
                "点击卡片右上角「⋮」按钮，选择「锁定」",
            )
            OemFamily.VIVO_ORIGINOS -> listOf(
                "底部上滑悬停进入「最近任务」",
                "下滑卡片或点击右上角图标选择「锁定后台」",
            )
            OemFamily.SAMSUNG_ONEUI -> listOf(
                "进入「最近任务」界面",
                "点击顶部应用图标，选择「保持打开」",
            )
            OemFamily.MEIZU_FLYME -> listOf(
                "底部上滑悬停进入「最近任务」",
                "长按应用卡片或下拉锁定后台",
            )
            else -> listOf(
                "在多任务界面长按应用卡片并锁定（如系统支持）",
                "开启下方「电池无限制」即可在息屏后台持续传输",
            )
        }

        val bgSteps = when (oem) {
            OemFamily.XIAOMI_HYPEROS -> listOf(
                "点击「电池无限制」或在应用详情 → 省电策略选择「无限制」",
                "点击「自启动与后台管理」，允许「夸克网盘极简版」自启动",
                "开启通知栏权限，实时查看上传/下载速度与进度",
            )
            OemFamily.HUAWEI_HARMONY -> listOf(
                "点击「自启动与后台管理」进入「应用启动管理」",
                "找到「夸克网盘极简版」，关闭「自动管理」",
                "手动勾选「允许自启动」「允许关联启动」「允许后台活动」",
            )
            OemFamily.HONOR_MAGICOS -> listOf(
                "点击「自启动与后台管理」进入「应用启动管理」",
                "找到「夸克网盘极简版」，切换为「手动管理」并全部开启",
                "点击「电池无限制」，避免息屏断流",
            )
            OemFamily.OPPO_COLOROS, OemFamily.ONEPLUS, OemFamily.REALME -> listOf(
                "点击「自启动与后台管理」，允许「完全允许后台行为」与「允许自启动」",
                "在电池管理中将本应用设为「不优化 / 允许高耗电」",
                "保持通知权限开启，前台通知栏将实时显示传输进度",
            )
            OemFamily.VIVO_ORIGINOS -> listOf(
                "点击「自启动与后台管理」，在「后台耗电管理」中选择「允许后台高耗电」",
                "在「自启动」列表中开启「夸克网盘极简版」",
                "开启通知栏权限，防止系统回收后台传输进程",
            )
            OemFamily.SAMSUNG_ONEUI -> listOf(
                "点击「电池无限制」，在电池设置中选「不受限制」",
                "在「电池 → 后台使用限制」中将本应用加入「永不休眠的应用程序」",
            )
            OemFamily.MEIZU_FLYME -> listOf(
                "点击「自启动与后台管理」，选择「允许后台运行」",
                "点击「电池无限制」，允许后台高耗电传输",
            )
            else -> listOf(
                "点击「电池无限制」，在系统弹窗中选择「允许」",
                "开启通知栏权限，传输期间常驻通知栏实时展示进度并防止休眠中断",
            )
        }

        val androidVersion = when {
            sdkInt >= 35 -> "Android 15+"
            sdkInt == 34 -> "Android 14"
            sdkInt == 33 -> "Android 13"
            sdkInt >= 31 -> "Android 12"
            sdkInt == 30 -> "Android 11"
            sdkInt == 29 -> "Android 10"
            sdkInt == 28 -> "Android 9"
            else -> "Android 8.x"
        }

        return KeepAliveGuide(
            oem = oem,
            romLabel = "${oem.displayName} · $androidVersion (API $sdkInt)",
            batteryExempt = batteryExempt,
            notificationsEnabled = notificationsEnabled,
            lockTaskSteps = lockSteps,
            backgroundSteps = bgSteps,
            supportsOemAutostartShortcut = oem != OemFamily.STOCK_ANDROID,
        )
    }

    fun inspect(context: Context): KeepAliveGuide {
        val oem = detectOemFamily()
        return buildGuide(
            oem = oem,
            batteryExempt = isIgnoringBatteryOptimizations(context),
            notificationsEnabled = areNotificationsEnabled(context),
        )
    }

    /**
     * One-tap request for native Android battery optimization exemption dialog,
     * falling back to OEM power settings or general battery optimization list.
     */
    fun requestIgnoreBatteryOptimizations(context: Context): Boolean {
        val pkg = context.packageName
        if (!isIgnoringBatteryOptimizations(context)) {
            val direct = Intent(Settings.ACTION_REQUEST_IGNORE_BATTERY_OPTIMIZATIONS).apply {
                data = Uri.parse("package:$pkg")
                addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
            }
            if (tryStartActivity(context, direct)) return true
        }
        val oem = detectOemFamily()
        if (launchFirstMatchingIntent(context, buildOemBatteryIntents(oem, pkg, appLabel(context)))) {
            return true
        }
        val listIntent = Intent(Settings.ACTION_IGNORE_BATTERY_OPTIMIZATION_SETTINGS).apply {
            addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
        }
        if (tryStartActivity(context, listIntent)) return true
        return openAppDetailsSettings(context)
    }

    /**
     * One-tap jump to OEM-specific autostart / background power management screen,
     * gracefully falling back to system battery list or App Details.
     */
    fun openOemBackgroundSettings(context: Context): Boolean {
        val pkg = context.packageName
        val label = appLabel(context)
        val oem = detectOemFamily()
        val candidates = buildOemAutostartIntents(oem, pkg, label) + buildOemBatteryIntents(oem, pkg, label)
        if (launchFirstMatchingIntent(context, candidates)) return true
        val batteryList = Intent(Settings.ACTION_IGNORE_BATTERY_OPTIMIZATION_SETTINGS).apply {
            addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
        }
        if (tryStartActivity(context, batteryList)) return true
        return openAppDetailsSettings(context)
    }

    /**
     * One-tap jump to system notification channel settings for this app (Android 8.0+).
     */
    fun openAppNotificationSettings(context: Context): Boolean {
        val intent = Intent(Settings.ACTION_APP_NOTIFICATION_SETTINGS).apply {
            putExtra(Settings.EXTRA_APP_PACKAGE, context.packageName)
            addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
        }
        if (tryStartActivity(context, intent)) return true
        return openAppDetailsSettings(context)
    }

    fun openAppDetailsSettings(context: Context): Boolean {
        val intent = Intent(Settings.ACTION_APPLICATION_DETAILS_SETTINGS).apply {
            data = Uri.parse("package:${context.packageName}")
            addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
        }
        return tryStartActivity(context, intent)
    }

    internal fun oemAutostartComponents(oem: OemFamily): List<Pair<String, String>> = when (oem) {
        OemFamily.XIAOMI_HYPEROS -> listOf(
            "com.miui.securitycenter" to "com.miui.permcenter.autostart.AutoStartManagementActivity",
            "com.miui.securitycenter" to "com.miui.powercenter.PowerSettings",
        )
        OemFamily.HUAWEI_HARMONY -> listOf(
            "com.huawei.systemmanager" to "com.huawei.systemmanager.appcontrol.activity.StartupAppControlActivity",
            "com.huawei.systemmanager" to "com.huawei.systemmanager.startupmgr.ui.StartupNormalAppListActivity",
            "com.huawei.systemmanager" to "com.huawei.systemmanager.optimize.process.ProtectActivity",
        )
        OemFamily.HONOR_MAGICOS -> listOf(
            "com.hihonor.systemmanager" to "com.hihonor.systemmanager.appcontrol.activity.StartupAppControlActivity",
            "com.hihonor.systemmanager" to "com.hihonor.systemmanager.startupmgr.ui.StartupNormalAppListActivity",
            "com.huawei.systemmanager" to "com.huawei.systemmanager.appcontrol.activity.StartupAppControlActivity",
            "com.huawei.systemmanager" to "com.huawei.systemmanager.optimize.process.ProtectActivity",
        )
        OemFamily.OPPO_COLOROS, OemFamily.ONEPLUS, OemFamily.REALME -> listOf(
            "com.coloros.safecenter" to "com.coloros.safecenter.permission.startup.StartupAppListActivity",
            "com.coloros.safecenter" to "com.coloros.safecenter.startupapp.StartupAppListActivity",
            "com.coloros.safecenter" to "com.coloros.safecenter.permission.startupapp.StartupAppListActivity",
            "com.oppo.safe" to "com.oppo.safe.permission.startup.StartupAppListActivity",
            "com.oneplus.security" to "com.oneplus.security.chainlaunch.view.ChainLaunchAppListActivity",
        )
        OemFamily.VIVO_ORIGINOS -> listOf(
            "com.vivo.permissionmanager" to "com.vivo.permissionmanager.activity.BgStartUpManagerActivity",
            "com.iqoo.secure" to "com.iqoo.secure.ui.phoneoptimize.BgStartUpManager",
            "com.iqoo.secure" to "com.iqoo.secure.ui.phoneoptimize.AddWhiteListActivity",
        )
        OemFamily.SAMSUNG_ONEUI -> listOf(
            "com.samsung.android.lool" to "com.samsung.android.sm.battery.ui.BatteryActivity",
            "com.samsung.android.lool" to "com.samsung.android.sm.ui.battery.BatteryActivity",
            "com.samsung.android.sm" to "com.samsung.android.sm.ui.battery.BatteryActivity",
        )
        OemFamily.MEIZU_FLYME -> listOf(
            "com.meizu.safe" to "com.meizu.safe.permission.SmartBGActivity",
        )
        OemFamily.LENOVO_ZUI -> listOf(
            "com.lenovo.security" to "com.lenovo.security.purebackground.PureBackgroundActivity",
        )
        OemFamily.NUBIA_REDMAGIC -> listOf(
            "cn.nubia.security2" to "cn.nubia.security.appmanage.selfstart.ui.SelfStartActivity",
        )
        OemFamily.STOCK_ANDROID -> emptyList()
    }

    internal fun buildOemAutostartIntents(oem: OemFamily, pkg: String, label: String): List<Intent> {
        val list = oemAutostartComponents(oem).map { (vendorPkg, cls) ->
            Intent().apply {
                component = ComponentName(vendorPkg, cls)
                addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
                if (vendorPkg == "com.meizu.safe") {
                    putExtra("packageName", pkg)
                }
                if (vendorPkg == "com.miui.powerkeeper") {
                    putExtra("package_name", pkg)
                    putExtra("package_label", label)
                }
            }
        }.toMutableList()
        if (oem == OemFamily.MEIZU_FLYME) {
            list += Intent("com.meizu.safe.security.SHOW_APPSEC").apply {
                setPackage("com.meizu.safe")
                putExtra("packageName", pkg)
                addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
            }
        }
        return list
    }

    private fun buildOemBatteryIntents(oem: OemFamily, pkg: String, label: String): List<Intent> {
        val list = mutableListOf<Intent>()
        when (oem) {
            OemFamily.XIAOMI_HYPEROS -> {
                list += Intent().apply {
                    component = ComponentName("com.miui.powerkeeper", "com.miui.powerkeeper.ui.HiddenAppsConfigActivity")
                    putExtra("package_name", pkg)
                    putExtra("package_label", label)
                    addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
                }
            }
            OemFamily.OPPO_COLOROS, OemFamily.ONEPLUS, OemFamily.REALME -> {
                list += Intent().apply {
                    component = ComponentName("com.oplus.battery", "com.oplus.powermanager.fuelgaue.PowerUsageModelActivity")
                    addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
                }
                list += Intent().apply {
                    component = ComponentName("com.coloros.oppoguardelf", "com.coloros.powermanager.fuelgaue.PowerUsageModelActivity")
                    addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
                }
            }
            OemFamily.VIVO_ORIGINOS -> {
                list += Intent().apply {
                    component = ComponentName("com.iqoo.powersaving", "com.iqoo.powersaving.PowerSavingManagerActivity")
                    addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
                }
            }
            else -> Unit
        }
        return list
    }

    private fun launchFirstMatchingIntent(context: Context, intents: List<Intent>): Boolean {
        val pm = context.packageManager
        for (intent in intents) {
            val resolvable = runCatching {
                if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
                    pm.queryIntentActivities(intent, PackageManager.ResolveInfoFlags.of(PackageManager.MATCH_DEFAULT_ONLY.toLong()))
                } else {
                    @Suppress("DEPRECATION")
                    pm.queryIntentActivities(intent, PackageManager.MATCH_DEFAULT_ONLY)
                }
            }.getOrDefault(emptyList()).isNotEmpty()
            if (resolvable && tryStartActivity(context, intent)) {
                return true
            }
        }
        // Second pass: some OEM ROMs hide activities from queryIntentActivities but still accept direct startActivity.
        for (intent in intents) {
            if (tryStartActivity(context, intent)) {
                return true
            }
        }
        return false
    }

    private fun tryStartActivity(context: Context, intent: Intent): Boolean {
        return runCatching {
            context.startActivity(intent)
            true
        }.getOrDefault(false)
    }

    private fun appLabel(context: Context): String {
        return runCatching {
            context.applicationInfo.loadLabel(context.packageManager).toString()
        }.getOrDefault("夸克网盘极简版")
    }
}
