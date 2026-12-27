package com.livesub.tv.protocol

import com.google.gson.Gson
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext
import okhttp3.MediaType.Companion.toMediaType
import okhttp3.OkHttpClient
import okhttp3.Request
import okhttp3.RequestBody.Companion.asRequestBody
import okhttp3.RequestBody.Companion.toRequestBody
import org.json.JSONObject
import java.io.File
import java.net.URLEncoder
import java.util.concurrent.TimeUnit

class SubNodeClient {
    private val gson = Gson()
    private val jsonType = "application/json; charset=utf-8".toMediaType()
    private val octetType = "application/octet-stream".toMediaType()

    private val shortClient = OkHttpClient.Builder()
        .connectTimeout(4, TimeUnit.SECONDS)
        .readTimeout(15, TimeUnit.SECONDS)
        .writeTimeout(15, TimeUnit.SECONDS)
        .build()

    private val uploadClient = OkHttpClient.Builder()
        .connectTimeout(6, TimeUnit.SECONDS)
        .readTimeout(120, TimeUnit.SECONDS)
        .writeTimeout(180, TimeUnit.SECONDS)
        .build()

    suspend fun probe(host: String, port: Int = SUBNODE_HTTP_PORT): Result<DiscoveredNode> =
        withContext(Dispatchers.IO) {
            runCatching {
                val req = Request.Builder()
                    .url("http://$host:$port/v1/probe")
                    .get()
                    .build()
                shortClient.newCall(req).execute().use { resp ->
                    if (!resp.isSuccessful) error("HTTP ${resp.code}")
                    val body = resp.body?.string() ?: error("空响应")
                    val beacon = gson.fromJson(body, NodeBeacon::class.java)
                    DiscoveredNode(host = host, beacon = beacon, lastSeenMs = System.currentTimeMillis())
                }
            }
        }

    suspend fun submitSrt(
        node: DiscoveredNode,
        title: String,
        srtText: String,
        targetLang: String = "zh",
        bilingual: Boolean = true,
        sourcePath: String? = null
    ): Result<String> = withContext(Dispatchers.IO) {
        runCatching {
            val map = mutableMapOf<String, Any>(
                "title" to title,
                "srt" to srtText,
                "target_lang" to targetLang,
                "bilingual" to bilingual
            )
            if (!sourcePath.isNullOrBlank()) {
                map["source_path"] = sourcePath
            }
            val payload = gson.toJson(map)
            val req = Request.Builder()
                .url("${node.baseUrl}/v1/jobs/translate-srt")
                .post(payload.toRequestBody(jsonType))
                .build()
            shortClient.newCall(req).execute().use { resp ->
                val text = resp.body?.string().orEmpty()
                if (!resp.isSuccessful) error("提交字幕失败 HTTP ${resp.code}: $text")
                gson.fromJson(text, JobSubmitResponse::class.java).jobId
            }
        }
    }

    suspend fun submitAudioStream(
        node: DiscoveredNode,
        title: String,
        ext: String,
        file: File,
        targetLang: String = "zh",
        bilingual: Boolean = true,
        sourcePath: String? = null
    ): Result<String> = withContext(Dispatchers.IO) {
        runCatching {
            val encodedTitle = URLEncoder.encode(title, "UTF-8")
            val builder = Request.Builder()
                .url("${node.baseUrl}/v1/jobs/from-audio")
                .header("X-Title", encodedTitle)
                .header("X-Ext", ext)
                .header("X-Target-Lang", targetLang)
                .header("X-Bilingual", if (bilingual) "1" else "0")
            if (!sourcePath.isNullOrBlank()) {
                builder.header("X-Source-Path", URLEncoder.encode(sourcePath, "UTF-8"))
            }
            val req = builder
                .post(file.asRequestBody(octetType))
                .build()
            uploadClient.newCall(req).execute().use { resp ->
                val text = resp.body?.string().orEmpty()
                if (!resp.isSuccessful) error("上传音轨失败 HTTP ${resp.code}: $text")
                gson.fromJson(text, JobSubmitResponse::class.java).jobId
            }
        }
    }

    suspend fun submitDirectStreamUrl(
        node: DiscoveredNode,
        title: String,
        streamUrl: String,
        targetLang: String = "zh",
        bilingual: Boolean = true,
        sourcePath: String? = null
    ): Result<String> = withContext(Dispatchers.IO) {
        runCatching {
            val map = mutableMapOf<String, Any>(
                "title" to title,
                "url" to streamUrl,
                "target_lang" to targetLang,
                "bilingual" to bilingual
            )
            if (!sourcePath.isNullOrBlank()) {
                map["source_path"] = sourcePath
            }
            val payload = gson.toJson(map)
            val req = Request.Builder()
                .url("${node.baseUrl}/v1/jobs/from-url")
                .post(payload.toRequestBody(jsonType))
                .build()
            shortClient.newCall(req).execute().use { resp ->
                val text = resp.body?.string().orEmpty()
                if (!resp.isSuccessful) error("提交直读任务失败 HTTP ${resp.code}: $text")
                gson.fromJson(text, JobSubmitResponse::class.java).jobId
            }
        }
    }

    suspend fun requestSmbWriteback(
        node: DiscoveredNode,
        sourcePath: String,
        srtText: String,
        tvIp: String? = null
    ): Result<String> = withContext(Dispatchers.IO) {
        runCatching {
            val map = mutableMapOf<String, Any>(
                "source_path" to sourcePath,
                "srt" to srtText
            )
            if (!tvIp.isNullOrBlank()) {
                map["tv_ip"] = tvIp
            }
            val req = Request.Builder()
                .url("${node.baseUrl}/v1/smb/writeback")
                .post(gson.toJson(map).toRequestBody(jsonType))
                .build()
            shortClient.newCall(req).execute().use { resp ->
                val text = resp.body?.string().orEmpty()
                if (!resp.isSuccessful) error("SMB 回写请求失败 HTTP ${resp.code}: $text")
                val obj = JSONObject(text)
                if (obj.optBoolean("ok", false)) {
                    val path = obj.optString("written_path")
                    if (path.isNotBlank()) path else error("PC 未返回写入路径")
                } else {
                    error(obj.optString("error").ifBlank { "电脑 SMB 回写失败" })
                }
            }
        }
    }

    suspend fun requestSmbDeleteSubtitle(
        node: DiscoveredNode,
        subtitlePath: String,
        tvIp: String? = null
    ): Result<String> = withContext(Dispatchers.IO) {
        runCatching {
            val map = mutableMapOf<String, Any>("subtitle_path" to subtitlePath)
            if (!tvIp.isNullOrBlank()) {
                map["tv_ip"] = tvIp
            }
            val req = Request.Builder()
                .url("${node.baseUrl}/v1/smb/delete-subtitle")
                .post(gson.toJson(map).toRequestBody(jsonType))
                .build()
            shortClient.newCall(req).execute().use { resp ->
                if (resp.code == 404) {
                    error("电脑端需升级到 v0.5.2 才支持 SMB 远程删字幕")
                }
                val text = resp.body?.string().orEmpty()
                if (!resp.isSuccessful) error("SMB 删字幕请求失败 HTTP ${resp.code}: $text")
                val obj = JSONObject(text)
                if (obj.optBoolean("ok", false)) {
                    obj.optString("deleted_path").ifBlank { subtitlePath }
                } else {
                    error(obj.optString("error").ifBlank { "电脑 SMB 删除字幕失败" })
                }
            }
        }
    }

    suspend fun getJob(node: DiscoveredNode, jobId: String): Result<JobInfo> =
        withContext(Dispatchers.IO) {
            runCatching {
                val req = Request.Builder()
                    .url("${node.baseUrl}/v1/jobs/$jobId")
                    .get()
                    .build()
                shortClient.newCall(req).execute().use { resp ->
                    val text = resp.body?.string().orEmpty()
                    if (!resp.isSuccessful) error("查询任务失败 HTTP ${resp.code}: $text")
                    gson.fromJson(text, JobInfo::class.java)
                }
            }
        }

    suspend fun downloadResultSrt(node: DiscoveredNode, jobId: String): Result<ByteArray> =
        withContext(Dispatchers.IO) {
            runCatching {
                val req = Request.Builder()
                    .url("${node.baseUrl}/v1/jobs/$jobId/result.srt")
                    .get()
                    .build()
                shortClient.newCall(req).execute().use { resp ->
                    if (!resp.isSuccessful) error("下载字幕失败 HTTP ${resp.code}")
                    resp.body?.bytes() ?: error("空字幕内容")
                }
            }
        }

    suspend fun searchOnlineSubtitles(
        node: DiscoveredNode,
        query: String
    ): Result<List<OnlineSubtitleItem>> = withContext(Dispatchers.IO) {
        runCatching {
            val payload = gson.toJson(mapOf("query" to query))
            val req = Request.Builder()
                .url("${node.baseUrl}/v1/subtitles/online/search")
                .post(payload.toRequestBody(jsonType))
                .build()
            shortClient.newCall(req).execute().use { resp ->
                if (resp.code == 404) {
                    error("电脑端需升级到 v0.5.0 才支持在线搜中字，仍可直接 AI 生成")
                }
                val text = resp.body?.string().orEmpty()
                if (!resp.isSuccessful) error("搜索在线字幕失败 HTTP ${resp.code}: $text")
                gson.fromJson(text, OnlineSearchResponse::class.java).items
            }
        }
    }

    suspend fun downloadOnlineSubtitle(
        node: DiscoveredNode,
        item: OnlineSubtitleItem,
        sourcePath: String,
        tvIp: String? = null
    ): Result<OnlineDownloadResponse> = withContext(Dispatchers.IO) {
        runCatching {
            val map = mutableMapOf<String, Any>(
                "url" to item.downloadUrl,
                "ext" to item.ext,
                "source_path" to sourcePath,
                "return_srt" to true
            )
            if (!tvIp.isNullOrBlank()) {
                map["tv_ip"] = tvIp
            }
            val req = Request.Builder()
                .url("${node.baseUrl}/v1/subtitles/online/download")
                .post(gson.toJson(map).toRequestBody(jsonType))
                .build()
            uploadClient.newCall(req).execute().use { resp ->
                if (resp.code == 404) {
                    error("电脑端需升级到 v0.5.0 才支持在线字幕下载")
                }
                val text = resp.body?.string().orEmpty()
                if (!resp.isSuccessful) error("下载在线字幕失败 HTTP ${resp.code}: $text")
                val parsed = gson.fromJson(text, OnlineDownloadResponse::class.java)
                if (!parsed.ok) error(parsed.error ?: "在线字幕下载失败")
                parsed
            }
        }
    }

    suspend fun inspectEmbeddedSubtitles(
        node: DiscoveredNode,
        streamUrl: String
    ): Result<PcEmbeddedInspectResponse> = withContext(Dispatchers.IO) {
        runCatching {
            val payload = gson.toJson(mapOf("url" to streamUrl))
            val req = Request.Builder()
                .url("${node.baseUrl}/v1/subtitles/inspect")
                .post(payload.toRequestBody(jsonType))
                .build()
            uploadClient.newCall(req).execute().use { resp ->
                if (resp.code == 404) {
                    error("电脑端需升级到 v0.5.0 以上才支持内嵌字幕提取接口")
                }
                val text = resp.body?.string().orEmpty()
                if (!resp.isSuccessful) error("探测内嵌字幕失败 HTTP ${resp.code}: $text")
                val parsed = gson.fromJson(text, PcEmbeddedInspectResponse::class.java)
                if (!parsed.ok) error(parsed.error ?: "探测内嵌字幕失败")
                parsed
            }
        }
    }

    suspend fun extractEmbeddedSubtitle(
        node: DiscoveredNode,
        streamUrl: String,
        streamIndex: Int,
        sourcePath: String,
        tvIp: String? = null
    ): Result<PcExtractEmbeddedResponse> = withContext(Dispatchers.IO) {
        runCatching {
            val map = mutableMapOf<String, Any>(
                "url" to streamUrl,
                "stream_index" to streamIndex,
                "source_path" to sourcePath
            )
            if (!tvIp.isNullOrBlank()) {
                map["tv_ip"] = tvIp
            }
            val req = Request.Builder()
                .url("${node.baseUrl}/v1/subtitles/extract-embedded")
                .post(gson.toJson(map).toRequestBody(jsonType))
                .build()
            uploadClient.newCall(req).execute().use { resp ->
                if (resp.code == 404) {
                    error("电脑端需升级到 v0.5.0 以上才支持内嵌字幕提取")
                }
                val text = resp.body?.string().orEmpty()
                if (!resp.isSuccessful) error("提取内嵌字幕失败 HTTP ${resp.code}: $text")
                val parsed = gson.fromJson(text, PcExtractEmbeddedResponse::class.java)
                if (!parsed.ok) error(parsed.error ?: "提取内嵌字幕失败")
                parsed
            }
        }
    }
}
