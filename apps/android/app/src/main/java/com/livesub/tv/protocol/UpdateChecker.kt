package com.livesub.tv.protocol

import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext
import okhttp3.OkHttpClient
import okhttp3.Request
import org.json.JSONObject
import java.net.InetAddress
import java.net.URI
import java.util.concurrent.TimeUnit

data class UpdateCheckResult(
    val ok: Boolean,
    val hasUpdate: Boolean,
    val currentVersion: String,
    val latestVersion: String,
    val releaseNotes: String,
    val downloadUrl: String,
    val message: String
)

object UpdateChecker {
    const val CURRENT_VERSION = "0.6.0-demo"
    const val CURRENT_VERSION_CODE = 9
    const val DEFAULT_UPDATE_URL = "https://api.github.com/repos/poea13/LiveSub/releases/latest"

    val CURRENT_CHANGELOG: String = """
        版本：v$CURRENT_VERSION (build $CURRENT_VERSION_CODE)

        ✨ 本次新增
        • 在线版本检查与更新公告栏：顶栏新增「更新」入口，自动拉取远端更新说明与修复内容
        • 长按确认键删除字幕：遥控器长按任意字幕或已生成字幕的视频即可弹出安全删除确认框
        • 菜单双通道删除：在「已有字幕」「已生成历史」「双语字幕」弹窗内同样提供删除按钮
        • 安全白名单与 SMB 联动：仅允许删除字幕文件（绝不误删原视频），本机/SAF 无权时自动委托 PC SMB 删除

        🎨 界面升级
        • 全新暗夜暖金撞色配色（暖曜石黑 + 焦糖琥珀金 + 柔雾丁香紫 + 鼠尾草灰绿），大幅降低夜间大屏刺眼感

        🔧 修复与优化
        • 删除字幕后自动清理防重复索引并原地刷新列表，保持遥控器焦点不回跳
        • 兼容新旧 PC 算力节点（配合 PC v0.5.2 可直接通过 SMB 删除外置盘字幕）
    """.trimIndent()

    private val client = OkHttpClient.Builder()
        .connectTimeout(6, TimeUnit.SECONDS)
        .readTimeout(10, TimeUnit.SECONDS)
        .build()

    fun parseSemver(raw: String): Triple<Int, Int, Int> {
        val core = raw.trim()
            .removePrefix("v")
            .removePrefix("V")
            .substringBefore('-')
            .substringBefore('+')
        val parts = core.split('.')
        val maj = parts.getOrNull(0)?.toIntOrNull() ?: 0
        val min = parts.getOrNull(1)?.toIntOrNull() ?: 0
        val pat = parts.getOrNull(2)?.toIntOrNull() ?: 0
        return Triple(maj, min, pat)
    }

    fun compareSemver(a: String, b: String): Int {
        val pa = parseSemver(a)
        val pb = parseSemver(b)
        if (pa.first != pb.first) return pa.first.compareTo(pb.first)
        if (pa.second != pb.second) return pa.second.compareTo(pb.second)
        return pa.third.compareTo(pb.third)
    }

    fun isSafePublicHttpsUrl(rawUrl: String): Boolean {
        val trimmed = rawUrl.trim()
        if (trimmed.isEmpty()) return false
        if (trimmed.any { it <= ' ' || it.code == 127 }) return false
        val uri = runCatching { URI(trimmed) }.getOrNull() ?: return false
        if (!"https".equals(uri.scheme, ignoreCase = true)) return false
        val host = uri.host?.trim()?.lowercase() ?: return false
        if (host.isEmpty() || host == "localhost" || host.endsWith(".local") || host.endsWith(".localhost")) {
            return false
        }
        // Reject private/loopback/link-local IPv4 & IPv6 literals directly
        val ipv4Match = Regex("""^(\d{1,3})\.(\d{1,3})\.(\d{1,3})\.(\d{1,3})$""").matchEntire(host)
        if (ipv4Match != null) {
            val (o1, o2, _, _) = ipv4Match.destructured
            val a = o1.toIntOrNull() ?: return false
            val b = o2.toIntOrNull() ?: return false
            if (a == 0 || a == 10 || a == 127 || a >= 224) return false
            if (a == 169 && b == 254) return false
            if (a == 172 && b in 16..31) return false
            if (a == 192 && b == 168) return false
            if (a == 100 && b in 64..127) return false
            return true
        }
        if (host.contains(':')) {
            val cleanV6 = host.removePrefix("[").removeSuffix("]")
            val addr = runCatching { InetAddress.getByName(cleanV6) }.getOrNull() ?: return false
            if (addr.isLoopbackAddress || addr.isLinkLocalAddress || addr.isSiteLocalAddress || addr.isAnyLocalAddress) {
                return false
            }
        }
        return true
    }

    suspend fun checkOnlineUpdate(manifestUrl: String): UpdateCheckResult = withContext(Dispatchers.IO) {
        val url = manifestUrl.trim().ifEmpty { DEFAULT_UPDATE_URL }
        if (!isSafePublicHttpsUrl(url)) {
            return@withContext UpdateCheckResult(
                ok = false,
                hasUpdate = false,
                currentVersion = CURRENT_VERSION,
                latestVersion = CURRENT_VERSION,
                releaseNotes = "",
                downloadUrl = "",
                message = "安全限制：更新源必须是公网 https:// 地址"
            )
        }

        runCatching {
            val req = Request.Builder()
                .url(url)
                .header("User-Agent", "LiveSubTV/$CURRENT_VERSION")
                .header("Accept", "application/json")
                .get()
                .build()
            client.newCall(req).execute().use { resp ->
                if (resp.code == 404) {
                    return@withContext UpdateCheckResult(
                        ok = false,
                        hasUpdate = false,
                        currentVersion = CURRENT_VERSION,
                        latestVersion = CURRENT_VERSION,
                        releaseNotes = "",
                        downloadUrl = "",
                        message = "更新源暂未发布正式 Release（HTTP 404）"
                    )
                }
                if (!resp.isSuccessful) {
                    return@withContext UpdateCheckResult(
                        ok = false,
                        hasUpdate = false,
                        currentVersion = CURRENT_VERSION,
                        latestVersion = CURRENT_VERSION,
                        releaseNotes = "",
                        downloadUrl = "",
                        message = "连接更新源失败（HTTP ${resp.code}）"
                    )
                }
                val body = resp.body?.string().orEmpty()
                val json = JSONObject(body)
                val latest = json.optString("tv_version")
                    .ifBlank { json.optString("tag_name") }
                    .ifBlank { json.optString("version") }
                    .trim()
                    .ifBlank { CURRENT_VERSION }

                val notes = json.optString("notes")
                    .ifBlank { json.optString("changelog") }
                    .ifBlank { json.optString("body") }
                    .trim()
                    .take(1500)

                var apkUrl = ""
                val assets = json.optJSONArray("assets")
                if (assets != null) {
                    for (i in 0 until assets.length()) {
                        val asset = assets.optJSONObject(i) ?: continue
                        val name = asset.optString("name").lowercase()
                        val dl = asset.optString("browser_download_url")
                        if (name.endsWith(".apk") && isSafePublicHttpsUrl(dl)) {
                            apkUrl = dl
                            break
                        }
                    }
                }
                val candidateUrl = apkUrl
                    .ifBlank { json.optString("tv_download_url") }
                    .ifBlank { json.optString("download_url") }
                    .ifBlank { json.optString("html_url") }
                    .trim()
                val safeDownloadUrl = if (isSafePublicHttpsUrl(candidateUrl)) candidateUrl else ""

                val hasUpdate = compareSemver(latest, CURRENT_VERSION) > 0
                val message = if (hasUpdate) {
                    "发现新版本 $latest（当前 v$CURRENT_VERSION）"
                } else {
                    "当前已是最新版本 v$CURRENT_VERSION"
                }
                UpdateCheckResult(
                    ok = true,
                    hasUpdate = hasUpdate,
                    currentVersion = CURRENT_VERSION,
                    latestVersion = latest,
                    releaseNotes = notes,
                    downloadUrl = safeDownloadUrl,
                    message = message
                )
            }
        }.getOrElse { err ->
            UpdateCheckResult(
                ok = false,
                hasUpdate = false,
                currentVersion = CURRENT_VERSION,
                latestVersion = CURRENT_VERSION,
                releaseNotes = "",
                downloadUrl = "",
                message = "检查更新失败：${err.message ?: "网络异常"}"
            )
        }
    }
}
