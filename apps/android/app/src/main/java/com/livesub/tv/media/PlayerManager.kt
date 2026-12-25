package com.livesub.tv.media

import android.content.ClipData
import android.content.ComponentName
import android.content.Context
import android.content.Intent
import android.content.pm.ApplicationInfo
import android.content.pm.PackageManager
import android.net.Uri
import android.os.Parcelable
import androidx.core.content.FileProvider
import java.io.File

enum class PlaybackMode {
    AUTO_NATIVE,
    MANUAL_PICKER
}

data class InstalledPlayer(
    val packageName: String,
    val activityName: String,
    val label: String,
    val isSystemApp: Boolean,
    val nativeScore: Int,
    val launchOnlyApp: Boolean = false
)

data class PlaybackPrefs(
    val mode: PlaybackMode = PlaybackMode.AUTO_NATIVE,
    val dontAskAgain: Boolean = false,
    val manualPackage: String? = null,
    val manualActivity: String? = null,
    val manualLabel: String? = null
)

object PlayerManager {
    private const val PREFS_NAME = "livesub_tv_prefs"
    private const val KEY_PLAY_MODE = "playback_mode"
    private const val KEY_DONT_ASK = "playback_dont_ask_again"
    private const val KEY_MANUAL_PKG = "playback_manual_package"
    private const val KEY_MANUAL_ACT = "playback_manual_activity"
    private const val KEY_MANUAL_LABEL = "playback_manual_label"

    private val KNOWN_EXTRA_APPS = listOf(
        "com.plexapp.android",
        "org.xbmc.kodi",
        "org.courville.nova",
        "org.videolan.vlc",
        "com.mxtech.videoplayer.pro",
        "com.mxtech.videoplayer.ad",
        "org.jellyfin.androidtv",
        "tv.emby.embyatv"
    )

    // ----- Pure Kotlin helpers (JVM unit-tested) -----

    fun mimeTypeForVideo(fileName: String): String {
        val ext = fileName.substringAfterLast('.', "").lowercase()
        return when (ext) {
            "mkv" -> "video/x-matroska"
            "mp4", "m4v" -> "video/mp4"
            "ts", "m2ts", "mts" -> "video/mp2t"
            "avi" -> "video/x-msvideo"
            "webm" -> "video/webm"
            "mov" -> "video/quicktime"
            "wmv" -> "video/x-ms-wmv"
            "flv" -> "video/x-flv"
            else -> "video/*"
        }
    }

    fun scoreNativePlayer(packageName: String, activityName: String, isSystemApp: Boolean): Int {
        val pkg = packageName.lowercase()
        val act = activityName.lowercase()

        if (pkg == "com.livesub.tv") return -1
        if (pkg.contains("chrome") || pkg.contains("firefox") || pkg.contains("browser") || pkg.contains("webview")) {
            return -1
        }

        // Zidoo & SoC vendor native hardware players
        if (pkg == "com.zidoo.videoplayer" || pkg == "com.zidoo.player" || pkg.startsWith("com.zidoo.video")) {
            return 1150
        }
        if (pkg == "com.realtek.videoplayer" || pkg == "com.amlogic.mediaplayer" || pkg == "com.hisilicon.android.videoplayer") {
            return 1100
        }
        if (pkg == "com.android.gallery3d" && (act.contains("movie") || act.contains("video") || isSystemApp)) {
            return 1080
        }
        if (pkg == "com.zidoo.fileexplorer") {
            return 960
        }

        // TV OEM built-in system players
        if (pkg.contains("xiaomi") || pkg.contains("miui.video") || pkg.contains("sony") ||
            pkg.contains("tcl") || pkg.contains("hisense") || pkg.contains("dangbei") ||
            pkg == "com.google.android.videos" || isSystemApp
        ) {
            return 850
        }

        // Popular third-party TV players
        return when {
            pkg == "org.xbmc.kodi" -> 580
            pkg == "org.courville.nova" -> 560
            pkg.startsWith("com.mxtech.videoplayer") -> 540
            pkg == "org.videolan.vlc" -> 520
            pkg == "com.brouken.player" -> 500
            pkg == "is.xyz.mpv" -> 480
            pkg == "com.plexapp.android" -> 460
            pkg.contains("jellyfin") || pkg.contains("emby") -> 440
            else -> 100
        }
    }

    fun prefersFileUri(player: InstalledPlayer): Boolean {
        val pkg = player.packageName.lowercase()
        return player.isSystemApp ||
            pkg.contains("com.zidoo") ||
            pkg.contains("gallery3d") ||
            pkg.contains("realtek") ||
            pkg.contains("amlogic") ||
            pkg.contains("hisilicon") ||
            pkg == "org.xbmc.kodi"
    }

    fun pickBestNativePlayer(players: List<InstalledPlayer>): InstalledPlayer? {
        return players
            .filter { !it.launchOnlyApp && it.nativeScore > 0 }
            .maxByOrNull { it.nativeScore }
    }

    // ----- Preferences -----

    fun loadPrefs(context: Context): PlaybackPrefs {
        val p = context.getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE)
        val modeRaw = p.getString(KEY_PLAY_MODE, PlaybackMode.AUTO_NATIVE.name)
        val mode = runCatching { PlaybackMode.valueOf(modeRaw ?: "") }.getOrDefault(PlaybackMode.AUTO_NATIVE)
        return PlaybackPrefs(
            mode = mode,
            dontAskAgain = p.getBoolean(KEY_DONT_ASK, false),
            manualPackage = p.getString(KEY_MANUAL_PKG, null),
            manualActivity = p.getString(KEY_MANUAL_ACT, null),
            manualLabel = p.getString(KEY_MANUAL_LABEL, null)
        )
    }

    fun savePrefs(context: Context, prefs: PlaybackPrefs) {
        context.getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE)
            .edit()
            .putString(KEY_PLAY_MODE, prefs.mode.name)
            .putBoolean(KEY_DONT_ASK, prefs.dontAskAgain)
            .putString(KEY_MANUAL_PKG, prefs.manualPackage)
            .putString(KEY_MANUAL_ACT, prefs.manualActivity)
            .putString(KEY_MANUAL_LABEL, prefs.manualLabel)
            .apply()
    }

    // ----- Probe & Launch -----

    @Suppress("DEPRECATION")
    fun probeInstalledPlayers(context: Context, videoFile: File): List<InstalledPlayer> {
        val pm = context.packageManager
        val mime = mimeTypeForVideo(videoFile.name)
        val seenKeys = mutableSetOf<String>()
        val seenPackages = mutableSetOf<String>()
        val result = mutableListOf<InstalledPlayer>()

        fun collectByMime(targetMime: String) {
            val probeUri = Uri.fromFile(videoFile)
            val intent = Intent(Intent.ACTION_VIEW).apply {
                setDataAndType(probeUri, targetMime)
            }
            val resolves = runCatching {
                pm.queryIntentActivities(intent, PackageManager.MATCH_DEFAULT_ONLY or PackageManager.GET_RESOLVED_FILTER)
            }.getOrDefault(emptyList())
            val allResolves = if (resolves.isEmpty()) {
                runCatching { pm.queryIntentActivities(intent, 0) }.getOrDefault(emptyList())
            } else {
                resolves
            }
            for (ri in allResolves) {
                val ai = ri.activityInfo ?: continue
                val key = "${ai.packageName}/${ai.name}"
                if (!seenKeys.add(key)) continue
                val appFlags = ai.applicationInfo?.flags ?: 0
                val isSys = (appFlags and (ApplicationInfo.FLAG_SYSTEM or ApplicationInfo.FLAG_UPDATED_SYSTEM_APP)) != 0
                val score = scoreNativePlayer(ai.packageName, ai.name, isSys)
                if (score <= 0) continue
                val label = runCatching { ri.loadLabel(pm).toString() }.getOrDefault(ai.packageName)
                seenPackages.add(ai.packageName)
                result.add(
                    InstalledPlayer(
                        packageName = ai.packageName,
                        activityName = ai.name,
                        label = label,
                        isSystemApp = isSys,
                        nativeScore = score,
                        launchOnlyApp = false
                    )
                )
            }
        }

        collectByMime(mime)
        if (mime != "video/*") {
            collectByMime("video/*")
        }

        // Also surface popular installed media apps (e.g. Plex / Jellyfin / Emby) that may not register ACTION_VIEW
        for (pkg in KNOWN_EXTRA_APPS) {
            if (pkg in seenPackages) continue
            val launchIntent = runCatching { pm.getLaunchIntentForPackage(pkg) }.getOrNull() ?: continue
            val comp = launchIntent.component ?: continue
            val appInfo = runCatching { pm.getApplicationInfo(pkg, 0) }.getOrNull() ?: continue
            val isSys = (appInfo.flags and ApplicationInfo.FLAG_SYSTEM) != 0
            val label = runCatching { pm.getApplicationLabel(appInfo).toString() }.getOrDefault(pkg)
            val score = scoreNativePlayer(pkg, comp.className, isSys)
            if (score <= 0) continue
            result.add(
                InstalledPlayer(
                    packageName = pkg,
                    activityName = comp.className,
                    label = label,
                    isSystemApp = isSys,
                    nativeScore = score - 10,
                    launchOnlyApp = true
                )
            )
        }

        return result.sortedWith(
            compareByDescending<InstalledPlayer> { !it.launchOnlyApp }
                .thenByDescending { it.nativeScore }
                .thenBy { it.label.lowercase() }
        )
    }

    fun launchWithPlayer(
        context: Context,
        videoFile: File,
        srtFile: File?,
        player: InstalledPlayer
    ): Result<Unit> = runCatching {
        if (player.launchOnlyApp) {
            val launchIntent = context.packageManager.getLaunchIntentForPackage(player.packageName)
                ?: error("无法获取 ${player.label} 启动入口")
            launchIntent.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
            context.startActivity(launchIntent)
            return@runCatching
        }

        val mime = mimeTypeForVideo(videoFile.name)
        val validSrt = srtFile?.takeIf { it.exists() && it.length() > 0L }

        if (prefersFileUri(player)) {
            val fileAttempt = runCatching {
                startExplicitViewIntent(context, videoFile, validSrt, player, mime, useFileUri = true)
            }
            if (fileAttempt.isSuccess) return@runCatching
            startExplicitViewIntent(context, videoFile, validSrt, player, mime, useFileUri = false)
        } else {
            val contentAttempt = runCatching {
                startExplicitViewIntent(context, videoFile, validSrt, player, mime, useFileUri = false)
            }
            if (contentAttempt.isSuccess) return@runCatching
            startExplicitViewIntent(context, videoFile, validSrt, player, mime, useFileUri = true)
        }
    }

    private fun startExplicitViewIntent(
        context: Context,
        videoFile: File,
        srtFile: File?,
        player: InstalledPlayer,
        mime: String,
        useFileUri: Boolean
    ) {
        val authority = "${context.packageName}.fileprovider"
        val videoUri = if (useFileUri) {
            Uri.fromFile(videoFile)
        } else {
            FileProvider.getUriForFile(context, authority, videoFile)
        }

        val intent = Intent(Intent.ACTION_VIEW).apply {
            component = ComponentName(player.packageName, player.activityName)
            setDataAndType(videoUri, mime)
            addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
            if (!useFileUri) {
                addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION)
            }
        }

        if (!useFileUri) {
            runCatching {
                context.grantUriPermission(
                    player.packageName,
                    videoUri,
                    Intent.FLAG_GRANT_READ_URI_PERMISSION
                )
            }
        }

        if (srtFile != null) {
            val srtUri = if (useFileUri) {
                Uri.fromFile(srtFile)
            } else {
                FileProvider.getUriForFile(context, authority, srtFile)
            }
            if (!useFileUri) {
                runCatching {
                    context.grantUriPermission(
                        player.packageName,
                        srtUri,
                        Intent.FLAG_GRANT_READ_URI_PERMISSION
                    )
                }
                val clip = ClipData.newUri(context.contentResolver, "video", videoUri)
                clip.addItem(ClipData.Item(srtUri))
                intent.clipData = clip
            }
            intent.putExtra("subs", arrayOf<Parcelable>(srtUri))
            intent.putExtra("subs.enable", arrayOf<Parcelable>(srtUri))
            intent.putExtra("subs.name", arrayOf(srtFile.name))
            intent.putExtra("subtitles_location", srtFile.absolutePath)
            intent.putExtra("subtitle_path", srtFile.absolutePath)
        }

        context.startActivity(intent)
    }
}
