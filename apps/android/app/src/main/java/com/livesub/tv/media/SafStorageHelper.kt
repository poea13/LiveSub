package com.livesub.tv.media

import android.content.Context
import android.content.Intent
import android.net.Uri
import android.os.Build
import android.os.Environment
import android.os.storage.StorageManager
import android.provider.DocumentsContract
import com.google.gson.Gson
import com.google.gson.reflect.TypeToken
import com.livesub.tv.protocol.sidecarZhSrtName
import java.io.File

enum class WriteMethod {
    POSIX,
    SAF,
    PC_SMB,
    FALLBACK_DOWNLOADS,
    FALLBACK_APP_DIR
}

data class SaveSubtitleResult(
    val file: File,
    val inSameDir: Boolean,
    val method: WriteMethod,
    val safUri: String? = null,
    val posixError: String? = null,
    val safError: String? = null
)

data class PathTreeMapping(
    val basePath: String,
    val treeUri: String
)

object SafStorageHelper {
    private const val PREFS_NAME = "livesub_saf_prefs"
    private const val KEY_MAPPINGS = "path_tree_mappings"
    private const val EXTERNAL_STORAGE_AUTHORITY = "com.android.externalstorage.documents"
    private const val MIME_SUBTITLE_BINARY = "application/octet-stream"

    private val gson = Gson()

    // ----- Pure Kotlin path helpers (unit-tested on JVM) -----

    fun normalizePath(path: String): String {
        val unified = path.replace('\\', '/').replace(Regex("/+"), "/")
        return if (unified.length > 1 && unified.endsWith("/")) {
            unified.trimEnd('/')
        } else {
            unified
        }
    }

    fun isReadOnlyFsError(error: String?): Boolean {
        if (error.isNullOrBlank()) return false
        val lower = error.lowercase()
        return lower.contains("erofs") || lower.contains("read-only file system")
    }

    /**
     * Extracts `(volumeId, relativePath)` from Android internal or external mount paths.
     * Supports `/storage/emulated/0/...`, `/storage/<volId>/...`, `/mnt/media_rw/<volId>/...`, `/mnt/usb/<volId>/...`.
     */
    fun extractVolumeAndRelPath(dirPath: String, primaryRootPath: String): Pair<String, String>? {
        val dir = normalizePath(dirPath)
        val primary = normalizePath(primaryRootPath)
        if (primary.isNotEmpty() && primary != "/") {
            if (dir == primary) return "primary" to ""
            if (dir.startsWith("$primary/")) {
                return "primary" to dir.substring(primary.length + 1)
            }
        }

        val mountPrefixes = listOf("/storage/", "/mnt/media_rw/", "/mnt/usb/")
        for (prefix in mountPrefixes) {
            if (!dir.startsWith(prefix)) continue
            val rest = dir.substring(prefix.length)
            if (rest.isEmpty()) continue
            val slashIdx = rest.indexOf('/')
            val volId = if (slashIdx >= 0) rest.substring(0, slashIdx) else rest
            if (volId.isEmpty() || volId == "emulated" || volId == "self") continue
            val rel = if (slashIdx >= 0) rest.substring(slashIdx + 1) else ""
            return volId to rel
        }
        return null
    }

    /**
     * Computes child directory segments from a granted SAF tree document ID to `targetDirPath`.
     * Returns `emptyList()` for exact directory match, non-empty segments for subdirectories, or `null` when unrelated.
     */
    fun computeRelativeSegments(
        treeDocId: String,
        targetDirPath: String,
        primaryRootPath: String,
        savedBasePath: String? = null
    ): List<String>? {
        val normalizedTarget = normalizePath(targetDirPath)

        // 1. Standard ExternalStorageProvider document ID match: "<volId>:<treeRel>"
        val colonIdx = treeDocId.indexOf(':')
        if (colonIdx > 0) {
            val treeVol = treeDocId.substring(0, colonIdx)
            val treeRel = normalizeRelative(treeDocId.substring(colonIdx + 1))
            val targetPair = extractVolumeAndRelPath(normalizedTarget, primaryRootPath)
            if (targetPair != null && targetPair.first.equals(treeVol, ignoreCase = true)) {
                val targetRel = normalizeRelative(targetPair.second)
                val segs = relativeRemainder(treeRel, targetRel)
                if (segs != null) return segs
            }
        }

        // 2. Fallback mapping match for custom TV/Zidoo mount paths (e.g. /storage/sda1 <-> UUID:)
        if (!savedBasePath.isNullOrBlank()) {
            val base = normalizePath(savedBasePath)
            if (normalizedTarget == base) return emptyList()
            if (normalizedTarget.startsWith("$base/")) {
                return normalizedTarget.substring(base.length + 1)
                    .split('/')
                    .filter { it.isNotEmpty() }
            }
        }

        return null
    }

    /**
     * Derives the best filesystem base path to associate with a newly granted SAF tree URI.
     */
    fun deriveMappingBasePath(
        treeDocId: String,
        targetDirPath: String?,
        volumeRootPath: String?
    ): String? {
        val colonIdx = treeDocId.indexOf(':')
        if (colonIdx <= 0) return targetDirPath?.let { normalizePath(it) }
        val treeRel = normalizeRelative(treeDocId.substring(colonIdx + 1))

        if (treeRel.isEmpty()) {
            return when {
                !volumeRootPath.isNullOrBlank() -> normalizePath(volumeRootPath)
                !targetDirPath.isNullOrBlank() -> normalizePath(targetDirPath)
                else -> null
            }
        }

        if (targetDirPath.isNullOrBlank()) return null
        val target = normalizePath(targetDirPath)

        if (target.endsWith("/$treeRel", ignoreCase = true) || target.equals(treeRel, ignoreCase = true)) {
            return target
        }

        val lastSeg = treeRel.substringAfterLast('/')
        val parts = target.split('/')
        for (i in parts.size - 1 downTo 1) {
            if (parts[i].equals(lastSeg, ignoreCase = true)) {
                return parts.subList(0, i + 1).joinToString("/").ifEmpty { "/" }
            }
        }

        return target
    }

    private fun normalizeRelative(rel: String): String {
        return rel.replace('\\', '/').replace(Regex("/+"), "/").trim('/')
    }

    private fun relativeRemainder(baseRel: String, targetRel: String): List<String>? {
        if (baseRel.isEmpty()) {
            return if (targetRel.isEmpty()) emptyList() else targetRel.split('/').filter { it.isNotEmpty() }
        }
        if (targetRel.equals(baseRel, ignoreCase = true)) return emptyList()
        if (targetRel.startsWith("$baseRel/", ignoreCase = true)) {
            return targetRel.substring(baseRel.length + 1)
                .split('/')
                .filter { it.isNotEmpty() }
        }
        return null
    }

    // ----- Android SAF & POSIX storage operations -----

    fun canWriteToDir(context: Context, targetDir: File): Boolean {
        if (probePosixWrite(targetDir)) return true
        return findMatchingTreeUri(context, targetDir) != null
    }

    fun probePosixWrite(targetDir: File): Boolean {
        return runCatching {
            if (!targetDir.exists() || !targetDir.isDirectory) return false
            val probe = File.createTempFile(".livesub_probe_", ".tmp", targetDir)
            val ok = probe.exists()
            probe.delete()
            ok
        }.getOrDefault(false)
    }

    fun findMatchingTreeUri(context: Context, targetDir: File): Pair<Uri, List<String>>? {
        val resolver = context.contentResolver
        val permissions = resolver.persistedUriPermissions.filter { it.isWritePermission }
        if (permissions.isEmpty()) return null

        val primaryRoot = runCatching {
            Environment.getExternalStorageDirectory().absolutePath
        }.getOrDefault("/storage/emulated/0")
        val targetPath = targetDir.absolutePath
        val mappingByUri = loadMappings(context).associateBy { it.treeUri }

        var bestMatch: Pair<Uri, List<String>>? = null
        var bestDepth = Int.MAX_VALUE

        for (perm in permissions) {
            val uri = perm.uri
            val treeDocId = runCatching { DocumentsContract.getTreeDocumentId(uri) }.getOrNull() ?: continue
            val savedBase = mappingByUri[uri.toString()]?.basePath
            val segments = computeRelativeSegments(treeDocId, targetPath, primaryRoot, savedBase) ?: continue
            if (segments.size < bestDepth) {
                bestDepth = segments.size
                bestMatch = uri to segments
            }
        }
        return bestMatch
    }

    fun writeSubtitleViaSaf(
        context: Context,
        targetDir: File,
        srtFileName: String,
        bytes: ByteArray
    ): Result<Pair<File, Uri>> = runCatching {
        val (treeUri, segments) = findMatchingTreeUri(context, targetDir)
            ?: error("尚未授权该外置盘的 SAF 写入权限")

        val resolver = context.contentResolver
        var currentDocId = DocumentsContract.getTreeDocumentId(treeUri)

        for (segment in segments) {
            val existingChild = findChildDocument(resolver, treeUri, currentDocId, segment)
            currentDocId = if (existingChild != null && existingChild.second == DocumentsContract.Document.MIME_TYPE_DIR) {
                existingChild.first
            } else {
                val parentDocUri = DocumentsContract.buildDocumentUriUsingTree(treeUri, currentDocId)
                val createdDirUri = DocumentsContract.createDocument(
                    resolver,
                    parentDocUri,
                    DocumentsContract.Document.MIME_TYPE_DIR,
                    segment
                ) ?: error("无法在授权目录中创建子目录: $segment")
                DocumentsContract.getDocumentId(createdDirUri)
            }
        }

        val existingFile = findChildDocument(resolver, treeUri, currentDocId, srtFileName)
        val docUri = if (existingFile != null && existingFile.second != DocumentsContract.Document.MIME_TYPE_DIR) {
            val existingUri = DocumentsContract.buildDocumentUriUsingTree(treeUri, existingFile.first)
            val stream = runCatching { resolver.openOutputStream(existingUri, "wt") }.getOrNull()
                ?: resolver.openOutputStream(existingUri, "w")
                ?: error("无法打开已存在字幕文件进行覆盖写入")
            stream.use { it.write(bytes) }
            existingUri
        } else {
            val dirDocUri = DocumentsContract.buildDocumentUriUsingTree(treeUri, currentDocId)
            // IMPORTANT: Never use text/plain here, or ExternalStorageProvider appends ".txt".
            val createdUri = DocumentsContract.createDocument(
                resolver,
                dirDocUri,
                MIME_SUBTITLE_BINARY,
                srtFileName
            ) ?: error("无法通过 SAF 创建字幕文件: $srtFileName")
            val stream = resolver.openOutputStream(createdUri, "w")
                ?: error("无法打开新建字幕文件的输出流")
            stream.use { it.write(bytes) }
            createdUri
        }

        File(targetDir, srtFileName) to docUri
    }

    fun isSubtitleFile(file: File): Boolean {
        val ext = file.extension.lowercase()
        return ext == "srt" || ext == "ass" || ext == "ssa" || ext == "vtt"
    }

    /**
     * Deletes a subtitle file locally via POSIX or persisted SAF tree URI.
     * Refuses to delete any non-subtitle file for safety.
     */
    fun deleteSubtitleLocalOrSaf(context: Context, srtFile: File): Pair<Boolean, String?> {
        if (!isSubtitleFile(srtFile)) {
            return false to "安全限制：仅允许删除 .srt / .ass / .ssa / .vtt 字幕文件"
        }
        if (!srtFile.exists()) {
            return true to null
        }
        val posixOk = runCatching { srtFile.delete() }.getOrDefault(false)
        if (posixOk || !srtFile.exists()) {
            return true to null
        }
        val parentDir = srtFile.parentFile ?: return false to "无法定位字幕父目录"
        val match = findMatchingTreeUri(context, parentDir)
            ?: return false to "外置盘无直接删除权限（也未授权 SAF 目录）"
        val (treeUri, segments) = match
        return runCatching {
            val resolver = context.contentResolver
            var currentDocId = DocumentsContract.getTreeDocumentId(treeUri)
            for (seg in segments) {
                val child = findChildDocument(resolver, treeUri, currentDocId, seg)
                    ?: error("在 SAF 目录中未找到子目录：$seg")
                currentDocId = child.first
            }
            val fileDoc = findChildDocument(resolver, treeUri, currentDocId, srtFile.name)
                ?: error("在 SAF 目录中未找到字幕：${srtFile.name}")
            val docUri = DocumentsContract.buildDocumentUriUsingTree(treeUri, fileDoc.first)
            val deleted = DocumentsContract.deleteDocument(resolver, docUri)
            if (deleted) true to null else false to "SAF 删除返回失败"
        }.getOrElse { err ->
            false to (err.message ?: "SAF 删除失败")
        }
    }

    private fun findChildDocument(
        resolver: android.content.ContentResolver,
        treeUri: Uri,
        parentDocId: String,
        displayName: String
    ): Pair<String, String>? {
        val childrenUri = DocumentsContract.buildChildDocumentsUriUsingTree(treeUri, parentDocId)
        val projection = arrayOf(
            DocumentsContract.Document.COLUMN_DOCUMENT_ID,
            DocumentsContract.Document.COLUMN_DISPLAY_NAME,
            DocumentsContract.Document.COLUMN_MIME_TYPE
        )
        var caseInsensitiveMatch: Pair<String, String>? = null
        resolver.query(childrenUri, projection, null, null, null)?.use { cursor ->
            val idIdx = cursor.getColumnIndex(DocumentsContract.Document.COLUMN_DOCUMENT_ID)
            val nameIdx = cursor.getColumnIndex(DocumentsContract.Document.COLUMN_DISPLAY_NAME)
            val mimeIdx = cursor.getColumnIndex(DocumentsContract.Document.COLUMN_MIME_TYPE)
            while (cursor.moveToNext()) {
                val docId = if (idIdx >= 0) cursor.getString(idIdx) else null
                val name = if (nameIdx >= 0) cursor.getString(nameIdx) else null
                val mime = if (mimeIdx >= 0) cursor.getString(mimeIdx) else ""
                if (docId == null || name == null) continue
                if (name == displayName) {
                    return docId to (mime ?: "")
                }
                if (caseInsensitiveMatch == null && name.equals(displayName, ignoreCase = true)) {
                    caseInsensitiveMatch = docId to (mime ?: "")
                }
            }
        }
        return caseInsensitiveMatch
    }

    @Suppress("DEPRECATION")
    fun saveSubtitleSmart(context: Context, sourceMedia: File, bytes: ByteArray): SaveSubtitleResult {
        val srtName = sidecarZhSrtName(sourceMedia.name)
        val parentDir = sourceMedia.parentFile
        var posixError: String? = null
        var safError: String? = null

        // 1. Direct POSIX write into same directory
        if (parentDir != null) {
            val sameDirFile = File(parentDir, srtName)
            val posixRes = runCatching {
                sameDirFile.writeBytes(bytes)
                sameDirFile
            }
            if (posixRes.isSuccess) {
                return SaveSubtitleResult(
                    file = sameDirFile,
                    inSameDir = true,
                    method = WriteMethod.POSIX
                )
            }
            posixError = posixRes.exceptionOrNull()?.message ?: "POSIX 写入被拒绝"

            // 2. Direct SAF write into same directory
            val safRes = writeSubtitleViaSaf(context, parentDir, srtName, bytes)
            if (safRes.isSuccess) {
                val (file, uri) = safRes.getOrThrow()
                return SaveSubtitleResult(
                    file = file,
                    inSameDir = true,
                    method = WriteMethod.SAF,
                    safUri = uri.toString(),
                    posixError = posixError
                )
            }
            safError = safRes.exceptionOrNull()?.message ?: "SAF 写入未授权或失败"
        }

        // 3. Fallback: public Downloads/LiveSub
        val publicDownloadsDir = File(
            Environment.getExternalStoragePublicDirectory(Environment.DIRECTORY_DOWNLOADS),
            "LiveSub"
        )
        val downloadDest = File(publicDownloadsDir, srtName)
        val downloadOk = runCatching {
            publicDownloadsDir.mkdirs()
            downloadDest.writeBytes(bytes)
            true
        }.getOrDefault(false)
        if (downloadOk) {
            return SaveSubtitleResult(
                file = downloadDest,
                inSameDir = false,
                method = WriteMethod.FALLBACK_DOWNLOADS,
                posixError = posixError,
                safError = safError
            )
        }

        // 4. Fallback: app external files dir
        val appSubDir = context.getExternalFilesDir("subtitles") ?: context.filesDir
        appSubDir.mkdirs()
        val appDest = File(appSubDir, srtName)
        appDest.writeBytes(bytes)
        return SaveSubtitleResult(
            file = appDest,
            inSameDir = false,
            method = WriteMethod.FALLBACK_APP_DIR,
            posixError = posixError,
            safError = safError
        )
    }

    fun moveFallbackToVideoDir(context: Context, fallbackSrt: File, videoFile: File): SaveSubtitleResult {
        val parentDir = videoFile.parentFile
            ?: return SaveSubtitleResult(
                file = fallbackSrt,
                inSameDir = false,
                method = WriteMethod.FALLBACK_DOWNLOADS,
                posixError = "无法获取视频所在目录"
            )
        val srtName = sidecarZhSrtName(videoFile.name)
        val bytes = fallbackSrt.readBytes()
        var posixError: String? = null
        var safError: String? = null

        val targetFile = File(parentDir, srtName)
        val posixRes = runCatching {
            targetFile.writeBytes(bytes)
            targetFile
        }
        if (posixRes.isSuccess) {
            deleteOldFallbackIfDifferent(fallbackSrt, targetFile)
            return SaveSubtitleResult(
                file = targetFile,
                inSameDir = true,
                method = WriteMethod.POSIX
            )
        }
        posixError = posixRes.exceptionOrNull()?.message ?: "POSIX 写入被拒绝"

        val safRes = writeSubtitleViaSaf(context, parentDir, srtName, bytes)
        if (safRes.isSuccess) {
            val (writtenFile, uri) = safRes.getOrThrow()
            deleteOldFallbackIfDifferent(fallbackSrt, writtenFile)
            return SaveSubtitleResult(
                file = writtenFile,
                inSameDir = true,
                method = WriteMethod.SAF,
                safUri = uri.toString(),
                posixError = posixError
            )
        }
        safError = safRes.exceptionOrNull()?.message ?: "SAF 写入未授权或失败"

        return SaveSubtitleResult(
            file = fallbackSrt,
            inSameDir = false,
            method = if (fallbackSrt.absolutePath.contains("/Download/LiveSub")) {
                WriteMethod.FALLBACK_DOWNLOADS
            } else {
                WriteMethod.FALLBACK_APP_DIR
            },
            posixError = posixError,
            safError = safError
        )
    }

    private fun deleteOldFallbackIfDifferent(oldFile: File, newFile: File) {
        if (!StorageScanner.isSamePath(oldFile, newFile)) {
            runCatching { oldFile.delete() }
        }
    }

    fun inferVolumeRoot(targetDir: File, knownRoots: List<File>): File? {
        val targetPath = normalizePath(targetDir.absolutePath)
        val matchingRoot = knownRoots
            .map { it to normalizePath(it.absolutePath) }
            .filter { (_, rp) -> targetPath == rp || targetPath.startsWith("$rp/") }
            .maxByOrNull { (_, rp) -> rp.length }
            ?.first
        if (matchingRoot != null) return matchingRoot

        val primaryRoot = runCatching {
            normalizePath(Environment.getExternalStorageDirectory().absolutePath)
        }.getOrDefault("/storage/emulated/0")
        if (targetPath == primaryRoot || targetPath.startsWith("$primaryRoot/")) {
            return File(primaryRoot)
        }

        val prefixes = listOf("/storage/", "/mnt/media_rw/", "/mnt/usb/")
        for (prefix in prefixes) {
            if (!targetPath.startsWith(prefix)) continue
            val rest = targetPath.substring(prefix.length)
            val vol = rest.substringBefore('/')
            if (vol.isNotEmpty() && vol != "emulated" && vol != "self") {
                return File("$prefix$vol")
            }
        }
        return null
    }

    fun buildAuthorizeDiskIntent(context: Context, targetDir: File): Intent? {
        val pm = context.packageManager
        val sm = context.getSystemService(Context.STORAGE_SERVICE) as? StorageManager
        val primaryRoot = runCatching {
            Environment.getExternalStorageDirectory().absolutePath
        }.getOrDefault("/storage/emulated/0")
        val grantFlags = Intent.FLAG_GRANT_READ_URI_PERMISSION or
            Intent.FLAG_GRANT_WRITE_URI_PERMISSION or
            Intent.FLAG_GRANT_PERSISTABLE_URI_PERMISSION or
            Intent.FLAG_GRANT_PREFIX_URI_PERMISSION

        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q && sm != null) {
            var vol = runCatching { sm.getStorageVolume(targetDir) }.getOrNull()
            if (vol == null) {
                val pair = extractVolumeAndRelPath(targetDir.absolutePath, primaryRoot)
                if (pair != null && pair.first != "primary") {
                    vol = runCatching { sm.getStorageVolume(File("/storage/${pair.first}")) }.getOrNull()
                }
            }
            val volumeIntent = vol?.let { runCatching { it.createOpenDocumentTreeIntent() }.getOrNull() }
            if (volumeIntent != null) {
                volumeIntent.addFlags(grantFlags)
                if (runCatching { volumeIntent.resolveActivity(pm) != null }.getOrDefault(false)) {
                    return volumeIntent
                }
            }
        }

        val fallbackIntent = Intent(Intent.ACTION_OPEN_DOCUMENT_TREE).apply {
            val pair = extractVolumeAndRelPath(targetDir.absolutePath, primaryRoot)
            if (pair != null && Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
                val initialDocId = if (pair.second.isEmpty()) "${pair.first}:" else "${pair.first}:${pair.second}"
                val initialUri = DocumentsContract.buildDocumentUri(EXTERNAL_STORAGE_AUTHORITY, initialDocId)
                putExtra(DocumentsContract.EXTRA_INITIAL_URI, initialUri)
            }
            addFlags(grantFlags)
        }

        return if (runCatching { fallbackIntent.resolveActivity(pm) != null }.getOrDefault(false)) {
            fallbackIntent
        } else {
            null
        }
    }

    fun persistGrantedTreeUri(
        context: Context,
        data: Intent?,
        targetDir: File?,
        volumeRoot: File?
    ): Uri? {
        val treeUri = data?.data ?: return null
        val grantedFlags = data.flags and (Intent.FLAG_GRANT_READ_URI_PERMISSION or Intent.FLAG_GRANT_WRITE_URI_PERMISSION)
        val takeFlags = if (grantedFlags != 0) {
            grantedFlags
        } else {
            Intent.FLAG_GRANT_READ_URI_PERMISSION or Intent.FLAG_GRANT_WRITE_URI_PERMISSION
        }
        runCatching {
            context.contentResolver.takePersistableUriPermission(treeUri, takeFlags)
        }

        val treeDocId = runCatching { DocumentsContract.getTreeDocumentId(treeUri) }.getOrNull() ?: ""
        val basePath = deriveMappingBasePath(
            treeDocId = treeDocId,
            targetDirPath = targetDir?.absolutePath,
            volumeRootPath = volumeRoot?.absolutePath
        )
        if (!basePath.isNullOrBlank()) {
            saveMapping(context, PathTreeMapping(basePath = basePath, treeUri = treeUri.toString()))
        }
        return treeUri
    }

    private fun loadMappings(context: Context): List<PathTreeMapping> {
        val json = context.getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE)
            .getString(KEY_MAPPINGS, null) ?: return emptyList()
        return runCatching {
            val type = object : TypeToken<List<PathTreeMapping>>() {}.type
            gson.fromJson<List<PathTreeMapping>>(json, type) ?: emptyList()
        }.getOrDefault(emptyList())
    }

    private fun saveMapping(context: Context, mapping: PathTreeMapping) {
        val current = loadMappings(context).toMutableList()
        current.removeAll { it.treeUri == mapping.treeUri && it.basePath == mapping.basePath }
        current.removeAll { it.treeUri == mapping.treeUri }
        current.add(0, mapping)
        val trimmed = current.take(32)
        context.getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE)
            .edit()
            .putString(KEY_MAPPINGS, gson.toJson(trimmed))
            .apply()
    }
}
