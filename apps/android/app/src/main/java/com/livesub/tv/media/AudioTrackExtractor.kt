package com.livesub.tv.media

import android.media.MediaCodec
import android.media.MediaExtractor
import android.media.MediaFormat
import android.media.MediaMuxer
import java.io.File
import java.nio.ByteBuffer

data class ExtractedAudio(
    val file: File,
    val ext: String,
    val isTemporary: Boolean,
    val note: String
)

sealed class ExtractResult {
    data class Ready(val audio: ExtractedAudio) : ExtractResult()
    data class NeedsDirectStream(val reason: String, val fileSizeBytes: Long) : ExtractResult()
}

/**
 * Zero-dependency audio track stripper using Android's built-in MediaExtractor + MediaMuxer.
 * Pulls compressed AAC/Opus/Vorbis audio into a tiny ~15-25 MB file in seconds.
 * If the container uses an unmuxable codec (e.g. AC3/DTS/TrueHD) and the source file is <= 180 MB,
 * falls back to uploading the source file so PC `ffmpeg` can decode it directly;
 * otherwise returns [ExtractResult.NeedsDirectStream] so the UI can prompt the user before enabling LAN direct mode.
 */
object AudioTrackExtractor {
    const val FALLBACK_MAX_BYTES = 180L * 1024L * 1024L

    fun extractOrFallback(sourceFile: File, cacheDir: File): ExtractResult {
        val extLower = sourceFile.extension.lowercase()
        if (extLower in setOf("mp3", "m4a", "aac", "wav", "flac", "ogg", "opus")) {
            return ExtractResult.Ready(ExtractedAudio(sourceFile, extLower, false, "音频文件直传"))
        }

        val extractor = MediaExtractor()
        var muxer: MediaMuxer? = null
        try {
            extractor.setDataSource(sourceFile.absolutePath)
            var audioTrackIndex = -1
            var audioFormat: MediaFormat? = null
            var mime = ""
            for (i in 0 until extractor.trackCount) {
                val format = extractor.getTrackFormat(i)
                val trackMime = format.getString(MediaFormat.KEY_MIME) ?: continue
                if (trackMime.startsWith("audio/")) {
                    audioTrackIndex = i
                    audioFormat = format
                    mime = trackMime
                    break
                }
            }
            if (audioTrackIndex < 0 || audioFormat == null) {
                error("视频中未检测到音轨")
            }

            val (muxFormat, outExt) = when (mime) {
                "audio/mp4a-latm" -> MediaMuxer.OutputFormat.MUXER_OUTPUT_MPEG_4 to "m4a"
                "audio/opus", "audio/vorbis" -> MediaMuxer.OutputFormat.MUXER_OUTPUT_WEBM to "webm"
                else -> return fallbackToRawFile(sourceFile, "音轨编码 $mime 需 PC ffmpeg 解码")
            }

            val outFile = File(cacheDir, "extract_${System.currentTimeMillis()}.$outExt")
            muxer = MediaMuxer(outFile.absolutePath, muxFormat)
            val writeTrack = muxer.addTrack(audioFormat)
            muxer.start()

            extractor.selectTrack(audioTrackIndex)
            val maxBuf = if (audioFormat.containsKey(MediaFormat.KEY_MAX_INPUT_SIZE)) {
                audioFormat.getInteger(MediaFormat.KEY_MAX_INPUT_SIZE).coerceAtLeast(256 * 1024)
            } else {
                512 * 1024
            }
            val buffer = ByteBuffer.allocate(maxBuf)
            val info = MediaCodec.BufferInfo()

            while (true) {
                val sampleSize = extractor.readSampleData(buffer, 0)
                if (sampleSize < 0) break
                info.offset = 0
                info.size = sampleSize
                info.presentationTimeUs = extractor.sampleTime
                info.flags = extractor.sampleFlags
                muxer.writeSampleData(writeTrack, buffer, info)
                extractor.advance()
            }

            muxer.stop()
            muxer.release()
            muxer = null
            extractor.release()

            val sizeMb = outFile.length() / (1024.0 * 1024.0)
            return ExtractResult.Ready(
                ExtractedAudio(
                    file = outFile,
                    ext = outExt,
                    isTemporary = true,
                    note = String.format("已极速剥离音轨 (%.1f MB)", sizeMb)
                )
            )
        } catch (e: Exception) {
            runCatching { muxer?.release() }
            runCatching { extractor.release() }
            return fallbackToRawFile(sourceFile, e.message ?: "剥离失败")
        }
    }

    private fun fallbackToRawFile(sourceFile: File, reason: String): ExtractResult {
        if (sourceFile.length() <= FALLBACK_MAX_BYTES) {
            return ExtractResult.Ready(
                ExtractedAudio(
                    file = sourceFile,
                    ext = sourceFile.extension.lowercase().ifBlank { "bin" },
                    isTemporary = false,
                    note = "$reason，改用原文件直传 PC"
                )
            )
        }
        return ExtractResult.NeedsDirectStream(reason = reason, fileSizeBytes = sourceFile.length())
    }
}
