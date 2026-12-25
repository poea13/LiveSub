package com.livesub.tv.media

import android.content.Context
import android.os.Environment
import com.livesub.tv.protocol.sidecarZhSrtName
import java.io.File

enum class SubtitleState {
    NONE,
    SAME_DIR,
    FALLBACK_DIR,
    IS_BILINGUAL_SRT,
    IS_FOREIGN_SRT
}

data class MediaItem(
    val file: File,
    val isDirectory: Boolean,
    val displayName: String,
    val badge: String,
    val isSubtitle: Boolean = false,
    val isParentNav: Boolean = false,
    val subtitleState: SubtitleState = SubtitleState.NONE,
    val existingSrtPath: String? = null
)

object StorageScanner {
    private val VIDEO_EXTS = setOf("mkv", "mp4", "avi", "mov", "ts", "m2ts", "wmv", "webm", "flv")
    private val SUB_EXTS = setOf("srt")

    fun isSamePath(a: File, b: File): Boolean {
        val pa = runCatching { a.canonicalPath }.getOrDefault(a.absolutePath)
        val pb = runCatching { b.canonicalPath }.getOrDefault(b.absolutePath)
        return pa == pb
    }

    /**
     * Natural string comparison so `E02` / `第2集` sorts before `E10` / `第10集`.
     */
    fun naturalCompare(a: String, b: String): Int {
        var ia = 0
        var ib = 0
        val la = a.length
        val lb = b.length

        while (ia < la && ib < lb) {
            val ca = a[ia]
            val cb = b[ib]
            if (ca.isDigit() && cb.isDigit()) {
                var endA = ia
                while (endA < la && a[endA].isDigit()) endA++
                var endB = ib
                while (endB < lb && b[endB].isDigit()) endB++

                // Skip leading zeros for numeric comparison
                var nzA = ia
                while (nzA < endA && a[nzA] == '0') nzA++
                var nzB = ib
                while (nzB < endB && b[nzB] == '0') nzB++

                val lenA = endA - nzA
                val lenB = endB - nzB
                if (lenA != lenB) return lenA - lenB

                for (k in 0 until lenA) {
                    val diff = a[nzA + k] - b[nzB + k]
                    if (diff != 0) return diff
                }
                // Tie-break by raw digit length (e.g., "02" vs "2")
                val rawDiff = (endA - ia) - (endB - ib)
                if (rawDiff != 0) return rawDiff

                ia = endA
                ib = endB
            } else {
                val diff = ca.lowercaseChar() - cb.lowercaseChar()
                if (diff != 0) return diff
                ia++
                ib++
            }
        }
        return la - lb
    }

    /**
     * Lists internal storage and any mounted USB/SATA drives under `/storage/`
     * (works across Zidoo, Shield, Xiaomi, Sony, and generic Android TV boxes).
     */
    fun discoverStorageRoots(context: Context? = null): List<File> {
        val roots = mutableListOf<File>()
        val seen = mutableSetOf<String>()

        fun addIfReadable(f: File?) {
            if (f == null) return
            val valid = runCatching { f.exists() && f.isDirectory && f.canRead() }.getOrDefault(false)
            if (!valid) return
            val key = runCatching { f.canonicalPath }.getOrDefault(f.absolutePath)
            if (seen.add(key)) {
                roots.add(f)
            }
        }

        fun scanMountParent(parentPath: String, skipNames: Set<String> = emptySet()) {
            runCatching {
                File(parentPath).listFiles()?.forEach { child ->
                    if (child.isDirectory && child.name !in skipNames) {
                        addIfReadable(child)
                    }
                }
            }
        }

        addIfReadable(Environment.getExternalStorageDirectory())
        scanMountParent("/storage", setOf("self", "emulated"))

        // Fallback for Android 11+ TV ROMs where `/storage` cannot be listed directly
        // even though mounted volume roots derived from app external dirs are readable.
        context?.getExternalFilesDirs(null)?.forEach { extDir ->
            val path = extDir?.absolutePath ?: return@forEach
            val markerIdx = path.indexOf("/Android/data/")
            if (markerIdx > 0) {
                addIfReadable(File(path.substring(0, markerIdx)))
            }
        }

        scanMountParent("/mnt/usb")
        scanMountParent("/mnt/media_rw")

        return roots
    }

    fun listDirectory(
        dir: File,
        findExisting: ((File) -> ExistingSubtitleMatch?)? = null
    ): List<MediaItem> {
        val children = dir.listFiles() ?: return emptyList()
        val dirs = mutableListOf<MediaItem>()
        val files = mutableListOf<MediaItem>()

        for (f in children) {
            val name = f.name
            if (name.startsWith(".")) continue
            if (f.isDirectory) {
                dirs.add(
                    MediaItem(
                        file = f,
                        isDirectory = true,
                        displayName = name,
                        badge = "目录"
                    )
                )
            } else {
                val ext = f.extension.lowercase()
                if (ext in VIDEO_EXTS) {
                    val match = if (findExisting != null) {
                        findExisting(f)
                    } else {
                        val sidecar = File(f.parentFile, sidecarZhSrtName(name))
                        if (sidecar.exists() && sidecar.length() > 0L) {
                            ExistingSubtitleMatch(sidecar, inSameDir = true, record = null)
                        } else {
                            null
                        }
                    }
                    val (state, badge) = when {
                        match == null -> SubtitleState.NONE to "生肉视频"
                        match.inSameDir -> SubtitleState.SAME_DIR to "已有中字"
                        else -> SubtitleState.FALLBACK_DIR to "已生成(暂存)"
                    }
                    files.add(
                        MediaItem(
                            file = f,
                            isDirectory = false,
                            displayName = name,
                            badge = badge,
                            isSubtitle = false,
                            subtitleState = state,
                            existingSrtPath = match?.srtFile?.absolutePath
                        )
                    )
                } else if (ext in SUB_EXTS) {
                    val isBilingual = SubtitleIndexEngine.isAlreadyTranslatedSrt(f)
                    files.add(
                        MediaItem(
                            file = f,
                            isDirectory = false,
                            displayName = name,
                            badge = if (isBilingual) "双语字幕" else "外语字幕",
                            isSubtitle = true,
                            subtitleState = if (isBilingual) {
                                SubtitleState.IS_BILINGUAL_SRT
                            } else {
                                SubtitleState.IS_FOREIGN_SRT
                            },
                            existingSrtPath = if (isBilingual) f.absolutePath else null
                        )
                    )
                }
            }
        }

        dirs.sortWith { a, b -> naturalCompare(a.displayName, b.displayName) }
        files.sortWith { a, b -> naturalCompare(a.displayName, b.displayName) }
        return dirs + files
    }

    fun listUntranslatedVideosInDir(
        dir: File,
        findExisting: (File) -> ExistingSubtitleMatch?
    ): List<File> {
        val children = dir.listFiles() ?: return emptyList()
        return children
            .filter { f ->
                !f.name.startsWith(".") &&
                    !f.isDirectory &&
                    f.extension.lowercase() in VIDEO_EXTS &&
                    findExisting(f) == null
            }
            .sortedWith { a, b -> naturalCompare(a.name, b.name) }
    }

    fun listUntranslatedFollowingVideos(
        dir: File,
        afterVideo: File,
        findExisting: (File) -> ExistingSubtitleMatch?
    ): List<File> {
        val children = dir.listFiles() ?: return emptyList()
        val allVideos = children
            .filter { f ->
                !f.name.startsWith(".") &&
                    !f.isDirectory &&
                    f.extension.lowercase() in VIDEO_EXTS
            }
            .sortedWith { a, b -> naturalCompare(a.name, b.name) }

        val idx = allVideos.indexOfFirst { isSamePath(it, afterVideo) }
        val candidates = if (idx >= 0) {
            allVideos.subList(idx + 1, allVideos.size)
        } else {
            allVideos.filter { naturalCompare(it.name, afterVideo.name) > 0 }
        }
        return candidates.filter { findExisting(it) == null }
    }
}
