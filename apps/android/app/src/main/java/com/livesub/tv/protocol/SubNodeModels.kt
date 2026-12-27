package com.livesub.tv.protocol

import com.google.gson.annotations.SerializedName

/**
 * Mirror of Rust `sub-sync::subnode` protocol (`subnode/1`).
 * `nodeKind` reserves `"pc"`, `"phone"`, and `"cloud"` so future phone/cloud nodes plug straight in.
 */
data class NodeCapabilities(
    @SerializedName("asr") val asr: List<String> = emptyList(),
    @SerializedName("translate") val translate: List<String> = emptyList(),
    @SerializedName("extract_media") val extractMedia: Boolean = false
)

data class NodeBeacon(
    @SerializedName("type") val type: String = "beacon",
    @SerializedName("protocol") val protocol: String = SUBNODE_PROTOCOL,
    @SerializedName("node_id") val nodeId: String = "",
    @SerializedName("node_name") val nodeName: String = "",
    @SerializedName("node_kind") val nodeKind: String = "pc",
    @SerializedName("http_port") val httpPort: Int = SUBNODE_HTTP_PORT,
    @SerializedName("lan_ips") val lanIps: List<String> = emptyList(),
    @SerializedName("capabilities") val capabilities: NodeCapabilities = NodeCapabilities(),
    @SerializedName("status") val status: String = "idle",
    @SerializedName("active_job") val activeJob: String? = null
)

data class DiscoverMessage(
    @SerializedName("type") val type: String = "discover",
    @SerializedName("protocol") val protocol: String = SUBNODE_PROTOCOL
)

data class JobInfo(
    @SerializedName("job_id") val jobId: String = "",
    @SerializedName("title") val title: String = "",
    @SerializedName("mode") val mode: String = "",
    @SerializedName("stage") val stage: String = "queued",
    @SerializedName("progress") val progress: Int = 0,
    @SerializedName("detail") val detail: String = "",
    @SerializedName("elapsed_ms") val elapsedMs: Long = 0,
    @SerializedName("subtitle_count") val subtitleCount: Int = 0,
    @SerializedName("sidecar_path") val sidecarPath: String? = null,
    @SerializedName("error") val error: String? = null
)

data class JobSubmitResponse(
    @SerializedName("job_id") val jobId: String = ""
)

data class OnlineSubtitleItem(
    @SerializedName("id") val id: String = "",
    @SerializedName("source") val source: String = "",
    @SerializedName("title") val title: String = "",
    @SerializedName("language_label") val languageLabel: String = "",
    @SerializedName("ext") val ext: String = "srt",
    @SerializedName("download_url") val downloadUrl: String = "",
    @SerializedName("is_bilingual") val isBilingual: Boolean = false,
    @SerializedName("is_zh") val isZh: Boolean = false,
    @SerializedName("score") val score: Int = 0
)

data class OnlineSearchResponse(
    @SerializedName("ok") val ok: Boolean = false,
    @SerializedName("items") val items: List<OnlineSubtitleItem> = emptyList()
)

data class OnlineDownloadResponse(
    @SerializedName("ok") val ok: Boolean = false,
    @SerializedName("subtitle_count") val subtitleCount: Int = 0,
    @SerializedName("written_path") val writtenPath: String? = null,
    @SerializedName("smb_written") val smbWritten: Boolean = false,
    @SerializedName("srt_text") val srtText: String? = null,
    @SerializedName("error") val error: String? = null
)

data class PcEmbeddedSubtitleTrack(
    @SerializedName("index") val index: Int = -1,
    @SerializedName("lang") val lang: String = "",
    @SerializedName("title") val title: String = "",
    @SerializedName("codec") val codec: String = "",
    @SerializedName("is_zh") val isZh: Boolean = false,
    @SerializedName("is_en") val isEn: Boolean = false,
    @SerializedName("is_sdh") val isSdh: Boolean = false,
    @SerializedName("is_forced") val isForced: Boolean = false,
    @SerializedName("frame_count") val frameCount: Long? = null,
    @SerializedName("full_likely") val fullLikely: Boolean = false
)

data class PcEmbeddedInspectResponse(
    @SerializedName("ok") val ok: Boolean = false,
    @SerializedName("duration_secs") val durationSecs: Double? = null,
    @SerializedName("has_official_zh") val hasOfficialZh: Boolean = false,
    @SerializedName("best_zh_index") val bestZhIndex: Int? = null,
    @SerializedName("best_foreign_index") val bestForeignIndex: Int? = null,
    @SerializedName("tracks") val tracks: List<PcEmbeddedSubtitleTrack> = emptyList(),
    @SerializedName("error") val error: String? = null
)

data class PcExtractEmbeddedResponse(
    @SerializedName("ok") val ok: Boolean = false,
    @SerializedName("subtitle_count") val subtitleCount: Int = 0,
    @SerializedName("written_path") val writtenPath: String? = null,
    @SerializedName("srt_text") val srtText: String? = null,
    @SerializedName("error") val error: String? = null
)

data class DiscoveredNode(
    val host: String,
    val beacon: NodeBeacon,
    val lastSeenMs: Long
) {
    val baseUrl: String get() = "http://$host:${beacon.httpPort}"

    fun summaryLabel(): String {
        val kindTag = when (beacon.nodeKind) {
            "pc" -> "PC"
            "phone" -> "手机"
            "cloud" -> "云端"
            else -> beacon.nodeKind
        }
        val asrShort = if (beacon.capabilities.asr.isNotEmpty()) "ASR✓" else "ASR✗"
        val trShort = if (beacon.capabilities.translate.isNotEmpty()) "翻译✓" else "翻译✗"
        return "[$kindTag] ${beacon.nodeName} ($host) · $asrShort · $trShort"
    }
}

const val SUBNODE_PROTOCOL = "subnode/1"
const val SUBNODE_DISCOVERY_PORT = 18768
const val SUBNODE_HTTP_PORT = 18769

fun sidecarZhSrtName(mediaFileName: String): String {
    val dot = mediaFileName.lastIndexOf('.')
    val stem = if (dot > 0) mediaFileName.substring(0, dot) else mediaFileName
    return "$stem.zh.srt"
}
