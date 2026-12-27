package com.livesub.tv.media

import android.media.MediaExtractor
import android.media.MediaFormat
import java.io.File
import java.io.IOException
import java.io.RandomAccessFile
import java.nio.charset.StandardCharsets

data class EmbeddedSubtitleTrack(
    val trackNumber: Int,
    val language: String,
    val title: String,
    val codec: String,
    val isChinese: Boolean,
    val isEnglish: Boolean,
    val isForced: Boolean,
    val isCommentary: Boolean,
    val isTextBased: Boolean
) {
    fun displayLabel(): String {
        val namePart = when {
            title.isNotBlank() -> title.trim()
            language.isNotBlank() -> language.trim()
            isChinese -> "中文"
            isEnglish -> "英语"
            else -> "轨道#$trackNumber"
        }
        val formatPart = shortCodecLabel(codec, isTextBased)
        return "$namePart · $formatPart"
    }

    private fun shortCodecLabel(rawCodec: String, textBased: Boolean): String {
        val c = rawCodec.trim().uppercase()
        return when {
            c.contains("PGS") -> "PGS图形字幕"
            c.contains("VOBSUB") || c.contains("DVD") -> "VobSub图形字幕"
            c.contains("DVBSUB") -> "DVB图形字幕"
            c.contains("ASS") -> "ASS"
            c.contains("SSA") -> "SSA"
            c.contains("UTF8") || c.contains("SUBRIP") || c == "SRT" -> "SRT"
            c.contains("WEBVTT") || c == "VTT" -> "VTT"
            c.contains("TTML") -> "TTML"
            c.contains("MOV_TEXT") || c.contains("TX3G") -> "TX3G"
            c.contains("CEA-608") || c.contains("CEA-708") -> "CC"
            rawCodec.isBlank() -> if (textBased) "文本字幕" else "图形字幕"
            else -> if (textBased) rawCodec else "$rawCodec(图形)"
        }
    }
}

data class EmbeddedSubtitleProbeResult(
    val probedLocally: Boolean,
    val source: String,
    val tracks: List<EmbeddedSubtitleTrack> = emptyList(),
    val error: String? = null
) {
    val fullChineseTracks: List<EmbeddedSubtitleTrack>
        get() = tracks.filter { it.isChinese && !it.isForced && !it.isCommentary }

    val hasChineseSubtitle: Boolean
        get() = fullChineseTracks.isNotEmpty()

    val hasTextChineseSubtitle: Boolean
        get() = fullChineseTracks.any { it.isTextBased }

    val fullForeignTextTracks: List<EmbeddedSubtitleTrack>
        get() = tracks.filter { !it.isChinese && !it.isForced && !it.isCommentary && it.isTextBased }

    val hasForeignTextSubtitle: Boolean
        get() = fullForeignTextTracks.isNotEmpty()

    fun chineseSummary(): String {
        if (fullChineseTracks.isEmpty()) return ""
        return fullChineseTracks.take(3).joinToString(" / ") { it.displayLabel() }
    }

    fun foreignSummary(): String {
        if (fullForeignTextTracks.isEmpty()) return ""
        val preferred = fullForeignTextTracks.sortedByDescending { it.isEnglish }
        return preferred.take(3).joinToString(" / ") { it.displayLabel() }
    }
}

/**
 * Fast, zero-dependency local embedded subtitle prober for Android TV.
 * - For MKV/WebM/MKA/MKS containers, parses only the EBML header / SeekHead / Tracks
 *   via RandomAccessFile so even 40 GB+ Blu-ray remuxes probe in milliseconds.
 * - Falls back to Android's MediaExtractor for MP4/MOV/TS/other containers.
 */
object EmbeddedSubtitleProber {
    private const val ID_EBML_HEADER = 0x1A45DFA3L
    private const val ID_SEGMENT = 0x18538067L
    private const val ID_SEEK_HEAD = 0x114D9B74L
    private const val ID_SEEK = 0x4DBBL
    private const val ID_SEEK_ID = 0x53ABL
    private const val ID_SEEK_POSITION = 0x53ACL
    private const val ID_TRACKS = 0x1654AE6BL
    private const val ID_CLUSTER = 0x1F43B675L
    private const val ID_TRACK_ENTRY = 0xAEL
    private const val ID_TRACK_NUMBER = 0xD7L
    private const val ID_TRACK_TYPE = 0x83L
    private const val ID_FLAG_FORCED = 0x55AAL
    private const val ID_NAME = 0x536EL
    private const val ID_LANGUAGE = 0x22B59CL
    private const val ID_LANGUAGE_BCP47 = 0x22B59DL
    private const val ID_CODEC_ID = 0x86L

    private const val TRACK_TYPE_SUBTITLE = 0x11L // 17
    private const val MAX_SEGMENT_TOP_ELEMENTS = 64
    private const val MAX_TRACKS_BYTES = 4 * 1024 * 1024
    private const val MAX_SEEK_HEAD_BYTES = 512 * 1024

    private val CHINESE_TITLE_TOKENS = listOf(
        "chinese", "mandarin", "cantonese",
        "中文", "简体", "繁体", "繁體", "简中", "繁中",
        "中字", "中英", "双语", "雙語", "国语", "國語", "简繁"
    )
    private val CHINESE_WORD_REGEX = Regex("""(?i)(?<![a-z0-9])(chs|cht)(?![a-z0-9])""")
    private val FORCED_TITLE_TOKENS = listOf("forced", "signs", "songs", "强制", "強制")
    private val COMMENTARY_TITLE_TOKENS = listOf("commentary", "评论", "評論", "导演解说", "導演解說")

    fun probe(file: File): EmbeddedSubtitleProbeResult {
        try {
            if (!file.exists() || !file.isFile) {
                return EmbeddedSubtitleProbeResult(
                    probedLocally = false,
                    source = "error",
                    error = "文件不存在"
                )
            }
            // Verify read access explicitly so EACCES surfaces clearly instead of looking like "no subtitles"
            file.inputStream().use { it.read() }
        } catch (e: IOException) {
            return EmbeddedSubtitleProbeResult(
                probedLocally = false,
                source = "error",
                error = e.message ?: "无法读取文件"
            )
        } catch (e: SecurityException) {
            return EmbeddedSubtitleProbeResult(
                probedLocally = false,
                source = "error",
                error = e.message ?: "EACCES (Permission denied)"
            )
        }

        val ext = file.extension.lowercase()
        if (ext in setOf("mkv", "webm", "mka", "mks", "mk3d")) {
            val mkvTracks = parseMkvTracks(file)
            if (mkvTracks != null) {
                return EmbeddedSubtitleProbeResult(
                    probedLocally = true,
                    source = "ebml",
                    tracks = mkvTracks
                )
            }
        } else {
            // Even if extension is renamed, quickly sniff EBML magic bytes
            val sniffed = parseMkvTracks(file)
            if (sniffed != null) {
                return EmbeddedSubtitleProbeResult(
                    probedLocally = true,
                    source = "ebml",
                    tracks = sniffed
                )
            }
        }

        val extractorResult = probeWithMediaExtractor(file)
        if (extractorResult != null) {
            return extractorResult
        }

        return EmbeddedSubtitleProbeResult(
            probedLocally = false,
            source = "none",
            tracks = emptyList()
        )
    }

    /**
     * Parses MKV/WebM EBML `Tracks` without scanning `Cluster` payloads.
     * Supports `Tracks` placed either near the head or at the tail via `SeekHead`.
     * Returns `null` if the file is not a valid EBML/Matroska container.
     */
    fun parseMkvTracks(file: File): List<EmbeddedSubtitleTrack>? {
        return runCatching {
            RandomAccessFile(file, "r").use { raf ->
                val fileLen = raf.length()
                if (fileLen < 12) return@use null

                // 1. Validate EBML header
                val headerId = readElementId(raf, fileLen) ?: return@use null
                if (headerId != ID_EBML_HEADER) return@use null
                val headerSize = readVintSize(raf, fileLen) ?: return@use null
                if (headerSize < 0 || raf.filePointer + headerSize > fileLen) return@use null
                raf.seek(raf.filePointer + headerSize)

                // 2. Locate Segment element
                val segmentId = readElementId(raf, fileLen) ?: return@use null
                if (segmentId != ID_SEGMENT) return@use null
                val segmentSize = readVintSize(raf, fileLen) ?: return@use null
                val segmentDataStart = raf.filePointer
                val segmentEnd = if (segmentSize < 0) fileLen else (segmentDataStart + segmentSize).coerceAtMost(fileLen)

                var tracksBytes: ByteArray? = null
                var seekHeadTracksOffset: Long? = null

                // 3. Scan top-level Segment children until Tracks or Cluster
                var seen = 0
                while (seen < MAX_SEGMENT_TOP_ELEMENTS && raf.filePointer < segmentEnd) {
                    val elemStart = raf.filePointer
                    val elemId = readElementId(raf, segmentEnd) ?: break
                    val elemSize = readVintSize(raf, segmentEnd) ?: break
                    val dataStart = raf.filePointer

                    if (elemId == ID_CLUSTER) {
                        // Do not scan media payload
                        break
                    }

                    if (elemSize < 0) {
                        // Unknown-size top-level element other than Segment: stop safely
                        break
                    }

                    val dataEnd = dataStart + elemSize
                    if (dataEnd > segmentEnd || dataEnd < elemStart) break

                    when (elemId) {
                        ID_TRACKS -> {
                            if (elemSize <= MAX_TRACKS_BYTES) {
                                val buf = ByteArray(elemSize.toInt())
                                raf.readFully(buf)
                                tracksBytes = buf
                                break
                            }
                        }
                        ID_SEEK_HEAD -> {
                            if (seekHeadTracksOffset == null && elemSize <= MAX_SEEK_HEAD_BYTES) {
                                val buf = ByteArray(elemSize.toInt())
                                raf.readFully(buf)
                                val relPos = parseSeekHeadForTracksPosition(buf)
                                if (relPos != null && relPos >= 0) {
                                    val absPos = segmentDataStart + relPos
                                    if (absPos in segmentDataStart until fileLen) {
                                        seekHeadTracksOffset = absPos
                                    }
                                }
                            }
                        }
                    }

                    raf.seek(dataEnd)
                    seen++
                }

                // 4. Fallback: jump to tail `Tracks` offset discovered in SeekHead
                if (tracksBytes == null && seekHeadTracksOffset != null) {
                    val target = seekHeadTracksOffset
                    if (target in segmentDataStart until fileLen) {
                        raf.seek(target)
                        val id = readElementId(raf, fileLen)
                        val size = readVintSize(raf, fileLen)
                        if (id == ID_TRACKS && size != null && size in 0..MAX_TRACKS_BYTES.toLong()) {
                            val end = raf.filePointer + size
                            if (end <= fileLen) {
                                val buf = ByteArray(size.toInt())
                                raf.readFully(buf)
                                tracksBytes = buf
                            }
                        }
                    }
                }

                val payload = tracksBytes ?: return@use emptyList()
                parseTracksElement(payload)
            }
        }.getOrNull()
    }

    private fun probeWithMediaExtractor(file: File): EmbeddedSubtitleProbeResult? {
        return runCatching {
            val extractor = MediaExtractor()
            try {
                extractor.setDataSource(file.absolutePath)
                val out = mutableListOf<EmbeddedSubtitleTrack>()
                for (i in 0 until extractor.trackCount) {
                    val fmt = extractor.getTrackFormat(i)
                    val mime = fmt.getString(MediaFormat.KEY_MIME)?.lowercase() ?: continue
                    if (mime.startsWith("audio/") || mime.startsWith("video/")) continue
                    val isSubMime = mime.startsWith("text/") ||
                        mime == "application/x-subrip" ||
                        mime == "application/cea-608" ||
                        mime == "application/cea-708" ||
                        mime == "application/dvbsubs" ||
                        mime == "application/pgs" ||
                        mime == "application/vobsub" ||
                        mime == "application/ttml+xml" ||
                        mime == "application/x-quicktime-tx3g" ||
                        mime.contains("sub") ||
                        mime.contains("caption")
                    if (!isSubMime) continue

                    val lang = if (fmt.containsKey(MediaFormat.KEY_LANGUAGE)) {
                        fmt.getString(MediaFormat.KEY_LANGUAGE).orEmpty()
                    } else {
                        ""
                    }
                    val forced = if (fmt.containsKey(MediaFormat.KEY_IS_FORCED_SUBTITLE)) {
                        fmt.getInteger(MediaFormat.KEY_IS_FORCED_SUBTITLE) != 0
                    } else {
                        false
                    }
                    val isZh = isChineseTrack(lang, "")
                    val isEn = !isZh && isEnglishTrack(lang, "")
                    out.add(
                        EmbeddedSubtitleTrack(
                            trackNumber = i,
                            language = lang,
                            title = "",
                            codec = mime,
                            isChinese = isZh,
                            isEnglish = isEn,
                            isForced = forced,
                            isCommentary = false,
                            isTextBased = isTextCodec(mime)
                        )
                    )
                }
                EmbeddedSubtitleProbeResult(
                    probedLocally = true,
                    source = "mediaextractor",
                    tracks = out
                )
            } finally {
                runCatching { extractor.release() }
            }
        }.getOrNull()
    }

    private fun parseSeekHeadForTracksPosition(buf: ByteArray): Long? {
        var pos = 0
        val end = buf.size
        while (pos < end) {
            val idRes = readElementId(buf, pos, end) ?: break
            pos = idRes.nextPos
            val sizeRes = readVintSize(buf, pos, end) ?: break
            pos = sizeRes.nextPos
            val elemSize = sizeRes.value
            if (elemSize < 0 || pos + elemSize > end) break
            val elemEnd = pos + elemSize.toInt()
            if (idRes.value == ID_SEEK) {
                val found = parseSingleSeekEntry(buf, pos, elemEnd)
                if (found != null) return found
            }
            pos = elemEnd
        }
        return null
    }

    private fun parseSingleSeekEntry(buf: ByteArray, start: Int, end: Int): Long? {
        var pos = start
        var seekId: Long? = null
        var seekPos: Long? = null
        while (pos < end) {
            val idRes = readElementId(buf, pos, end) ?: break
            pos = idRes.nextPos
            val sizeRes = readVintSize(buf, pos, end) ?: break
            pos = sizeRes.nextPos
            val elemSize = sizeRes.value
            if (elemSize < 0 || pos + elemSize > end) break
            val len = elemSize.toInt()
            when (idRes.value) {
                ID_SEEK_ID -> seekId = readUnsignedInt(buf, pos, len)
                ID_SEEK_POSITION -> seekPos = readUnsignedInt(buf, pos, len)
            }
            pos += len
        }
        return if (seekId == ID_TRACKS) seekPos else null
    }

    private fun parseTracksElement(buf: ByteArray): List<EmbeddedSubtitleTrack> {
        val result = mutableListOf<EmbeddedSubtitleTrack>()
        var pos = 0
        val end = buf.size
        while (pos < end) {
            val idRes = readElementId(buf, pos, end) ?: break
            pos = idRes.nextPos
            val sizeRes = readVintSize(buf, pos, end) ?: break
            pos = sizeRes.nextPos
            val elemSize = sizeRes.value
            if (elemSize < 0 || pos + elemSize > end) break
            val elemEnd = pos + elemSize.toInt()
            if (idRes.value == ID_TRACK_ENTRY) {
                parseTrackEntry(buf, pos, elemEnd)?.let { result.add(it) }
            }
            pos = elemEnd
        }
        return result
    }

    private fun parseTrackEntry(buf: ByteArray, start: Int, end: Int): EmbeddedSubtitleTrack? {
        var pos = start
        var trackNumber = 0
        var trackType = 0L
        var flagForced = false
        var name = ""
        var language = ""
        var languageBcp47 = ""
        var codecId = ""

        while (pos < end) {
            val idRes = readElementId(buf, pos, end) ?: break
            pos = idRes.nextPos
            val sizeRes = readVintSize(buf, pos, end) ?: break
            pos = sizeRes.nextPos
            val elemSize = sizeRes.value
            if (elemSize < 0 || pos + elemSize > end) break
            val len = elemSize.toInt()
            when (idRes.value) {
                ID_TRACK_NUMBER -> trackNumber = readUnsignedInt(buf, pos, len).toInt()
                ID_TRACK_TYPE -> trackType = readUnsignedInt(buf, pos, len)
                ID_FLAG_FORCED -> flagForced = readUnsignedInt(buf, pos, len) != 0L
                ID_NAME -> name = readString(buf, pos, len)
                ID_LANGUAGE -> language = readString(buf, pos, len)
                ID_LANGUAGE_BCP47 -> languageBcp47 = readString(buf, pos, len)
                ID_CODEC_ID -> codecId = readString(buf, pos, len)
            }
            pos += len
        }

        if (trackType != TRACK_TYPE_SUBTITLE) return null

        val effectiveLang = languageBcp47.ifBlank { language }
        val isZh = isChineseTrack(effectiveLang, name)
        val isEn = !isZh && isEnglishTrack(effectiveLang, name)
        val isForced = isForcedTrack(flagForced, name)
        val isCommentary = isCommentaryTrack(name)
        val isText = isTextCodec(codecId)

        return EmbeddedSubtitleTrack(
            trackNumber = trackNumber,
            language = effectiveLang,
            title = name,
            codec = codecId,
            isChinese = isZh,
            isEnglish = isEn,
            isForced = isForced,
            isCommentary = isCommentary,
            isTextBased = isText
        )
    }

    internal fun isChineseTrack(lang: String, title: String): Boolean {
        val l = lang.trim().lowercase().replace('_', '-')
        if (l == "zh" || l == "zho" || l == "chi" || l == "cmn" || l == "yue" ||
            l == "chs" || l == "cht" || l.startsWith("zh-")
        ) {
            return true
        }
        val t = title.trim().lowercase()
        if (t.isEmpty()) return false
        if (CHINESE_TITLE_TOKENS.any { t.contains(it) }) return true
        return CHINESE_WORD_REGEX.containsMatchIn(t)
    }

    internal fun isEnglishTrack(lang: String, title: String): Boolean {
        val l = lang.trim().lowercase().replace('_', '-')
        if (l == "en" || l == "eng" || l.startsWith("en-")) return true
        val t = title.trim().lowercase()
        return t.contains("english") || t.contains("英文") || t.contains("英语")
    }

    internal fun isForcedTrack(flagForced: Boolean, title: String): Boolean {
        if (flagForced) return true
        val t = title.trim().lowercase()
        if (t.isEmpty()) return false
        return FORCED_TITLE_TOKENS.any { t.contains(it) }
    }

    internal fun isCommentaryTrack(title: String): Boolean {
        val t = title.trim().lowercase()
        if (t.isEmpty()) return false
        return COMMENTARY_TITLE_TOKENS.any { t.contains(it) }
    }

    internal fun isTextCodec(codec: String): Boolean {
        val c = codec.trim().lowercase()
        if (c.isEmpty()) return false
        if (c.contains("pgs") || c.contains("vobsub") || c.contains("dvd") || c.contains("dvbsub")) {
            return false
        }
        return c.startsWith("s_text/") ||
            c.startsWith("text/") ||
            c.contains("subrip") ||
            c == "srt" ||
            c.contains("ass") ||
            c.contains("ssa") ||
            c.contains("webvtt") ||
            c == "vtt" ||
            c.contains("mov_text") ||
            c.contains("tx3g") ||
            c.contains("3gpp-tt") ||
            c.contains("ttml") ||
            c.contains("cea-608") ||
            c.contains("cea-708")
    }

    private data class VintResult(val value: Long, val nextPos: Int)

    private fun readElementId(raf: RandomAccessFile, limit: Long): Long? {
        if (raf.filePointer >= limit) return null
        val first = raf.read()
        if (first < 0) return null
        val len = vintLength(first, maxLen = 4) ?: return null
        if (raf.filePointer + (len - 1) > limit) return null
        var value = first.toLong()
        for (i in 1 until len) {
            val b = raf.read()
            if (b < 0) return null
            value = (value shl 8) or b.toLong()
        }
        return value
    }

    private fun readVintSize(raf: RandomAccessFile, limit: Long): Long? {
        if (raf.filePointer >= limit) return null
        val first = raf.read()
        if (first < 0) return null
        val len = vintLength(first, maxLen = 8) ?: return null
        if (raf.filePointer + (len - 1) > limit) return null
        val mask = (1 shl (8 - len)) - 1
        var value = (first and mask).toLong()
        var allOnes = (first and mask) == mask
        for (i in 1 until len) {
            val b = raf.read()
            if (b < 0) return null
            if (b != 0xFF) allOnes = false
            value = (value shl 8) or b.toLong()
        }
        return if (allOnes) -1L else value
    }

    private fun readElementId(buf: ByteArray, pos: Int, end: Int): VintResult? {
        if (pos >= end) return null
        val first = buf[pos].toInt() and 0xFF
        val len = vintLength(first, maxLen = 4) ?: return null
        if (pos + len > end) return null
        var value = first.toLong()
        for (i in 1 until len) {
            value = (value shl 8) or (buf[pos + i].toInt() and 0xFF).toLong()
        }
        return VintResult(value, pos + len)
    }

    private fun readVintSize(buf: ByteArray, pos: Int, end: Int): VintResult? {
        if (pos >= end) return null
        val first = buf[pos].toInt() and 0xFF
        val len = vintLength(first, maxLen = 8) ?: return null
        if (pos + len > end) return null
        val mask = (1 shl (8 - len)) - 1
        var value = (first and mask).toLong()
        var allOnes = (first and mask) == mask
        for (i in 1 until len) {
            val b = buf[pos + i].toInt() and 0xFF
            if (b != 0xFF) allOnes = false
            value = (value shl 8) or b.toLong()
        }
        return VintResult(if (allOnes) -1L else value, pos + len)
    }

    private fun vintLength(firstByte: Int, maxLen: Int): Int? {
        if (firstByte == 0) return null
        var mask = 0x80
        for (len in 1..maxLen) {
            if ((firstByte and mask) != 0) return len
            mask = mask shr 1
        }
        return null
    }

    private fun readUnsignedInt(buf: ByteArray, pos: Int, len: Int): Long {
        var value = 0L
        val safeLen = len.coerceAtMost(8)
        for (i in 0 until safeLen) {
            value = (value shl 8) or (buf[pos + i].toInt() and 0xFF).toLong()
        }
        return value
    }

    private fun readString(buf: ByteArray, pos: Int, len: Int): String {
        var actualLen = len
        while (actualLen > 0 && buf[pos + actualLen - 1] == 0.toByte()) {
            actualLen--
        }
        if (actualLen <= 0) return ""
        return String(buf, pos, actualLen, StandardCharsets.UTF_8).trim()
    }
}
