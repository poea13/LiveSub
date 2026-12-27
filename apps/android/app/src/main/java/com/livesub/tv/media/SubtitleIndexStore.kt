package com.livesub.tv.media

import android.content.Context
import android.os.Environment
import com.google.gson.Gson
import com.google.gson.reflect.TypeToken
import com.livesub.tv.protocol.sidecarZhSrtName
import java.io.File

data class GeneratedSubtitleRecord(
    val sourcePath: String,
    val sourceName: String,
    val sourceSize: Long,
    val sourceLastModified: Long,
    val srtPath: String,
    val inSameDir: Boolean,
    val subtitleCount: Int,
    val createdAtMs: Long,
    val safUri: String? = null
)

data class ExistingSubtitleMatch(
    val srtFile: File,
    val inSameDir: Boolean,
    val record: GeneratedSubtitleRecord?
)

/**
 * Pure Kotlin index engine for duplicate subtitle detection and history tracking.
 * Android persistence is provided by `SubtitleIndexStore`.
 */
class SubtitleIndexEngine(
    private val loadJson: () -> String?,
    private val saveJson: (String) -> Unit
) {
    private val gson = Gson()
    private val lock = Any()

    fun recordGenerated(record: GeneratedSubtitleRecord) {
        synchronized(lock) {
            val normalizedSource = SafStorageHelper.normalizePath(record.sourcePath)
            val normalizedRecord = record.copy(
                sourcePath = normalizedSource,
                srtPath = SafStorageHelper.normalizePath(record.srtPath)
            )
            val list = loadListLocked().toMutableList()
            list.removeAll { existing ->
                val samePath = SafStorageHelper.normalizePath(existing.sourcePath) == normalizedSource
                val sameFileSignature = existing.sourceName.equals(normalizedRecord.sourceName, ignoreCase = true) &&
                    normalizedRecord.sourceSize > 0L &&
                    existing.sourceSize == normalizedRecord.sourceSize
                samePath || sameFileSignature
            }
            list.add(0, normalizedRecord)
            list.sortByDescending { it.createdAtMs }
            val trimmed = list.take(MAX_RECORDS)
            saveJson(gson.toJson(trimmed))
        }
    }

    fun updateAfterMove(
        sourcePath: String,
        newSrtPath: String,
        inSameDir: Boolean,
        safUri: String? = null
    ) {
        synchronized(lock) {
            val normalizedSource = SafStorageHelper.normalizePath(sourcePath)
            val normalizedNewSrt = SafStorageHelper.normalizePath(newSrtPath)
            val list = loadListLocked().toMutableList()
            val idx = list.indexOfFirst { SafStorageHelper.normalizePath(it.sourcePath) == normalizedSource }
            if (idx >= 0) {
                val old = list[idx]
                list[idx] = old.copy(
                    srtPath = normalizedNewSrt,
                    inSameDir = inSameDir,
                    safUri = safUri ?: old.safUri
                )
                saveJson(gson.toJson(list))
            }
        }
    }

    fun removeByPaths(srtPath: String, sourcePath: String? = null) {
        synchronized(lock) {
            val normSrt = SafStorageHelper.normalizePath(srtPath)
            val normSrc = sourcePath?.let { SafStorageHelper.normalizePath(it) }
            val list = loadListLocked().toMutableList()
            val changed = list.removeAll { rec ->
                SafStorageHelper.normalizePath(rec.srtPath) == normSrt ||
                    (normSrc != null && SafStorageHelper.normalizePath(rec.sourcePath) == normSrc)
            }
            if (changed) {
                saveJson(gson.toJson(list))
            }
        }
    }

    fun listAll(): List<GeneratedSubtitleRecord> {
        synchronized(lock) {
            return loadListLocked().sortedByDescending { it.createdAtMs }
        }
    }

    fun findExistingSubtitle(sourceFile: File, fallbackDirs: List<File>): ExistingSubtitleMatch? {
        val records = listAll()
        val normalizedSource = SafStorageHelper.normalizePath(sourceFile.absolutePath)
        val sourceSize = runCatching { sourceFile.length() }.getOrDefault(0L)
        val matchedRecord = records.firstOrNull {
            SafStorageHelper.normalizePath(it.sourcePath) == normalizedSource
        } ?: if (sourceSize > 0L) {
            records.firstOrNull {
                it.sourceName.equals(sourceFile.name, ignoreCase = true) && it.sourceSize == sourceSize
            }
        } else {
            null
        }

        // 1. Same directory sidecar always wins (prefer `.zh.srt`, also detect common Chinese external subs).
        val srtName = sidecarZhSrtName(sourceFile.name)
        val parent = sourceFile.parentFile
        if (parent != null) {
            val sidecar = File(parent, srtName)
            if (runCatching { sidecar.exists() && sidecar.length() > 0L }.getOrDefault(false)) {
                return ExistingSubtitleMatch(
                    srtFile = sidecar,
                    inSameDir = true,
                    record = matchedRecord
                )
            }
            val otherZhSidecar = findOtherChineseSidecar(parent, sourceFile.name)
            if (otherZhSidecar != null) {
                return ExistingSubtitleMatch(
                    srtFile = otherZhSidecar,
                    inSameDir = true,
                    record = matchedRecord
                )
            }
        }

        // 2. Recorded subtitle path from persistent index.
        if (matchedRecord != null) {
            val recFile = File(matchedRecord.srtPath)
            if (runCatching { recFile.exists() && recFile.length() > 0L }.getOrDefault(false)) {
                val sameDir = parent != null && recFile.parentFile != null &&
                    StorageScanner.isSamePath(parent, recFile.parentFile!!)
                return ExistingSubtitleMatch(
                    srtFile = recFile,
                    inSameDir = sameDir,
                    record = matchedRecord
                )
            }
        }

        // 3. Fallback directories (Download/LiveSub, app subtitles dir).
        for (dir in fallbackDirs) {
            val candidate = File(dir, srtName)
            if (runCatching { candidate.exists() && candidate.length() > 0L }.getOrDefault(false)) {
                val sameDir = parent != null && StorageScanner.isSamePath(parent, dir)
                return ExistingSubtitleMatch(
                    srtFile = candidate,
                    inSameDir = sameDir,
                    record = matchedRecord
                )
            }
        }

        return null
    }

    private fun loadListLocked(): List<GeneratedSubtitleRecord> {
        val raw = loadJson() ?: return emptyList()
        return runCatching {
            val type = object : TypeToken<List<GeneratedSubtitleRecord>>() {}.type
            gson.fromJson<List<GeneratedSubtitleRecord>>(raw, type) ?: emptyList()
        }.getOrDefault(emptyList())
    }

    companion object {
        const val MAX_RECORDS = 300
        private val SUBTITLE_EXTS = setOf("srt", "ass", "ssa", "vtt")
        private val CHINESE_SIDECAR_TOKENS = setOf(
            "zh", "zho", "chi", "cmn", "yue",
            "zh-cn", "zh-tw", "zh-hk", "zh-sg", "zh-hans", "zh-hant",
            "zh_cn", "zh_tw", "zh_hans", "zh_hant",
            "chs", "cht", "sc", "tc", "gb", "big5",
            "chs&eng", "cht&eng", "sc&en", "tc&en", "chs.eng", "cht.eng",
            "中文", "简体", "繁体", "繁體", "简中", "繁中", "中字", "中英", "双语", "雙語", "简繁"
        )

        private fun findOtherChineseSidecar(dir: File, mediaFileName: String): File? {
            val dot = mediaFileName.lastIndexOf('.')
            val stem = if (dot > 0) mediaFileName.substring(0, dot) else mediaFileName
            val stemLower = stem.lowercase()
            val files = runCatching { dir.listFiles() }.getOrNull() ?: return null
            return files.firstOrNull { f ->
                if (!f.isFile || f.length() <= 0L) return@firstOrNull false
                val ext = f.extension.lowercase()
                if (ext !in SUBTITLE_EXTS) return@firstOrNull false
                val baseName = f.name.substring(0, f.name.length - ext.length - 1)
                val baseLower = baseName.lowercase()
                if (!baseLower.startsWith(stemLower)) return@firstOrNull false
                if (baseLower.length == stemLower.length) return@firstOrNull false
                val sep = baseLower[stemLower.length]
                if (sep != '.' && sep != '_' && sep != '-') return@firstOrNull false
                val tag = baseLower.substring(stemLower.length + 1).trim()
                tag in CHINESE_SIDECAR_TOKENS
            }
        }

        fun isAlreadyTranslatedSrt(file: File): Boolean {
            return file.name.lowercase().endsWith(".zh.srt")
        }

        fun readPreviewLines(srtFile: File, maxCues: Int = 3): String {
            return runCatching {
                if (!srtFile.exists() || srtFile.length() == 0L) return "（字幕文件不存在或为空）"
                val raw = srtFile.readText(Charsets.UTF_8).removePrefix("\uFEFF")
                val lines = raw.replace("\r\n", "\n").split("\n")
                val out = mutableListOf<String>()
                var cueCount = 0
                var inCue = false
                for (line in lines) {
                    val trimmed = line.trim()
                    if (trimmed.isEmpty()) {
                        if (inCue) {
                            cueCount++
                            inCue = false
                            if (cueCount >= maxCues || out.size >= 15) break
                            out.add("")
                        }
                        continue
                    }
                    inCue = true
                    out.add(trimmed)
                    if (out.size >= 15) break
                }
                if (out.isEmpty()) "（字幕内容为空）" else out.joinToString("\n").trim()
            }.getOrElse { "（读取字幕预览失败：${it.message}）" }
        }
    }
}

object SubtitleIndexStore {
    private const val PREFS_NAME = "livesub_index_prefs"
    private const val KEY_RECORDS = "generated_subtitle_records"

    private fun engine(context: Context): SubtitleIndexEngine {
        val prefs = context.applicationContext.getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE)
        return SubtitleIndexEngine(
            loadJson = { prefs.getString(KEY_RECORDS, null) },
            saveJson = { json -> prefs.edit().putString(KEY_RECORDS, json).apply() }
        )
    }

    fun recordGenerated(context: Context, record: GeneratedSubtitleRecord) {
        engine(context).recordGenerated(record)
    }

    fun updateAfterMove(
        context: Context,
        sourcePath: String,
        newSrtPath: String,
        inSameDir: Boolean,
        safUri: String? = null
    ) {
        engine(context).updateAfterMove(sourcePath, newSrtPath, inSameDir, safUri)
    }

    fun removeByPaths(context: Context, srtPath: String, sourcePath: String? = null) {
        engine(context).removeByPaths(srtPath, sourcePath)
    }

    fun listAll(context: Context): List<GeneratedSubtitleRecord> {
        return engine(context).listAll()
    }

    fun findExistingSubtitle(
        context: Context,
        sourceFile: File,
        fallbackDirs: List<File> = defaultFallbackDirs(context)
    ): ExistingSubtitleMatch? {
        return engine(context).findExistingSubtitle(sourceFile, fallbackDirs)
    }

    fun isAlreadyTranslatedSrt(file: File): Boolean =
        SubtitleIndexEngine.isAlreadyTranslatedSrt(file)

    fun readPreviewLines(srtFile: File, maxCues: Int = 3): String =
        SubtitleIndexEngine.readPreviewLines(srtFile, maxCues)

    @Suppress("DEPRECATION")
    fun defaultFallbackDirs(context: Context): List<File> {
        val dirs = mutableListOf<File>()
        runCatching {
            File(
                Environment.getExternalStoragePublicDirectory(Environment.DIRECTORY_DOWNLOADS),
                "LiveSub"
            )
        }.getOrNull()?.let { dirs.add(it) }
        context.getExternalFilesDir("subtitles")?.let { dirs.add(it) }
        return dirs
    }
}
