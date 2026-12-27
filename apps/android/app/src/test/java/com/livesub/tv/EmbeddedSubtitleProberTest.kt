package com.livesub.tv

import com.livesub.tv.media.EmbeddedSubtitleProber
import com.livesub.tv.media.SubtitleIndexEngine
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertTrue
import org.junit.Test
import java.io.ByteArrayOutputStream
import java.io.File
import java.nio.charset.StandardCharsets
import java.nio.file.Files

class EmbeddedSubtitleProberTest {

    private fun ebmlIdBytes(id: Long): ByteArray {
        val list = mutableListOf<Byte>()
        var v = id
        do {
            list.add(0, (v and 0xFF).toByte())
            v = v ushr 8
        } while (v != 0L)
        return list.toByteArray()
    }

    private fun ebmlSizeBytes(size: Long): ByteArray {
        // Use 4-byte VINT size for simplicity (0x10xxxxxx)
        require(size in 0L..0x0FFFFFFEL)
        val encoded = 0x10000000L or size
        return byteArrayOf(
            ((encoded ushr 24) and 0xFF).toByte(),
            ((encoded ushr 16) and 0xFF).toByte(),
            ((encoded ushr 8) and 0xFF).toByte(),
            (encoded and 0xFF).toByte()
        )
    }

    private fun elem(id: Long, payload: ByteArray): ByteArray {
        val out = ByteArrayOutputStream()
        out.write(ebmlIdBytes(id))
        out.write(ebmlSizeBytes(payload.size.toLong()))
        out.write(payload)
        return out.toByteArray()
    }

    private fun uintBytes(value: Long): ByteArray {
        if (value == 0L) return byteArrayOf(0)
        val list = mutableListOf<Byte>()
        var v = value
        while (v != 0L) {
            list.add(0, (v and 0xFF).toByte())
            v = v ushr 8
        }
        return list.toByteArray()
    }

    private fun strElem(id: Long, value: String): ByteArray =
        elem(id, value.toByteArray(StandardCharsets.UTF_8))

    private fun trackEntry(
        number: Int,
        trackType: Int,
        codecId: String,
        lang: String? = null,
        langBcp47: String? = null,
        name: String? = null,
        forced: Boolean = false
    ): ByteArray {
        val body = ByteArrayOutputStream()
        body.write(elem(0xD7L, uintBytes(number.toLong())))
        body.write(elem(0x83L, uintBytes(trackType.toLong())))
        if (forced) body.write(elem(0x55AAL, uintBytes(1L)))
        if (name != null) body.write(strElem(0x536EL, name))
        if (lang != null) body.write(strElem(0x22B59CL, lang))
        if (langBcp47 != null) body.write(strElem(0x22B59DL, langBcp47))
        body.write(strElem(0x86L, codecId))
        return elem(0xAEL, body.toByteArray())
    }

    private fun writeMkv(segmentBody: ByteArray, unknownSegmentSize: Boolean = false): File {
        val header = elem(0x1A45DFA3L, strElem(0x4282L, "matroska"))
        val out = ByteArrayOutputStream()
        out.write(header)
        out.write(ebmlIdBytes(0x18538067L))
        if (unknownSegmentSize) {
            out.write(byteArrayOf(0x01, 0xFF.toByte(), 0xFF.toByte(), 0xFF.toByte(), 0xFF.toByte(), 0xFF.toByte(), 0xFF.toByte(), 0xFF.toByte()))
        } else {
            out.write(ebmlSizeBytes(segmentBody.size.toLong()))
        }
        out.write(segmentBody)
        val tmp = Files.createTempFile("livesub_test_", ".mkv").toFile()
        tmp.writeBytes(out.toByteArray())
        tmp.deleteOnExit()
        return tmp
    }

    @Test
    fun detectsInlineChineseAssAndEnglishSrt() {
        val tracks = ByteArrayOutputStream().apply {
            write(trackEntry(1, 0x01, "V_MPEG4/ISO/AVC")) // video (should be ignored)
            write(trackEntry(2, 0x11, "S_TEXT/ASS", lang = "chi", name = "简体中文"))
            write(trackEntry(3, 0x11, "S_TEXT/UTF8", lang = "eng", name = "English"))
        }.toByteArray()
        val mkv = writeMkv(elem(0x1654AE6BL, tracks), unknownSegmentSize = true)
        val res = EmbeddedSubtitleProber.probe(mkv)
        assertTrue(res.probedLocally)
        assertEquals("ebml", res.source)
        assertTrue(res.hasChineseSubtitle)
        assertTrue(res.hasTextChineseSubtitle)
        assertTrue(res.hasForeignTextSubtitle)
        assertEquals(2, res.tracks.size)
        assertEquals(1, res.fullChineseTracks.size)
        assertEquals(1, res.fullForeignTextTracks.size)
        mkv.delete()
    }

    @Test
    fun detectsChinesePgsGraphicsSubtitleAndBlocksTranscription() {
        val tracks = ByteArrayOutputStream().apply {
            write(trackEntry(4, 0x11, "S_HDMV/PGS", lang = "chi", name = "Simplified Chinese"))
        }.toByteArray()
        val mkv = writeMkv(elem(0x1654AE6BL, tracks))
        val res = EmbeddedSubtitleProber.probe(mkv)
        assertTrue(res.hasChineseSubtitle)
        assertFalse(res.hasTextChineseSubtitle)
        assertFalse(res.hasForeignTextSubtitle)
        assertTrue(res.chineseSummary().contains("PGS"))
        mkv.delete()
    }

    @Test
    fun ignoresForcedChineseAndKeepsFullEnglish() {
        val tracks = ByteArrayOutputStream().apply {
            write(trackEntry(2, 0x11, "S_TEXT/UTF8", lang = "zho", name = "Forced", forced = true))
            write(trackEntry(3, 0x11, "S_TEXT/UTF8", lang = "eng", name = "English SDH"))
        }.toByteArray()
        val mkv = writeMkv(elem(0x1654AE6BL, tracks))
        val res = EmbeddedSubtitleProber.probe(mkv)
        assertFalse(res.hasChineseSubtitle)
        assertTrue(res.hasForeignTextSubtitle)
        assertEquals(1, res.fullForeignTextTracks.size)
        assertTrue(res.fullForeignTextTracks[0].isEnglish)
        mkv.delete()
    }

    @Test
    fun followsSeekHeadToTailTracksAfterCluster() {
        val tracksElem = elem(
            0x1654AE6BL,
            trackEntry(5, 0x11, "S_TEXT/UTF8", langBcp47 = "zh-Hans", name = "中英双语")
        )
        val clusterElem = elem(0x1F43B675L, ByteArray(128))
        val dummySeekEntry = elem(
            0x4DBBL,
            elem(0x53ABL, ebmlIdBytes(0x1654AE6BL)) + elem(0x53ACL, byteArrayOf(0, 0, 0, 0))
        )
        val seekHeadSize = elem(0x114D9B74L, dummySeekEntry).size
        val tracksRelPos = (seekHeadSize + clusterElem.size).toLong()
        val realSeekEntry = elem(
            0x4DBBL,
            elem(0x53ABL, ebmlIdBytes(0x1654AE6BL)) + elem(
                0x53ACL,
                byteArrayOf(
                    ((tracksRelPos ushr 24) and 0xFF).toByte(),
                    ((tracksRelPos ushr 16) and 0xFF).toByte(),
                    ((tracksRelPos ushr 8) and 0xFF).toByte(),
                    (tracksRelPos and 0xFF).toByte()
                )
            )
        )
        val realSeekHead = elem(0x114D9B74L, realSeekEntry)
        assertEquals(seekHeadSize, realSeekHead.size)

        val segBody = ByteArrayOutputStream().apply {
            write(realSeekHead)
            write(clusterElem)
            write(tracksElem)
        }.toByteArray()
        val mkv = writeMkv(segBody)
        val res = EmbeddedSubtitleProber.probe(mkv)
        assertTrue(res.probedLocally)
        assertTrue(res.hasChineseSubtitle)
        assertTrue(res.hasTextChineseSubtitle)
        mkv.delete()
    }

    @Test
    fun treatsChineseStyledEffectsTrackAsFullChinese() {
        val tracks = trackEntry(2, 0x11, "S_TEXT/ASS", lang = "chi", name = "简体特效", forced = false)
        val mkv = writeMkv(elem(0x1654AE6BL, tracks))
        val res = EmbeddedSubtitleProber.probe(mkv)
        assertTrue(res.hasChineseSubtitle)
        assertTrue(res.hasTextChineseSubtitle)
        mkv.delete()
    }

    @Test
    fun detectsChineseExternalSidecarsWithoutMatchingEnglish() {
        val dir = Files.createTempDirectory("livesub_sidecar_").toFile()
        try {
            val video = File(dir, "Show.S01E01.mkv").apply { writeText("v") }
            val enSub = File(dir, "Show.S01E01.en.srt").apply { writeText("1\n00:00:01,000 --> 00:00:02,000\nHi\n") }
            val engine = SubtitleIndexEngine(loadJson = { null }, saveJson = {})

            // Only English sidecar exists: must NOT be treated as existing Chinese subtitle
            val miss = engine.findExistingSubtitle(video, emptyList())
            assertTrue(miss == null)

            // Now add `.chs.srt`
            val chsSub = File(dir, "Show.S01E01.chs.srt").apply { writeText("1\n00:00:01,000 --> 00:00:02,000\n你好\n") }
            val hitChs = engine.findExistingSubtitle(video, emptyList())
            assertNotNull(hitChs)
            assertEquals(chsSub.absolutePath, hitChs?.srtFile?.absolutePath)

            // Switch to `.zh-cn.ass`
            chsSub.delete()
            val zhCnAss = File(dir, "Show.S01E01.zh-cn.ass").apply { writeText("[Script Info]\n") }
            val hitAss = engine.findExistingSubtitle(video, emptyList())
            assertNotNull(hitAss)
            assertEquals(zhCnAss.absolutePath, hitAss?.srtFile?.absolutePath)

            enSub.delete()
            zhCnAss.delete()
            video.delete()
        } finally {
            dir.deleteRecursively()
        }
    }
}
