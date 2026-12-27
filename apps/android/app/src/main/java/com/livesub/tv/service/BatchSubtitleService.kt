package com.livesub.tv.service

import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.app.Service
import android.content.Context
import android.content.Intent
import android.content.pm.ServiceInfo
import android.os.Build
import android.os.IBinder
import androidx.core.app.NotificationCompat
import androidx.core.content.ContextCompat
import com.livesub.tv.media.AudioTrackExtractor
import com.livesub.tv.media.EmbeddedSubtitleProber
import com.livesub.tv.media.ExtractResult
import com.livesub.tv.media.GeneratedSubtitleRecord
import com.livesub.tv.media.SafStorageHelper
import com.livesub.tv.media.StorageScanner
import com.livesub.tv.media.SubtitleIndexStore
import com.livesub.tv.media.WriteMethod
import com.livesub.tv.protocol.DiscoveredNode
import com.livesub.tv.protocol.LanStreamServer
import com.livesub.tv.protocol.SubNodeClient
import com.livesub.tv.protocol.sidecarZhSrtName
import com.livesub.tv.ui.MainActivity
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.cancel
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.MutableSharedFlow
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.SharedFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asSharedFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import java.io.File
import java.util.UUID

enum class QueueItemStatus {
    PENDING,
    RUNNING,
    DONE,
    FAILED,
    SKIPPED,
    CANCELLED
}

data class BatchQueueRequest(
    val file: File,
    val displayName: String,
    val isSubtitle: Boolean,
    val allowDirectStream: Boolean = false,
    val forceRegenerate: Boolean = false
)

data class BatchQueueItem(
    val id: String,
    val file: File,
    val displayName: String,
    val isSubtitle: Boolean,
    val allowDirectStream: Boolean,
    val forceRegenerate: Boolean = false,
    val status: QueueItemStatus = QueueItemStatus.PENDING,
    val progress: Int = 0,
    val detail: String = "排队等待中",
    val subtitleCount: Int = 0,
    val elapsedMs: Long = 0L,
    val savedSrtPath: String? = null,
    val inSameDir: Boolean = false,
    val writeMethod: WriteMethod? = null,
    val posixError: String? = null,
    val safError: String? = null,
    val error: String? = null
)

data class QueueSnapshot(
    val items: List<BatchQueueItem> = emptyList(),
    val isRunning: Boolean = false,
    val activeItemId: String? = null,
    val lastCompleted: BatchQueueItem? = null
)

sealed class QueueEvent {
    data class ItemCompleted(val item: BatchQueueItem, val remainingPending: Int) : QueueEvent()
    data class ItemNeedsDirectConfirm(val item: BatchQueueItem, val reason: String, val fileSizeBytes: Long) : QueueEvent()
    data class ItemReadDenied(val item: BatchQueueItem) : QueueEvent()
}

object SubtitleQueueManager {
    private val lock = Any()
    private val _snapshot = MutableStateFlow(QueueSnapshot())
    val snapshot: StateFlow<QueueSnapshot> = _snapshot.asStateFlow()

    private val _events = MutableSharedFlow<QueueEvent>(extraBufferCapacity = 16)
    val events: SharedFlow<QueueEvent> = _events.asSharedFlow()

    @Volatile
    var activeNode: DiscoveredNode? = null

    fun enqueue(
        context: Context,
        node: DiscoveredNode,
        requests: List<BatchQueueRequest>
    ): Int {
        activeNode = node
        val addedCount: Int
        synchronized(lock) {
            val current = _snapshot.value.items.toMutableList()
            val activeKeys = current
                .filter { it.status == QueueItemStatus.PENDING || it.status == QueueItemStatus.RUNNING }
                .map { canonicalKey(it.file) }
                .toMutableSet()

            var added = 0
            for (req in requests) {
                val key = canonicalKey(req.file)
                if (!activeKeys.add(key)) continue
                current.add(
                    BatchQueueItem(
                        id = UUID.randomUUID().toString().take(8),
                        file = req.file,
                        displayName = req.displayName,
                        isSubtitle = req.isSubtitle,
                        allowDirectStream = req.allowDirectStream,
                        forceRegenerate = req.forceRegenerate
                    )
                )
                added++
            }
            addedCount = added
            if (added > 0) {
                _snapshot.value = _snapshot.value.copy(items = current)
            }
        }

        if (addedCount > 0) {
            startService(context)
        }
        return addedCount
    }

    fun cancelItem(id: String) {
        synchronized(lock) {
            val updated = _snapshot.value.items.map { item ->
                if (item.id == id && item.status == QueueItemStatus.PENDING) {
                    item.copy(status = QueueItemStatus.CANCELLED, detail = "已取消排队")
                } else {
                    item
                }
            }
            _snapshot.value = _snapshot.value.copy(items = updated)
        }
    }

    fun clearPending() {
        synchronized(lock) {
            val updated = _snapshot.value.items.map { item ->
                if (item.status == QueueItemStatus.PENDING) {
                    item.copy(status = QueueItemStatus.CANCELLED, detail = "已清空排队")
                } else {
                    item
                }
            }
            _snapshot.value = _snapshot.value.copy(items = updated)
        }
    }

    fun clearFinished() {
        synchronized(lock) {
            val keep = _snapshot.value.items.filter {
                it.status == QueueItemStatus.PENDING || it.status == QueueItemStatus.RUNNING
            }
            _snapshot.value = _snapshot.value.copy(items = keep)
        }
    }

    fun retryFailed(context: Context, node: DiscoveredNode): Int {
        activeNode = node
        var retried = 0
        synchronized(lock) {
            val updated = _snapshot.value.items.map { item ->
                if (item.status == QueueItemStatus.FAILED) {
                    retried++
                    item.copy(
                        status = QueueItemStatus.PENDING,
                        progress = 0,
                        detail = "等待重试",
                        error = null
                    )
                } else {
                    item
                }
            }
            if (retried > 0) {
                _snapshot.value = _snapshot.value.copy(items = updated)
            }
        }
        if (retried > 0) {
            startService(context)
        }
        return retried
    }

    fun markMovedToSameDir(sourcePath: String, newSrtFile: File, method: WriteMethod) {
        val normSource = SafStorageHelper.normalizePath(sourcePath)
        synchronized(lock) {
            val updatedItems = _snapshot.value.items.map { item ->
                if (SafStorageHelper.normalizePath(item.file.absolutePath) == normSource) {
                    item.copy(
                        savedSrtPath = newSrtFile.absolutePath,
                        inSameDir = true,
                        writeMethod = method,
                        detail = "✓ 已移入原视频同目录：${newSrtFile.name}"
                    )
                } else {
                    item
                }
            }
            val updatedLast = _snapshot.value.lastCompleted?.let { last ->
                if (SafStorageHelper.normalizePath(last.file.absolutePath) == normSource) {
                    last.copy(
                        savedSrtPath = newSrtFile.absolutePath,
                        inSameDir = true,
                        writeMethod = method,
                        detail = "✓ 已移入原视频同目录：${newSrtFile.name}"
                    )
                } else {
                    last
                }
            }
            _snapshot.value = _snapshot.value.copy(items = updatedItems, lastCompleted = updatedLast)
        }
    }

    internal fun hasActiveWorkFor(file: File): Boolean {
        val key = canonicalKey(file)
        return _snapshot.value.items.any {
            (it.status == QueueItemStatus.PENDING || it.status == QueueItemStatus.RUNNING) &&
                canonicalKey(it.file) == key
        }
    }

    internal fun nextPending(): BatchQueueItem? {
        synchronized(lock) {
            return _snapshot.value.items.firstOrNull { it.status == QueueItemStatus.PENDING }
        }
    }

    internal fun pendingCount(): Int {
        synchronized(lock) {
            return _snapshot.value.items.count { it.status == QueueItemStatus.PENDING }
        }
    }

    internal fun setRunningState(isRunning: Boolean, activeItemId: String?) {
        synchronized(lock) {
            _snapshot.value = _snapshot.value.copy(
                isRunning = isRunning,
                activeItemId = activeItemId
            )
        }
    }

    internal fun updateItem(id: String, transform: (BatchQueueItem) -> BatchQueueItem): BatchQueueItem? {
        synchronized(lock) {
            var target: BatchQueueItem? = null
            val updated = _snapshot.value.items.map { item ->
                if (item.id == id) {
                    transform(item).also { target = it }
                } else {
                    item
                }
            }
            _snapshot.value = _snapshot.value.copy(items = updated)
            return target
        }
    }

    internal fun markCompleted(item: BatchQueueItem) {
        val remaining: Int
        synchronized(lock) {
            val updated = _snapshot.value.items.map { if (it.id == item.id) item else it }
            remaining = updated.count { it.status == QueueItemStatus.PENDING }
            _snapshot.value = _snapshot.value.copy(
                items = updated,
                activeItemId = null,
                lastCompleted = item
            )
        }
        _events.tryEmit(QueueEvent.ItemCompleted(item, remaining))
    }

    internal fun emitEvent(event: QueueEvent) {
        _events.tryEmit(event)
    }

    internal fun isSameOrActive(file: File, targetDir: File): Boolean {
        return file.parentFile != null && StorageScanner.isSamePath(file.parentFile!!, targetDir)
    }

    private fun canonicalKey(file: File): String {
        return runCatching { file.canonicalPath }.getOrDefault(file.absolutePath)
    }

    private fun startService(context: Context) {
        val intent = Intent(context.applicationContext, BatchSubtitleService::class.java)
        runCatching {
            ContextCompat.startForegroundService(context.applicationContext, intent)
        }.onFailure {
            runCatching { context.applicationContext.startService(intent) }
        }
    }
}

class BatchSubtitleService : Service() {
    private val serviceScope = CoroutineScope(SupervisorJob() + Dispatchers.IO)
    private val client = SubNodeClient()
    private var workerJob: Job? = null
    private var lanStreamServer: LanStreamServer? = null

    override fun onBind(intent: Intent?): IBinder? = null

    override fun onCreate() {
        super.onCreate()
        ensureNotificationChannel()
    }

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        startForegroundSafe(buildNotification("准备后台字幕队列...", 0, true))
        if (workerJob?.isActive != true) {
            workerJob = serviceScope.launch {
                runQueueLoop()
            }
        }
        return START_NOT_STICKY
    }

    override fun onDestroy() {
        workerJob?.cancel()
        lanStreamServer?.stop()
        lanStreamServer = null
        SubtitleQueueManager.setRunningState(isRunning = false, activeItemId = null)
        serviceScope.cancel()
        super.onDestroy()
    }

    private suspend fun runQueueLoop() {
        SubtitleQueueManager.setRunningState(isRunning = true, activeItemId = null)
        try {
            while (true) {
                val next = SubtitleQueueManager.nextPending() ?: break
                val node = SubtitleQueueManager.activeNode
                if (node == null) {
                    SubtitleQueueManager.updateItem(next.id) {
                        it.copy(
                            status = QueueItemStatus.FAILED,
                            detail = "✗ 未连接局域网算力节点",
                            error = "未连接局域网算力节点"
                        )
                    }
                    break
                }
                processOneItem(node, next)
            }
        } finally {
            lanStreamServer?.stop()
            lanStreamServer = null
            SubtitleQueueManager.setRunningState(isRunning = false, activeItemId = null)
            stopForegroundCompat()
            stopSelf()
        }
    }

    private suspend fun processOneItem(node: DiscoveredNode, initialItem: BatchQueueItem) {
        SubtitleQueueManager.setRunningState(isRunning = true, activeItemId = initialItem.id)
        SubtitleQueueManager.updateItem(initialItem.id) {
            it.copy(status = QueueItemStatus.RUNNING, progress = 2, detail = "准备处理...")
        }
        updateNotification("处理中：${initialItem.displayName}", 2, false)

        var tempToDelete: File? = null
        var activeStreamToken: String? = null
        val startMs = System.currentTimeMillis()

        try {
            // Secondary duplicate check right before doing heavy work
            if (!initialItem.forceRegenerate) {
                val existing = SubtitleIndexStore.findExistingSubtitle(applicationContext, initialItem.file)
                if (existing != null) {
                    SubtitleQueueManager.updateItem(initialItem.id) {
                        it.copy(
                            status = QueueItemStatus.SKIPPED,
                            progress = 100,
                            savedSrtPath = existing.srtFile.absolutePath,
                            inSameDir = existing.inSameDir,
                            detail = if (existing.inSameDir) "已跳过（同目录已有字幕）" else "已跳过（暂存目录已有字幕）"
                        )
                    }
                    return
                }
            }

            // Verify read access before calling PC node
            val readable = withContext(Dispatchers.IO) {
                runCatching {
                    initialItem.file.inputStream().use { it.read() }
                    true
                }.getOrDefault(false)
            }
            if (!readable) {
                val denied = SubtitleQueueManager.updateItem(initialItem.id) {
                    it.copy(
                        status = QueueItemStatus.FAILED,
                        progress = 0,
                        detail = "✗ 没有权限读取文件 (EACCES)",
                        error = "EACCES (Permission denied)"
                    )
                }
                if (denied != null) {
                    SubtitleQueueManager.emitEvent(QueueEvent.ItemReadDenied(denied))
                }
                return
            }

            val jobId = if (initialItem.isSubtitle) {
                updateProgress(initialItem, 8, "发送外语字幕到 ${node.beacon.nodeName}...")
                val srtText = withContext(Dispatchers.IO) { initialItem.file.readText(Charsets.UTF_8) }
                client.submitSrt(
                    node = node,
                    title = initialItem.displayName,
                    srtText = srtText,
                    sourcePath = initialItem.file.absolutePath
                ).getOrThrow()
            } else {
                var foreignSubSummary: String? = null
                if (!initialItem.forceRegenerate) {
                    updateProgress(initialItem, 3, "① 正在本地探测视频内嵌字幕...")
                    val probe = withContext(Dispatchers.IO) {
                        EmbeddedSubtitleProber.probe(initialItem.file)
                    }
                    if (probe.hasChineseSubtitle) {
                        SubtitleQueueManager.updateItem(initialItem.id) {
                            it.copy(
                                status = QueueItemStatus.SKIPPED,
                                progress = 100,
                                detail = "✓ 已跳过（视频已内嵌中文字幕：${probe.chineseSummary()}，无需听写）"
                            )
                        }
                        return
                    }
                    if (probe.hasForeignTextSubtitle) {
                        foreignSubSummary = probe.foreignSummary()
                    }
                }

                if (foreignSubSummary != null) {
                    // Preserve container so PC extracts & translates embedded foreign subtitles directly without ASR
                    val directPrefEnabled = getSharedPreferences(MAIN_PREFS_NAME, MODE_PRIVATE)
                        .getBoolean(KEY_DIRECT_MODE, false)
                    if (initialItem.file.length() <= AudioTrackExtractor.FALLBACK_MAX_BYTES) {
                        updateProgress(initialItem, 8, "检测到内嵌外语轨（$foreignSubSummary），直传原容器免听写...")
                        client.submitAudioStream(
                            node = node,
                            title = initialItem.displayName,
                            ext = initialItem.file.extension.lowercase().ifBlank { "mkv" },
                            file = initialItem.file,
                            sourcePath = initialItem.file.absolutePath
                        ).getOrThrow()
                    } else if (!initialItem.allowDirectStream && !directPrefEnabled) {
                        val cancelled = SubtitleQueueManager.updateItem(initialItem.id) {
                            it.copy(
                                status = QueueItemStatus.CANCELLED,
                                progress = 0,
                                detail = "等待确认开启局域网直读（免听写翻译内嵌外语轨）"
                            )
                        }
                        if (cancelled != null) {
                            SubtitleQueueManager.emitEvent(
                                QueueEvent.ItemNeedsDirectConfirm(
                                    item = cancelled,
                                    reason = "视频内嵌了外语字幕（$foreignSubSummary），开启直读可直接提取翻译、免语音听写",
                                    fileSizeBytes = initialItem.file.length()
                                )
                            )
                        }
                        return
                    } else {
                        val server = lanStreamServer ?: LanStreamServer().also { lanStreamServer = it }
                        val (token, encodedName) = server.registerFile(initialItem.file)
                        activeStreamToken = token
                        val localIp = withContext(Dispatchers.IO) {
                            LanStreamServer.resolveLocalIpForTarget(node.host, node.beacon.httpPort)
                        } ?: error("无法获取本机局域网 IP")
                        val streamUrl = server.buildStreamUrl(localIp, token, encodedName)
                        updateProgress(initialItem, 10, "直读提取内嵌外语轨（$foreignSubSummary），免语音听写...")
                        client.submitDirectStreamUrl(
                            node = node,
                            title = initialItem.displayName,
                            streamUrl = streamUrl,
                            sourcePath = initialItem.file.absolutePath
                        ).getOrThrow()
                    }
                } else {
                    updateProgress(initialItem, 5, "正在剥离视频音轨...")
                    when (
                        val extractRes = withContext(Dispatchers.IO) {
                            AudioTrackExtractor.extractOrFallback(initialItem.file, cacheDir)
                        }
                    ) {
                        is ExtractResult.Ready -> {
                            val audio = extractRes.audio
                            if (audio.isTemporary) tempToDelete = audio.file
                            updateProgress(initialItem, 10, "${audio.note}，正在上传到 PC...")
                            client.submitAudioStream(
                                node = node,
                                title = initialItem.displayName,
                                ext = audio.ext,
                                file = audio.file,
                                sourcePath = initialItem.file.absolutePath
                            ).getOrThrow()
                        }
                        is ExtractResult.NeedsDirectStream -> {
                            val directPrefEnabled = getSharedPreferences(MAIN_PREFS_NAME, MODE_PRIVATE)
                                .getBoolean(KEY_DIRECT_MODE, false)
                            if (!initialItem.allowDirectStream && !directPrefEnabled) {
                                val cancelled = SubtitleQueueManager.updateItem(initialItem.id) {
                                    it.copy(
                                        status = QueueItemStatus.CANCELLED,
                                        progress = 0,
                                        detail = "等待确认开启局域网直读"
                                    )
                                }
                                if (cancelled != null) {
                                    SubtitleQueueManager.emitEvent(
                                        QueueEvent.ItemNeedsDirectConfirm(
                                            item = cancelled,
                                            reason = extractRes.reason,
                                            fileSizeBytes = extractRes.fileSizeBytes
                                        )
                                    )
                                }
                                return
                            }
                            val server = lanStreamServer ?: LanStreamServer().also { lanStreamServer = it }
                            val (token, encodedName) = server.registerFile(initialItem.file)
                            activeStreamToken = token
                            val localIp = withContext(Dispatchers.IO) {
                                LanStreamServer.resolveLocalIpForTarget(node.host, node.beacon.httpPort)
                            } ?: error("无法获取本机局域网 IP")
                            val streamUrl = server.buildStreamUrl(localIp, token, encodedName)
                            updateProgress(initialItem, 10, "局域网直读通道已开启 (端口 ${server.actualPort})...")
                            client.submitDirectStreamUrl(
                                node = node,
                                title = initialItem.displayName,
                                streamUrl = streamUrl,
                                sourcePath = initialItem.file.absolutePath
                            ).getOrThrow()
                        }
                    }
                }
            }

            // Poll job with transient Wi-Fi retry tolerance
            var consecutiveErrors = 0
            while (true) {
                val infoResult = client.getJob(node, jobId)
                if (infoResult.isFailure) {
                    consecutiveErrors++
                    if (consecutiveErrors >= 5) {
                        throw infoResult.exceptionOrNull() ?: IllegalStateException("连续查询 PC 任务失败")
                    }
                    delay(1500)
                    continue
                }
                consecutiveErrors = 0
                val info = infoResult.getOrThrow()
                val pct = info.progress.coerceIn(0, 100)
                val sec = String.format("%.1f", info.elapsedMs / 1000.0)
                updateProgress(initialItem, pct, "${info.detail} (${sec}s)")

                if (info.stage == "done") {
                    val totalElapsed = System.currentTimeMillis() - startMs
                    val doneItem = if (!info.sidecarPath.isNullOrBlank()) {
                        // PC node already wrote the subtitle straight into the TV/Zidoo disk via SMB.
                        delay(250)
                        val localSidecar = File(
                            initialItem.file.parentFile,
                            sidecarZhSrtName(initialItem.file.name)
                        )
                        SubtitleIndexStore.recordGenerated(
                            applicationContext,
                            GeneratedSubtitleRecord(
                                sourcePath = initialItem.file.absolutePath,
                                sourceName = initialItem.displayName,
                                sourceSize = runCatching { initialItem.file.length() }.getOrDefault(0L),
                                sourceLastModified = runCatching { initialItem.file.lastModified() }.getOrDefault(0L),
                                srtPath = localSidecar.absolutePath,
                                inSameDir = true,
                                subtitleCount = info.subtitleCount,
                                createdAtMs = System.currentTimeMillis(),
                                safUri = null
                            )
                        )
                        initialItem.copy(
                            status = QueueItemStatus.DONE,
                            progress = 100,
                            detail = "✓ 电脑已通过 SMB 直写原视频盘：${localSidecar.name} (${info.subtitleCount} 条)",
                            subtitleCount = info.subtitleCount,
                            elapsedMs = info.elapsedMs.coerceAtLeast(totalElapsed),
                            savedSrtPath = localSidecar.absolutePath,
                            inSameDir = true,
                            writeMethod = WriteMethod.PC_SMB
                        )
                    } else {
                        updateProgress(initialItem, 96, "下载并保存双语字幕...")
                        val bytes = client.downloadResultSrt(node, jobId).getOrThrow()
                        val saveRes = withContext(Dispatchers.IO) {
                            SafStorageHelper.saveSubtitleSmart(applicationContext, initialItem.file, bytes)
                        }
                        SubtitleIndexStore.recordGenerated(
                            applicationContext,
                            GeneratedSubtitleRecord(
                                sourcePath = initialItem.file.absolutePath,
                                sourceName = initialItem.displayName,
                                sourceSize = runCatching { initialItem.file.length() }.getOrDefault(0L),
                                sourceLastModified = runCatching { initialItem.file.lastModified() }.getOrDefault(0L),
                                srtPath = saveRes.file.absolutePath,
                                inSameDir = saveRes.inSameDir,
                                subtitleCount = info.subtitleCount,
                                createdAtMs = System.currentTimeMillis(),
                                safUri = saveRes.safUri
                            )
                        )
                        val detailText = if (saveRes.inSameDir) {
                            val methodTag = if (saveRes.method == WriteMethod.SAF) "SAF" else "同目录"
                            "✓ 已保存（$methodTag）：${saveRes.file.name} (${info.subtitleCount} 条)"
                        } else {
                            "⚠ 原盘未授权写入，已暂存：${saveRes.file.absolutePath}"
                        }
                        initialItem.copy(
                            status = QueueItemStatus.DONE,
                            progress = 100,
                            detail = detailText,
                            subtitleCount = info.subtitleCount,
                            elapsedMs = info.elapsedMs.coerceAtLeast(totalElapsed),
                            savedSrtPath = saveRes.file.absolutePath,
                            inSameDir = saveRes.inSameDir,
                            writeMethod = saveRes.method,
                            posixError = saveRes.posixError,
                            safError = saveRes.safError
                        )
                    }
                    SubtitleQueueManager.markCompleted(doneItem)
                    updateNotification("完成：${initialItem.displayName}", 100, false)
                    break
                } else if (info.stage == "failed") {
                    val errMsg = info.error ?: info.detail
                    SubtitleQueueManager.updateItem(initialItem.id) {
                        it.copy(
                            status = QueueItemStatus.FAILED,
                            detail = "✗ 失败：$errMsg",
                            error = errMsg,
                            elapsedMs = info.elapsedMs
                        )
                    }
                    break
                }
                delay(800)
            }
        } catch (e: Exception) {
            SubtitleQueueManager.updateItem(initialItem.id) {
                it.copy(
                    status = QueueItemStatus.FAILED,
                    detail = "✗ 出错：${e.message}",
                    error = e.message ?: "未知错误",
                    elapsedMs = System.currentTimeMillis() - startMs
                )
            }
        } finally {
            activeStreamToken?.let { token -> lanStreamServer?.unregisterToken(token) }
            tempToDelete?.let { runCatching { it.delete() } }
        }
    }

    private fun updateProgress(item: BatchQueueItem, progress: Int, detail: String) {
        SubtitleQueueManager.updateItem(item.id) {
            it.copy(status = QueueItemStatus.RUNNING, progress = progress, detail = detail)
        }
        val remaining = SubtitleQueueManager.pendingCount()
        val suffix = if (remaining > 0) "（后续 $remaining 集排队）" else ""
        updateNotification("${item.displayName} · $progress% $suffix", progress, false)
    }

    private fun ensureNotificationChannel() {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
            val nm = getSystemService(Context.NOTIFICATION_SERVICE) as? NotificationManager ?: return
            val channel = NotificationChannel(
                CHANNEL_ID,
                "LiveSub TV 后台字幕队列",
                NotificationManager.IMPORTANCE_LOW
            ).apply {
                description = "观影时在后台自动处理后续剧集的双语字幕"
                setShowBadge(false)
            }
            nm.createNotificationChannel(channel)
        }
    }

    private fun buildNotification(text: String, progress: Int, indeterminate: Boolean): Notification {
        val openIntent = Intent(this, MainActivity::class.java).apply {
            flags = Intent.FLAG_ACTIVITY_SINGLE_TOP or Intent.FLAG_ACTIVITY_CLEAR_TOP
        }
        val pendingFlags = PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE
        val pending = PendingIntent.getActivity(this, 0, openIntent, pendingFlags)

        return NotificationCompat.Builder(this, CHANNEL_ID)
            .setSmallIcon(android.R.drawable.stat_sys_download)
            .setContentTitle("LiveSub TV 后台生成双语字幕")
            .setContentText(text)
            .setContentIntent(pending)
            .setOngoing(true)
            .setOnlyAlertOnce(true)
            .setProgress(100, progress.coerceIn(0, 100), indeterminate)
            .build()
    }

    private fun updateNotification(text: String, progress: Int, indeterminate: Boolean) {
        val nm = getSystemService(Context.NOTIFICATION_SERVICE) as? NotificationManager ?: return
        runCatching { nm.notify(NOTIFICATION_ID, buildNotification(text, progress, indeterminate)) }
    }

    private fun startForegroundSafe(notification: Notification) {
        runCatching {
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
                startForeground(
                    NOTIFICATION_ID,
                    notification,
                    ServiceInfo.FOREGROUND_SERVICE_TYPE_DATA_SYNC
                )
            } else {
                startForeground(NOTIFICATION_ID, notification)
            }
        }
    }

    private fun stopForegroundCompat() {
        runCatching {
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.N) {
                stopForeground(STOP_FOREGROUND_REMOVE)
            } else {
                @Suppress("DEPRECATION")
                stopForeground(true)
            }
        }
    }

    companion object {
        private const val CHANNEL_ID = "livesub_batch"
        private const val NOTIFICATION_ID = 18771
        private const val MAIN_PREFS_NAME = "livesub_tv_prefs"
        private const val KEY_DIRECT_MODE = "direct_stream_enabled"
    }
}
