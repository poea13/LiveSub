package com.livesub.tv

import com.livesub.tv.media.GeneratedSubtitleRecord
import com.livesub.tv.media.SubtitleIndexEngine
import com.livesub.tv.protocol.UpdateChecker
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class UpdateCheckerTest {
    @Test
    fun comparesSemverCorrectly() {
        assertTrue(UpdateChecker.compareSemver("v0.6.1", "0.6.0-demo") > 0)
        assertEquals(0, UpdateChecker.compareSemver("v0.6.0", "0.6.0-demo"))
        assertTrue(UpdateChecker.compareSemver("0.5.9", "0.6.0-demo") < 0)
        assertTrue(UpdateChecker.compareSemver("1.0.0", "0.99.9") > 0)
    }

    @Test
    fun enforcesSafePublicHttpsUrls() {
        assertTrue(UpdateChecker.isSafePublicHttpsUrl("https://api.github.com/repos/poea13/LiveSub/releases/latest"))
        assertFalse(UpdateChecker.isSafePublicHttpsUrl("http://api.github.com/repos/poea13/LiveSub/releases/latest"))
        assertFalse(UpdateChecker.isSafePublicHttpsUrl("https://127.0.0.1/latest.json"))
        assertFalse(UpdateChecker.isSafePublicHttpsUrl("https://192.168.1.1/latest.json"))
        assertFalse(UpdateChecker.isSafePublicHttpsUrl("https://localhost/latest.json"))
        assertFalse(UpdateChecker.isSafePublicHttpsUrl("javascript:alert(1)"))
    }

    @Test
    fun removesSubtitleIndexRecordOnDelete() {
        var json: String? = null
        val engine = SubtitleIndexEngine(loadJson = { json }, saveJson = { json = it })
        engine.recordGenerated(
            GeneratedSubtitleRecord(
                sourcePath = "/storage/USB/Shows/E01.mkv",
                sourceName = "E01.mkv",
                sourceSize = 1024L,
                sourceLastModified = 1L,
                srtPath = "/storage/USB/Shows/E01.zh.srt",
                inSameDir = true,
                subtitleCount = 120,
                createdAtMs = 100L
            )
        )
        assertEquals(1, engine.listAll().size)
        engine.removeByPaths("/storage/USB/Shows/E01.zh.srt", "/storage/USB/Shows/E01.mkv")
        assertTrue(engine.listAll().isEmpty())
    }
}
