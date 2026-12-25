package com.livesub.tv

import com.livesub.tv.media.GeneratedSubtitleRecord
import com.livesub.tv.media.InstalledPlayer
import com.livesub.tv.media.PlayerManager
import com.livesub.tv.media.SafStorageHelper
import com.livesub.tv.media.StorageScanner
import com.livesub.tv.media.SubtitleIndexEngine
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Rule
import org.junit.Test
import org.junit.rules.TemporaryFolder
import java.io.File

class TvBatchAndStorageTest {

    @get:Rule
    val tempFolder = TemporaryFolder()

    // ----- SafStorageHelper pure path helpers -----

    @Test
    fun safExtractVolumeAndRelativePath() {
        val primary = "/storage/emulated/0"
        assertEquals("primary" to "", SafStorageHelper.extractVolumeAndRelPath("/storage/emulated/0", primary))
        assertEquals("primary" to "Movies/SciFi", SafStorageHelper.extractVolumeAndRelPath("/storage/emulated/0/Movies/SciFi/", primary))
        assertEquals("ABCD-1234" to "", SafStorageHelper.extractVolumeAndRelPath("/storage/ABCD-1234", primary))
        assertEquals("ABCD-1234" to "TV/Show", SafStorageHelper.extractVolumeAndRelPath("/storage/ABCD-1234/TV/Show", primary))
        assertEquals("USB1" to "Season1", SafStorageHelper.extractVolumeAndRelPath("/mnt/media_rw/USB1/Season1", primary))
        assertEquals("DISK" to "Films", SafStorageHelper.extractVolumeAndRelPath("/mnt/usb/DISK/Films", primary))
        assertNull(SafStorageHelper.extractVolumeAndRelPath("/storage/emulated", primary))
        assertNull(SafStorageHelper.extractVolumeAndRelPath("/storage/self/primary", primary))
    }

    @Test
    fun safComputeRelativeSegments() {
        val primary = "/storage/emulated/0"
        // Standard internal storage root
        assertEquals(
            listOf("Movies", "S01"),
            SafStorageHelper.computeRelativeSegments("primary:", "/storage/emulated/0/Movies/S01", primary)
        )
        // USB/SATA volume root
        assertEquals(
            listOf("Show", "Season 1"),
            SafStorageHelper.computeRelativeSegments("ABCD-1234:", "/storage/ABCD-1234/Show/Season 1", primary)
        )
        // Subdirectory tree grant
        assertEquals(
            emptyList<String>(),
            SafStorageHelper.computeRelativeSegments("abcd-1234:Movies", "/storage/ABCD-1234/Movies", primary)
        )
        assertEquals(
            listOf("Action"),
            SafStorageHelper.computeRelativeSegments("ABCD-1234:Movies", "/storage/ABCD-1234/Movies/Action", primary)
        )
        // /mnt/media_rw mapping
        assertEquals(
            listOf("Drama", "Ep"),
            SafStorageHelper.computeRelativeSegments("ABCD-1234:", "/mnt/media_rw/ABCD-1234/Drama/Ep", primary)
        )
        // Zidoo custom mount path fallback via savedBasePath
        assertEquals(
            listOf("Show", "S01"),
            SafStorageHelper.computeRelativeSegments(
                treeDocId = "9A8B-7C6D:",
                targetDirPath = "/storage/sda1/Show/S01",
                primaryRootPath = primary,
                savedBasePath = "/storage/sda1"
            )
        )
        // Unrelated volume must return null
        assertNull(
            SafStorageHelper.computeRelativeSegments("OTHER-9999:", "/storage/ABCD-1234/Movies", primary)
        )
    }

    @Test
    fun safDeriveMappingBasePath() {
        assertEquals(
            "/storage/sda1",
            SafStorageHelper.deriveMappingBasePath("9A8B-7C6D:", "/storage/sda1/TV/S01", "/storage/sda1")
        )
        assertEquals(
            "/storage/ABCD-1234/Movies",
            SafStorageHelper.deriveMappingBasePath("ABCD-1234:Movies", "/storage/ABCD-1234/Movies/SciFi", "/storage/ABCD-1234")
        )
    }

    @Test
    fun safDetectsReadOnlyFileSystemErrors() {
        assertTrue(SafStorageHelper.isReadOnlyFsError("open failed: EROFS (Read-only file system)"))
        assertTrue(SafStorageHelper.isReadOnlyFsError("Read-only file system"))
        assertFalse(SafStorageHelper.isReadOnlyFsError("open failed: EACCES (Permission denied)"))
        assertFalse(SafStorageHelper.isReadOnlyFsError(null))
        assertFalse(SafStorageHelper.isReadOnlyFsError(""))
    }

    // ----- SubtitleIndexEngine -----

    @Test
    fun subtitleIndexMatchesSameDirFallbackAndUpdatesAfterMove() {
        var jsonStore: String? = null
        val engine = SubtitleIndexEngine(
            loadJson = { jsonStore },
            saveJson = { jsonStore = it }
        )

        val videoDir = tempFolder.newFolder("videos")
        val fallbackDir = tempFolder.newFolder("fallback")
        val ep1 = File(videoDir, "Show.S01E01.mkv").apply { writeText("video1") }
        val ep2 = File(videoDir, "Show.S01E02.mkv").apply { writeText("video2-data") }
        val ep3 = File(videoDir, "Show.S01E03.mkv").apply { writeText("video3") }

        // ep1 has sidecar in same directory
        val ep1Srt = File(videoDir, "Show.S01E01.zh.srt").apply {
            writeText("\uFEFF1\n00:00:01,000 --> 00:00:03,000\nHello\n你好\n")
        }
        // ep2 was saved to fallback dir and indexed
        val ep2FallbackSrt = File(fallbackDir, "Show.S01E02.zh.srt").apply {
            writeText("1\n00:00:01,000 --> 00:00:02,000\nLine\n字幕\n")
        }
        engine.recordGenerated(
            GeneratedSubtitleRecord(
                sourcePath = ep2.absolutePath,
                sourceName = ep2.name,
                sourceSize = ep2.length(),
                sourceLastModified = ep2.lastModified(),
                srtPath = ep2FallbackSrt.absolutePath,
                inSameDir = false,
                subtitleCount = 42,
                createdAtMs = 1000L
            )
        )

        // ep3 exists only in fallback dir without index record
        File(fallbackDir, "Show.S01E03.zh.srt").writeText("1\n00:00:01,000 --> 00:00:02,000\nA\n甲\n")

        val match1 = engine.findExistingSubtitle(ep1, listOf(fallbackDir))
        assertNotNull(match1)
        assertTrue(match1!!.inSameDir)
        assertEquals(ep1Srt.absolutePath, match1.srtFile.absolutePath)

        val match2 = engine.findExistingSubtitle(ep2, listOf(fallbackDir))
        assertNotNull(match2)
        assertFalse(match2!!.inSameDir)
        assertEquals(42, match2.record?.subtitleCount)

        val match3 = engine.findExistingSubtitle(ep3, listOf(fallbackDir))
        assertNotNull(match3)
        assertFalse(match3!!.inSameDir)

        // Simulate move into same dir
        val movedEp2Srt = File(videoDir, "Show.S01E02.zh.srt").apply {
            writeText(ep2FallbackSrt.readText())
        }
        ep2FallbackSrt.delete()
        engine.updateAfterMove(ep2.absolutePath, movedEp2Srt.absolutePath, inSameDir = true, safUri = "content://tree/doc")

        val afterMove = engine.findExistingSubtitle(ep2, listOf(fallbackDir))
        assertNotNull(afterMove)
        assertTrue(afterMove!!.inSameDir)
        assertTrue(afterMove.record?.inSameDir == true)
        assertEquals("content://tree/doc", afterMove.record?.safUri)

        assertTrue(SubtitleIndexEngine.isAlreadyTranslatedSrt(ep1Srt))
        assertFalse(SubtitleIndexEngine.isAlreadyTranslatedSrt(File(videoDir, "Show.S01E01.en.srt")))

        val preview = SubtitleIndexEngine.readPreviewLines(ep1Srt, maxCues = 3)
        assertTrue(preview.contains("Hello"))
        assertTrue(preview.contains("你好"))
        assertFalse(preview.startsWith("\uFEFF"))
    }

    // ----- StorageScanner natural sorting & batch following episodes -----

    @Test
    fun storageScannerNaturalSortAndFollowingUntranslated() {
        assertTrue(StorageScanner.naturalCompare("Show.E02.mkv", "Show.E10.mkv") < 0)
        assertTrue(StorageScanner.naturalCompare("第2集.mkv", "第10集.mkv") < 0)
        assertTrue(StorageScanner.naturalCompare("ep9.mp4", "ep10.mp4") < 0)

        val dir = tempFolder.newFolder("season")
        val f1 = File(dir, "Drama.E01.mkv").apply { writeText("1") }
        val f2 = File(dir, "Drama.E02.mkv").apply { writeText("2") }
        val f3 = File(dir, "Drama.E03.mkv").apply { writeText("3") }
        val f10 = File(dir, "Drama.E10.mkv").apply { writeText("10") }
        // E03 already has subtitle
        File(dir, "Drama.E03.zh.srt").writeText("1\n00:00:01,000 --> 00:00:02,000\nhi\n嗨\n")

        var jsonStore: String? = null
        val engine = SubtitleIndexEngine({ jsonStore }, { jsonStore = it })
        val allUntranslated = StorageScanner.listUntranslatedVideosInDir(dir) { f ->
            engine.findExistingSubtitle(f, emptyList())
        }
        assertEquals(listOf("Drama.E01.mkv", "Drama.E02.mkv", "Drama.E10.mkv"), allUntranslated.map { it.name })

        val following = StorageScanner.listUntranslatedFollowingVideos(dir, f1) { f ->
            engine.findExistingSubtitle(f, emptyList())
        }
        assertEquals(listOf("Drama.E02.mkv", "Drama.E10.mkv"), following.map { it.name })

        // Verify f2 following skips E03 and keeps E10
        assertEquals(
            listOf("Drama.E10.mkv"),
            StorageScanner.listUntranslatedFollowingVideos(dir, f2) { f ->
                engine.findExistingSubtitle(f, emptyList())
            }.map { it.name }
        )
        assertTrue(
            StorageScanner.listUntranslatedFollowingVideos(dir, f10) { f ->
                engine.findExistingSubtitle(f, emptyList())
            }.isEmpty()
        )
    }

    // ----- PlayerManager -----

    @Test
    fun playerManagerMimeScoresAndUriStrategy() {
        assertEquals("video/x-matroska", PlayerManager.mimeTypeForVideo("Movie.2025.mkv"))
        assertEquals("video/mp4", PlayerManager.mimeTypeForVideo("clip.MP4"))
        assertEquals("video/mp2t", PlayerManager.mimeTypeForVideo("disc.m2ts"))
        assertEquals("video/*", PlayerManager.mimeTypeForVideo("unknown.xyz"))

        val zidooScore = PlayerManager.scoreNativePlayer("com.zidoo.videoplayer", "com.zidoo.videoplayer.Main", true)
        val kodiScore = PlayerManager.scoreNativePlayer("org.xbmc.kodi", "org.xbmc.kodi.Splash", false)
        val plexScore = PlayerManager.scoreNativePlayer("com.plexapp.android", "com.plexapp.plex.Main", false)
        val chromeScore = PlayerManager.scoreNativePlayer("com.android.chrome", "Main", false)

        assertTrue(zidooScore > kodiScore)
        assertTrue(kodiScore > plexScore)
        assertEquals(-1, chromeScore)

        val zidoo = InstalledPlayer("com.zidoo.videoplayer", "Main", "芝杜播放器", true, zidooScore)
        val vlc = InstalledPlayer("org.videolan.vlc", "Main", "VLC", false, 520)
        val kodi = InstalledPlayer("org.xbmc.kodi", "Splash", "Kodi", false, kodiScore)
        assertTrue(PlayerManager.prefersFileUri(zidoo))
        assertTrue(PlayerManager.prefersFileUri(kodi))
        assertFalse(PlayerManager.prefersFileUri(vlc))
    }
}
